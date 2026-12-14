use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use rustops_protocol::{
    AgentOperation, AgentResponse, PROTOCOL_VERSION, RpcRequestEnvelope, ServiceActionKind,
    ServiceStatus, stack_network_name, validate_stack_slug,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::api::deploy::parse_dotenv_entries;
use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{
    AuditRepo, DeploymentRepo, JobRepo, NewAuditEntry, NewJob, NewStack, ProjectRecord,
    ProjectRepo, SecretRepo, StackRecord, StackRepo, UpdateStack,
};
use crate::deploy::{
    AvailableReferenceChip, DetectedTopologyEdge, build_available_reference_chips,
    effective_project_alias, extract_topology_edges_best_effort, is_reserved_secret_key,
    load_stack_env_context, resolve_project_env_pure,
};

#[derive(Debug, Deserialize)]
pub struct CreateStackRequest {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_network_mode")]
    pub network_mode: String,
    #[serde(default)]
    pub members: Vec<StackMemberAssignment>,
}

fn default_network_mode() -> String {
    "isolated".to_owned()
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateStackRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub clear_description: Option<bool>,
    pub network_mode: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StackMemberAssignment {
    pub project_id: String,
    #[serde(default = "default_deploy_order")]
    pub deploy_order: i32,
}

fn default_deploy_order() -> i32 {
    100
}

#[derive(Debug, Deserialize)]
pub struct SetStackMembersRequest {
    pub members: Vec<StackMemberAssignment>,
}

#[derive(Debug, Default, Deserialize)]
pub struct TriggerStackDeployRequest {
    #[serde(default = "default_deploy_mode")]
    pub mode: String, // "smart" | "force"
    #[serde(default)]
    pub run_on_host_build: bool,
}

fn default_deploy_mode() -> String {
    "smart".to_owned()
}

#[derive(Debug, Deserialize)]
pub struct BulkStackSecretsRequest {
    pub dotenv: String,
    #[serde(default)]
    pub replace_all: bool,
}

#[derive(Debug, Serialize)]
pub struct StackMemberSummary {
    pub project: ProjectRecord,
    pub effective_alias: String,
    pub latest_deployment_state: Option<String>,
    pub latest_commit_sha: Option<String>,
    pub stale_env: bool,
    pub env_error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct StackOverviewView {
    pub stack: StackRecord,
    pub network_name: String,
    pub secret_count: usize,
    pub members: Vec<StackMemberSummary>,
    pub topology_edges: Vec<DetectedTopologyEdge>,
    pub latest_deploy_job: Option<crate::db::JobRecord>,
}

#[derive(Debug, Serialize)]
pub struct ProjectEnvReferencesView {
    pub stack_id: Option<String>,
    pub stack_slug: Option<String>,
    pub stack_name: Option<String>,
    pub network_name: Option<String>,
    pub effective_alias: String,
    pub stale_env: bool,
    pub env_error: Option<String>,
    pub inherited_keys: Vec<String>,
    pub overridden_keys: Vec<String>,
    pub chips: Vec<AvailableReferenceChip>,
    pub edges: Vec<DetectedTopologyEdge>,
}

pub async fn list_stacks(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let stacks = StackRepo::list(&state.db.reader)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("failed listing stacks: {err}")))?;

    let mut views = Vec::with_capacity(stacks.len());
    for st in stacks {
        let view = build_stack_overview(&state, st, &request_id).await?;
        views.push(view);
    }

    Ok(Json(json!({ "stacks": views, "total": views.len() })))
}

pub async fn get_stack(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let stack = StackRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("stack '{id}' not found")))?;

    let view = build_stack_overview(&state, stack, &request_id).await?;
    let secrets = StackRepo::list_secret_metadata(&state.db.reader, &view.stack.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    Ok(Json(json!({
        "stack": view.stack,
        "network_name": view.network_name,
        "secret_count": view.secret_count,
        "members": view.members,
        "topology_edges": view.topology_edges,
        "latest_deploy_job": view.latest_deploy_job,
        "secrets": secrets,
    })))
}

