use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path as StdPath, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use rustops_protocol::{
    AgentOperation, AgentResponse, PROTOCOL_VERSION, PostgresMode, RpcErrorCode,
    RpcRequestEnvelope, SHARED_POSTGRES_HOST, SHARED_POSTGRES_PORT, SqliteUrlFormat,
    validate_network_alias, validate_sqlite_container_path,
};
use serde::Deserialize;
use serde_json::json;

use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{AuditRepo, NewAuditEntry, NewJob, ProjectRepo, SecretRepo, UpdateProject, new_id};
use crate::jobs::deploy::{
    derive_managed_pg_ident, derive_sqlite_volume_name, generate_pg_password,
    provision_managed_postgres_for_project,
};
use crate::redact::redact_log_line;

pub const MAX_DB_UPLOAD_BYTES: usize = 512 * 1024 * 1024;
const SQLITE_MAGIC_HEADER: &[u8; 16] = b"SQLite format 3\0";

struct StagedUploadGuard(PathBuf);

impl Drop for StagedUploadGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(Debug, Deserialize)]
pub struct BackupPostgresRequest {
    pub container_name: String,
    pub db_name: String,
}

#[derive(Debug, Deserialize)]
pub struct RestorePostgresRequest {
    pub container_name: String,
    pub db_name: String,
    pub backup_filename: String,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Debug, Deserialize)]
pub struct DropPostgresRequest {
    pub container_name: String,
    pub db_name: String,
    pub confirm_name: String,
    #[serde(default)]
    pub confirm: bool,
    #[serde(default)]
    pub drop_role: bool,
    #[serde(default)]
    pub remove_dedicated_container: bool,
    #[serde(default = "default_true_bool")]
    pub backup_first: bool,
}

#[derive(Debug, Deserialize)]
pub struct MigrateDatabaseRequest {
    pub target_mode: String,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default = "default_true_bool")]
    pub stop_app: bool,
    #[serde(default = "default_true_bool")]
    pub redeploy_after: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct UploadSqliteQuery {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub env_key: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct UploadPostgresQuery {
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub target_mode: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct BackupSqliteRequest {
    pub project_slug: String,
    #[serde(default)]
    pub db_path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RestoreSqliteRequest {
    pub project_slug: String,
    pub backup_filename: String,
    #[serde(default)]
    pub db_path: Option<String>,
    #[serde(default)]
    pub confirm: bool,
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct ApplyDatabaseWizardRequest {
    pub db_mode: String,
    #[serde(default)]
    pub db_env_key: Option<String>,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub sqlite_path: Option<String>,
    #[serde(default)]
    pub sqlite_format: Option<String>,
    #[serde(default)]
    pub sqlite_value: Option<String>,
    #[serde(default)]
    pub shared_network: Option<bool>,
    #[serde(default)]
    pub network_alias: Option<String>,
    #[serde(default)]
    pub migrate_command: Option<String>,
    #[serde(default)]
    pub provision_now: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct RunMigrationRequest {
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
}

pub fn validate_db_mode(raw: &str) -> Result<String, &'static str> {
    let clean = raw.trim().to_ascii_lowercase();
    match clean.as_str() {
        "auto" | "none" | "shared_postgres" | "dedicated_postgres" | "sqlite" | "external" => {
            Ok(clean)
        }
        _ => Err(
            "db_mode must be one of: auto, none, shared_postgres, dedicated_postgres, sqlite, external",
        ),
    }
}

pub fn validate_env_key(raw: &str) -> Result<String, String> {
    let k = raw.trim();
    if k.is_empty()
        || k.len() > 64
        || !k
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(format!("env key '{raw}' must be UPPER_SNAKE_CASE"));
    }
    if k == "GIT_TOKEN" || k == "WEBHOOK_SECRET" {
        return Err(format!(
            "env key '{k}' is reserved for internal credentials"
        ));
    }
    Ok(k.to_owned())
}

pub fn validate_migrate_command(raw: &str) -> Result<String, &'static str> {
    let cmd = raw.trim();
    if cmd.len() > 512 || cmd.contains('\0') || cmd.contains(['\n', '\r']) {
        return Err("migrate_command must be a single line (max 512 chars)");
    }
    Ok(cmd.to_owned())
}

pub async fn get_infra_overview(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(30),
            operation: AgentOperation::InfraSnapshot,
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let AgentResponse::InfraSnapshot(mut snapshot) = resp else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to InfraSnapshot",
        ));
    };

    // Match database identifiers (app_<slug>_<6hex>) and dedicated containers to known projects.
    let projects = ProjectRepo::list(&state.db.reader)
        .await
        .unwrap_or_default();
    let mut db_to_slug: HashMap<String, String> = HashMap::new();
    let mut vol_to_slug: HashMap<String, String> = HashMap::new();
    let mut slug_to_name: HashMap<String, String> = HashMap::new();
    for p in &projects {
        db_to_slug.insert(derive_managed_pg_ident(&p.slug), p.slug.clone());
        vol_to_slug.insert(derive_sqlite_volume_name(&p.slug), p.slug.clone());
        slug_to_name.insert(p.slug.clone(), p.name.clone());
    }

    for db in &mut snapshot.shared_postgres.databases {
        if db.project_slug.is_none() {
            db.project_slug = db_to_slug.get(&db.name).cloned();
        }
    }
    for srv in &mut snapshot.dedicated_postgres {
        for db in &mut srv.databases {
            if db.project_slug.is_none() {
                db.project_slug = db_to_slug
                    .get(&db.name)
                    .cloned()
                    .or_else(|| srv.project_slug.clone());
            }
        }
    }
    for vol in &mut snapshot.sqlite_volumes {
        if let Some(slug) = vol_to_slug.get(&vol.volume_name) {
            vol.project_slug = Some(slug.clone());
        }
    }

    Ok(Json(json!({
        "infra": snapshot,
        "project_names": slug_to_name,
    })))
}

