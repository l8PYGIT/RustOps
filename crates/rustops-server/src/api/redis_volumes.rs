use std::fs;
use std::path::Path;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, Path as AxumPath, State};
use axum::http::StatusCode;
use rand::RngCore;
use rustops_protocol::{
    AgentOperation, AgentResponse, DetectedRedisService, PROTOCOL_VERSION, RedisConnectionKind,
    RedisEngine, RedisMode, RedisProvisionRequest, RpcRequestEnvelope, SHARED_REDIS_HOST,
    SHARED_REDIS_PORT, parse_compose_file, stack_network_name, validate_memory_quantity,
};
use serde::Deserialize;
use serde_json::json;

use crate::api::services::map_rpc_error;
use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{
    AuditRepo, NewAuditEntry, ProjectRecord, ProjectRedisRepo, ProjectRepo, SecretRepo, StackRepo,
    UpsertProjectRedisConfig,
};

#[derive(Debug, Deserialize)]
pub struct ApplyRedisWizardRequest {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub mode: String,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub connection: Option<String>,
    #[serde(default)]
    pub maxmemory: Option<String>,
    #[serde(default)]
    pub eviction_policy: Option<String>,
    #[serde(default)]
    pub persistence: bool,
    #[serde(default)]
    pub appendonly: bool,
    #[serde(default)]
    pub rdb_save: Option<String>,
    #[serde(default)]
    pub env_key: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub unix_socket_path: Option<String>,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub force_override: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct MigrateRedisRequest {
    pub target_mode: String,
    #[serde(default)]
    pub external_url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RestoreRedisRequest {
    pub backup_filename: String,
}

#[derive(Debug, Deserialize)]
pub struct BackupVolumeRequest {
    #[serde(default)]
    pub project_slug: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RestoreVolumeRequest {
    pub backup_filename: String,
}

#[derive(Debug, Deserialize)]
pub struct MigrateVolumeRequest {
    pub target_volume: String,
}

#[derive(Debug, Deserialize)]
pub struct PruneVolumesRequest {
    pub volume_names: Vec<String>,
    pub confirm: bool,
}

const COMPOSE_FILES: &[&str] = &[
    "docker-compose.yml",
    "docker-compose.yaml",
    "compose.yml",
    "compose.yaml",
];

fn detect_compose_redis_for_project(project: &ProjectRecord) -> Vec<DetectedRedisService> {
    let dir = Path::new(&project.working_dir);
    if let Some(rel) = project.compose_file.as_deref() {
        let p = dir.join(rel);
        if p.is_file()
            && let Ok(text) = fs::read_to_string(p)
        {
            return parse_compose_file(&text)
                .detected_redis_services()
                .into_iter()
                .cloned()
                .collect();
        }
    }
    for cand in COMPOSE_FILES {
        let p = dir.join(cand);
        if p.is_file()
            && let Ok(text) = fs::read_to_string(p)
        {
            return parse_compose_file(&text)
                .detected_redis_services()
                .into_iter()
                .cloned()
                .collect();
        }
    }
    Vec::new()
}

fn generate_redis_password() -> String {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn validate_env_key_name(raw: &str) -> Result<String, String> {
    let k = raw.trim();
    if k.is_empty()
        || k.len() > 64
        || !k
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        || k == "GIT_TOKEN"
        || k == "WEBHOOK_SECRET"
    {
        return Err(format!("invalid Redis env_key '{raw}'"));
    }
    Ok(k.to_owned())
}

pub async fn get_project_redis(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let config = ProjectRedisRepo::get(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    let detected = detect_compose_redis_for_project(&project);

    Ok(Json(json!({
        "project_id": project.id,
        "project_slug": project.slug,
        "config": config,
        "detected_compose_redis": detected,
    })))
}

pub async fn apply_project_redis_wizard(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
    Json(req): Json<ApplyRedisWizardRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let mode =
        RedisMode::parse(&req.mode).map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let engine = match req
        .engine
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(e) => RedisEngine::parse(e).map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        None => RedisEngine::Redis,
    };
    let connection = match req
        .connection
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(c) => {
            RedisConnectionKind::parse(c).map_err(|msg| ApiError::bad_request(&request_id, msg))?
        }
        None => {
            if mode == RedisMode::Unix {
                RedisConnectionKind::Unix
            } else {
                RedisConnectionKind::Tcp
            }
        }
    };
    let maxmemory = req
        .maxmemory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("64mb")
        .to_owned();
    validate_memory_quantity(&maxmemory, "redis", "maxmemory")
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let eviction_policy = req
        .eviction_policy
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("allkeys-lru")
        .to_owned();
    if !matches!(
        eviction_policy.as_str(),
        "noeviction"
            | "allkeys-lru"
            | "volatile-lru"
            | "allkeys-lfu"
            | "volatile-lfu"
            | "allkeys-random"
            | "volatile-random"
            | "volatile-ttl"
    ) {
        return Err(ApiError::bad_request(
            &request_id,
            format!("invalid eviction_policy '{eviction_policy}'"),
        ));
    }

    let env_key = validate_env_key_name(req.env_key.as_deref().unwrap_or("REDIS_URL"))
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let image = req
        .image
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| engine.default_image().to_owned());

    // Prevent duplicate provisioning when the repository Compose file already defines Redis!
    let detected = detect_compose_redis_for_project(&project);
    if req.enabled
        && !detected.is_empty()
        && matches!(
            mode,
            RedisMode::Dedicated | RedisMode::Shared | RedisMode::Unix
        )
        && !req.force_override
    {
        let names: Vec<&str> = detected.iter().map(|d| d.service_name.as_str()).collect();
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "duplicate_redis_prevented",
            format!(
                "Repository Compose already provides Redis service(s): {}. Select mode='existing' to adopt it without duplicate provisioning.",
                names.join(", ")
            ),
            request_id,
        ));
    }

