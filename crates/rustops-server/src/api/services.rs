use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use rustops_protocol::{
    AgentOperation, AgentResponse, Ownership, PROTOCOL_VERSION, RpcErrorCode, RpcRequestEnvelope,
    ServiceActionKind,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex as AsyncMutex;

use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{AuditRepo, NewAuditEntry, NewProject, ProjectRepo, ServiceRepo};
use crate::events::EVENT_SERVICE_UPDATED;
use crate::redact::redact_log_line;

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
    pub working_dir: String,
    pub repository_url: Option<String>,
    pub branch: Option<String>,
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
    let working_dir = req.working_dir.trim().to_owned();
    if slug.is_empty()
        || !slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(ApiError::bad_request(
            &request_id,
            "project slug must be non-empty lowercase alphanumeric, '-' or '_'",
        ));
    }
    if name.is_empty() || working_dir.is_empty() {
        return Err(ApiError::bad_request(
            &request_id,
            "project name and working_dir are required",
        ));
    }

    let project = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug,
            name,
            ownership: Ownership::Discovered,
            working_dir,
            repository_url: req.repository_url,
            branch: req.branch,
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
            details_json: json!({ "slug": project.slug }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((StatusCode::CREATED, Json(json!({ "project": project }))))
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
