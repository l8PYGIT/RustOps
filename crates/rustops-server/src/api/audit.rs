use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, Query, State};
use serde::{Deserialize, Serialize};

use crate::auth::Actor;
use crate::db::{AuditRecord, AuditRepo};

use super::{ApiError, AppState, RequestId};

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct AuditListResponse {
    pub entries: Vec<AuditRecord>,
    pub total: i64,
}

pub async fn list_audit(
    _actor: Actor,
    State(state): State<Arc<AppState>>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Query(query): Query<AuditQuery>,
) -> Result<Json<AuditListResponse>, ApiError> {
    let limit = query.limit.unwrap_or(50).clamp(1, 500);
    let offset = query.offset.unwrap_or(0).max(0);

    let (entries, total) = AuditRepo::list(&state.db.reader, limit, offset)
        .await
        .map_err(|err| ApiError::internal(&req_id, format!("failed to list audit logs: {err}")))?;

    Ok(Json(AuditListResponse { entries, total }))
}