    let mut container_name: Option<String> = None;
    let mut volume_name: Option<String> = None;
    let mut acl_username: Option<String> = None;
    let mut database_index: u8 = 0;
    let mut injected_url: Option<String> = None;
    let detail: String;
    let mut unix_socket_path = req.unix_socket_path.clone();
    let detected_name = detected.first().map(|d| d.service_name.clone());

    if !req.enabled {
        detail = "Managed Redis disabled for project".to_owned();
    } else {
        match mode {
            RedisMode::Existing => {
                if let Some(d) = detected.first() {
                    container_name = Some(format!("rustops-{}-{}-1", project.slug, d.service_name));
                    unix_socket_path = d.unix_socket_path.clone();
                    detail = format!(
                        "Adopted existing repository Redis service '{}' (zero duplicate provisioning)",
                        d.service_name
                    );
                } else {
                    detail = "Configured to use repository-managed Redis service".to_owned();
                }
            }
            RedisMode::External => {
                let url = req
                    .external_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| {
                        s.starts_with("redis://")
                            || s.starts_with("rediss://")
                            || s.starts_with("redis+unix://")
                    })
                    .ok_or_else(|| {
                        ApiError::bad_request(
                            &request_id,
                            "external_url must start with redis://, rediss://, or redis+unix://",
                        )
                    })?;
                SecretRepo::upsert(&state.db.writer, &state.cipher, &project.id, &env_key, url)
                    .await
                    .map_err(|err| {
                        ApiError::internal(&request_id, format!("secret error: {err}"))
                    })?;
                injected_url = Some("[ENCRYPTED]".to_owned());
                detail = format!("Saved encrypted external Redis URL into {env_key}");
            }
            RedisMode::Dedicated | RedisMode::Shared | RedisMode::Unix => {
                let is_unix = mode == RedisMode::Unix || connection == RedisConnectionKind::Unix;
                let password = (!is_unix).then(generate_redis_password);
                if mode == RedisMode::Shared {
                    acl_username = Some(format!("app_{}", project.slug.replace('-', "_")));
                    database_index =
                        ProjectRedisRepo::next_available_shared_db_index(&state.db.reader)
                            .await
                            .unwrap_or(0);
                }
                let stack_net = if mode != RedisMode::Shared
                    && let Some(sid) = project.stack_id.as_deref()
                    && let Ok(Some(st)) = StackRepo::get_by_id_or_slug(&state.db.reader, sid).await
                    && st.network_mode == "isolated"
                {
                    stack_network_name(&st.slug).ok()
                } else {
                    None
                };
                if is_unix && unix_socket_path.is_none() {
                    unix_socket_path = Some("/run/rustops-redis/redis.sock".to_owned());
                }

                let prov_req = RedisProvisionRequest {
                    project_slug: project.slug.clone(),
                    mode,
                    engine,
                    image: image.clone(),
                    connection,
                    maxmemory: maxmemory.clone(),
                    eviction_policy: eviction_policy.clone(),
                    persistence: req.persistence,
                    appendonly: req.appendonly,
                    rdb_save: req.rdb_save.clone(),
                    password: password.clone(),
                    acl_username: acl_username.clone(),
                    database_index,
                    unix_socket_path: unix_socket_path.clone(),
                    stack_network: stack_net,
                };

                let resp = state
                    .agent
                    .call(RpcRequestEnvelope {
                        version: PROTOCOL_VERSION,
                        request_id: request_id.clone(),
                        actor: actor.audit_actor(),
                        timeout_secs: Some(90),
                        operation: AgentOperation::ProvisionRedis(prov_req),
                    })
                    .await
                    .map_err(|err| map_rpc_error(err, &request_id))?;

                let AgentResponse::RedisProvisioned(info) = resp else {
                    return Err(ApiError::internal(
                        request_id,
                        "unexpected response to ProvisionRedis",
                    ));
                };

                container_name = Some(info.container_name.clone());
                volume_name = Some(info.volume_name.clone());
                detail = info.detail;

                let redis_url = if info.connection == RedisConnectionKind::Unix {
                    let sock = info
                        .unix_socket_path
                        .as_deref()
                        .unwrap_or("/run/rustops-redis/redis.sock");
                    format!("redis+unix://{sock}")
                } else if mode == RedisMode::Shared {
                    let user = acl_username.as_deref().unwrap_or("default");
                    let pw = password.as_deref().unwrap_or("");
                    format!(
                        "redis://{user}:{pw}@{SHARED_REDIS_HOST}:{SHARED_REDIS_PORT}/{database_index}"
                    )
                } else {
                    let pw = password.as_deref().unwrap_or("");
                    format!(
                        "redis://:{pw}@{}:{}/0",
                        info.host,
                        info.port.unwrap_or(SHARED_REDIS_PORT)
                    )
                };

                SecretRepo::upsert(
                    &state.db.writer,
                    &state.cipher,
                    &project.id,
                    &env_key,
                    &redis_url,
                )
                .await
                .map_err(|err| ApiError::internal(&request_id, format!("secret error: {err}")))?;
                injected_url = Some("[ENCRYPTED]".to_owned());
            }
        }
    }

    let record = ProjectRedisRepo::upsert(
        &state.db.writer,
        UpsertProjectRedisConfig {
            project_id: project.id.clone(),
            enabled: req.enabled,
            mode: mode.as_str().to_owned(),
            engine: engine.as_str().to_owned(),
            image,
            connection: connection.as_str().to_owned(),
            maxmemory,
            eviction_policy,
            persistence: req.persistence,
            appendonly: req.appendonly,
            rdb_save: req.rdb_save,
            env_key,
            required: req.required,
            unix_socket_path,
            database_index,
            container_name,
            volume_name,
            acl_username,
            detected_service_name: detected_name,
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.redis.apply".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "mode": record.mode,
                "engine": record.engine,
                "connection": record.connection,
                "enabled": record.enabled,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "config": record,
        "injected_env": injected_url.is_some(),
        "detail": detail,
    })))
}