pub async fn ensure_shared_postgres(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(180),
            operation: AgentOperation::EnsureSharedPostgres,
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let AgentResponse::InfraSnapshot(snapshot) = resp else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to EnsureSharedPostgres",
        ));
    };

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "infra.postgres.ensure".to_owned(),
            target_type: Some("infra".to_owned()),
            target_id: Some("rustops-postgres".to_owned()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "running": snapshot.shared_postgres.running,
                "network_exists": snapshot.network.exists,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "infra": snapshot })))
}

pub async fn backup_postgres(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<BackupPostgresRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(180),
            operation: AgentOperation::BackupPostgresDatabase {
                container_name: req.container_name.trim().to_owned(),
                db_name: req.db_name.trim().to_owned(),
            },
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let AgentResponse::PostgresBackupCreated(backup) = resp else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to BackupPostgresDatabase",
        ));
    };

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "infra.postgres.backup".to_owned(),
            target_type: Some("database".to_owned()),
            target_id: Some(format!("{}/{}", backup.container_name, backup.db_name)),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "filename": backup.filename,
                "size_bytes": backup.size_bytes,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((StatusCode::CREATED, Json(json!({ "backup": backup }))))
}

pub async fn download_postgres_backup(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(filename): Path<String>,
) -> Result<Response, ApiError> {
    if filename.len() < 5
        || filename.len() > 160
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || !(filename.ends_with(".dump") || filename.ends_with(".sql"))
        || !filename
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(ApiError::bad_request(
            &request_id,
            "invalid postgres backup filename",
        ));
    }

    let snap_resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(15),
            operation: AgentOperation::InfraSnapshot,
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let backup_dir = match snap_resp {
        AgentResponse::InfraSnapshot(snap) => snap.backup_dir,
        _ => "/srv/rustops/infra/postgres/backups".to_owned(),
    };

    let full_path = StdPath::new(&backup_dir).join(&filename);
    let meta = fs::symlink_metadata(&full_path)
        .map_err(|_| ApiError::not_found(&request_id, format!("backup '{filename}' not found")))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "policy_denied",
            "backup path must be a regular file",
            &request_id,
        ));
    }

    let bytes = fs::read(&full_path)
        .map_err(|err| ApiError::internal(&request_id, format!("failed reading backup: {err}")))?;

    let mut resp = Response::new(Body::from(bytes));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, cd);
    }
    Ok(resp.into_response())
}

pub async fn restore_postgres(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<RestorePostgresRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !req.confirm {
        return Err(ApiError::bad_request(
            &request_id,
            "restore requires explicit confirm=true",
        ));
    }

    let trimmed_db = req.db_name.trim().to_owned();
    let target_role = if trimmed_db.starts_with("app_") {
        Some(trimmed_db.clone())
    } else {
        None
    };

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(240),
            operation: AgentOperation::RestorePostgresDatabase {
                container_name: req.container_name.trim().to_owned(),
                db_name: trimmed_db,
                backup_filename: req.backup_filename.trim().to_owned(),
                target_role,
            },
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let AgentResponse::PostgresRestored {
        container_name,
        db_name,
        backup_filename,
        detail,
    } = resp
    else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to RestorePostgresDatabase",
        ));
    };

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "infra.postgres.restore".to_owned(),
            target_type: Some("database".to_owned()),
            target_id: Some(format!("{container_name}/{db_name}")),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "backup_filename": backup_filename,
                "detail": detail,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "restored": true,
        "container_name": container_name,
        "db_name": db_name,
        "backup_filename": backup_filename,
        "detail": detail,
    })))
}

