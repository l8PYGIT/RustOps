use std::path::Path;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, Path as AxumPath, State};
use axum::http::StatusCode;
use rustops_protocol::{HealthcheckKind, validate_ssrf_safe_healthcheck};
use serde::Deserialize;
use serde_json::json;

use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{
    AuditRepo, DeploymentRepo, JobRepo, NewAuditEntry, NewDeployment, NewJob, ProjectRepo,
    SecretRepo, new_id,
};
use crate::deploy::scan_directory_for_secrets;
use crate::events::EVENT_DEPLOYMENT_UPDATED;

#[derive(Debug, Default, Deserialize)]
pub struct TriggerDeployRequest {
    pub commit_sha: Option<String>,
    #[serde(default)]
    pub run_on_host_build: bool,
    pub compose_file: Option<String>,
    pub systemd_unit: Option<String>,
    pub healthcheck_kind: Option<HealthcheckKind>,
    pub healthcheck_target: Option<String>,
    pub rollback_on_failure: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct SetSecretRequest {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Deserialize)]
pub struct BulkSecretsRequest {
    pub dotenv: String,
    #[serde(default)]
    pub replace_all: bool,
}

pub async fn trigger_deploy(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(project_key): AxumPath<String>,
    payload: Option<Json<TriggerDeployRequest>>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let req = payload.map(|Json(p)| p).unwrap_or_default();
    if let (Some(kind), Some(target)) = (req.healthcheck_kind, req.healthcheck_target.as_deref())
        && let Err(msg) = validate_ssrf_safe_healthcheck(kind, target)
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "ssrf_blocked",
            msg,
            request_id,
        ));
    }

    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &project_key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{project_key}' not found"))
        })?;

    let prev = DeploymentRepo::latest_succeeded(&state.db.reader, &project.id)
        .await
        .ok()
        .flatten()
        .map(|d| d.release_id);
    let release_id = format!(
        "rel-{}",
        new_id()
            .replace('-', "")
            .chars()
            .take(12)
            .collect::<String>()
    );

    let deployment = DeploymentRepo::create(
        &state.db.writer,
        NewDeployment {
            project_id: project.id.clone(),
            release_id: release_id.clone(),
            commit_sha: req.commit_sha.clone(),
            previous_release_id: prev.clone(),
            created_by: actor.audit_actor(),
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("failed creating deployment: {err}")))?;

    let job = state
        .jobs
        .enqueue_and_wake(NewJob {
            kind: "project.deploy".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            idempotency_key: None,
            payload_json: json!({
                "deployment_id": deployment.id,
                "project_id": project.id,
                "release_id": release_id,
                "previous_release_id": prev,
                "run_on_host_build": req.run_on_host_build,
                "compose_file": req.compose_file,
                "systemd_unit": req.systemd_unit,
                "healthcheck_kind": req.healthcheck_kind,
                "healthcheck_target": req.healthcheck_target,
                "rollback_on_failure": req.rollback_on_failure.unwrap_or(true),
            }),
            max_attempts: 1,
            created_by: actor.audit_actor(),
        })
        .await
        .map_err(|err| {
            ApiError::internal(&request_id, format!("failed enqueueing deploy: {err}"))
        })?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "deployment.enqueued".to_owned(),
            target_type: Some("deployment".to_owned()),
            target_id: Some(deployment.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({ "project_id": project.id, "job_id": job.id }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "job_id": job.id, "deployment_id": deployment.id })),
    ))
}

pub async fn list_deployments(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let deployments = DeploymentRepo::list(&state.db.reader, 50)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(
        json!({ "deployments": deployments, "total": deployments.len() }),
    ))
}

pub async fn get_deployment(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let dep = DeploymentRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("deployment '{id}' not found")))?;
    Ok(Json(json!({ "deployment": dep })))
}

#[derive(Debug, Default, Deserialize)]
pub struct ClearQueuedDeploymentsRequest {
    pub project_id: Option<String>,
}

