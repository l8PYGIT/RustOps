use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use chrono::Utc;
use rustops_protocol::validate_sqlite_container_path;
use serde::Deserialize;
use serde_json::json;

use crate::api::infra::validate_migrate_command;
use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::cron::CronExpr;
use crate::db::{
    AuditRepo, CronRepo, NewAuditEntry, NewCronJob, NewJob, ProjectRepo, UpdateCronJob,
};

#[derive(Debug, Deserialize)]
pub struct CreateCronJobRequest {
    pub name: String,
    pub schedule: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub action_kind: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub payload_json: serde_json::Value,
    #[serde(default = "default_true")]
    pub prevent_overlap: bool,
}

#[derive(Debug, Deserialize)]
pub struct UpdateCronJobRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub schedule: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub payload_json: Option<serde_json::Value>,
    #[serde(default)]
    pub prevent_overlap: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct PreviewCronRequest {
    pub schedule: String,
    #[serde(default = "default_preview_count")]
    pub count: usize,
}

fn default_true() -> bool {
    true
}

fn default_preview_count() -> usize {
    5
}

fn validate_action_kind(raw: &str) -> Result<&'static str, &'static str> {
    match raw.trim() {
        "project_command" => Ok("project_command"),
        "postgres_backup" => Ok("postgres_backup"),
        "sqlite_backup" => Ok("sqlite_backup"),
        _ => Err("action_kind must be one of: project_command, postgres_backup, sqlite_backup"),
    }
}

fn validate_cron_payload(
    action_kind: &str,
    project_id: Option<&str>,
    payload: &serde_json::Value,
) -> Result<(), String> {
    if !payload.is_object() && !payload.is_null() {
        return Err("payload_json must be a JSON object".to_owned());
    }
    match action_kind {
        "project_command" => {
            if project_id.is_none() {
                return Err("project_command requires selecting a target project".to_owned());
            }
            let cmd = payload
                .get("command")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if cmd.is_empty() {
                return Err("project_command requires a non-empty 'command'".to_owned());
            }
            validate_migrate_command(cmd).map_err(str::to_owned)?;
        }
        "postgres_backup" => {
            let has_explicit = payload
                .get("container_name")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty())
                && payload
                    .get("db_name")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty());
            if project_id.is_none() && !has_explicit {
                return Err(
                    "postgres_backup requires either project_id or container_name + db_name"
                        .to_owned(),
                );
            }
            if let Some(ret) = payload.get("retention_count").and_then(|v| v.as_u64())
                && ret > 365
            {
                return Err("retention_count must be between 0 and 365".to_owned());
            }
        }
        "sqlite_backup" => {
            if project_id.is_none() {
                return Err("sqlite_backup requires selecting a target project".to_owned());
            }
            if let Some(path) = payload
                .get("db_path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                validate_sqlite_container_path(path)?;
            }
            if let Some(ret) = payload.get("retention_count").and_then(|v| v.as_u64())
                && ret > 365
            {
                return Err("retention_count must be between 0 and 365".to_owned());
            }
        }
        _ => return Err(format!("unsupported action_kind '{action_kind}'")),
    }
    Ok(())
}

pub async fn list_cron_jobs(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let jobs = CronRepo::list(&state.db.reader)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({ "cron_jobs": jobs })))
}

pub async fn get_cron_job(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let job = CronRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("cron job '{id}' not found")))?;
    let runs = CronRepo::list_runs(&state.db.reader, &job.id, 30)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({ "cron_job": job, "runs": runs })))
}

pub async fn preview_cron_schedule(
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<PreviewCronRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let expr =
        CronExpr::parse(&req.schedule).map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let count = req.count.clamp(1, 10);
    let next_runs = expr.preview_next(Utc::now(), count);
    Ok(Json(json!({
        "schedule": expr.raw(),
        "timezone": "UTC",
        "next_runs": next_runs,
    })))
}