pub async fn apply_project_database_wizard(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    Json(req): Json<ApplyDatabaseWizardRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let existing = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let db_mode =
        validate_db_mode(&req.db_mode).map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let db_env_key = match req.db_env_key.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => Some(Some(
            validate_env_key(raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        )),
        None => None,
    };

    let parsed_sqlite_format = match req.sqlite_format.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => Some(Some(
            SqliteUrlFormat::parse(raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        )),
        None => None,
    };
    let sqlite_format_patch = parsed_sqlite_format.map(|opt| opt.map(|f| f.as_str().to_owned()));

    let network_alias = match req.network_alias.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => {
            let clean = validate_network_alias(raw)
                .map_err(|msg| ApiError::bad_request(&request_id, msg))?;
            for probe in [clean.clone(), clean.replace('-', "_")] {
                if let Some(other) = ProjectRepo::get_by_id_or_slug(&state.db.reader, &probe)
                    .await
                    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
                    && other.id != existing.id
                {
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        "conflict",
                        format!(
                            "network_alias '{clean}' conflicts with existing project '{}'",
                            other.slug
                        ),
                        &request_id,
                    ));
                }
            }
            Some(Some(clean))
        }
        None => None,
    };

    let migrate_command = match req.migrate_command.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => Some(Some(
            validate_migrate_command(raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        )),
        None => None,
    };

    let effective_shared_net = match req.shared_network {
        Some(v) => Some(v || matches!(db_mode.as_str(), "shared_postgres" | "dedicated_postgres")),
        None if matches!(db_mode.as_str(), "shared_postgres" | "dedicated_postgres") => Some(true),
        None => None,
    };

    let updated = ProjectRepo::update(
        &state.db.writer,
        &existing.id,
        UpdateProject {
            db_mode: Some(db_mode.clone()),
            db_env_key,
            sqlite_format: sqlite_format_patch,
            shared_network: effective_shared_net,
            network_alias,
            migrate_command,
            ..Default::default()
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("failed updating project: {err}")))?
    .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let env_key = updated
        .db_env_key
        .as_deref()
        .unwrap_or("DATABASE_URL")
        .to_owned();
    let mut provisioned_summary = serde_json::Value::Null;

    if db_mode == "sqlite" {
        let sq_path = req
            .sqlite_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("/data/app.db");
        let mount_dir = validate_sqlite_container_path(sq_path)
            .map_err(|msg| ApiError::bad_request(&request_id, msg))?;
        let eff_fmt = updated
            .sqlite_format
            .as_deref()
            .and_then(|s| SqliteUrlFormat::parse(s).ok())
            .unwrap_or_else(|| SqliteUrlFormat::default_for_env_key(&env_key));
        let sq_val = req
            .sqlite_value
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| eff_fmt.format_path(sq_path));
        SecretRepo::upsert(
            &state.db.writer,
            &state.cipher,
            &updated.id,
            &env_key,
            &sq_val,
        )
        .await
        .map_err(|err| {
            ApiError::internal(&request_id, format!("failed saving sqlite env var: {err}"))
        })?;
        let vol_name = derive_sqlite_volume_name(&updated.slug);
        provisioned_summary = json!({
            "mode": "sqlite",
            "env_key": env_key,
            "volume": vol_name,
            "mount_dir": mount_dir,
            "path": sq_path,
            "format": eff_fmt.as_str(),
            "value": sq_val,
            "detail": format!("Configured persistent SQLite volume {vol_name}:{mount_dir} -> {env_key} ({})", eff_fmt.as_str()),
        });
    } else if db_mode == "external"
        && let Some(ext_url) = req
            .external_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        SecretRepo::upsert(
            &state.db.writer,
            &state.cipher,
            &updated.id,
            &env_key,
            ext_url,
        )
        .await
        .map_err(|err| {
            ApiError::internal(&request_id, format!("failed saving external db URL: {err}"))
        })?;
        provisioned_summary = json!({
            "mode": "external",
            "env_key": env_key,
            "detail": format!("Saved external connection string into {env_key}"),
        });
    } else if req.provision_now
        && matches!(db_mode.as_str(), "shared_postgres" | "dedicated_postgres")
    {
        let mode = if db_mode == "dedicated_postgres" {
            PostgresMode::Dedicated
        } else {
            PostgresMode::Shared
        };
        let mut env_vars =
            SecretRepo::decrypt_all_for_project(&state.db.reader, &state.cipher, &updated.id)
                .await
                .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
        let mut secret_values: Vec<String> = env_vars.iter().map(|(_, v)| v.clone()).collect();

        let prov = provision_managed_postgres_for_project(
            &state.db,
            state.agent.as_ref(),
            &state.cipher,
            &updated,
            mode,
            &env_key,
            &request_id,
            &actor.audit_actor(),
            &mut env_vars,
            &mut secret_values,
            true,
        )
        .await
        .map_err(|err| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "provision_failed",
                err,
                &request_id,
            )
        })?;

        if let Some(p) = prov {
            provisioned_summary = json!({
                "mode": mode.as_str(),
                "host": p.host,
                "port": p.port,
                "database": p.database,
                "username": p.username,
                "env_key": env_key,
                "detail": p.detail,
            });
        }
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.database.wizard".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(updated.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "slug": updated.slug,
                "db_mode": updated.db_mode,
                "shared_network": updated.shared_network,
                "provision_now": req.provision_now,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "project": updated,
        "provisioned": provisioned_summary,
    })))
}

