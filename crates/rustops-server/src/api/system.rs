use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use rustops_protocol::{
    AgentOperation, AgentResponse, HostInfoSnapshot, PROTOCOL_VERSION, PolicySummaryView, RpcError,
    RpcErrorCode, RpcRequestEnvelope,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::Actor;
use crate::db::{AuditRepo, HostRepo, NewAuditEntry, NewJob, now_rfc3339};

use super::{ApiError, AppState, RequestId, publish_audit_event};

#[derive(Debug, Default, Deserialize)]
pub struct SystemCheckRequest {
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AgentStatusView {
    pub connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SystemInfoResponse {
    pub agent: AgentStatusView,
    pub host: Option<HostInfoSnapshot>,
    pub policy: Option<PolicySummaryView>,
    pub last_seen_at: Option<String>,
}

pub async fn health() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok" }))
}

pub async fn system_info(
    actor: Actor,
    State(state): State<Arc<AppState>>,
    Extension(RequestId(req_id)): Extension<RequestId>,
) -> Result<Json<SystemInfoResponse>, ApiError> {
    let actor_name = actor.audit_actor();

    match fetch_live_agent_info(state.agent.as_ref(), &req_id, &actor_name).await {
        Ok((version, uptime_secs, host, policy)) => Ok(Json(SystemInfoResponse {
            agent: AgentStatusView {
                connected: true,
                version: Some(version),
                uptime_secs: Some(uptime_secs),
                error: None,
            },
            host: Some(host),
            policy: Some(policy),
            last_seen_at: Some(now_rfc3339()),
        })),
        Err(err) => {
            let cached_host =
                HostRepo::get_primary_host(&state.db.reader)
                    .await
                    .map_err(|db_err| {
                        ApiError::internal(
                            &req_id,
                            format!("failed to load cached host snapshot: {db_err}"),
                        )
                    })?;

            Ok(Json(SystemInfoResponse {
                agent: AgentStatusView {
                    connected: false,
                    version: None,
                    uptime_secs: None,
                    error: Some(err.to_string()),
                },
                host: cached_host.as_ref().map(|h| h.snapshot.clone()),
                policy: None,
                last_seen_at: cached_host.map(|h| h.last_seen_at),
            }))
        }
    }
}

pub async fn system_check(
    actor: Actor,
    State(state): State<Arc<AppState>>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    body: Bytes,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let payload: SystemCheckRequest = if body.iter().all(|b| b.is_ascii_whitespace()) {
        SystemCheckRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|err| {
            ApiError::bad_request(&req_id, format!("invalid JSON request body: {err}"))
        })?
    };

    let mut new_job = NewJob::new("system.check", actor.audit_actor());
    new_job.idempotency_key = payload
        .idempotency_key
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty());
    new_job.payload_json = json!({ "request_id": req_id });

    let job = state
        .jobs
        .enqueue_and_wake(new_job)
        .await
        .map_err(|err| ApiError::internal(&req_id, format!("failed to enqueue job: {err}")))?;

    let audit = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "system.check.enqueued".to_owned(),
            target_type: Some("job".to_owned()),
            target_id: Some(job.id.clone()),
            result: "ok".to_owned(),
            request_id: req_id.clone(),
            details_json: json!({
                "job_id": job.id,
                "idempotency_key": job.idempotency_key,
            }),
        },
    )
    .await
    .map_err(|err| ApiError::internal(&req_id, format!("failed to record audit log: {err}")))?;
    publish_audit_event(&state.events, &audit);

    Ok((StatusCode::ACCEPTED, Json(json!({ "job_id": job.id }))))
}

async fn fetch_live_agent_info(
    agent: &dyn crate::agent_client::AgentClient,
    request_id: &str,
    actor: &str,
) -> Result<(String, u64, HostInfoSnapshot, PolicySummaryView), RpcError> {
    let make_req = |op: AgentOperation| RpcRequestEnvelope {
        version: PROTOCOL_VERSION,
        request_id: request_id.to_owned(),
        actor: actor.to_owned(),
        timeout_secs: Some(5),
        operation: op,
    };

    let (pong_res, host_res, policy_res) = tokio::join!(
        agent.call(make_req(AgentOperation::Ping)),
        agent.call(make_req(AgentOperation::HostInfo)),
        agent.call(make_req(AgentOperation::PolicySummary)),
    );

    let (agent_version, uptime_secs) = match pong_res? {
        AgentResponse::Pong {
            agent_version,
            uptime_secs,
            ..
        } => (agent_version, uptime_secs),
        other => {
            return Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("unexpected Ping response: {other:?}"),
            });
        }
    };

    let host = match host_res? {
        AgentResponse::HostInfo(snapshot) => snapshot,
        other => {
            return Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("unexpected HostInfo response: {other:?}"),
            });
        }
    };

    let policy = match policy_res? {
        AgentResponse::PolicySummary(summary) => summary,
        other => {
            return Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("unexpected PolicySummary response: {other:?}"),
            });
        }
    };

    Ok((agent_version, uptime_secs, host, policy))
}