pub async fn create_cron_job(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<CreateCronJobRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let name = req.name.trim().to_owned();
    if name.is_empty() || name.len() > 100 {
        return Err(ApiError::bad_request(
            &request_id,
            "name must be 1..=100 characters",
        ));
    }
    let expr =
        CronExpr::parse(&req.schedule).map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let action_kind = validate_action_kind(&req.action_kind)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let resolved_project_id = match req
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(pid) => {
            let p = ProjectRepo::get_by_id_or_slug(&state.db.reader, pid)
                .await
                .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
                .ok_or_else(|| {
                    ApiError::not_found(&request_id, format!("project '{pid}' not found"))
                })?;
            Some(p.id)
        }
        None => None,
    };

    let payload = if req.payload_json.is_null() {
        json!({})
    } else {
        req.payload_json
    };
    validate_cron_payload(action_kind, resolved_project_id.as_deref(), &payload)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let next_run_at = if req.enabled {
        expr.next_after(Utc::now())
    } else {
        None
    };

    let created = CronRepo::create(
        &state.db.writer,
        NewCronJob {
            name: name.clone(),
            schedule: expr.raw().to_owned(),
            enabled: req.enabled,
            action_kind: action_kind.to_owned(),
            project_id: resolved_project_id,
            payload_json: payload,
            prevent_overlap: req.prevent_overlap,
            next_run_at,
            created_by: actor.audit_actor(),
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("failed creating cron job: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "cron.created".to_owned(),
            target_type: Some("cron_job".to_owned()),
            target_id: Some(created.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "name": name,
                "schedule": created.schedule,
                "action_kind": created.action_kind,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((StatusCode::CREATED, Json(json!({ "cron_job": created }))))
}

pub async fn update_cron_job(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    Json(req): Json<UpdateCronJobRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let existing = CronRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("cron job '{id}' not found")))?;

    let name = match req.name {
        Some(raw) => {
            let trimmed = raw.trim().to_owned();
            if trimmed.is_empty() || trimmed.len() > 100 {
                return Err(ApiError::bad_request(
                    &request_id,
                    "name must be 1..=100 characters",
                ));
            }
            Some(trimmed)
        }
        None => None,
    };

    let effective_schedule = match req.schedule.as_deref() {
        Some(raw) => {
            let expr =
                CronExpr::parse(raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?;
            expr.raw().to_owned()
        }
        None => existing.schedule.clone(),
    };
    let effective_enabled = req.enabled.unwrap_or(existing.enabled);

    let project_id_patch = match req.project_id.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => {
            let p = ProjectRepo::get_by_id_or_slug(&state.db.reader, raw.trim())
                .await
                .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
                .ok_or_else(|| {
                    ApiError::not_found(&request_id, format!("project '{}' not found", raw.trim()))
                })?;
            Some(Some(p.id))
        }
        None => None,
    };

    let effective_project_id = project_id_patch
        .as_ref()
        .cloned()
        .unwrap_or_else(|| existing.project_id.clone());
    let effective_payload = req.payload_json.as_ref().unwrap_or(&existing.payload_json);
    validate_cron_payload(
        &existing.action_kind,
        effective_project_id.as_deref(),
        effective_payload,
    )
    .map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let next_run_patch = if req.schedule.is_some() || req.enabled.is_some() {
        let next = if effective_enabled {
            CronExpr::parse(&effective_schedule)
                .ok()
                .and_then(|e| e.next_after(Utc::now()))
        } else {
            None
        };
        Some(next)
    } else {
        None
    };

    let updated = CronRepo::update(
        &state.db.writer,
        &existing.id,
        UpdateCronJob {
            name,
            schedule: req.schedule.map(|_| effective_schedule),
            enabled: req.enabled,
            project_id: project_id_patch,
            payload_json: req.payload_json,
            prevent_overlap: req.prevent_overlap,
            next_run_at: next_run_patch,
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("failed updating cron job: {err}")))?
    .ok_or_else(|| ApiError::not_found(&request_id, format!("cron job '{id}' not found")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "cron.updated".to_owned(),
            target_type: Some("cron_job".to_owned()),
            target_id: Some(updated.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "name": updated.name,
                "schedule": updated.schedule,
                "enabled": updated.enabled,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "cron_job": updated })))
}

pub async fn delete_cron_job(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let existing = CronRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("cron job '{id}' not found")))?;

    let deleted = CronRepo::delete(&state.db.writer, &existing.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "cron.deleted".to_owned(),
            target_type: Some("cron_job".to_owned()),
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

    Ok(Json(json!({ "deleted": deleted })))
}

pub async fn run_cron_job_now(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let cron_job = CronRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("cron job '{id}' not found")))?;

    let run = CronRepo::create_run(
        &state.db.writer,
        &cron_job.id,
        None,
        "manual",
        "queued",
        None,
        None,
        false,
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    let payload = json!({
        "cron_job_id": cron_job.id,
        "cron_run_id": run.id,
        "trigger_kind": "manual",
    });

    let job = state
        .jobs
        .enqueue_and_wake(NewJob {
            kind: "cron.execute".to_owned(),
            target_type: Some("cron_job".to_owned()),
            target_id: Some(cron_job.id.clone()),
            payload_json: payload,
            created_by: actor.audit_actor(),
            idempotency_key: None,
            max_attempts: 1,
        })
        .await
        .map_err(|err| {
            ApiError::internal(&request_id, format!("failed queuing cron run: {err}"))
        })?;

    let _ = CronRepo::record_run_status(
        &state.db.writer,
        &cron_job.id,
        "running",
        Some(&job.id),
        None,
        Utc::now(),
    )
    .await;

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "job": job, "run": run })),
    ))
}

pub async fn list_cron_job_runs(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let existing = CronRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("cron job '{id}' not found")))?;
    let runs = CronRepo::list_runs(&state.db.reader, &existing.id, 50)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({ "runs": runs })))
}