pub async fn run_project_migration(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    payload: Option<Json<RunMigrationRequest>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let req = payload.map(|Json(p)| p).unwrap_or_default();
    let command = req
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(project.migrate_command.as_deref())
        .ok_or_else(|| {
            ApiError::bad_request(
                &request_id,
                "no migrate_command configured on project or request",
            )
        })?;
    let clean_cmd =
        validate_migrate_command(command).map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let env_vars =
        SecretRepo::decrypt_all_for_project(&state.db.reader, &state.cipher, &project.id)
            .await
            .unwrap_or_default();
    let secret_values: Vec<String> = env_vars.into_iter().map(|(_, v)| v).collect();

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(180),
            operation: AgentOperation::RunProjectCommand {
                project_slug: project.slug.clone(),
                service: req.service,
                command: clean_cmd.clone(),
                timeout_secs: Some(150),
            },
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let AgentResponse::ProjectCommandResult {
        exit_code,
        stdout,
        stderr,
        service,
    } = resp
    else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to RunProjectCommand",
        ));
    };

    let safe_stdout = redact_log_line(&stdout, &secret_values);
    let safe_stderr = redact_log_line(&stderr, &secret_values);

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.migrate".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: if exit_code == 0 {
                "ok".to_owned()
            } else {
                "error".to_owned()
            },
            request_id,
            details_json: json!({
                "slug": project.slug,
                "service": service,
                "exit_code": exit_code,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "ok": exit_code == 0,
        "exit_code": exit_code,
        "service": service,
        "stdout": safe_stdout,
        "stderr": safe_stderr,
    })))
}

pub async fn delete_postgres_backup(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(filename): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(30),
            operation: AgentOperation::DeletePostgresBackup {
                filename: filename.clone(),
            },
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let AgentResponse::PostgresBackupDeleted { filename } = resp else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to DeletePostgresBackup",
        ));
    };

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "infra.postgres.backup_deleted".to_owned(),
            target_type: Some("backup".to_owned()),
            target_id: Some(filename.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({ "filename": filename }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "deleted": true, "filename": filename })))
}

pub async fn drop_postgres_database(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<DropPostgresRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let db_name = req.db_name.trim().to_owned();
    let container_name = req.container_name.trim().to_owned();
    if !req.confirm || req.confirm_name.trim() != db_name {
        return Err(ApiError::bad_request(
            &request_id,
            "drop requires confirm=true and confirm_name matching the exact database name",
        ));
    }

    let db_role = if req.drop_role {
        Some(db_name.clone())
    } else {
        None
    };

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(180),
            operation: AgentOperation::DropPostgresDatabase {
                container_name,
                db_name,
                db_role,
                remove_dedicated_container: req.remove_dedicated_container,
                backup_first: req.backup_first,
            },
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let AgentResponse::PostgresDatabaseDropped {
        container_name,
        db_name,
        removed_container,
        backup_filename,
        detail,
    } = resp
    else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to DropPostgresDatabase",
        ));
    };

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "infra.postgres.dropped".to_owned(),
            target_type: Some("database".to_owned()),
            target_id: Some(format!("{container_name}/{db_name}")),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "removed_container": removed_container,
                "backup_filename": backup_filename,
                "detail": detail,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "dropped": true,
        "container_name": container_name,
        "db_name": db_name,
        "removed_container": removed_container,
        "backup_filename": backup_filename,
        "detail": detail,
    })))
}