pub async fn get_project_redis_metrics(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let cfg = ProjectRedisRepo::get(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    let detected = detect_compose_redis_for_project(&project);

    let (container_name, unix_sock) =
        if let Some(c) = cfg.as_ref().and_then(|c| c.container_name.clone()) {
            (c, cfg.as_ref().and_then(|c| c.unix_socket_path.clone()))
        } else if let Some(d) = detected.first() {
            (
                format!("rustops-{}-{}-1", project.slug, d.service_name),
                d.unix_socket_path.clone(),
            )
        } else {
            return Err(ApiError::not_found(
                &request_id,
                "No managed or Compose Redis instance configured for this project",
            ));
        };

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(15),
            operation: AgentOperation::InspectRedisMetrics {
                container_name,
                unix_socket_path: unix_sock,
                password: None,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::RedisMetrics(m) => Ok(Json(json!(m))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to InspectRedisMetrics: {other:?}"),
        )),
    }
}

pub async fn test_project_redis_connection(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let cfg = ProjectRedisRepo::get(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    let detected = detect_compose_redis_for_project(&project);

    let (target, sock) = if let Some(c) = cfg.as_ref() {
        if let Some(cn) = &c.container_name {
            (format!("container:{cn}"), c.unix_socket_path.clone())
        } else {
            let secrets =
                SecretRepo::decrypt_all_for_project(&state.db.reader, &state.cipher, &project.id)
                    .await
                    .unwrap_or_default();
            let url = secrets
                .into_iter()
                .find(|(k, _)| k == &c.env_key)
                .map(|(_, v)| v)
                .ok_or_else(|| {
                    ApiError::bad_request(&request_id, "Redis URL secret is not configured")
                })?;
            (url, None)
        }
    } else if let Some(d) = detected.first() {
        (
            format!("container:rustops-{}-{}-1", project.slug, d.service_name),
            d.unix_socket_path.clone(),
        )
    } else {
        return Err(ApiError::not_found(
            &request_id,
            "No Redis configured for this project",
        ));
    };

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(15),
            operation: AgentOperation::TestRedisConnection {
                target,
                unix_socket_path: sock,
                password: None,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::RedisConnectionTested {
            reachable,
            latency_ms,
            detail,
        } => Ok(Json(json!({
            "reachable": reachable,
            "latency_ms": latency_ms,
            "detail": detail,
        }))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to TestRedisConnection: {other:?}"),
        )),
    }
}