pub async fn create_stack(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<CreateStackRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let slug =
        validate_stack_slug(&req.slug).map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let name = req.name.trim().to_owned();
    if name.is_empty() || name.len() > 80 {
        return Err(ApiError::bad_request(
            &request_id,
            "stack name must be 1..=80 characters",
        ));
    }
    let network_mode = validate_network_mode(&req.network_mode)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let description = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(280).collect::<String>());

    let member_pairs: Vec<(String, i32)> = req
        .members
        .iter()
        .map(|m| (m.project_id.clone(), m.deploy_order.clamp(1, 9999)))
        .collect();
    if !member_pairs.is_empty() {
        validate_member_aliases_unique(&state, &member_pairs, &request_id).await?;
    }

    let stack = StackRepo::create(
        &state.db.writer,
        NewStack {
            slug,
            name,
            description,
            network_mode,
        },
    )
    .await
    .map_err(|err| {
        if err.to_string().contains("UNIQUE") {
            ApiError::new(
                StatusCode::CONFLICT,
                "conflict",
                "a stack with that slug already exists",
                &request_id,
            )
        } else {
            ApiError::internal(&request_id, format!("failed creating stack: {err}"))
        }
    })?;

    if !member_pairs.is_empty() {
        StackRepo::set_members(&state.db.writer, &stack.id, &member_pairs)
            .await
            .map_err(|err| {
                ApiError::internal(
                    &request_id,
                    format!("failed assigning stack members: {err}"),
                )
            })?;
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "stack.create".to_owned(),
            target_type: Some("stack".to_owned()),
            target_id: Some(stack.id.clone()),
            result: "ok".to_owned(),
            request_id: request_id.clone(),
            details_json: json!({
                "slug": stack.slug,
                "network_mode": stack.network_mode,
                "member_count": req.members.len(),
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    let view = build_stack_overview(&state, stack, &request_id).await?;
    Ok((StatusCode::CREATED, Json(json!({ "stack": view }))))
}

pub async fn update_stack(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateStackRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let existing = StackRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("stack '{id}' not found")))?;

    let name = match req.name {
        Some(raw) => {
            let trimmed = raw.trim().to_owned();
            if trimmed.is_empty() || trimmed.len() > 80 {
                return Err(ApiError::bad_request(
                    &request_id,
                    "stack name must be 1..=80 characters",
                ));
            }
            Some(trimmed)
        }
        None => None,
    };
    let description = if req.clear_description == Some(true) {
        Some(None)
    } else {
        req.description.map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.chars().take(280).collect())
            }
        })
    };
    let network_mode = match req.network_mode.as_deref() {
        Some(m) => {
            Some(validate_network_mode(m).map_err(|msg| ApiError::bad_request(&request_id, msg))?)
        }
        None => None,
    };

    let updated = StackRepo::update(
        &state.db.writer,
        &existing.id,
        UpdateStack {
            name,
            description,
            network_mode,
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("failed updating stack: {err}")))?
    .ok_or_else(|| ApiError::not_found(&request_id, format!("stack '{id}' not found")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "stack.update".to_owned(),
            target_type: Some("stack".to_owned()),
            target_id: Some(updated.id.clone()),
            result: "ok".to_owned(),
            request_id: request_id.clone(),
            details_json: json!({ "slug": updated.slug, "network_mode": updated.network_mode }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    let view = build_stack_overview(&state, updated, &request_id).await?;
    Ok(Json(json!({ "stack": view })))
}

pub async fn delete_stack(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let existing = StackRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("stack '{id}' not found")))?;

    StackRepo::delete(&state.db.writer, &existing.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("failed deleting stack: {err}")))?;

    let mut network_cleanup_msg = None;
    if existing.network_mode == "isolated"
        && let Ok(net_name) = stack_network_name(&existing.slug)
        && let Ok(AgentResponse::StackNetworkRemoved { message, .. }) = state
            .agent
            .call(RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: request_id.clone(),
                actor: actor.audit_actor(),
                timeout_secs: Some(15),
                operation: AgentOperation::RemoveStackNetwork {
                    network_name: net_name,
                },
            })
            .await
    {
        network_cleanup_msg = Some(message);
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "stack.delete".to_owned(),
            target_type: Some("stack".to_owned()),
            target_id: Some(existing.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "slug": existing.slug,
                "network_cleanup": network_cleanup_msg,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "deleted": true,
        "slug": existing.slug,
        "network_cleanup": network_cleanup_msg,
    })))
}