pub async fn get_project_database_connection(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let env_key = project
        .db_env_key
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("DATABASE_URL")
        .to_owned();

    let secrets = SecretRepo::decrypt_all_for_project(&state.db.reader, &state.cipher, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    let connection_url = secrets
        .into_iter()
        .find(|(k, _)| k == &env_key)
        .map(|(_, v)| v);

    let alias = project
        .network_alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| project.slug.to_ascii_lowercase().replace('_', "-"));
    let stack_reference = format!("${{{{{alias}.{env_key}}}}}");

    let shared_network_required = matches!(
        project.db_mode.as_str(),
        "shared_postgres" | "dedicated_postgres"
    );
    let internal_host = match project.db_mode.as_str() {
        "shared_postgres" => Some(format!("{SHARED_POSTGRES_HOST}:{SHARED_POSTGRES_PORT}")),
        "dedicated_postgres" => Some(format!(
            "rustops-pg-{}:{SHARED_POSTGRES_PORT}",
            project.slug.replace('_', "-")
        )),
        _ => None,
    };
    let sqlite_volume = if project.db_mode == "sqlite" {
        Some(derive_sqlite_volume_name(&project.slug))
    } else {
        None
    };
    let managed_db_name = if shared_network_required {
        Some(derive_managed_pg_ident(&project.slug))
    } else {
        None
    };

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.database.connection_revealed".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "slug": project.slug,
                "db_mode": project.db_mode,
                "env_key": env_key,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "project_slug": project.slug,
        "db_mode": project.db_mode,
        "env_key": env_key,
        "configured": connection_url.is_some(),
        "connection_url": connection_url,
        "stack_reference": stack_reference,
        "in_stack": project.stack_id.is_some(),
        "shared_network_required": shared_network_required,
        "internal_host": internal_host,
        "managed_db_name": managed_db_name,
        "sqlite_volume": sqlite_volume,
    })))
}

pub async fn rotate_project_database_password(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let mode = match project.db_mode.as_str() {
        "shared_postgres" => PostgresMode::Shared,
        "dedicated_postgres" => PostgresMode::Dedicated,
        other => {
            return Err(ApiError::bad_request(
                &request_id,
                format!(
                    "password rotation is only supported for shared_postgres or dedicated_postgres (current mode: '{other}')"
                ),
            ));
        }
    };

    let env_key = project
        .db_env_key
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("DATABASE_URL")
        .to_owned();
    let db_ident = derive_managed_pg_ident(&project.slug);
    let new_pw = generate_pg_password();

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(120),
            operation: AgentOperation::ProvisionPostgres {
                project_slug: project.slug.clone(),
                db_name: db_ident.clone(),
                db_user: db_ident.clone(),
                db_password: new_pw.clone(),
                mode,
            },
        })
        .await
        .map_err(|err| {
            let safe = redact_log_line(&err.message, std::slice::from_ref(&new_pw));
            map_rpc_error(
                &request_id,
                rustops_protocol::RpcError {
                    code: err.code,
                    message: safe,
                },
            )
        })?;

    let AgentResponse::PostgresProvisioned {
        host,
        port,
        database,
        username,
        ..
    } = resp
    else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to ProvisionPostgres",
        ));
    };

    let final_url = format!("postgres://{username}:{new_pw}@{host}:{port}/{database}");
    SecretRepo::upsert(
        &state.db.writer,
        &state.cipher,
        &project.id,
        &env_key,
        &final_url,
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("failed saving secret: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.database.password_rotated".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "slug": project.slug,
                "mode": mode.as_str(),
                "host": host,
                "database": database,
                "env_key": env_key,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "rotated": true,
        "env_key": env_key,
        "host": host,
        "port": port,
        "database": database,
        "connection_url": final_url,
        "note": "Password updated in PostgreSQL and encrypted secrets. Redeploy this project (and update any consumer projects) to apply the new credentials.",
    })))
}

pub async fn trigger_project_database_migrate(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    Json(req): Json<MigrateDatabaseRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    if !matches!(
        project.db_mode.as_str(),
        "shared_postgres" | "dedicated_postgres" | "external"
    ) {
        return Err(ApiError::bad_request(
            &request_id,
            format!(
                "PostgreSQL migration requires source db_mode to be shared_postgres, dedicated_postgres, or external (current: '{}')",
                project.db_mode
            ),
        ));
    }

    let target_mode = req.target_mode.trim().to_ascii_lowercase();
    if !matches!(
        target_mode.as_str(),
        "shared_postgres" | "dedicated_postgres" | "external"
    ) {
        return Err(ApiError::bad_request(
            &request_id,
            "target_mode must be shared_postgres, dedicated_postgres, or external",
        ));
    }
    if project.db_mode == target_mode && target_mode != "external" {
        return Err(ApiError::bad_request(
            &request_id,
            format!("project is already configured for '{target_mode}'"),
        ));
    }
    if target_mode == "external" {
        let ext = req.external_url.as_deref().map(str::trim).unwrap_or("");
        if !(ext.starts_with("postgres://") || ext.starts_with("postgresql://")) {
            return Err(ApiError::bad_request(
                &request_id,
                "external_url must start with postgres:// or postgresql://",
            ));
        }
    }

    let job_payload = json!({
        "project_id": project.id,
        "target_mode": target_mode,
        "external_url": req.external_url.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        "stop_app": req.stop_app,
        "redeploy_after": req.redeploy_after,
    });

    let job = state
        .jobs
        .enqueue_and_wake(NewJob {
            kind: "database.migrate".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            payload_json: job_payload,
            created_by: actor.audit_actor(),
            idempotency_key: None,
            max_attempts: 1,
        })
        .await
        .map_err(|err| {
            ApiError::internal(&request_id, format!("failed queuing migration: {err}"))
        })?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.database.migrate_queued".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "slug": project.slug,
                "source_mode": project.db_mode,
                "target_mode": target_mode,
                "job_id": job.id,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((StatusCode::ACCEPTED, Json(json!({ "job": job }))))
}