pub async fn rotate_project_redis_password(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let cfg = ProjectRedisRepo::get(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, "No managed Redis configured"))?;
    let container_name = cfg.container_name.clone().ok_or_else(|| {
        ApiError::bad_request(&request_id, "Redis mode does not have a managed container")
    })?;
    let mode = RedisMode::parse(&cfg.mode).unwrap_or(RedisMode::Dedicated);
    let new_password = generate_redis_password();

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(20),
            operation: AgentOperation::RotateRedisPassword {
                container_name: container_name.clone(),
                acl_username: cfg.acl_username.clone(),
                new_password: new_password.clone(),
                mode,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    let AgentResponse::RedisPasswordRotated { detail, .. } = resp else {
        return Err(ApiError::internal(
            request_id,
            "unexpected response to RotateRedisPassword",
        ));
    };

    let new_url = if mode == RedisMode::Shared {
        let user = cfg.acl_username.as_deref().unwrap_or("default");
        format!(
            "redis://{user}:{new_password}@{SHARED_REDIS_HOST}:{SHARED_REDIS_PORT}/{}",
            cfg.database_index
        )
    } else {
        format!("redis://:{new_password}@{container_name}:{SHARED_REDIS_PORT}/0")
    };
    SecretRepo::upsert(
        &state.db.writer,
        &state.cipher,
        &project.id,
        &cfg.env_key,
        &new_url,
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("secret error: {err}")))?;

    Ok(Json(json!({
        "rotated": true,
        "env_key": cfg.env_key,
        "detail": detail,
    })))
}

