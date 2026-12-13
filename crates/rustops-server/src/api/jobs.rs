use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::Actor;
use crate::db::{AuditRepo, JobRecord, JobRepo, NewAuditEntry};

use super::{ApiError, AppState, RequestId, publish_audit_event};

#[derive(Debug, Deserialize)]
pub struct PaginationQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct JobsListResponse {
    pub jobs: Vec<JobRecord>,
    pub total: i64,
}

#[derive(Debug, Serialize)]
pub struct JobResponse {
    pub job: JobRecord,
}

pub async fn list_jobs(
    _actor: Actor,
    State(state): State<Arc<AppState>>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Query(query): Query<PaginationQuery>,
) -> Result<Json<JobsListResponse>, ApiError> {
    let limit = query.limit.unwrap_or(50).clamp(1, 500);
    let offset = query.offset.unwrap_or(0).max(0);

    let (jobs, total) = JobRepo::list_with_total(&state.db.reader, limit, offset)
        .await
        .map_err(|err| ApiError::internal(&req_id, format!("failed to list jobs: {err}")))?;

    Ok(Json(JobsListResponse { jobs, total }))
}

pub async fn get_job(
    _actor: Actor,
    State(state): State<Arc<AppState>>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<JobResponse>, ApiError> {
    let job = JobRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&req_id, format!("failed to fetch job: {err}")))?
        .ok_or_else(|| ApiError::not_found(&req_id, format!("job '{id}' not found")))?;

    Ok(Json(JobResponse { job }))
}

pub async fn cancel_job(
    actor: Actor,
    State(state): State<Arc<AppState>>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<JobResponse>, ApiError> {
    let exists = JobRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&req_id, format!("failed to fetch job: {err}")))?;

    if exists.is_none() {
        return Err(ApiError::not_found(req_id, format!("job '{id}' not found")));
    }

    let cancelled = state
        .jobs
        .cancel_job(&id)
        .await
        .map_err(|err| ApiError::internal(&req_id, format!("failed to cancel job: {err}")))?;

    let updated = JobRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&req_id, format!("failed to reload job: {err}")))?
        .ok_or_else(|| ApiError::not_found(&req_id, format!("job '{id}' not found")))?;

    let audit = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "job.cancel".to_owned(),
            target_type: Some("job".to_owned()),
            target_id: Some(id),
            result: if cancelled { "ok" } else { "noop" }.to_owned(),
            request_id: req_id.clone(),
            details_json: json!({
                "cancelled": cancelled,
                "state": updated.state,
            }),
        },
    )
    .await
    .map_err(|err| ApiError::internal(&req_id, format!("failed to record cancel audit: {err}")))?;
    publish_audit_event(&state.events, &audit);

    Ok(Json(JobResponse { job: updated }))
}
