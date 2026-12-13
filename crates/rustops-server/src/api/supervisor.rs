use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use futures_util::future::join_all;
use rustops_protocol::supervisor::validate_supervisor_config_filename;
use rustops_protocol::{
    AgentOperation, AgentResponse, PROTOCOL_VERSION, RpcRequestEnvelope, SupervisorActionKind,
    SupervisorActionResult, SupervisorDaemonInfo, SupervisorLogChunk, SupervisorLogStream,
    SupervisorSnapshot,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::api::services::map_rpc_error;
use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{
    AuditRepo, NewAuditEntry, NewSupervisorInstance, SupervisorInstanceMetadata,
    SupervisorInstanceRepo, UpdateSupervisorInstance, now_rfc3339,
};
use crate::events::EVENT_SUPERVISOR_UPDATED;
use crate::redact::redact_log_line;
use crate::supervisor_rpc::{
    RemoteSupervisorClient, RemoteSupervisorError, validate_supervisor_url,
};

pub const LOCAL_INSTANCE_ID: &str = "local";
const MAX_BULK_ITEMS: usize = 50;

#[derive(Debug, Serialize)]
pub struct SupervisorInstanceOverview {
    pub id: String,
    pub name: String,
    pub url: String,
    pub is_local: bool,
    pub enabled: bool,
    pub tags: String,
    pub username: Option<String>,
    pub has_password: bool,
    pub daemon: SupervisorDaemonInfo,
    pub processes: Vec<rustops_protocol::SupervisorProcessInfo>,
}

#[derive(Debug, Default, Serialize)]
pub struct SupervisorSummary {
    pub total_instances: usize,
    pub online_instances: usize,
    pub total_processes: usize,
    pub running: usize,
    pub stopped: usize,
    pub failed: usize,
    pub transitional: usize,
    pub total_memory_bytes: u64,
}

#[derive(Debug, Deserialize)]
pub struct CreateInstanceRequest {
    pub name: String,
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    #[serde(default)]
    pub tags: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateInstanceRequest {
    pub name: Option<String>,
    pub url: Option<String>,
    pub username: Option<String>,
    pub clear_username: Option<bool>,
    pub password: Option<String>,
    #[serde(default)]
    pub clear_password: bool,
    pub tags: Option<String>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct TestDraftInstanceRequest {
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SupervisorActionRequest {
    pub action: String,
    pub target: Option<String>,
    pub signal: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct BulkActionItem {
    pub instance_id: String,
    pub target: String,
}

#[derive(Debug, Deserialize)]
pub struct BulkActionRequest {
    pub action: String,
    pub items: Vec<BulkActionItem>,
}

#[derive(Debug, Serialize)]
pub struct BulkActionItemResult {
    pub instance_id: String,
    pub target: String,
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct SupervisorLogsQuery {
    pub stream: Option<String>,
    pub offset: Option<i64>,
    pub length: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct WriteConfigRequest {
    pub content: String,
    #[serde(default)]
    pub apply_update: bool,
}

fn default_true() -> bool {
    true
}

fn validate_instance_name(raw: &str) -> Result<String, &'static str> {
    let name = raw.trim();
    if name.is_empty() || name.len() > 64 {
        return Err("instance name must be 1..64 characters");
    }
    if name.eq_ignore_ascii_case(LOCAL_INSTANCE_ID) {
        return Err("instance name 'local' is reserved for the built-in local host");
    }
    if name.chars().any(|c| c.is_control()) {
        return Err("instance name must not contain control characters");
    }
    Ok(name.to_owned())
}

fn clean_tags(raw: &str) -> String {
    raw.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .take(12)
        .collect::<Vec<_>>()
        .join(", ")
}

enum ResolvedTarget {
    Agent { socket_path: Option<String> },
    Remote(RemoteSupervisorClient),
}

async fn resolve_instance_target(
    state: &AppState,
    instance_id: &str,
    request_id: &str,
) -> Result<(String, ResolvedTarget), ApiError> {
    if instance_id == LOCAL_INSTANCE_ID {
        return Ok((
            "Local Host".to_owned(),
            ResolvedTarget::Agent { socket_path: None },
        ));
    }

    let inst = SupervisorInstanceRepo::get(&state.db.reader, instance_id)
        .await
        .map_err(|err| ApiError::internal(request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(
                request_id,
                format!("supervisor instance '{instance_id}' not found"),
            )
        })?;

    if let Some(sock) = inst.url.strip_prefix("unix://") {
        return Ok((
            inst.name,
            ResolvedTarget::Agent {
                socket_path: Some(sock.to_owned()),
            },
        ));
    }

    let password =
        SupervisorInstanceRepo::decrypt_password(&state.db.reader, &state.cipher, &inst.id)
            .await
            .map_err(|err| {
                ApiError::internal(request_id, format!("credential decrypt error: {err}"))
            })?;

    Ok((
        inst.name,
        ResolvedTarget::Remote(RemoteSupervisorClient::new(
            inst.url,
            inst.username,
            password,
        )),
    ))
}

async fn fetch_snapshot_for_target(
    state: &AppState,
    actor: &Actor,
    request_id: &str,
    target: &ResolvedTarget,
) -> SupervisorSnapshot {
    match target {
        ResolvedTarget::Agent { socket_path } => {
            let res = state
                .agent
                .call(RpcRequestEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: request_id.to_owned(),
                    actor: actor.audit_actor(),
                    timeout_secs: Some(8),
                    operation: AgentOperation::SupervisorSnapshot {
                        socket_path: socket_path.clone(),
                    },
                })
                .await;
            match res {
                Ok(AgentResponse::SupervisorSnapshot(snap)) => snap,
                Ok(_) => SupervisorSnapshot {
                    daemon: SupervisorDaemonInfo {
                        available: false,
                        endpoint: socket_path.clone().unwrap_or_else(|| "local".to_owned()),
                        error: Some("unexpected agent response for supervisor snapshot".to_owned()),
                        ..Default::default()
                    },
                    processes: Vec::new(),
                },
                Err(err) => SupervisorSnapshot {
                    daemon: SupervisorDaemonInfo {
                        available: false,
                        endpoint: socket_path.clone().unwrap_or_else(|| "local".to_owned()),
                        error: Some(err.message),
                        ..Default::default()
                    },
                    processes: Vec::new(),
                },
            }
        }
        ResolvedTarget::Remote(client) => client.fetch_snapshot().await,
    }
}

async fn execute_action_for_target(
    state: &AppState,
    actor: &Actor,
    request_id: &str,
    target: &ResolvedTarget,
    action: SupervisorActionKind,
    proc_target: Option<String>,
    signal: Option<String>,
) -> Result<SupervisorActionResult, ApiError> {
    match target {
        ResolvedTarget::Agent { socket_path } => {
            let resp = state
                .agent
                .call(RpcRequestEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: request_id.to_owned(),
                    actor: actor.audit_actor(),
                    timeout_secs: Some(30),
                    operation: AgentOperation::SupervisorAction {
                        socket_path: socket_path.clone(),
                        action,
                        target: proc_target,
                        signal,
                    },
                })
                .await
                .map_err(|err| map_rpc_error(err, request_id))?;
            match resp {
                AgentResponse::SupervisorActionResult(res) => Ok(res),
                _ => Err(ApiError::internal(
                    request_id,
                    "unexpected agent response for supervisor action",
                )),
            }
        }
        ResolvedTarget::Remote(client) => client
            .execute_action(action, proc_target.as_deref(), signal.as_deref())
            .await
            .map_err(|err| map_remote_error(err, request_id)),
    }
}

fn map_remote_error(err: RemoteSupervisorError, request_id: &str) -> ApiError {
    match err {
        RemoteSupervisorError::Invalid(msg) => ApiError::bad_request(request_id, msg),
        RemoteSupervisorError::Fault(f) => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "supervisor_fault",
            f.to_string(),
            request_id,
        ),
        RemoteSupervisorError::Transport(msg) => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "supervisor_unreachable",
            msg,
            request_id,
        ),
    }
}

pub async fn get_overview(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let registered = SupervisorInstanceRepo::list(&state.db.reader)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    let local_fut = {
        let state = Arc::clone(&state);
        let actor = actor.clone();
        let req_id = request_id.clone();
        async move {
            let snap = fetch_snapshot_for_target(
                &state,
                &actor,
                &req_id,
                &ResolvedTarget::Agent { socket_path: None },
            )
            .await;
            SupervisorInstanceOverview {
                id: LOCAL_INSTANCE_ID.to_owned(),
                name: "Local Host".to_owned(),
                url: snap.daemon.endpoint.clone(),
                is_local: true,
                enabled: true,
                tags: "local".to_owned(),
                username: None,
                has_password: false,
                daemon: snap.daemon,
                processes: snap.processes,
            }
        }
    };

    let remote_futs = registered.into_iter().map(|inst| {
        let state = Arc::clone(&state);
        let actor = actor.clone();
        let req_id = request_id.clone();
        async move {
            if !inst.enabled {
                return SupervisorInstanceOverview {
                    id: inst.id,
                    name: inst.name,
                    url: inst.url.clone(),
                    is_local: false,
                    enabled: false,
                    tags: inst.tags,
                    username: inst.username,
                    has_password: inst.has_password,
                    daemon: SupervisorDaemonInfo {
                        available: false,
                        endpoint: inst.url,
                        error: Some("Instance is disabled".to_owned()),
                        ..Default::default()
                    },
                    processes: Vec::new(),
                };
            }

            let target = if let Some(sock) = inst.url.strip_prefix("unix://") {
                ResolvedTarget::Agent {
                    socket_path: Some(sock.to_owned()),
                }
            } else {
                let password = SupervisorInstanceRepo::decrypt_password(
                    &state.db.reader,
                    &state.cipher,
                    &inst.id,
                )
                .await
                .ok()
                .flatten();
                ResolvedTarget::Remote(RemoteSupervisorClient::new(
                    inst.url.clone(),
                    inst.username.clone(),
                    password,
                ))
            };

            let snap = fetch_snapshot_for_target(&state, &actor, &req_id, &target).await;
            SupervisorInstanceOverview {
                id: inst.id,
                name: inst.name,
                url: inst.url,
                is_local: false,
                enabled: inst.enabled,
                tags: inst.tags,
                username: inst.username,
                has_password: inst.has_password,
                daemon: snap.daemon,
                processes: snap.processes,
            }
        }
    });

    let (local_overview, remote_overviews) = tokio::join!(local_fut, join_all(remote_futs));
    let mut instances = Vec::with_capacity(1 + remote_overviews.len());
    instances.push(local_overview);
    instances.extend(remote_overviews);

    let mut summary = SupervisorSummary::default();
    for inst in &instances {
        if inst.enabled {
            summary.total_instances += 1;
            if inst.daemon.available {
                summary.online_instances += 1;
            }
        }
        for p in &inst.processes {
            summary.total_processes += 1;
            match p.statename.to_ascii_uppercase().as_str() {
                "RUNNING" => summary.running += 1,
                "STOPPED" | "EXITED" => summary.stopped += 1,
                "FATAL" | "BACKOFF" => summary.failed += 1,
                "STARTING" | "STOPPING" => summary.transitional += 1,
                _ => {}
            }
            if let Some(mem) = p.memory_bytes {
                summary.total_memory_bytes = summary.total_memory_bytes.saturating_add(mem);
            }
        }
    }

    Ok(Json(json!({
        "instances": instances,
        "summary": summary,
        "fetched_at": now_rfc3339(),
    })))
}

pub async fn list_instances(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let instances: Vec<SupervisorInstanceMetadata> = SupervisorInstanceRepo::list(&state.db.reader)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({
        "instances": instances,
        "total": instances.len(),
    })))
}