pub async fn backup_project_redis(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;
    let cfg = ProjectRedisRepo::get(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, "No managed Redis configured"))?;
    let container_name = cfg
        .container_name
        .ok_or_else(|| ApiError::bad_request(&request_id, "No managed Redis container"))?;
    let volume_name = cfg
        .volume_name
        .ok_or_else(|| ApiError::bad_request(&request_id, "No managed Redis volume"))?;

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(60),
            operation: AgentOperation::BackupRedis {
                project_slug: project.slug,
                container_name,
                volume_name,
                password: None,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::RedisBackupCreated(info) => Ok(Json(json!(info))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to BackupRedis: {other:?}"),
        )),
    }
}

pub async fn restore_project_redis(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
    Json(req): Json<RestoreRedisRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;
    let cfg = ProjectRedisRepo::get(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, "No managed Redis configured"))?;
    let container_name = cfg
        .container_name
        .ok_or_else(|| ApiError::bad_request(&request_id, "No managed Redis container"))?;
    let volume_name = cfg
        .volume_name
        .ok_or_else(|| ApiError::bad_request(&request_id, "No managed Redis volume"))?;

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(60),
            operation: AgentOperation::RestoreRedis {
                project_slug: project.slug,
                container_name,
                volume_name,
                backup_filename: req.backup_filename,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::RedisRestored {
            container_name,
            backup_filename,
            detail,
        } => Ok(Json(json!({
            "container_name": container_name,
            "backup_filename": backup_filename,
            "detail": detail,
        }))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to RestoreRedis: {other:?}"),
        )),
    }
}

pub async fn migrate_project_redis_mode(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
    Json(req): Json<MigrateRedisRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;
    let existing = ProjectRedisRepo::get(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    // If persistent & migrating from a managed container, take a safety snapshot first
    let mut pre_backup: Option<String> = None;
    if let Some(cfg) = existing.as_ref()
        && cfg.persistence
        && let (Some(cn), Some(vn)) = (&cfg.container_name, &cfg.volume_name)
        && let Ok(AgentResponse::RedisBackupCreated(b)) = state
            .agent
            .call(RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: format!("{request_id}-prebackup"),
                actor: actor.audit_actor(),
                timeout_secs: Some(60),
                operation: AgentOperation::BackupRedis {
                    project_slug: project.slug.clone(),
                    container_name: cn.clone(),
                    volume_name: vn.clone(),
                    password: None,
                },
            })
            .await
    {
        pre_backup = Some(b.filename);
    }

    let apply_req = ApplyRedisWizardRequest {
        enabled: true,
        mode: req.target_mode,
        engine: existing.as_ref().map(|c| c.engine.clone()),
        image: existing.as_ref().map(|c| c.image.clone()),
        connection: None,
        maxmemory: existing.as_ref().map(|c| c.maxmemory.clone()),
        eviction_policy: existing.as_ref().map(|c| c.eviction_policy.clone()),
        persistence: existing.as_ref().is_some_and(|c| c.persistence),
        appendonly: existing.as_ref().is_some_and(|c| c.appendonly),
        rdb_save: existing.as_ref().and_then(|c| c.rdb_save.clone()),
        env_key: existing.as_ref().map(|c| c.env_key.clone()),
        required: existing.as_ref().is_some_and(|c| c.required),
        unix_socket_path: existing.as_ref().and_then(|c| c.unix_socket_path.clone()),
        external_url: req.external_url,
        force_override: true,
    };

    let Json(mut applied) = apply_project_redis_wizard(
        State(state),
        actor,
        Extension(RequestId(request_id)),
        AxumPath(id_or_slug),
        Json(apply_req),
    )
    .await?;
    if let Some(obj) = applied.as_object_mut() {
        obj.insert("pre_migration_backup".to_owned(), json!(pre_backup));
    }
    Ok(Json(applied))
}

pub async fn get_redis_overview(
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
            timeout_secs: Some(20),
            operation: AgentOperation::InspectRedisOverview,
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    let configs = ProjectRedisRepo::list_all(&state.db.reader)
        .await
        .unwrap_or_default();

    match resp {
        AgentResponse::RedisOverview(overview) => Ok(Json(json!({
            "overview": overview,
            "project_configs": configs,
        }))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to InspectRedisOverview: {other:?}"),
        )),
    }
}