pub async fn set_stack_members(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<SetStackMembersRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let existing = StackRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("stack '{id}' not found")))?;

    let pairs: Vec<(String, i32)> = req
        .members
        .iter()
        .map(|m| (m.project_id.clone(), m.deploy_order.clamp(1, 9999)))
        .collect();
    validate_member_aliases_unique(&state, &pairs, &request_id).await?;

    StackRepo::set_members(&state.db.writer, &existing.id, &pairs)
        .await
        .map_err(|err| {
            ApiError::internal(&request_id, format!("failed updating stack members: {err}"))
        })?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "stack.members.set".to_owned(),
            target_type: Some("stack".to_owned()),
            target_id: Some(existing.id.clone()),
            result: "ok".to_owned(),
            request_id: request_id.clone(),
            details_json: json!({ "slug": existing.slug, "member_count": pairs.len() }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    let view = build_stack_overview(&state, existing, &request_id).await?;
    Ok(Json(json!({ "stack": view })))
}

pub async fn trigger_stack_deploy(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
    payload: Option<Json<TriggerStackDeployRequest>>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let req = payload.map(|j| j.0).unwrap_or_default();
    let mode = match req.mode.trim().to_ascii_lowercase().as_str() {
        "" | "smart" => "smart".to_owned(),
        "force" | "all" => "force".to_owned(),
        other => {
            return Err(ApiError::bad_request(
                &request_id,
                format!("deploy mode '{other}' must be 'smart' or 'force'"),
            ));
        }
    };

    let stack = StackRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("stack '{id}' not found")))?;

    let members = StackRepo::list_members(&state.db.reader, &stack.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    if members.is_empty() {
        return Err(ApiError::bad_request(
            &request_id,
            format!("stack '{}' has no member projects yet", stack.slug),
        ));
    }

    let job = state
        .jobs
        .enqueue_and_wake(NewJob {
            kind: "stack.deploy".to_owned(),
            target_type: Some("stack".to_owned()),
            target_id: Some(stack.id.clone()),
            idempotency_key: None,
            payload_json: json!({
                "stack_id": stack.id,
                "mode": mode,
                "run_on_host_build": req.run_on_host_build,
            }),
            max_attempts: 1,
            created_by: actor.audit_actor(),
        })
        .await
        .map_err(|err| {
            ApiError::internal(
                &request_id,
                format!("failed enqueueing stack deploy: {err}"),
            )
        })?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "stack.deploy.trigger".to_owned(),
            target_type: Some("stack".to_owned()),
            target_id: Some(stack.id.clone()),
            result: "queued".to_owned(),
            request_id,
            details_json: json!({
                "slug": stack.slug,
                "mode": mode,
                "job_id": job.id,
                "members": members.len(),
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "job_id": job.id, "stack_id": stack.id, "mode": mode })),
    ))
}

pub async fn start_stack(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(req_id): Extension<RequestId>,
    path: AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    perform_stack_lifecycle(state, actor, req_id, path, ServiceActionKind::Start).await
}

pub async fn stop_stack(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(req_id): Extension<RequestId>,
    path: AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    perform_stack_lifecycle(state, actor, req_id, path, ServiceActionKind::Stop).await
}

pub async fn restart_stack(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(req_id): Extension<RequestId>,
    path: AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    perform_stack_lifecycle(state, actor, req_id, path, ServiceActionKind::Restart).await
}