pub async fn cancel_deployment(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let dep = DeploymentRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("deployment '{id}' not found")))?;

    if !matches!(
        dep.state.as_str(),
        "queued" | "cloning" | "staging" | "activating"
    ) {
        return Err(ApiError::conflict(
            &request_id,
            format!(
                "deployment '{id}' is already in terminal state '{}'",
                dep.state
            ),
        ));
    }

    let mut cancelled_job_id: Option<String> = None;
    if let Some(job) = JobRepo::find_active_for_deployment(&state.db.reader, &dep.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
    {
        let _ = state.jobs.cancel_job(&job.id).await.map_err(|err| {
            ApiError::internal(&request_id, format!("failed cancelling deploy job: {err}"))
        })?;
        cancelled_job_id = Some(job.id);
    }

    let _ = DeploymentRepo::cancel(&state.db.writer, &dep.id, "Cancelled by operator", None)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    let updated = DeploymentRepo::get_by_id(&state.db.reader, &dep.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .unwrap_or(dep);

    if let Ok(val) = serde_json::to_value(&updated) {
        state.events.publish(EVENT_DEPLOYMENT_UPDATED, val);
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "deployment.cancel".to_owned(),
            target_type: Some("deployment".to_owned()),
            target_id: Some(updated.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "project_id": updated.project_id,
                "cancelled_job_id": cancelled_job_id,
                "state": updated.state,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "deployment": updated,
        "cancelled_job_id": cancelled_job_id,
    })))
}

pub async fn delete_deployment(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let dep = DeploymentRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("deployment '{id}' not found")))?;

    if matches!(dep.state.as_str(), "cloning" | "staging" | "activating") {
        return Err(ApiError::conflict(
            &request_id,
            format!(
                "deployment '{id}' is currently '{}'; cancel it before deleting",
                dep.state
            ),
        ));
    }

    if dep.state == "succeeded" {
        return Err(ApiError::conflict(
            &request_id,
            "succeeded release records are preserved for rollback history and cannot be deleted",
        ));
    }

    let mut cancelled_job_id: Option<String> = None;
    if dep.state == "queued"
        && let Some(job) = JobRepo::find_active_for_deployment(&state.db.reader, &dep.id)
            .await
            .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
    {
        let _ = state.jobs.cancel_job(&job.id).await.map_err(|err| {
            ApiError::internal(&request_id, format!("failed cancelling queued job: {err}"))
        })?;
        cancelled_job_id = Some(job.id);
    }

    let deleted = DeploymentRepo::delete_by_id(&state.db.writer, &dep.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    state.events.publish(
        EVENT_DEPLOYMENT_UPDATED,
        json!({
            "id": dep.id,
            "project_id": dep.project_id,
            "deleted": true,
        }),
    );

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "deployment.delete".to_owned(),
            target_type: Some("deployment".to_owned()),
            target_id: Some(dep.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "project_id": dep.project_id,
                "previous_state": dep.state,
                "cancelled_job_id": cancelled_job_id,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "deleted": deleted,
        "deployment_id": dep.id,
        "cancelled_job_id": cancelled_job_id,
    })))
}

pub async fn clear_queued_deployments(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    payload: Option<Json<ClearQueuedDeploymentsRequest>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let req = payload.map(|Json(p)| p).unwrap_or_default();
    let resolved_project_id = if let Some(ref key) = req
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, key)
            .await
            .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
            .ok_or_else(|| {
                ApiError::not_found(&request_id, format!("project '{key}' not found"))
            })?;
        Some(project.id)
    } else {
        None
    };

    let queued = DeploymentRepo::list_queued(&state.db.reader, resolved_project_id.as_deref())
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    let mut cleared_ids = Vec::with_capacity(queued.len());
    for dep in queued {
        if let Some(job) = JobRepo::find_active_for_deployment(&state.db.reader, &dep.id)
            .await
            .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        {
            let _ = state.jobs.cancel_job(&job.id).await;
        }
        if DeploymentRepo::delete_by_id(&state.db.writer, &dep.id)
            .await
            .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        {
            cleared_ids.push(dep.id.clone());
            state.events.publish(
                EVENT_DEPLOYMENT_UPDATED,
                json!({
                    "id": dep.id,
                    "project_id": dep.project_id,
                    "deleted": true,
                }),
            );
        }
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "deployment.clear_queued".to_owned(),
            target_type: Some("deployment".to_owned()),
            target_id: resolved_project_id.clone(),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "project_id": resolved_project_id,
                "cleared": cleared_ids.len(),
                "deployment_ids": cleared_ids,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "cleared": cleared_ids.len(),
        "deployment_ids": cleared_ids,
    })))
}

