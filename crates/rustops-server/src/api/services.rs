use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use rustops_protocol::{
    AgentOperation, AgentResponse, ManifestComponent, Ownership, PROTOCOL_VERSION, RpcErrorCode,
    RpcRequestEnvelope, ServiceActionKind, SqliteUrlFormat, validate_manifest_components,
    validate_network_alias,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex as AsyncMutex;

use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{
    AuditRepo, CredentialRepo, DeploymentRepo, DomainRepo, NewAuditEntry, NewProject, ProjectRepo,
    RegistryCredentialRepo, SecretRepo, ServiceRepo, UpdateProject,
};
use crate::deploy::{validate_git_branch, validate_git_url};
use crate::events::EVENT_SERVICE_UPDATED;
use crate::redact::redact_log_line;
use rand::RngCore;

static SERVICE_LOCKS: OnceLock<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>> = OnceLock::new();

fn lock_for_service(service_id: &str) -> Arc<AsyncMutex<()>> {
    let map = SERVICE_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().expect("service locks mutex poisoned");
    Arc::clone(
        guard
            .entry(service_id.to_owned())
            .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
    )
}

#[derive(Debug, Deserialize)]
pub struct CreateProjectRequest {
    pub slug: String,
    pub name: String,
    pub working_dir: Option<String>,
    pub repository_url: Option<String>,
    pub branch: Option<String>,
    pub runtime: Option<String>,
    pub port: Option<u16>,
    #[serde(default)]
    pub auto_deploy: bool,
    pub compose_file: Option<String>,
    pub healthcheck_path: Option<String>,
    pub credential_id: Option<String>,
    #[serde(default)]
    pub registry_credential_id: Option<String>,
    #[serde(default)]
    pub reuse_git_credential_for_ghcr: bool,
    pub git_token: Option<String>,
    #[serde(default)]
    pub db_mode: Option<String>,
    #[serde(default)]
    pub db_env_key: Option<String>,
    #[serde(default)]
    pub sqlite_format: Option<String>,
    #[serde(default)]
    pub shared_network: Option<bool>,
    #[serde(default)]
    pub network_alias: Option<String>,
    #[serde(default)]
    pub migrate_command: Option<String>,
    #[serde(default)]
    pub stack_services: Option<Vec<ManifestComponent>>,
    #[serde(default)]
    pub stack_id: Option<String>,
    #[serde(default)]
    pub deploy_order: Option<i32>,
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateProjectRequest {
    pub name: Option<String>,
    pub repository_url: Option<String>,
    pub branch: Option<String>,
    pub runtime: Option<String>,
    pub port: Option<u16>,
    pub clear_port: Option<bool>,
    pub auto_deploy: Option<bool>,
    pub compose_file: Option<String>,
    pub healthcheck_path: Option<String>,
    pub credential_id: Option<String>,
    pub clear_credential: Option<bool>,
    pub registry_credential_id: Option<String>,
    pub clear_registry_credential: Option<bool>,
    pub reuse_git_credential_for_ghcr: Option<bool>,
    pub git_token: Option<String>,
    pub db_mode: Option<String>,
    pub db_env_key: Option<String>,
    pub sqlite_format: Option<String>,
    pub shared_network: Option<bool>,
    pub network_alias: Option<String>,
    pub migrate_command: Option<String>,
    pub stack_services: Option<Vec<ManifestComponent>>,
    pub stack_id: Option<String>,
    pub clear_stack: Option<bool>,
    pub deploy_order: Option<i32>,
}

fn validate_runtime_mode(raw: &str) -> Result<String, &'static str> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "" | "auto" => Ok("auto".to_owned()),
        "compose" | "docker" | "static" | "python" | "files" | "local" => Ok(normalized),
        _ => Err("runtime must be one of: auto, compose, docker, static, python, files"),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct LogsQuery {
    pub limit: Option<usize>,
    pub cursor: Option<String>,
}

pub async fn list_projects(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let projects = ProjectRepo::list(&state.db.reader).await.map_err(|err| {
        ApiError::internal(&request_id, format!("failed listing projects: {err}"))
    })?;
    Ok(Json(
        json!({ "projects": projects, "total": projects.len() }),
    ))
}

pub async fn create_project(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<CreateProjectRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let slug = req.slug.trim().to_ascii_lowercase();
    let name = req.name.trim().to_owned();
    if slug.is_empty()
        || slug.len() > 64
        || !slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(ApiError::bad_request(
            &request_id,
            "project slug must be 1..64 lowercase alphanumeric, '-' or '_'",
        ));
    }
    if name.is_empty() {
        return Err(ApiError::bad_request(
            &request_id,
            "project name is required",
        ));
    }

    let repository_url = match req
        .repository_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(url) => {
            Some(validate_git_url(url).map_err(|msg| ApiError::bad_request(&request_id, msg))?)
        }
        None => None,
    };

    let branch = match req
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(b) => {
            Some(validate_git_branch(b).map_err(|msg| ApiError::bad_request(&request_id, msg))?)
        }
        None if repository_url.is_some() => Some("main".to_owned()),
        None => None,
    };

    let working_dir = match req
        .working_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(dir) => dir.to_owned(),
        None if repository_url.is_some() => format!("/srv/rustops/stacks/{slug}/current"),
        None => {
            return Err(ApiError::bad_request(
                &request_id,
                "either repository_url or working_dir is required",
            ));
        }
    };

    let runtime = validate_runtime_mode(req.runtime.as_deref().unwrap_or("auto"))
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    if let Some(0) = req.port {
        return Err(ApiError::bad_request(
            &request_id,
            "port must be between 1 and 65535",
        ));
    }

    let ownership = if repository_url.is_some() {
        Ownership::Managed
    } else {
        Ownership::Discovered
    };

    let compose_file = req
        .compose_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let healthcheck_path = req
        .healthcheck_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let credential_id = match req
        .credential_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(cid) => {
            if CredentialRepo::get_metadata(&state.db.reader, cid)
                .await
                .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
                .is_none()
            {
                return Err(ApiError::bad_request(
                    &request_id,
                    format!("credential '{cid}' not found"),
                ));
            }
            Some(cid.to_owned())
        }
        None => None,
    };

    let registry_credential_id = match req
        .registry_credential_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(rcid) => {
            if RegistryCredentialRepo::get_metadata(&state.db.reader, rcid)
                .await
                .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
                .is_none()
            {
                return Err(ApiError::bad_request(
                    &request_id,
                    format!("registry credential '{rcid}' not found"),
                ));
            }
            Some(rcid.to_owned())
        }
        None => None,
    };

    let db_mode = match req.db_mode.as_deref() {
        Some(m) => crate::api::infra::validate_db_mode(m)
            .map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        None => "auto".to_owned(),
    };
    let db_env_key = match req
        .db_env_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(k) => Some(
            crate::api::infra::validate_env_key(k)
                .map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        ),
        None => None,
    };
    let sqlite_format = match req
        .sqlite_format
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(
            SqliteUrlFormat::parse(raw)
                .map_err(|msg| ApiError::bad_request(&request_id, msg))?
                .as_str()
                .to_owned(),
        ),
        None => None,
    };
    let network_alias = match req
        .network_alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(a) => {
            Some(validate_network_alias(a).map_err(|msg| ApiError::bad_request(&request_id, msg))?)
        }
        None => None,
    };
    let migrate_command = match req
        .migrate_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(c) => Some(
            crate::api::infra::validate_migrate_command(c)
                .map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        ),
        None => None,
    };
    let stack_services = req.stack_services.unwrap_or_default();
    if !stack_services.is_empty() {
        validate_manifest_components(&stack_services)
            .map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    }
    let shared_network = req.shared_network.unwrap_or(matches!(
        db_mode.as_str(),
        "shared_postgres" | "dedicated_postgres"
    ));

    let stack_id = match req
        .stack_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(sid) => {
            let stack = crate::db::StackRepo::get_by_id_or_slug(&state.db.reader, sid)
                .await
                .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
                .ok_or_else(|| {
                    ApiError::bad_request(&request_id, format!("stack '{sid}' not found"))
                })?;
            Some(stack.id)
        }
        None => None,
    };
    let deploy_order = req.deploy_order.unwrap_or(100).clamp(1, 9999);

    if let Some(sid) = stack_id.as_deref() {
        let effective_alias = network_alias
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| slug.replace('_', "-"));
        if let Some(other_slug) =
            ProjectRepo::find_alias_conflict(&state.db.reader, &effective_alias, "", Some(sid))
                .await
                .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "alias_conflict",
                format!(
                    "project '{other_slug}' already uses stack DNS alias '{effective_alias}' in this stack — choose a distinct network_alias"
                ),
                &request_id,
            ));
        }
    }

    let project = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug,
            name,
            ownership,
            working_dir,
            repository_url,
            branch,
            runtime,
            port: req.port,
            auto_deploy: req.auto_deploy,
            compose_file,
            healthcheck_path,
            credential_id,
            registry_credential_id,
            reuse_git_credential_for_ghcr: req.reuse_git_credential_for_ghcr,
            db_mode,
            db_env_key,
            sqlite_format,
            shared_network,
            network_alias,
            migrate_command,
            stack_services,
            stack_id,
            deploy_order,
        },
    )
    .await
    .map_err(|err| {
        if err.to_string().contains("UNIQUE") {
            ApiError::new(
                StatusCode::CONFLICT,
                "conflict",
                "a project with that slug already exists",
                &request_id,
            )
        } else {
            ApiError::internal(&request_id, format!("failed creating project: {err}"))
        }
    })?;

    if let Some(token) = req
        .git_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        SecretRepo::upsert(
            &state.db.writer,
            &state.cipher,
            &project.id,
            "GIT_TOKEN",
            token,
        )
        .await
        .map_err(|err| {
            ApiError::internal(&request_id, format!("failed saving git token: {err}"))
        })?;
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.create".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "slug": project.slug,
                "runtime": project.runtime,
                "has_repo": project.repository_url.is_some(),
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((StatusCode::CREATED, Json(json!({ "project": project }))))
}