pub async fn upload_project_sqlite(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    Query(query): Query<UploadSqliteQuery>,
    body: Body,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let env_key = match query
        .env_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            validate_env_key(raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?
        }
        None => project
            .db_env_key
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("DATABASE_URL")
            .to_owned(),
    };
    let db_path = query
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/data/app.db")
        .to_owned();
    let mount_dir = validate_sqlite_container_path(&db_path)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let explicit_fmt = match query
        .format
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(
            SqliteUrlFormat::parse(raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        ),
        None => project
            .sqlite_format
            .as_deref()
            .and_then(|s| SqliteUrlFormat::parse(s).ok()),
    };
    let eff_fmt = explicit_fmt.unwrap_or_else(|| SqliteUrlFormat::default_for_env_key(&env_key));

    let (_guard, staged_path, written_bytes) = stream_body_to_staged_file(
        state.jobs.staging_root(),
        &format!("sqlite-{}-{}.db", project.slug, new_id()),
        body,
        Some(SQLITE_MAGIC_HEADER),
        &request_id,
    )
    .await?;
    if written_bytes < 100 {
        return Err(ApiError::bad_request(
            &request_id,
            "uploaded SQLite file is too small to be a valid SQLite 3 database",
        ));
    }

    let volume_name = derive_sqlite_volume_name(&project.slug);
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(300),
            operation: AgentOperation::ImportSqliteDatabase {
                project_slug: project.slug.clone(),
                volume_name: volume_name.clone(),
                db_path: db_path.clone(),
                staged_path: staged_path.display().to_string(),
            },
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let AgentResponse::SqliteRestored {
        pre_backup_filename,
        detail,
        ..
    } = resp
    else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to ImportSqliteDatabase",
        ));
    };

    let updated = ProjectRepo::update(
        &state.db.writer,
        &project.id,
        UpdateProject {
            db_mode: Some("sqlite".to_owned()),
            db_env_key: Some(Some(env_key.clone())),
            sqlite_format: Some(Some(eff_fmt.as_str().to_owned())),
            ..Default::default()
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("failed updating project: {err}")))?
    .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let formatted_val = eff_fmt.format_path(&db_path);
    SecretRepo::upsert(
        &state.db.writer,
        &state.cipher,
        &updated.id,
        &env_key,
        &formatted_val,
    )
    .await
    .map_err(|err| {
        ApiError::internal(&request_id, format!("failed saving sqlite secret: {err}"))
    })?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.database.sqlite_uploaded".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(updated.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "slug": updated.slug,
                "volume_name": volume_name,
                "mount_dir": mount_dir,
                "db_path": db_path,
                "size_bytes": written_bytes,
                "pre_backup_filename": pre_backup_filename,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "imported": true,
        "project": updated,
        "volume_name": volume_name,
        "mount_dir": mount_dir,
        "db_path": db_path,
        "env_key": env_key,
        "env_value": formatted_val,
        "size_bytes": written_bytes,
        "pre_backup_filename": pre_backup_filename,
        "detail": detail,
    })))
}