/// Executes Start / Restart in ascending `(deploy_order ASC, slug ASC)` order, and Stop in
/// reverse **descending** order so downstream consumers stop before core backends.
async fn perform_stack_lifecycle(
    state: Arc<AppState>,
    actor: Actor,
    RequestId(request_id): RequestId,
    AxumPath(id): AxumPath<String>,
    action: ServiceActionKind,
) -> Result<Json<serde_json::Value>, ApiError> {
    let stack = StackRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("stack '{id}' not found")))?;

    let mut members = StackRepo::list_members(&state.db.reader, &stack.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    if members.is_empty() {
        return Err(ApiError::bad_request(
            &request_id,
            format!("stack '{}' has no member projects", stack.slug),
        ));
    }

    if action == ServiceActionKind::Stop {
        members.reverse();
    }

    let mut results = Vec::with_capacity(members.len());
    let mut succeeded = 0usize;
    let mut failed = 0usize;

    for member in &members {
        let rpc_res = state
            .agent
            .call(RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: request_id.clone(),
                actor: actor.audit_actor(),
                timeout_secs: Some(60),
                operation: AgentOperation::ProjectLifecycle {
                    project_slug: member.slug.clone(),
                    action,
                    compose_file: member.compose_file.clone(),
                },
            })
            .await;

        match rpc_res {
            Ok(AgentResponse::ServiceActionResult { status, message }) => {
                succeeded += 1;
                results.push(json!({
                    "project_id": member.id,
                    "slug": member.slug,
                    "deploy_order": member.deploy_order,
                    "ok": true,
                    "status": status.as_str(),
                    "message": message,
                }));
            }
            Ok(other) => {
                failed += 1;
                results.push(json!({
                    "project_id": member.id,
                    "slug": member.slug,
                    "deploy_order": member.deploy_order,
                    "ok": false,
                    "status": ServiceStatus::Unknown.as_str(),
                    "message": format!("unexpected agent response: {other:?}"),
                }));
            }
            Err(err) => {
                failed += 1;
                results.push(json!({
                    "project_id": member.id,
                    "slug": member.slug,
                    "deploy_order": member.deploy_order,
                    "ok": false,
                    "status": ServiceStatus::Failed.as_str(),
                    "message": err.message,
                }));
            }
        }
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: format!("stack.{}", action.as_str()),
            target_type: Some("stack".to_owned()),
            target_id: Some(stack.id.clone()),
            result: if failed == 0 { "ok" } else { "partial" }.to_owned(),
            request_id,
            details_json: json!({
                "slug": stack.slug,
                "succeeded": succeeded,
                "failed": failed,
                "results": results,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "stack_id": stack.id,
        "slug": stack.slug,
        "action": action.as_str(),
        "succeeded": succeeded,
        "failed": failed,
        "results": results,
    })))
}

pub async fn list_stack_secrets(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let stack = StackRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("stack '{id}' not found")))?;

    let secrets = StackRepo::list_secret_metadata(&state.db.reader, &stack.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({ "secrets": secrets })))
}