pub async fn get_project(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let deployments = DeploymentRepo::list_for_project(&state.db.reader, &project.id, 30)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    let secrets = SecretRepo::list_metadata(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    let domains = DomainRepo::list_for_project(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    let has_git_token = secrets.iter().any(|s| s.key == "GIT_TOKEN");
    let has_webhook_secret = secrets.iter().any(|s| s.key == "WEBHOOK_SECRET");
    let credential = match project.credential_id.as_deref() {
        Some(cid) => CredentialRepo::get_metadata(&state.db.reader, cid)
            .await
            .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?,
        None => None,
    };

    Ok(Json(json!({
        "project": project,
        "credential": credential,
        "deployments": deployments,
        "secrets": secrets,
        "domains": domains,
        "has_git_token": has_git_token,
        "has_webhook_secret": has_webhook_secret,
        "webhook_path": format!("/api/v1/webhooks/git/{}", project.slug),
    })))
}

pub async fn update_project(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    Json(req): Json<UpdateProjectRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let existing = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let repository_url = match req.repository_url {
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => Some(Some(
            validate_git_url(&raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        )),
        None => None,
    };
    let branch = match req.branch {
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => Some(Some(
            validate_git_branch(&raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        )),
        None => None,
    };
    let runtime = match req.runtime {
        Some(raw) => Some(
            validate_runtime_mode(&raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        ),
        None => None,
    };
    let port = if req.clear_port == Some(true) {
        Some(None)
    } else if let Some(p) = req.port {
        if p == 0 {
            return Err(ApiError::bad_request(
                &request_id,
                "port must be between 1 and 65535",
            ));
        }
        Some(Some(p))
    } else {
        None
    };

    let credential_id = if req.clear_credential == Some(true) {
        Some(None)
    } else if let Some(cid) = req.credential_id.as_deref() {
        let trimmed = cid.trim();
        if trimmed.is_empty() {
            Some(None)
        } else {
            if CredentialRepo::get_metadata(&state.db.reader, trimmed)
                .await
                .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
                .is_none()
            {
                return Err(ApiError::bad_request(
                    &request_id,
                    format!("credential '{trimmed}' not found"),
                ));
            }
            Some(Some(trimmed.to_owned()))
        }
    } else {
        None
    };

    let registry_credential_id = if req.clear_registry_credential == Some(true) {
        Some(None)
    } else if let Some(rcid) = req.registry_credential_id.as_deref() {
        let trimmed = rcid.trim();
        if trimmed.is_empty() {
            Some(None)
        } else {
            if RegistryCredentialRepo::get_metadata(&state.db.reader, trimmed)
                .await
                .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
                .is_none()
            {
                return Err(ApiError::bad_request(
                    &request_id,
                    format!("registry credential '{trimmed}' not found"),
                ));
            }
            Some(Some(trimmed.to_owned()))
        }
    } else {
        None
    };

    let db_mode = match req.db_mode.as_deref() {
        Some(m) => Some(
            crate::api::infra::validate_db_mode(m)
                .map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        ),
        None => None,
    };
    let db_env_key = match req.db_env_key.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => Some(Some(
            crate::api::infra::validate_env_key(raw)
                .map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        )),
        None => None,
    };
    let sqlite_format = match req.sqlite_format.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => Some(Some(
            SqliteUrlFormat::parse(raw)
                .map_err(|msg| ApiError::bad_request(&request_id, msg))?
                .as_str()
                .to_owned(),
        )),
        None => None,
    };
    let network_alias = match req.network_alias.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => Some(Some(
            validate_network_alias(raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        )),
        None => None,
    };
    let migrate_command = match req.migrate_command.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => Some(Some(
            crate::api::infra::validate_migrate_command(raw)
                .map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        )),
        None => None,
    };
    if let Some(ref comps) = req.stack_services
        && !comps.is_empty()
    {
        validate_manifest_components(comps)
            .map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    }

    let stack_id = if req.clear_stack == Some(true) {
        Some(None)
    } else if let Some(raw) = req.stack_id.as_deref() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            Some(None)
        } else {
            let stack = crate::db::StackRepo::get_by_id_or_slug(&state.db.reader, trimmed)
                .await
                .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
                .ok_or_else(|| {
                    ApiError::bad_request(&request_id, format!("stack '{trimmed}' not found"))
                })?;
            Some(Some(stack.id))
        }
    } else {
        None
    };

    let next_stack_id = match &stack_id {
        Some(opt) => opt.as_deref(),
        None => existing.stack_id.as_deref(),
    };
    if let Some(sid) = next_stack_id
        && (stack_id.is_some() || network_alias.is_some())
    {
        let next_alias = match &network_alias {
            Some(Some(a)) => a.clone(),
            Some(None) => existing.slug.to_ascii_lowercase().replace('_', "-"),
            None => existing
                .network_alias
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .unwrap_or_else(|| existing.slug.to_ascii_lowercase().replace('_', "-")),
        };
        if let Some(other_slug) =
            ProjectRepo::find_alias_conflict(&state.db.reader, &next_alias, &existing.id, Some(sid))
                .await
                .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "alias_conflict",
                format!(
                    "project '{other_slug}' already uses stack DNS alias '{next_alias}' in this stack — choose a distinct network_alias"
                ),
                &request_id,
            ));
        }
    }

    let patch = UpdateProject {
        name: req
            .name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty()),
        repository_url,
        branch,
        runtime,
        port,
        auto_deploy: req.auto_deploy,
        compose_file: req.compose_file.map(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }),
        healthcheck_path: req.healthcheck_path.map(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }),
        credential_id,
        registry_credential_id,
        reuse_git_credential_for_ghcr: req.reuse_git_credential_for_ghcr,
        db_mode,
        db_env_key,
        sqlite_format,
        shared_network: req.shared_network,
        network_alias,
        migrate_command,
        stack_services: req.stack_services,
        stack_id,
        deploy_order: req.deploy_order.map(|o| o.clamp(1, 9999)),
    };

    let updated = ProjectRepo::update(&state.db.writer, &existing.id, patch)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("failed updating project: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    if let Some(token) = req
        .git_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        SecretRepo::upsert(
            &state.db.writer,
            &state.cipher,
            &updated.id,
            "GIT_TOKEN",
            token,
        )
        .await
        .map_err(|err| {
            ApiError::internal(&request_id, format!("failed saving git token: {err}"))
        })?;
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.update".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(updated.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "slug": updated.slug,
                "auto_deploy": updated.auto_deploy,
                "runtime": updated.runtime,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "project": updated })))
}