pub async fn upload_project_postgres(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    Query(query): Query<UploadPostgresQuery>,
    body: Body,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let effective_mode = match query
        .target_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some("shared_postgres") => PostgresMode::Shared,
        Some("dedicated_postgres") => PostgresMode::Dedicated,
        Some(other) => {
            return Err(ApiError::bad_request(
                &request_id,
                format!("target_mode '{other}' must be shared_postgres or dedicated_postgres"),
            ));
        }
        None => match project.db_mode.as_str() {
            "dedicated_postgres" => PostgresMode::Dedicated,
            "shared_postgres" | "auto" | "none" | "sqlite" => PostgresMode::Shared,
            other => {
                return Err(ApiError::bad_request(
                    &request_id,
                    format!(
                        "PostgreSQL upload targets managed Postgres (shared or dedicated); current mode is '{other}'"
                    ),
                ));
            }
        },
    };
    let mode_str = match effective_mode {
        PostgresMode::Shared => "shared_postgres",
        PostgresMode::Dedicated => "dedicated_postgres",
    };

    let orig_name = query
        .filename
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let ext = match orig_name.as_deref().map(|s| s.to_ascii_lowercase()) {
        Some(ref s) if s.ends_with(".sql") => "sql",
        _ => "dump",
    };

    let (_guard, staged_path, written_bytes) = stream_body_to_staged_file(
        state.jobs.staging_root(),
        &format!("pg-{}-{}.{ext}", project.slug, new_id()),
        body,
        None,
        &request_id,
    )
    .await?;
    if written_bytes == 0 {
        return Err(ApiError::bad_request(
            &request_id,
            "uploaded PostgreSQL backup file is empty",
        ));
    }

    // Ensure project db_mode and managed PostgreSQL database/role exist before restoring.
    if (project.db_mode != mode_str || !project.shared_network)
        && let Some(updated) = ProjectRepo::update(
            &state.db.writer,
            &project.id,
            UpdateProject {
                db_mode: Some(mode_str.to_owned()),
                shared_network: Some(true),
                ..Default::default()
            },
        )
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("failed updating project: {err}")))?
    {
        project = updated;
    }

    let env_key = project
        .db_env_key
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("DATABASE_URL")
        .to_owned();
    let mut env_vars =
        SecretRepo::decrypt_all_for_project(&state.db.reader, &state.cipher, &project.id)
            .await
            .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    let mut secret_values: Vec<String> = env_vars.iter().map(|(_, v)| v.clone()).collect();

    let prov = provision_managed_postgres_for_project(
        &state.db,
        state.agent.as_ref(),
        &state.cipher,
        &project,
        effective_mode,
        &env_key,
        &request_id,
        &actor.audit_actor(),
        &mut env_vars,
        &mut secret_values,
        true,
    )
    .await
    .map_err(|err| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "provision_failed",
            err,
            &request_id,
        )
    })?
    .ok_or_else(|| ApiError::internal(&request_id, "failed provisioning target PostgreSQL"))?;

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(300),
            operation: AgentOperation::ImportPostgresBackup {
                staged_path: staged_path.display().to_string(),
                container_name: prov.host.clone(),
                db_name: prov.database.clone(),
                target_role: Some(prov.username.clone()),
                original_filename: orig_name,
            },
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let AgentResponse::PostgresRestored {
        container_name,
        db_name,
        backup_filename,
        detail,
    } = resp
    else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to ImportPostgresBackup",
        ));
    };

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.database.postgres_uploaded".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "slug": project.slug,
                "container_name": container_name,
                "db_name": db_name,
                "backup_filename": backup_filename,
                "size_bytes": written_bytes,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "imported": true,
        "project": project,
        "container_name": container_name,
        "db_name": db_name,
        "backup_filename": backup_filename,
        "size_bytes": written_bytes,
        "detail": detail,
    })))
}

pub async fn backup_sqlite(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<BackupSqliteRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let project_slug = req.project_slug.trim().to_owned();
    let volume_name = derive_sqlite_volume_name(&project_slug);
    let db_path = req
        .db_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/data/app.db")
        .to_owned();
    validate_sqlite_container_path(&db_path)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(180),
            operation: AgentOperation::BackupSqliteVolume {
                project_slug: project_slug.clone(),
                volume_name,
                db_path,
            },
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let AgentResponse::SqliteBackupCreated(backup) = resp else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to BackupSqliteVolume",
        ));
    };

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "infra.sqlite.backup".to_owned(),
            target_type: Some("sqlite".to_owned()),
            target_id: Some(project_slug),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "filename": backup.filename,
                "volume_name": backup.volume_name,
                "size_bytes": backup.size_bytes,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((StatusCode::CREATED, Json(json!({ "backup": backup }))))
}

pub async fn download_sqlite_backup(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(filename): Path<String>,
) -> Result<Response, ApiError> {
    if filename.len() < 5
        || filename.len() > 160
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || !(filename.ends_with(".db")
            || filename.ends_with(".sqlite")
            || filename.ends_with(".sqlite3"))
        || !filename
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(ApiError::bad_request(
            &request_id,
            "invalid sqlite backup filename",
        ));
    }

    let snap_resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(15),
            operation: AgentOperation::InfraSnapshot,
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let backup_dir = match snap_resp {
        AgentResponse::InfraSnapshot(snap) if !snap.sqlite_backup_dir.is_empty() => {
            snap.sqlite_backup_dir
        }
        _ => "/srv/rustops/infra/sqlite/backups".to_owned(),
    };

    let full_path = StdPath::new(&backup_dir).join(&filename);
    let meta = fs::symlink_metadata(&full_path)
        .map_err(|_| ApiError::not_found(&request_id, format!("backup '{filename}' not found")))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "policy_denied",
            "backup path must be a regular file",
            &request_id,
        ));
    }

    let bytes = fs::read(&full_path)
        .map_err(|err| ApiError::internal(&request_id, format!("failed reading backup: {err}")))?;

    let mut resp = Response::new(Body::from(bytes));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, cd);
    }
    Ok(resp.into_response())
}