pub async fn delete_redis_backup(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(filename): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(15),
            operation: AgentOperation::DeleteRedisBackup { filename },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::RedisBackupDeleted { filename } => {
            Ok(Json(json!({ "deleted": true, "filename": filename })))
        }
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to DeleteRedisBackup: {other:?}"),
        )),
    }
}

// ============================================================
// Volume & Storage Management APIs
// ============================================================

pub async fn list_volumes(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project_slugs: Vec<String> = ProjectRepo::list(&state.db.reader)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.slug)
        .collect();

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(20),
            operation: AgentOperation::ListVolumes { project_slugs },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::VolumesList { volumes, backups } => Ok(Json(json!({
            "volumes": volumes,
            "backups": backups,
        }))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to ListVolumes: {other:?}"),
        )),
    }
}

pub async fn backup_volume(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(volume_name): AxumPath<String>,
    Json(req): Json<BackupVolumeRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(120),
            operation: AgentOperation::BackupVolume {
                volume_name,
                project_slug: req.project_slug,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::VolumeBackupCreated(info) => Ok(Json(json!(info))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to BackupVolume: {other:?}"),
        )),
    }
}

pub async fn restore_volume(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(volume_name): AxumPath<String>,
    Json(req): Json<RestoreVolumeRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(120),
            operation: AgentOperation::RestoreVolume {
                volume_name,
                backup_filename: req.backup_filename,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::VolumeRestored {
            volume_name,
            backup_filename,
            detail,
        } => Ok(Json(json!({
            "volume_name": volume_name,
            "backup_filename": backup_filename,
            "detail": detail,
        }))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to RestoreVolume: {other:?}"),
        )),
    }
}

pub async fn migrate_volume(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(source_volume): AxumPath<String>,
    Json(req): Json<MigrateVolumeRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(180),
            operation: AgentOperation::MigrateVolume {
                source_volume,
                target_volume: req.target_volume,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::VolumeMigrated {
            source_volume,
            target_volume,
            detail,
        } => Ok(Json(json!({
            "source_volume": source_volume,
            "target_volume": target_volume,
            "detail": detail,
        }))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to MigrateVolume: {other:?}"),
        )),
    }
}

pub async fn preview_volume_cleanup(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project_slugs: Vec<String> = ProjectRepo::list(&state.db.reader)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.slug)
        .collect();

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(20),
            operation: AgentOperation::PreviewVolumeCleanup { project_slugs },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::VolumeCleanupPreview(preview) => Ok(Json(json!(preview))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to PreviewVolumeCleanup: {other:?}"),
        )),
    }
}

pub async fn prune_volumes(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<PruneVolumesRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !req.confirm {
        return Err(ApiError::bad_request(
            &request_id,
            "Explicit confirmation (confirm: true) is required before pruning volumes",
        ));
    }
    if req.volume_names.is_empty() {
        return Err(ApiError::bad_request(
            &request_id,
            "Specify at least one orphaned volume name to prune",
        ));
    }

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(60),
            operation: AgentOperation::PruneOrphanedVolumes {
                volume_names: req.volume_names,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::VolumesPruned {
            removed,
            skipped_protected,
            reclaimed_bytes,
        } => {
            if let Ok(audit) = AuditRepo::record(
                &state.db.writer,
                NewAuditEntry {
                    actor: actor.audit_actor(),
                    actor_type: actor.actor_type().to_owned(),
                    action: "volumes.prune".to_owned(),
                    target_type: Some("volume".to_owned()),
                    target_id: None,
                    result: "ok".to_owned(),
                    request_id,
                    details_json: json!({
                        "removed": removed,
                        "skipped_protected": skipped_protected,
                        "reclaimed_bytes": reclaimed_bytes,
                    }),
                },
            )
            .await
            {
                publish_audit_event(&state.events, &audit);
            }
            Ok(Json(json!({
                "removed": removed,
                "skipped_protected": skipped_protected,
                "reclaimed_bytes": reclaimed_bytes,
            })))
        }
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to PruneOrphanedVolumes: {other:?}"),
        )),
    }
}