pub async fn delete_project(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let existing = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let deleted = ProjectRepo::delete(&state.db.writer, &existing.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.delete".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(existing.id.clone()),
            result: if deleted { "ok" } else { "not_found" }.to_owned(),
            request_id,
            details_json: json!({ "slug": existing.slug }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "deleted": deleted })))
}

pub async fn generate_webhook_secret(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let mut raw = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let secret = hex::encode(raw);

    SecretRepo::upsert(
        &state.db.writer,
        &state.cipher,
        &project.id,
        "WEBHOOK_SECRET",
        &secret,
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("failed storing secret: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.webhook_secret_rotated".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({ "slug": project.slug }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "webhook_secret": secret,
        "webhook_path": format!("/api/v1/webhooks/git/{}", project.slug),
    })))
}

pub async fn adopt_project(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("project '{id}' not found")))?;

    let services = ServiceRepo::list_for_project(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    for svc in &services {
        verify_policy_for_service(&state, &actor, &request_id, svc).await?;
    }

    ProjectRepo::set_ownership(&state.db.writer, &project.id, Ownership::Adopted)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    for svc in &services {
        let _ = ServiceRepo::set_ownership(&state.db.writer, &svc.id, Ownership::Adopted).await;
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.adopt".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id: request_id.clone(),
            details_json: json!({ "slug": project.slug, "services_adopted": services.len() }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    let updated = ProjectRepo::get_by_id_or_slug(&state.db.reader, &project.id)
        .await
        .ok()
        .flatten()
        .unwrap_or(project);
    Ok(Json(json!({ "project": updated })))
}

pub async fn list_services(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let services = ServiceRepo::list(&state.db.reader).await.map_err(|err| {
        ApiError::internal(&request_id, format!("failed listing services: {err}"))
    })?;
    Ok(Json(
        json!({ "services": services, "total": services.len() }),
    ))
}

pub async fn adopt_service(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let svc = ServiceRepo::get_by_id_or_external(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("service '{id}' not found")))?;

    if let Err(api_err) = verify_policy_for_service(&state, &actor, &request_id, &svc).await {
        if let Ok(audit) = AuditRepo::record(
            &state.db.writer,
            NewAuditEntry {
                actor: actor.audit_actor(),
                actor_type: actor.actor_type().to_owned(),
                action: "service.adopt".to_owned(),
                target_type: Some("service".to_owned()),
                target_id: Some(svc.id.clone()),
                result: "denied".to_owned(),
                request_id: request_id.clone(),
                details_json: json!({
                    "external_id": svc.external_id,
                    "reason": api_err.message,
                }),
            },
        )
        .await
        {
            publish_audit_event(&state.events, &audit);
        }
        return Err(api_err);
    }

    ServiceRepo::set_ownership(&state.db.writer, &svc.id, Ownership::Adopted)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    let updated = ServiceRepo::get_by_id_or_external(&state.db.reader, &svc.id)
        .await
        .ok()
        .flatten()
        .unwrap_or(svc);

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "service.adopt".to_owned(),
            target_type: Some("service".to_owned()),
            target_id: Some(updated.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({ "external_id": updated.external_id }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    if let Ok(payload) = serde_json::to_value(&updated) {
        state.events.publish(EVENT_SERVICE_UPDATED, payload);
    }

    Ok(Json(json!({ "service": updated })))
}

pub async fn start_service(
    state: State<Arc<AppState>>,
    actor: Actor,
    req_id: Extension<RequestId>,
    path: Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    perform_service_action(state, actor, req_id, path, ServiceActionKind::Start).await
}

pub async fn stop_service(
    state: State<Arc<AppState>>,
    actor: Actor,
    req_id: Extension<RequestId>,
    path: Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    perform_service_action(state, actor, req_id, path, ServiceActionKind::Stop).await
}

pub async fn restart_service(
    state: State<Arc<AppState>>,
    actor: Actor,
    req_id: Extension<RequestId>,
    path: Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    perform_service_action(state, actor, req_id, path, ServiceActionKind::Restart).await
}

async fn perform_service_action(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    action: ServiceActionKind,
) -> Result<Json<serde_json::Value>, ApiError> {
    let svc = ServiceRepo::get_by_id_or_external(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("service '{id}' not found")))?;

    // Hard Ownership Gate: Discovered/External/Archived services are strictly read-only.
    if !matches!(svc.ownership, Ownership::Adopted | Ownership::Managed) {
        let msg = format!(
            "service '{}' has ownership '{}' and cannot be mutated until adopted",
            svc.name, svc.ownership
        );
        if let Ok(audit) = AuditRepo::record(
            &state.db.writer,
            NewAuditEntry {
                actor: actor.audit_actor(),
                actor_type: actor.actor_type().to_owned(),
                action: format!("service.{}", action.as_str()),
                target_type: Some("service".to_owned()),
                target_id: Some(svc.id.clone()),
                result: "denied".to_owned(),
                request_id: request_id.clone(),
                details_json: json!({ "reason": msg }),
            },
        )
        .await
        {
            publish_audit_event(&state.events, &audit);
        }
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ownership_denied",
            msg,
            request_id,
        ));
    }

    let svc_lock = lock_for_service(&svc.id);
    let _guard = svc_lock.lock().await;

    let target = svc.agent_target();
    let rpc_res = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(30),
            operation: AgentOperation::ServiceAction {
                runtime: svc.runtime,
                target,
                action,
            },
        })
        .await;

    match rpc_res {
        Ok(AgentResponse::ServiceActionResult { status, message }) => {
            let _ = ServiceRepo::update_status(&state.db.writer, &svc.id, status).await;
            let updated = ServiceRepo::get_by_id_or_external(&state.db.reader, &svc.id)
                .await
                .ok()
                .flatten()
                .unwrap_or(svc);

            if let Ok(audit) = AuditRepo::record(
                &state.db.writer,
                NewAuditEntry {
                    actor: actor.audit_actor(),
                    actor_type: actor.actor_type().to_owned(),
                    action: format!("service.{}", action.as_str()),
                    target_type: Some("service".to_owned()),
                    target_id: Some(updated.id.clone()),
                    result: "ok".to_owned(),
                    request_id,
                    details_json: json!({ "status": status, "message": message }),
                },
            )
            .await
            {
                publish_audit_event(&state.events, &audit);
            }

            if let Ok(payload) = serde_json::to_value(&updated) {
                state.events.publish(EVENT_SERVICE_UPDATED, payload);
            }

            Ok(Json(json!({ "service": updated, "message": message })))
        }
        Ok(other) => Err(ApiError::internal(
            request_id,
            format!("unexpected agent response: {other:?}"),
        )),
        Err(err) => {
            if let Ok(audit) = AuditRepo::record(
                &state.db.writer,
                NewAuditEntry {
                    actor: actor.audit_actor(),
                    actor_type: actor.actor_type().to_owned(),
                    action: format!("service.{}", action.as_str()),
                    target_type: Some("service".to_owned()),
                    target_id: Some(svc.id.clone()),
                    result: "failed".to_owned(),
                    request_id: request_id.clone(),
                    details_json: json!({ "code": err.code, "message": err.message }),
                },
            )
            .await
            {
                publish_audit_event(&state.events, &audit);
            }
            Err(map_rpc_error(err, &request_id))
        }
    }
}