pub async fn create_instance(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<CreateInstanceRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let name =
        validate_instance_name(&req.name).map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let url =
        validate_supervisor_url(&req.url).map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let username = req
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());
    let password = req.password.as_deref().filter(|p| !p.is_empty());
    let tags = clean_tags(&req.tags);

    let created = SupervisorInstanceRepo::create(
        &state.db.writer,
        &state.cipher,
        NewSupervisorInstance {
            name: &name,
            url: &url,
            username,
            password,
            tags: &tags,
            enabled: req.enabled,
        },
    )
    .await
    .map_err(|err| {
        if err.to_string().contains("UNIQUE") {
            ApiError::new(
                StatusCode::CONFLICT,
                "conflict",
                format!("supervisor instance '{name}' already exists"),
                &request_id,
            )
        } else {
            ApiError::internal(
                &request_id,
                format!("failed creating supervisor instance: {err}"),
            )
        }
    })?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "supervisor.instance.create".to_owned(),
            target_type: Some("supervisor_instance".to_owned()),
            target_id: Some(created.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({ "name": created.name, "url": created.url }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    state.events.publish(
        EVENT_SUPERVISOR_UPDATED,
        json!({ "kind": "instance_created", "instance_id": created.id }),
    );

    Ok((StatusCode::CREATED, Json(json!({ "instance": created }))))
}

pub async fn update_instance(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    Json(req): Json<UpdateInstanceRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if id == LOCAL_INSTANCE_ID {
        return Err(ApiError::bad_request(
            &request_id,
            "the built-in 'local' supervisor instance cannot be edited",
        ));
    }

    let name = match req.name {
        Some(raw) => Some(
            validate_instance_name(&raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        ),
        None => None,
    };
    let url = match req.url {
        Some(raw) => Some(
            validate_supervisor_url(&raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        ),
        None => None,
    };
    let username_owned: Option<Option<String>> = if req.clear_username == Some(true) {
        Some(None)
    } else {
        req.username.map(|u| {
            let t = u.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_owned())
            }
        })
    };
    let tags = req.tags.as_deref().map(clean_tags);

    let updated = SupervisorInstanceRepo::update(
        &state.db.writer,
        &state.cipher,
        &id,
        UpdateSupervisorInstance {
            name: name.as_deref(),
            url: url.as_deref(),
            username: username_owned.as_ref().map(|opt| opt.as_deref()),
            password: req.password.as_deref(),
            clear_password: req.clear_password,
            tags: tags.as_deref(),
            enabled: req.enabled,
        },
    )
    .await
    .map_err(|err| {
        if err.to_string().contains("UNIQUE") {
            ApiError::new(
                StatusCode::CONFLICT,
                "conflict",
                "a supervisor instance with that name already exists",
                &request_id,
            )
        } else {
            ApiError::internal(
                &request_id,
                format!("failed updating supervisor instance: {err}"),
            )
        }
    })?
    .ok_or_else(|| {
        ApiError::not_found(&request_id, format!("supervisor instance '{id}' not found"))
    })?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "supervisor.instance.update".to_owned(),
            target_type: Some("supervisor_instance".to_owned()),
            target_id: Some(updated.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({ "name": updated.name, "enabled": updated.enabled }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    state.events.publish(
        EVENT_SUPERVISOR_UPDATED,
        json!({ "kind": "instance_updated", "instance_id": updated.id }),
    );

    Ok(Json(json!({ "instance": updated })))
}

pub async fn delete_instance(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if id == LOCAL_INSTANCE_ID {
        return Err(ApiError::bad_request(
            &request_id,
            "the built-in 'local' supervisor instance cannot be deleted",
        ));
    }

    let existing = SupervisorInstanceRepo::get(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("supervisor instance '{id}' not found"))
        })?;

    let deleted = SupervisorInstanceRepo::delete(&state.db.writer, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "supervisor.instance.delete".to_owned(),
            target_type: Some("supervisor_instance".to_owned()),
            target_id: Some(existing.id.clone()),
            result: if deleted { "ok" } else { "not_found" }.to_owned(),
            request_id,
            details_json: json!({ "name": existing.name }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    state.events.publish(
        EVENT_SUPERVISOR_UPDATED,
        json!({ "kind": "instance_deleted", "instance_id": existing.id }),
    );

    Ok(Json(json!({ "deleted": deleted })))
}

pub async fn test_instance(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (_name, target) = resolve_instance_target(&state, &id, &request_id).await?;
    let snap = fetch_snapshot_for_target(&state, &actor, &request_id, &target).await;
    Ok(Json(json!({
        "ok": snap.daemon.available,
        "daemon": snap.daemon,
        "process_count": snap.processes.len(),
    })))
}

pub async fn test_draft_instance(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<TestDraftInstanceRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let url =
        validate_supervisor_url(&req.url).map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let target = if let Some(sock) = url.strip_prefix("unix://") {
        ResolvedTarget::Agent {
            socket_path: Some(sock.to_owned()),
        }
    } else {
        ResolvedTarget::Remote(RemoteSupervisorClient::new(
            url,
            req.username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            req.password.filter(|p| !p.is_empty()),
        ))
    };
    let snap = fetch_snapshot_for_target(&state, &actor, &request_id, &target).await;
    Ok(Json(json!({
        "ok": snap.daemon.available,
        "daemon": snap.daemon,
        "process_count": snap.processes.len(),
    })))
}

pub async fn instance_action(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    Json(req): Json<SupervisorActionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let action = SupervisorActionKind::parse(&req.action).ok_or_else(|| {
        ApiError::bad_request(
            &request_id,
            format!("unsupported supervisor action '{}'", req.action),
        )
    })?;

    let (inst_name, target) = resolve_instance_target(&state, &id, &request_id).await?;
    let result = execute_action_for_target(
        &state,
        &actor,
        &request_id,
        &target,
        action,
        req.target.clone(),
        req.signal.clone(),
    )
    .await?;

    let snapshot = fetch_snapshot_for_target(&state, &actor, &request_id, &target).await;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: format!("supervisor.{}", action.as_str()),
            target_type: Some("supervisor_instance".to_owned()),
            target_id: Some(id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "instance": inst_name,
                "target": req.target,
                "signal": req.signal,
                "message": result.message,
                "added": result.added,
                "changed": result.changed,
                "removed": result.removed,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    state.events.publish(
        EVENT_SUPERVISOR_UPDATED,
        json!({ "kind": "action", "instance_id": id, "action": action.as_str() }),
    );

    Ok(Json(json!({
        "result": result,
        "snapshot": snapshot,
    })))
}

pub async fn bulk_action(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<BulkActionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let action = match SupervisorActionKind::parse(&req.action) {
        Some(
            a @ (SupervisorActionKind::Start
            | SupervisorActionKind::Stop
            | SupervisorActionKind::Restart
            | SupervisorActionKind::ClearLog),
        ) => a,
        _ => {
            return Err(ApiError::bad_request(
                &request_id,
                "bulk action must be one of: start, stop, restart, clear_log",
            ));
        }
    };

    if req.items.is_empty() || req.items.len() > MAX_BULK_ITEMS {
        return Err(ApiError::bad_request(
            &request_id,
            format!("bulk action requires 1..={MAX_BULK_ITEMS} items"),
        ));
    }

    let futs = req.items.into_iter().map(|item| {
        let state = Arc::clone(&state);
        let actor = actor.clone();
        let req_id = request_id.clone();
        async move {
            match resolve_instance_target(&state, &item.instance_id, &req_id).await {
                Ok((_name, resolved)) => match execute_action_for_target(
                    &state,
                    &actor,
                    &req_id,
                    &resolved,
                    action,
                    Some(item.target.clone()),
                    None,
                )
                .await
                {
                    Ok(res) => BulkActionItemResult {
                        instance_id: item.instance_id,
                        target: item.target,
                        ok: true,
                        message: res.message,
                    },
                    Err(err) => BulkActionItemResult {
                        instance_id: item.instance_id,
                        target: item.target,
                        ok: false,
                        message: err.message,
                    },
                },
                Err(err) => BulkActionItemResult {
                    instance_id: item.instance_id,
                    target: item.target,
                    ok: false,
                    message: err.message,
                },
            }
        }
    });

    let results = join_all(futs).await;
    let succeeded = results.iter().filter(|r| r.ok).count();
    let failed = results.len() - succeeded;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: format!("supervisor.bulk_{}", action.as_str()),
            target_type: Some("supervisor".to_owned()),
            target_id: None,
            result: if failed == 0 { "ok" } else { "partial" }.to_owned(),
            request_id,
            details_json: json!({ "succeeded": succeeded, "failed": failed }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    state.events.publish(
        EVENT_SUPERVISOR_UPDATED,
        json!({ "kind": "bulk_action", "action": action.as_str() }),
    );

    Ok(Json(json!({
        "succeeded": succeeded,
        "failed": failed,
        "results": results,
    })))
}

pub async fn get_process_logs(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path((id, process_name)): Path<(String, String)>,
    Query(query): Query<SupervisorLogsQuery>,
) -> Result<Json<SupervisorLogChunk>, ApiError> {
    let stream = SupervisorLogStream::parse(query.stream.as_deref().unwrap_or("stdout"))
        .ok_or_else(|| ApiError::bad_request(&request_id, "stream must be 'stdout' or 'stderr'"))?;
    let offset = query.offset.unwrap_or(0).max(0);
    let length = query.length.unwrap_or(32_768).clamp(1, 65_536);

    let (_name, target) = resolve_instance_target(&state, &id, &request_id).await?;
    let mut chunk = match target {
        ResolvedTarget::Agent { socket_path } => {
            let resp = state
                .agent
                .call(RpcRequestEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: request_id.clone(),
                    actor: actor.audit_actor(),
                    timeout_secs: Some(10),
                    operation: AgentOperation::SupervisorTailLog {
                        socket_path,
                        target: process_name,
                        stream,
                        offset,
                        length,
                    },
                })
                .await
                .map_err(|err| map_rpc_error(err, &request_id))?;
            match resp {
                AgentResponse::SupervisorLogChunk(c) => c,
                _ => {
                    return Err(ApiError::internal(
                        &request_id,
                        "unexpected agent response for supervisor logs",
                    ));
                }
            }
        }
        ResolvedTarget::Remote(client) => client
            .tail_log(&process_name, stream, offset, length)
            .await
            .map_err(|err| map_remote_error(err, &request_id))?,
    };

    // Always redact sensitive secrets/tokens/keys line-by-line before sending to clients.
    let trailing_newline = chunk.data.ends_with('\n');
    let mut redacted = chunk
        .data
        .lines()
        .map(|line| redact_log_line(line, &[]))
        .collect::<Vec<_>>()
        .join("\n");
    if trailing_newline && !redacted.is_empty() {
        redacted.push('\n');
    }
    chunk.data = redacted;

    Ok(Json(chunk))
}

pub async fn list_configs(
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
            timeout_secs: Some(10),
            operation: AgentOperation::SupervisorListConfigs,
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::SupervisorConfigList {
            conf_dir,
            available,
            files,
        } => Ok(Json(json!({
            "conf_dir": conf_dir,
            "available": available,
            "files": files,
        }))),
        _ => Err(ApiError::internal(
            &request_id,
            "unexpected agent response for supervisor config list",
        )),
    }
}

pub async fn read_config(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(filename): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let clean = validate_supervisor_config_filename(&filename)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(10),
            operation: AgentOperation::SupervisorReadConfig {
                filename: clean.to_owned(),
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::SupervisorConfigRead(file) => Ok(Json(json!({ "config": file }))),
        _ => Err(ApiError::internal(
            &request_id,
            "unexpected agent response for supervisor config read",
        )),
    }
}

pub async fn write_config(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(filename): Path<String>,
    Json(req): Json<WriteConfigRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let clean = validate_supervisor_config_filename(&filename)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(15),
            operation: AgentOperation::SupervisorWriteConfig {
                filename: clean.to_owned(),
                content: req.content,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    let (written_name, path, backup_path) = match resp {
        AgentResponse::SupervisorConfigWritten {
            filename,
            path,
            backup_path,
        } => (filename, path, backup_path),
        _ => {
            return Err(ApiError::internal(
                &request_id,
                "unexpected agent response for supervisor config write",
            ));
        }
    };

    let mut update_result: Option<SupervisorActionResult> = None;
    let mut update_error: Option<String> = None;
    if req.apply_update {
        match execute_action_for_target(
            &state,
            &actor,
            &request_id,
            &ResolvedTarget::Agent { socket_path: None },
            SupervisorActionKind::Update,
            None,
            None,
        )
        .await
        {
            Ok(res) => update_result = Some(res),
            Err(err) => update_error = Some(err.message),
        }
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "supervisor.config.write".to_owned(),
            target_type: Some("supervisor_config".to_owned()),
            target_id: Some(written_name.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "path": path,
                "apply_update": req.apply_update,
                "update_error": update_error,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    state.events.publish(
        EVENT_SUPERVISOR_UPDATED,
        json!({ "kind": "config_written", "filename": written_name }),
    );

    Ok(Json(json!({
        "filename": written_name,
        "path": path,
        "backup_path": backup_path,
        "update_result": update_result,
        "update_error": update_error,
    })))
}

pub async fn delete_config(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(filename): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let clean = validate_supervisor_config_filename(&filename)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(15),
            operation: AgentOperation::SupervisorDeleteConfig {
                filename: clean.to_owned(),
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    let (deleted_name, path) = match resp {
        AgentResponse::SupervisorConfigDeleted { filename, path } => (filename, path),
        _ => {
            return Err(ApiError::internal(
                &request_id,
                "unexpected agent response for supervisor config delete",
            ));
        }
    };

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "supervisor.config.delete".to_owned(),
            target_type: Some("supervisor_config".to_owned()),
            target_id: Some(deleted_name.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({ "path": path }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    state.events.publish(
        EVENT_SUPERVISOR_UPDATED,
        json!({ "kind": "config_deleted", "filename": deleted_name }),
    );

    Ok(Json(json!({
        "deleted": true,
        "filename": deleted_name,
        "path": path,
    })))
}