pub async fn rollback_deployment(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let dep = DeploymentRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("deployment '{id}' not found")))?;

    let target_release = dep
        .previous_release_id
        .clone()
        .unwrap_or_else(|| dep.release_id.clone());

    let job = state
        .jobs
        .enqueue_and_wake(NewJob {
            kind: "project.rollback".to_owned(),
            target_type: Some("deployment".to_owned()),
            target_id: Some(dep.id.clone()),
            idempotency_key: None,
            payload_json: json!({
                "deployment_id": dep.id,
                "project_id": dep.project_id,
                "target_release_id": target_release,
                "systemd_unit": null,
            }),
            max_attempts: 1,
            created_by: actor.audit_actor(),
        })
        .await
        .map_err(|err| {
            ApiError::internal(&request_id, format!("failed enqueueing rollback: {err}"))
        })?;

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "job_id": job.id, "deployment_id": dep.id })),
    ))
}

pub async fn list_project_secrets(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(project_key): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &project_key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{project_key}' not found"))
        })?;

    let secrets = SecretRepo::list_metadata(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({ "secrets": secrets })))
}

pub async fn set_project_secret(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(project_key): AxumPath<String>,
    Json(req): Json<SetSecretRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let key = req.key.trim();
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(ApiError::bad_request(
            &request_id,
            "secret key must be non-empty UPPER_SNAKE_CASE",
        ));
    }

    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &project_key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{project_key}' not found"))
        })?;

    let meta = SecretRepo::upsert(
        &state.db.writer,
        &state.cipher,
        &project.id,
        key,
        &req.value,
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("failed storing secret: {err}")))?;

    // Audit key name ONLY — NEVER log secret value!
    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "secret.set".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({ "key": key, "key_version": meta.key_version }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "secret": meta })))
}

/// Returns the project's runtime environment variables formatted as `.env` text for explicit
/// operator bulk editing. Excludes internal RustOps keys (`GIT_TOKEN`, `WEBHOOK_SECRET`) and
/// records an audit event without logging any secret values.
pub async fn get_project_dotenv(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(project_key): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &project_key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{project_key}' not found"))
        })?;

    let all = SecretRepo::decrypt_all_for_project(&state.db.reader, &state.cipher, &project.id)
        .await
        .map_err(|err| {
            ApiError::internal(&request_id, format!("failed decrypting secrets: {err}"))
        })?;

    let runtime_entries: Vec<(String, String)> = all
        .into_iter()
        .filter(|(k, _)| k != "GIT_TOKEN" && k != "WEBHOOK_SECRET")
        .collect();

    let mut lines = Vec::with_capacity(runtime_entries.len());
    for (k, v) in &runtime_entries {
        let formatted = if v.contains([' ', '\t', '#', '"', '\'']) {
            let escaped = v.replace('\\', "\\\\").replace('"', "\\\"");
            format!("{k}=\"{escaped}\"")
        } else {
            format!("{k}={v}")
        };
        lines.push(formatted);
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "secret.reveal_dotenv".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({ "count": runtime_entries.len() }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "dotenv": lines.join("\n"),
        "count": runtime_entries.len(),
    })))
}

