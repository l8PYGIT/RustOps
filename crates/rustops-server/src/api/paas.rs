use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use hmac::{Hmac, Mac};
use rustops_protocol::{AgentOperation, AgentResponse, PROTOCOL_VERSION, RpcRequestEnvelope};
use serde::Deserialize;
use serde_json::json;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::api::services::map_rpc_error;
use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{
    AuditRepo, DeploymentRepo, DomainRepo, NewAuditEntry, NewDeployment, NewJob, ProjectRepo,
    SecretRepo, UpsertDomain, WebhookDeliveryRepo, new_id,
};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Deserialize)]
pub struct CreateDomainRequest {
    pub project_id: Option<String>,
    pub domain: String,
    pub upstream: String,
    #[serde(default)]
    pub ssl_enabled: bool,
}

#[derive(Debug, Default, Deserialize)]
struct WebhookPushBody {
    #[serde(rename = "ref")]
    git_ref: Option<String>,
    after: Option<String>,
}

pub async fn list_domains(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let domains = DomainRepo::list(&state.db.reader)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({ "domains": domains, "total": domains.len() })))
}

pub async fn create_domain(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<CreateDomainRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let domain = req.domain.trim().to_ascii_lowercase();
    let upstream = req.upstream.trim().to_owned();

    if !is_safe_domain(&domain) {
        return Err(ApiError::bad_request(
            &request_id,
            format!("invalid or unsafe domain '{domain}'"),
        ));
    }
    if !is_safe_loopback_upstream(&upstream) {
        return Err(ApiError::bad_request(
            &request_id,
            format!(
                "upstream '{upstream}' must be a valid loopback http://127.0.0.1:<port> or http://[::1]:<port>"
            ),
        ));
    }

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(20),
            operation: AgentOperation::ApplyNginxSite {
                domain: domain.clone(),
                upstream: upstream.clone(),
                ssl_enabled: req.ssl_enabled,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    let (config_path, reloaded) = match resp {
        AgentResponse::NginxApplied {
            config_path,
            reloaded,
        } => (config_path, reloaded),
        other => {
            return Err(ApiError::internal(
                request_id,
                format!("unexpected response to ApplyNginxSite: {other:?}"),
            ));
        }
    };

    let record = DomainRepo::upsert(
        &state.db.writer,
        UpsertDomain {
            project_id: req.project_id,
            domain,
            upstream,
            ssl_enabled: req.ssl_enabled,
            config_path,
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "domain.apply".to_owned(),
            target_type: Some("domain".to_owned()),
            target_id: Some(record.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "domain": record.domain,
                "upstream": record.upstream,
                "reloaded": reloaded,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((
        StatusCode::CREATED,
        Json(json!({ "domain": record, "reloaded": reloaded })),
    ))
}

pub async fn ssl_status(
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
            timeout_secs: Some(20),
            operation: AgentOperation::CheckSslRenewal,
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::SslRenewalStatus {
            certbot_available,
            detail,
        } => Ok(Json(json!({
            "certbot_available": certbot_available,
            "detail": detail,
        }))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to CheckSslRenewal: {other:?}"),
        )),
    }
}

/// Authenticated via constant-time HMAC-SHA256 (`X-Hub-Signature-256: sha256=<hex>`) +
/// delivery replay protection (`X-GitHub-Delivery` / `X-RustOps-Delivery`).
pub async fn git_webhook(
    State(state): State<Arc<AppState>>,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(project_key): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &project_key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{project_key}' not found"))
        })?;

    let sig_header = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::unauthorized(&request_id, "missing X-Hub-Signature-256 header"))?;

    let delivery_id = headers
        .get("x-github-delivery")
        .or_else(|| headers.get("x-rustops-delivery"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or_else(|| {
            ApiError::bad_request(
                &request_id,
                "missing X-GitHub-Delivery or X-RustOps-Delivery header for replay protection",
            )
        })?;

    let secrets = SecretRepo::decrypt_all_for_project(&state.db.reader, &state.cipher, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("secret error: {err}")))?;
    let webhook_secret = secrets
        .into_iter()
        .find(|(k, _)| k == "WEBHOOK_SECRET")
        .map(|(_, v)| v)
        .ok_or_else(|| {
            ApiError::unauthorized(
                &request_id,
                "WEBHOOK_SECRET is not configured for this project",
            )
        })?;

    if !verify_hmac_sha256(&webhook_secret, &body, sig_header) {
        if let Ok(audit) = AuditRepo::record(
            &state.db.writer,
            NewAuditEntry {
                actor: "webhook".to_owned(),
                actor_type: "webhook".to_owned(),
                action: "webhook.rejected".to_owned(),
                target_type: Some("project".to_owned()),
                target_id: Some(project.id.clone()),
                result: "denied".to_owned(),
                request_id: request_id.clone(),
                details_json: json!({ "reason": "invalid_signature", "delivery_id": delivery_id }),
            },
        )
        .await
        {
            publish_audit_event(&state.events, &audit);
        }
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid_signature",
            "webhook HMAC-SHA256 signature verification failed",
            request_id,
        ));
    }

    // Replay protection check
    let is_fresh = WebhookDeliveryRepo::record_once(&state.db.writer, delivery_id, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    if !is_fresh {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "replay_detected",
            format!("webhook delivery '{delivery_id}' was already processed"),
            request_id,
        ));
    }

    let push: WebhookPushBody = serde_json::from_slice(&body).unwrap_or_default();
    let allowed_branch = project.branch.as_deref().unwrap_or("main");
    let pushed_branch = push
        .git_ref
        .as_deref()
        .and_then(|r| r.strip_prefix("refs/heads/"));
    let branch_matched = pushed_branch.map(|b| b == allowed_branch).unwrap_or(true);

    let mut triggered_deployment_id: Option<String> = None;
    let mut triggered_job_id: Option<String> = None;
    if project.auto_deploy && branch_matched {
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
        if let Ok(dep) = DeploymentRepo::create(
            &state.db.writer,
            NewDeployment {
                project_id: project.id.clone(),
                release_id: release_id.clone(),
                commit_sha: push.after.clone(),
                previous_release_id: prev.clone(),
                created_by: "webhook".to_owned(),
            },
        )
        .await
            && let Ok(job) = state
                .jobs
                .enqueue_and_wake(NewJob {
                    kind: "project.deploy".to_owned(),
                    target_type: Some("project".to_owned()),
                    target_id: Some(project.id.clone()),
                    idempotency_key: Some(format!("webhook:{delivery_id}")),
                    payload_json: json!({
                        "deployment_id": dep.id,
                        "project_id": project.id,
                        "release_id": release_id,
                        "previous_release_id": prev,
                        "run_on_host_build": false,
                        "compose_file": project.compose_file,
                        "systemd_unit": null,
                        "healthcheck_kind": null,
                        "healthcheck_target": null,
                        "rollback_on_failure": true,
                    }),
                    max_attempts: 1,
                    created_by: "webhook".to_owned(),
                })
                .await
        {
            triggered_deployment_id = Some(dep.id);
            triggered_job_id = Some(job.id);
        }
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: "webhook".to_owned(),
            actor_type: "webhook".to_owned(),
            action: "webhook.accepted".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "delivery_id": delivery_id,
                "branch": pushed_branch,
                "branch_matched": branch_matched,
                "commit": push.after,
                "auto_deploy": project.auto_deploy,
                "deployment_id": triggered_deployment_id,
                "job_id": triggered_job_id,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "accepted": true,
        "delivery_id": delivery_id,
        "branch_matched": branch_matched,
        "auto_deploy": project.auto_deploy,
        "deployment_id": triggered_deployment_id,
        "job_id": triggered_job_id,
    })))
}

pub fn verify_hmac_sha256(secret: &str, body: &[u8], header_value: &str) -> bool {
    let Some(hex_sig) = header_value.trim().strip_prefix("sha256=") else {
        return false;
    };
    let Ok(provided) = hex::decode(hex_sig) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    let expected = mac.finalize().into_bytes();
    provided.len() == expected.len() && bool::from(provided.as_slice().ct_eq(expected.as_slice()))
}

fn is_safe_domain(d: &str) -> bool {
    !d.is_empty()
        && d.len() <= 253
        && d.contains('.')
        && !d.starts_with('.')
        && !d.ends_with('.')
        && !d.contains("..")
        && d.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

fn is_safe_loopback_upstream(u: &str) -> bool {
    let Some(rest) = u.strip_prefix("http://") else {
        return false;
    };
    if rest.contains(['/', ';', '{', '}', '\n', '\r', ' ', '\t']) {
        return false;
    }
    rest.strip_prefix("127.0.0.1:")
        .or_else(|| rest.strip_prefix("[::1]:"))
        .and_then(|p| p.parse::<u16>().ok())
        .is_some_and(|p| p > 0)
}