pub async fn restore_sqlite(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<RestoreSqliteRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !req.confirm {
        return Err(ApiError::bad_request(
            &request_id,
            "restore requires explicit confirm=true",
        ));
    }

    let project_slug = req.project_slug.trim().to_owned();
    let volume_name = derive_sqlite_volume_name(&project_slug);
    let db_path = req
        .db_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/data/app.db")
        .to_owned();
    validate_sqlite_container_path(&db_path)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(240),
            operation: AgentOperation::RestoreSqliteBackup {
                project_slug: project_slug.clone(),
                volume_name: volume_name.clone(),
                db_path: db_path.clone(),
                backup_filename: req.backup_filename.trim().to_owned(),
            },
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let AgentResponse::SqliteRestored {
        pre_backup_filename,
        detail,
        ..
    } = resp
    else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to RestoreSqliteBackup",
        ));
    };

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "infra.sqlite.restore".to_owned(),
            target_type: Some("sqlite".to_owned()),
            target_id: Some(project_slug.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "backup_filename": req.backup_filename,
                "volume_name": volume_name,
                "pre_backup_filename": pre_backup_filename,
                "detail": detail,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "restored": true,
        "project_slug": project_slug,
        "volume_name": volume_name,
        "db_path": db_path,
        "pre_backup_filename": pre_backup_filename,
        "detail": detail,
    })))
}

pub async fn delete_sqlite_backup(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(filename): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(30),
            operation: AgentOperation::DeleteSqliteBackup {
                filename: filename.clone(),
            },
        })
        .await
        .map_err(|err| map_rpc_error(&request_id, err))?;

    let AgentResponse::SqliteBackupDeleted { filename } = resp else {
        return Err(ApiError::internal(
            &request_id,
            "unexpected agent response to DeleteSqliteBackup",
        ));
    };

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "infra.sqlite.backup_deleted".to_owned(),
            target_type: Some("backup".to_owned()),
            target_id: Some(filename.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({ "filename": filename }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "deleted": true, "filename": filename })))
}

async fn stream_body_to_staged_file(
    staging_root: &StdPath,
    filename: &str,
    body: Body,
    required_prefix: Option<&[u8]>,
    request_id: &str,
) -> Result<(StagedUploadGuard, PathBuf, usize), ApiError> {
    let uploads_dir = staging_root.join("uploads");
    fs::create_dir_all(&uploads_dir).map_err(|err| {
        ApiError::internal(
            request_id,
            format!("failed creating upload staging directory: {err}"),
        )
    })?;
    let _ = fs::set_permissions(&uploads_dir, fs::Permissions::from_mode(0o750));

    let dest = uploads_dir.join(filename);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dest)
        .map_err(|err| {
            ApiError::internal(request_id, format!("failed creating staged upload: {err}"))
        })?;
    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o640));
    let guard = StagedUploadGuard(dest.clone());

    let mut stream = body.into_data_stream();
    let mut total: usize = 0;
    let mut head_buf: Vec<u8> = Vec::with_capacity(32);

    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|err| {
            ApiError::bad_request(request_id, format!("failed reading upload stream: {err}"))
        })?;
        total = total.saturating_add(chunk.len());
        if total > MAX_DB_UPLOAD_BYTES {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                format!(
                    "uploaded file exceeds maximum allowed size of {} MiB",
                    MAX_DB_UPLOAD_BYTES / (1024 * 1024)
                ),
                request_id,
            ));
        }
        if let Some(prefix) = required_prefix
            && head_buf.len() < prefix.len()
        {
            let need = (prefix.len() - head_buf.len()).min(chunk.len());
            head_buf.extend_from_slice(&chunk[..need]);
            if head_buf.len() == prefix.len() && head_buf.as_slice() != prefix {
                return Err(ApiError::bad_request(
                    request_id,
                    "file header does not match expected SQLite 3 format ('SQLite format 3')",
                ));
            }
        }
        file.write_all(&chunk).map_err(|err| {
            ApiError::internal(request_id, format!("failed writing staged upload: {err}"))
        })?;
    }

    if let Some(prefix) = required_prefix
        && (head_buf.len() < prefix.len() || head_buf.as_slice() != prefix)
    {
        return Err(ApiError::bad_request(
            request_id,
            "file header does not match expected SQLite 3 format ('SQLite format 3')",
        ));
    }
    file.sync_all().map_err(|err| {
        ApiError::internal(request_id, format!("failed flushing staged upload: {err}"))
    })?;

    Ok((guard, dest, total))
}

fn map_rpc_error(request_id: &str, err: rustops_protocol::RpcError) -> ApiError {
    match err.code {
        RpcErrorCode::PolicyDenied | RpcErrorCode::ProtectedService => ApiError::new(
            StatusCode::FORBIDDEN,
            "policy_denied",
            err.message,
            request_id,
        ),
        RpcErrorCode::NotFound => ApiError::not_found(request_id, err.message),
        RpcErrorCode::InvalidRequest => ApiError::bad_request(request_id, err.message),
        RpcErrorCode::Timeout => ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            err.message,
            request_id,
        ),
        _ => ApiError::internal(request_id, err.message),
    }
}
