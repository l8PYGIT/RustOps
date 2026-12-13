use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, Query, State};
use axum::http::StatusCode;
use rustops_protocol::Runtime;
use serde::Deserialize;
use serde_json::json;

use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{AuditRepo, DiscoveryRepo, NewAuditEntry, NewJob};

#[derive(Debug, Default, Deserialize)]
pub struct DiscoveryQuery {
    pub runtime: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct TriggerScanRequest {
    pub idempotency_key: Option<String>,
}

pub async fn trigger_scan(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    payload: Option<Json<TriggerScanRequest>>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let idempotency_key = payload
        .and_then(|Json(p)| p.idempotency_key)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let job = state
        .jobs
        .enqueue_and_wake(NewJob {
            kind: "discovery.scan".to_owned(),
            target_type: Some("host".to_owned()),
            target_id: None,
            idempotency_key,
            payload_json: json!({}),
            max_attempts: 2,
            created_by: actor.audit_actor(),
        })
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("failed to enqueue scan: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "discovery.scan.enqueued".to_owned(),
            target_type: Some("job".to_owned()),
            target_id: Some(job.id.clone()),
            result: "ok".to_owned(),
            request_id: request_id.clone(),
            details_json: json!({ "job_id": job.id }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((StatusCode::ACCEPTED, Json(json!({ "job_id": job.id }))))
}

pub async fn get_results(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Query(query): Query<DiscoveryQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let runtime_filter = match query
        .runtime
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(rt) => Some(rt.parse::<Runtime>().map_err(|_| {
            ApiError::bad_request(&request_id, format!("invalid runtime filter '{rt}'"))
        })?),
        None => None,
    };

    let items = DiscoveryRepo::list_items(&state.db.reader, runtime_filter)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("failed loading items: {err}")))?;
    let dependencies = DiscoveryRepo::list_dependencies(&state.db.reader)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("failed loading deps: {err}")))?;

    let last_scan_at = items
        .iter()
        .map(|i| i.last_seen_at.as_str())
        .max()
        .map(str::to_owned);

    Ok(Json(json!({
        "items": items,
        "dependencies": dependencies,
        "total": items.len(),
        "last_scan_at": last_scan_at,
    })))
}
