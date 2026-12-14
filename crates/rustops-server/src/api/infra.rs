use std::collections::HashMap;
use std::fs;
use std::path::Path as StdPath;
use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rustops_protocol::{
    AgentOperation, AgentResponse, PROTOCOL_VERSION, PostgresMode, RpcErrorCode,
    RpcRequestEnvelope, SqliteUrlFormat, validate_network_alias, validate_sqlite_container_path,
};
use serde::Deserialize;
use serde_json::json;

use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{AuditRepo, NewAuditEntry, ProjectRepo, SecretRepo, UpdateProject};
use crate::jobs::deploy::{
    derive_managed_pg_ident, derive_sqlite_volume_name, provision_managed_postgres_for_project,
};
use crate::redact::redact_log_line;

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
    let mut slug_to_name: HashMap<String, String> = HashMap::new();
    for p in &projects {
        db_to_slug.insert(derive_managed_pg_ident(&p.slug), p.slug.clone());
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

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(240),
            operation: AgentOperation::RestorePostgresDatabase {
                container_name: req.container_name.trim().to_owned(),
                db_name: req.db_name.trim().to_owned(),
                backup_filename: req.backup_filename.trim().to_owned(),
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