pub async fn get_stack_dotenv(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let stack = StackRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("stack '{id}' not found")))?;

    let all = StackRepo::decrypt_all_for_stack(&state.db.reader, &state.cipher, &stack.id)
        .await
        .map_err(|err| {
            ApiError::internal(
                &request_id,
                format!("failed decrypting stack secrets: {err}"),
            )
        })?;

    let mut lines = Vec::with_capacity(all.len());
    for (k, v) in &all {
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
            action: "stack.secret.reveal_dotenv".to_owned(),
            target_type: Some("stack".to_owned()),
            target_id: Some(stack.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({ "count": all.len() }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(
        json!({ "dotenv": lines.join("\n"), "count": all.len() }),
    ))
}

pub async fn bulk_set_stack_secrets(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<BulkStackSecretsRequest>,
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
    for (k, _) in &parsed {
        if is_reserved_secret_key(k) {
            return Err(ApiError::bad_request(
                &request_id,
                format!(
                    "'{k}' is a per-project reserved credential and cannot be stored in Stack Shared Env"
                ),
            ));
        }
    }

    let stack = StackRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("stack '{id}' not found")))?;

    let mut imported_keys = Vec::with_capacity(parsed.len());
    for (key, value) in parsed {
        StackRepo::upsert_secret(&state.db.writer, &state.cipher, &stack.id, &key, &value)
            .await
            .map_err(|err| {
                ApiError::internal(
                    &request_id,
                    format!("failed storing stack secret '{key}': {err}"),
                )
            })?;
        imported_keys.push(key);
    }

    let mut deleted_keys = Vec::new();
    if req.replace_all {
        let existing = StackRepo::list_secret_metadata(&state.db.reader, &stack.id)
            .await
            .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
        for meta in existing {
            if !imported_keys.iter().any(|k| k == &meta.key) {
                let _ = StackRepo::delete_secret(&state.db.writer, &stack.id, &meta.key).await;
                deleted_keys.push(meta.key);
            }
        }
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "stack.secret.bulk_upsert".to_owned(),
            target_type: Some("stack".to_owned()),
            target_id: Some(stack.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "imported": imported_keys.len(),
                "deleted": deleted_keys.len(),
                "replace_all": req.replace_all,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    let secrets = StackRepo::list_secret_metadata(&state.db.reader, &stack.id)
        .await
        .unwrap_or_default();

    Ok(Json(json!({
        "imported": imported_keys.len(),
        "deleted": deleted_keys.len(),
        "secrets": secrets,
    })))
}

pub async fn delete_stack_secret(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath((id, key)): AxumPath<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let stack = StackRepo::get_by_id_or_slug(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("stack '{id}' not found")))?;

    let deleted = StackRepo::delete_secret(&state.db.writer, &stack.id, &key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if deleted
        && let Ok(audit) = AuditRepo::record(
            &state.db.writer,
            NewAuditEntry {
                actor: actor.audit_actor(),
                actor_type: actor.actor_type().to_owned(),
                action: "stack.secret.delete".to_owned(),
                target_type: Some("stack".to_owned()),
                target_id: Some(stack.id.clone()),
                result: "ok".to_owned(),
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

/// Returns the project's Stack context, inherited/overridden keys, 1-click `${{...}}` reference chips,
/// detected topology edges, and `stale_env` drift status.
pub async fn get_project_env_references(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(project_key): AxumPath<String>,
) -> Result<Json<ProjectEnvReferencesView>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &project_key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{project_key}' not found"))
        })?;

    let raw_proj =
        SecretRepo::decrypt_all_for_project(&state.db.reader, &state.cipher, &project.id)
            .await
            .map_err(|err| {
                ApiError::internal(
                    &request_id,
                    format!("failed decrypting project secrets: {err}"),
                )
            })?;
    let proj_map: BTreeMap<String, String> = raw_proj.into_iter().collect();

    let (stack_opt, stack_secrets, peers) =
        load_stack_env_context(&state.db.reader, &state.cipher, &project)
            .await
            .map_err(|err| ApiError::internal(&request_id, err))?;

    let self_alias = effective_project_alias(&project);
    let stack_secret_keys: Vec<String> = stack_secrets.keys().cloned().collect();
    let chips = if stack_opt.is_some() {
        build_available_reference_chips(&project.id, &stack_secret_keys, &peers)
    } else {
        Vec::new()
    };

    let (stale_env, env_error, inherited_keys, overridden_keys, edges) =
        match resolve_project_env_pure(
            &project.id,
            &project.slug,
            &self_alias,
            stack_opt.as_ref().map(|s| s.slug.as_str()),
            &stack_secrets,
            &proj_map,
            &peers,
        ) {
            Ok(resolved) => {
                let stale = project
                    .active_env_fingerprint
                    .as_deref()
                    .is_some_and(|fp| fp != resolved.env_fingerprint);
                (
                    stale,
                    None,
                    resolved.inherited_keys,
                    resolved.overridden_keys,
                    resolved.detected_edges,
                )
            }
            Err(err) => {
                let mut inherited = Vec::new();
                let mut overridden = Vec::new();
                for k in stack_secrets.keys() {
                    if proj_map.contains_key(k) {
                        overridden.push(k.clone());
                    } else {
                        inherited.push(k.clone());
                    }
                }
                let edges = extract_topology_edges_best_effort(
                    &project.id,
                    &project.slug,
                    &proj_map,
                    &peers,
                );
                (
                    project.active_env_fingerprint.is_some(),
                    Some(err),
                    inherited,
                    overridden,
                    edges,
                )
            }
        };

    let network_name = stack_opt.as_ref().map(|st| {
        if st.network_mode == "isolated" {
            stack_network_name(&st.slug).unwrap_or_else(|_| "rustops-shared".to_owned())
        } else {
            "rustops-shared".to_owned()
        }
    });

    Ok(Json(ProjectEnvReferencesView {
        stack_id: stack_opt.as_ref().map(|s| s.id.clone()),
        stack_slug: stack_opt.as_ref().map(|s| s.slug.clone()),
        stack_name: stack_opt.as_ref().map(|s| s.name.clone()),
        network_name,
        effective_alias: self_alias,
        stale_env,
        env_error,
        inherited_keys,
        overridden_keys,
        chips,
        edges,
    }))
}

pub async fn start_project(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(req_id): Extension<RequestId>,
    path: AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    perform_project_lifecycle(state, actor, req_id, path, ServiceActionKind::Start).await
}

pub async fn stop_project(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(req_id): Extension<RequestId>,
    path: AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    perform_project_lifecycle(state, actor, req_id, path, ServiceActionKind::Stop).await
}

pub async fn restart_project(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(req_id): Extension<RequestId>,
    path: AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    perform_project_lifecycle(state, actor, req_id, path, ServiceActionKind::Restart).await
}

async fn perform_project_lifecycle(
    state: Arc<AppState>,
    actor: Actor,
    RequestId(request_id): RequestId,
    AxumPath(project_key): AxumPath<String>,
    action: ServiceActionKind,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &project_key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{project_key}' not found"))
        })?;

    let rpc_res = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(60),
            operation: AgentOperation::ProjectLifecycle {
                project_slug: project.slug.clone(),
                action,
                compose_file: project.compose_file.clone(),
            },
        })
        .await;

    match rpc_res {
        Ok(AgentResponse::ServiceActionResult { status, message }) => {
            if let Ok(audit) = AuditRepo::record(
                &state.db.writer,
                NewAuditEntry {
                    actor: actor.audit_actor(),
                    actor_type: actor.actor_type().to_owned(),
                    action: format!("project.{}", action.as_str()),
                    target_type: Some("project".to_owned()),
                    target_id: Some(project.id.clone()),
                    result: "ok".to_owned(),
                    request_id,
                    details_json: json!({
                        "slug": project.slug,
                        "status": status.as_str(),
                        "message": message,
                    }),
                },
            )
            .await
            {
                publish_audit_event(&state.events, &audit);
            }
            Ok(Json(json!({
                "project_id": project.id,
                "slug": project.slug,
                "action": action.as_str(),
                "status": status.as_str(),
                "message": message,
            })))
        }
        Ok(other) => Err(ApiError::internal(
            &request_id,
            format!("unexpected agent response: {other:?}"),
        )),
        Err(err) => {
            let status = match err.code {
                rustops_protocol::RpcErrorCode::NotFound => StatusCode::NOT_FOUND,
                rustops_protocol::RpcErrorCode::InvalidRequest
                | rustops_protocol::RpcErrorCode::UnsupportedRuntime => StatusCode::BAD_REQUEST,
                rustops_protocol::RpcErrorCode::PolicyDenied
                | rustops_protocol::RpcErrorCode::ProtectedService => StatusCode::FORBIDDEN,
                rustops_protocol::RpcErrorCode::Timeout => StatusCode::GATEWAY_TIMEOUT,
                _ => StatusCode::BAD_GATEWAY,
            };
            Err(ApiError::new(
                status,
                err.code.as_str(),
                err.message,
                &request_id,
            ))
        }
    }
}