/// Parses a standard `.env` text payload (`KEY=VALUE`, optional `export `, `# comments`,
/// matching single/double quotes) and bulk-encrypts every entry at rest. When `replace_all` is
/// true, runtime keys omitted from the payload are deleted (preserving `GIT_TOKEN` & `WEBHOOK_SECRET`).
pub async fn bulk_set_project_secrets(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(project_key): AxumPath<String>,
    Json(req): Json<BulkSecretsRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let parsed =
        parse_dotenv_entries(&req.dotenv).map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    if parsed.is_empty() && !req.replace_all {
        return Err(ApiError::bad_request(
            &request_id,
            "no environment variables found in input",
        ));
    }
    if parsed.len() > 200 {
        return Err(ApiError::bad_request(
            &request_id,
            "bulk import supports up to 200 variables at once",
        ));
    }

    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &project_key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{project_key}' not found"))
        })?;

    let mut imported_keys = Vec::with_capacity(parsed.len());
    for (key, value) in parsed {
        SecretRepo::upsert(&state.db.writer, &state.cipher, &project.id, &key, &value)
            .await
            .map_err(|err| {
                ApiError::internal(&request_id, format!("failed storing secret '{key}': {err}"))
            })?;
        imported_keys.push(key);
    }

    let mut deleted_keys = Vec::new();
    if req.replace_all {
        let existing = SecretRepo::list_metadata(&state.db.reader, &project.id)
            .await
            .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
        for meta in existing {
            if meta.key == "GIT_TOKEN" || meta.key == "WEBHOOK_SECRET" {
                continue;
            }
            if !imported_keys.iter().any(|k| k == &meta.key) {
                let _ = SecretRepo::delete(&state.db.writer, &project.id, &meta.key).await;
                deleted_keys.push(meta.key);
            }
        }
    }

    let secrets = SecretRepo::list_metadata(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    // Audit key names ONLY — NEVER log secret values!
    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "secret.bulk_set".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "count": imported_keys.len(),
                "keys": imported_keys,
                "replace_all": req.replace_all,
                "deleted_keys": deleted_keys,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "imported": imported_keys.len(),
        "deleted": deleted_keys.len(),
        "keys": imported_keys,
        "deleted_keys": deleted_keys,
        "secrets": secrets,
    })))
}

pub fn parse_dotenv_entries(input: &str) -> Result<Vec<(String, String)>, String> {
    let mut entries = Vec::new();
    for (idx, raw_line) in input.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed
            .strip_prefix("export ")
            .or_else(|| trimmed.strip_prefix("export\t"))
            .unwrap_or(trimmed)
            .trim_start();
        let Some((raw_key, raw_val)) = body.split_once('=') else {
            return Err(format!("line {line_no}: expected KEY=VALUE format"));
        };
        let key = raw_key.trim().to_ascii_uppercase();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            return Err(format!(
                "line {line_no}: invalid key '{}' (must be UPPER_SNAKE_CASE)",
                raw_key.trim()
            ));
        }
        let mut val = raw_val.trim().to_owned();
        if val.len() >= 2
            && ((val.starts_with('"') && val.ends_with('"'))
                || (val.starts_with('\'') && val.ends_with('\'')))
        {
            val = val[1..val.len() - 1].to_owned();
        }
        entries.push((key, val));
    }
    Ok(entries)
}

pub async fn delete_project_secret(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath((project_key, key)): AxumPath<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &project_key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{project_key}' not found"))
        })?;

    let deleted = SecretRepo::delete(&state.db.writer, &project.id, &key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "secret.delete".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: if deleted { "ok" } else { "not_found" }.to_owned(),
            request_id,
            details_json: json!({ "key": key }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "deleted": deleted })))
}

pub async fn scan_project_secrets(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(project_key): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &project_key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{project_key}' not found"))
        })?;

    let findings = scan_directory_for_secrets(Path::new(&project.working_dir));
    Ok(Json(json!({
        "clean": findings.is_empty(),
        "findings": findings,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dotenv_with_comments_export_quotes_and_equals_in_values() {
        let input = r#"
# Database config
DATABASE_URL=postgres://user:pass@db:5432/app?sslmode=disable
export JWT_SECRET="abc=123==xyz"
BOT_TOKEN='999:AAABBB'
empty_val=
"#;
        let parsed = parse_dotenv_entries(input).unwrap();
        assert_eq!(
            parsed,
            vec![
                (
                    "DATABASE_URL".to_owned(),
                    "postgres://user:pass@db:5432/app?sslmode=disable".to_owned()
                ),
                ("JWT_SECRET".to_owned(), "abc=123==xyz".to_owned()),
                ("BOT_TOKEN".to_owned(), "999:AAABBB".to_owned()),
                ("EMPTY_VAL".to_owned(), String::new()),
            ]
        );
        assert!(parse_dotenv_entries("NOT_A_VALID_LINE").is_err());
        assert!(parse_dotenv_entries("BAD-KEY=123").is_err());
    }
}
