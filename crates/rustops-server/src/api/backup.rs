use std::fs;
use std::path::Path;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, Path as AxumPath, State};
use axum::http::StatusCode;
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::json;

use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::backup::{
    build_safe_cleanup_candidates, create_sqlite_online_backup, is_protected_cleanup_kind,
    verify_sqlite_backup_restore,
};
use crate::db::{
    AuditRepo, BackupRepo, CleanupItem, CleanupPlanRepo, NewAuditEntry, NewBackup, format_utc,
    parse_utc,
};

#[derive(Debug, Default, Deserialize)]
pub struct CreateBackupRequest {
    pub label: Option<String>,
    pub project_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct CreateCleanupPlanRequest {
    pub keep_latest_backups: Option<usize>,
    pub extra_items: Option<Vec<CleanupItem>>,
    pub ttl_minutes: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct ExecuteCleanupRequest {
    pub plan_id: String,
    pub confirm: bool,
}

pub async fn list_backups(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let backups = BackupRepo::list(&state.db.reader, 50)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({ "backups": backups, "total": backups.len() })))
}

pub async fn create_backup(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    payload: Option<Json<CreateBackupRequest>>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let req = payload.map(|Json(p)| p).unwrap_or_default();
    let label = req.label.unwrap_or_else(|| "rustops-panel".to_owned());
    let backup_dir = state
        .config
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("/tmp"))
        .join("backups");

    let (artifact_path, size_bytes, sha256_hex) =
        create_sqlite_online_backup(&state.db.writer, &backup_dir, &label)
            .await
            .map_err(|err| ApiError::internal(&request_id, err))?;

    let backup = BackupRepo::create(
        &state.db.writer,
        NewBackup {
            project_id: req.project_id,
            kind: "sqlite_online".to_owned(),
            target_name: label,
            artifact_path: artifact_path.display().to_string(),
            size_bytes,
            sha256_hex,
            encrypted: false,
            created_by: actor.audit_actor(),
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "backup.create".to_owned(),
            target_type: Some("backup".to_owned()),
            target_id: Some(backup.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "size_bytes": backup.size_bytes,
                "sha256_hex": backup.sha256_hex,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((StatusCode::CREATED, Json(json!({ "backup": backup }))))
}

pub async fn verify_backup_restore(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let backup = BackupRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("backup '{id}' not found")))?;

    match verify_sqlite_backup_restore(&backup).await {
        Ok(detail) => {
            let _ =
                BackupRepo::mark_restore_verified(&state.db.writer, &backup.id, true, None).await;
            if let Ok(audit) = AuditRepo::record(
                &state.db.writer,
                NewAuditEntry {
                    actor: actor.audit_actor(),
                    actor_type: actor.actor_type().to_owned(),
                    action: "backup.verify_restore".to_owned(),
                    target_type: Some("backup".to_owned()),
                    target_id: Some(backup.id.clone()),
                    result: "ok".to_owned(),
                    request_id: request_id.clone(),
                    details_json: json!({ "detail": detail }),
                },
            )
            .await
            {
                publish_audit_event(&state.events, &audit);
            }
            let updated = BackupRepo::get_by_id(&state.db.reader, &backup.id)
                .await
                .ok()
                .flatten()
                .unwrap_or(backup);
            Ok(Json(
                json!({ "verified": true, "detail": detail, "backup": updated }),
            ))
        }
        Err(reason) => {
            let _ = BackupRepo::mark_restore_verified(
                &state.db.writer,
                &backup.id,
                false,
                Some(&reason),
            )
            .await;
            if let Ok(audit) = AuditRepo::record(
                &state.db.writer,
                NewAuditEntry {
                    actor: actor.audit_actor(),
                    actor_type: actor.actor_type().to_owned(),
                    action: "backup.verify_restore".to_owned(),
                    target_type: Some("backup".to_owned()),
                    target_id: Some(backup.id.clone()),
                    result: "failed".to_owned(),
                    request_id: request_id.clone(),
                    details_json: json!({ "reason": reason }),
                },
            )
            .await
            {
                publish_audit_event(&state.events, &audit);
            }
            Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "restore_verification_failed",
                reason,
                request_id,
            ))
        }
    }
}

pub async fn list_cleanup_plans(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let plans = CleanupPlanRepo::list(&state.db.reader, 20)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({ "plans": plans })))
}

pub async fn create_cleanup_plan(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    payload: Option<Json<CreateCleanupPlanRequest>>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let req = payload.map(|Json(p)| p).unwrap_or_default();
    let backup_dir = state
        .config
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("/tmp"))
        .join("backups");
    let mut items =
        build_safe_cleanup_candidates(&backup_dir, req.keep_latest_backups.unwrap_or(5));
    if let Some(extra) = req.extra_items {
        for mut item in extra {
            if is_protected_cleanup_kind(&item.kind) {
                item.protected = true;
            }
            items.push(item);
        }
    }

    let ttl = req.ttl_minutes.unwrap_or(15).clamp(-60, 60);
    let expires_at = format_utc(Utc::now() + Duration::minutes(ttl));
    let plan = CleanupPlanRepo::create(&state.db.writer, items, expires_at, actor.audit_actor())
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    Ok((StatusCode::CREATED, Json(json!({ "plan": plan }))))
}

pub async fn execute_cleanup_plan(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<ExecuteCleanupRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !req.confirm {
        return Err(ApiError::bad_request(
            &request_id,
            "cleanup execution requires explicit confirm=true",
        ));
    }

    let plan = CleanupPlanRepo::get_by_id(&state.db.reader, &req.plan_id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(
                &request_id,
                format!("cleanup plan '{}' not found", req.plan_id),
            )
        })?;

    if plan.state != "planned" {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "plan_stale",
            format!("cleanup plan '{}' is already '{}'", plan.id, plan.state),
            request_id,
        ));
    }

    let expires_at = parse_utc(&plan.expires_at)
        .map_err(|err| ApiError::internal(&request_id, format!("invalid expires_at: {err}")))?;
    if Utc::now() > expires_at {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "plan_stale",
            "cleanup plan has expired; generate a fresh dry-run plan before executing",
            request_id,
        ));
    }

    // Hard volume & database protection guard!
    for item in &plan.items {
        if item.protected || is_protected_cleanup_kind(&item.kind) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "protected_resource",
                format!(
                    "cleanup blocked: resource '{}' (kind '{}') is protected from deletion",
                    item.path_or_target, item.kind
                ),
                request_id,
            ));
        }
    }

    let backup_dir = state
        .config
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("/tmp"))
        .join("backups");
    let mut removed_count = 0usize;
    let mut reclaimed_bytes = 0u64;

    for item in &plan.items {
        if item.kind == "old_backup" {
            let p = Path::new(&item.path_or_target);
            if p.starts_with(&backup_dir)
                && fs::symlink_metadata(p)
                    .map(|m| m.is_file() && !m.file_type().is_symlink())
                    .unwrap_or(false)
                && fs::remove_file(p).is_ok()
            {
                removed_count += 1;
                reclaimed_bytes += item.estimated_bytes;
            }
        }
    }

    let _ = CleanupPlanRepo::mark_executed(&state.db.writer, &plan.id).await;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "cleanup.execute".to_owned(),
            target_type: Some("cleanup_plan".to_owned()),
            target_id: Some(plan.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "removed_count": removed_count,
                "reclaimed_bytes": reclaimed_bytes,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "executed": true,
        "plan_id": plan.id,
        "removed_count": removed_count,
        "reclaimed_bytes": reclaimed_bytes,
    })))
}