pub async fn get_service_logs(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    Query(query): Query<LogsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let svc = ServiceRepo::get_by_id_or_external(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("service '{id}' not found")))?;

    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(15),
            operation: AgentOperation::ServiceLogs {
                runtime: svc.runtime,
                target: svc.agent_target(),
                limit,
                cursor: query.cursor,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::ServiceLogs(mut page) => {
            for entry in &mut page.entries {
                entry.line = redact_log_line(&entry.line, &[]);
            }
            Ok(Json(json!({ "service_id": svc.id, "logs": page })))
        }
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to ServiceLogs: {other:?}"),
        )),
    }
}

pub async fn get_service_metrics(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let svc = ServiceRepo::get_by_id_or_external(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("service '{id}' not found")))?;

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(10),
            operation: AgentOperation::ServiceMetrics {
                runtime: svc.runtime,
                target: svc.agent_target(),
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::ServiceMetrics(metrics) => {
            Ok(Json(json!({ "service_id": svc.id, "metrics": metrics })))
        }
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to ServiceMetrics: {other:?}"),
        )),
    }
}

async fn verify_policy_for_service(
    state: &Arc<AppState>,
    actor: &Actor,
    request_id: &str,
    svc: &crate::db::ServiceRecord,
) -> Result<(), ApiError> {
    let target = svc.agent_target();
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.to_owned(),
            actor: actor.audit_actor(),
            timeout_secs: Some(10),
            operation: AgentOperation::CheckTargetPolicy {
                runtime: svc.runtime,
                target,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, request_id))?;

    match resp {
        AgentResponse::PolicyDecision { allowed: true, .. } => Ok(()),
        AgentResponse::PolicyDecision {
            allowed: false,
            reason,
        } => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "policy_denied",
            reason,
            request_id,
        )),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to CheckTargetPolicy: {other:?}"),
        )),
    }
}

pub(crate) fn map_rpc_error(err: rustops_protocol::RpcError, request_id: &str) -> ApiError {
    let status = match err.code {
        RpcErrorCode::ProtectedService
        | RpcErrorCode::PolicyDenied
        | RpcErrorCode::UnauthorizedPeer => StatusCode::FORBIDDEN,
        RpcErrorCode::NotFound => StatusCode::NOT_FOUND,
        RpcErrorCode::InvalidRequest
        | RpcErrorCode::UnsupportedRuntime
        | RpcErrorCode::UnsupportedVersion => StatusCode::BAD_REQUEST,
        RpcErrorCode::Timeout => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, err.code.as_str(), err.message, request_id)
}