async fn build_stack_overview(
    state: &AppState,
    stack: StackRecord,
    request_id: &str,
) -> Result<StackOverviewView, ApiError> {
    let members = StackRepo::list_members(&state.db.reader, &stack.id)
        .await
        .map_err(|err| ApiError::internal(request_id, format!("db error: {err}")))?;
    let secret_meta = StackRepo::list_secret_metadata(&state.db.reader, &stack.id)
        .await
        .map_err(|err| ApiError::internal(request_id, format!("db error: {err}")))?;
    let stack_secrets_vec =
        StackRepo::decrypt_all_for_stack(&state.db.reader, &state.cipher, &stack.id)
            .await
            .unwrap_or_default();
    let stack_secrets: BTreeMap<String, String> = stack_secrets_vec.into_iter().collect();

    // Load peer contexts once for the whole stack.
    let peers = if let Some(first) = members.first() {
        load_stack_env_context(&state.db.reader, &state.cipher, first)
            .await
            .map(|(_, _, p)| p)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut member_views = Vec::with_capacity(members.len());
    let mut all_edges = Vec::new();

    for member in members {
        let alias = effective_project_alias(&member);
        let latest_dep = DeploymentRepo::list_for_project(&state.db.reader, &member.id, 1)
            .await
            .ok()
            .and_then(|mut list| list.pop());

        let raw_secrets = peers
            .iter()
            .find(|p| p.project_id == member.id)
            .map(|p| p.raw_secrets.clone())
            .unwrap_or_default();

        let (stale_env, env_error) = match resolve_project_env_pure(
            &member.id,
            &member.slug,
            &alias,
            Some(&stack.slug),
            &stack_secrets,
            &raw_secrets,
            &peers,
        ) {
            Ok(resolved) => {
                all_edges.extend(resolved.detected_edges);
                let stale = member
                    .active_env_fingerprint
                    .as_deref()
                    .is_some_and(|fp| fp != resolved.env_fingerprint);
                (stale, None)
            }
            Err(err) => {
                all_edges.extend(extract_topology_edges_best_effort(
                    &member.id,
                    &member.slug,
                    &raw_secrets,
                    &peers,
                ));
                (member.active_env_fingerprint.is_some(), Some(err))
            }
        };

        member_views.push(StackMemberSummary {
            effective_alias: alias,
            latest_deployment_state: latest_dep.as_ref().map(|d| d.state.clone()),
            latest_commit_sha: latest_dep.and_then(|d| d.commit_sha),
            stale_env,
            env_error,
            project: member,
        });
    }

    let latest_deploy_job = JobRepo::latest_for_target(&state.db.reader, "stack.deploy", &stack.id)
        .await
        .ok()
        .flatten();

    let network_name = if stack.network_mode == "isolated" {
        stack_network_name(&stack.slug).unwrap_or_else(|_| "rustops-shared".to_owned())
    } else {
        "rustops-shared".to_owned()
    };

    Ok(StackOverviewView {
        stack,
        network_name,
        secret_count: secret_meta.len(),
        members: member_views,
        topology_edges: all_edges,
        latest_deploy_job,
    })
}

async fn validate_member_aliases_unique(
    state: &AppState,
    members: &[(String, i32)],
    request_id: &str,
) -> Result<(), ApiError> {
    let mut seen_aliases: BTreeMap<String, String> = BTreeMap::new();
    for (proj_key, _) in members {
        let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, proj_key)
            .await
            .map_err(|err| ApiError::internal(request_id, format!("db error: {err}")))?
            .ok_or_else(|| {
                ApiError::bad_request(request_id, format!("project '{proj_key}' not found"))
            })?;
        let alias = effective_project_alias(&project);
        if let Some(other_slug) = seen_aliases.insert(alias.clone(), project.slug.clone()) {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "alias_conflict",
                format!(
                    "projects '{other_slug}' and '{}' share the same stack DNS alias '{alias}' — set a distinct network_alias on one of them first",
                    project.slug
                ),
                request_id,
            ));
        }
    }
    Ok(())
}

fn validate_network_mode(raw: &str) -> Result<String, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "isolated" => Ok("isolated".to_owned()),
        "shared" => Ok("shared".to_owned()),
        other => Err(format!(
            "network_mode '{other}' must be 'isolated' or 'shared'"
        )),
    }
}
