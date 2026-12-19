use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use rustops_protocol::{
    AgentOperation, AgentResponse, HostInfoSnapshot, PROTOCOL_VERSION, PolicySummaryView, RpcError,
    RpcErrorCode, RpcRequestEnvelope, SystemOptimizeRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::process::Command;

use crate::api::services::map_rpc_error;
use crate::auth::Actor;
use crate::db::{AuditRepo, HostRepo, NewAuditEntry, NewJob, now_rfc3339};
use crate::events::EVENT_HOST_METRICS;

use super::{ApiError, AppState, RequestId, publish_audit_event};

const UPDATE_RELEASES_API: &str = "https://api.github.com/repos/l8PYGIT/RustOps/releases/latest";

#[derive(Debug, Default, Deserialize)]
pub struct ApplyUpdateRequest {
    pub target_tag: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateCheckResponse {
    pub current_version: String,
    pub latest_version: String,
    pub latest_tag: String,
    pub update_available: bool,
    pub release_url: String,
    pub release_notes: Option<String>,
    pub published_at: Option<String>,
    pub checked_at: String,
}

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
    Json(json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION") }))
}

pub async fn check_update(
    _actor: Actor,
    Extension(RequestId(req_id)): Extension<RequestId>,
) -> Result<Json<UpdateCheckResponse>, ApiError> {
    let info = fetch_latest_release_info(&req_id).await?;
    Ok(Json(info))
}

pub async fn apply_update(
    actor: Actor,
    State(state): State<Arc<AppState>>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let payload: ApplyUpdateRequest = if body.iter().all(|b| b.is_ascii_whitespace()) {
        ApplyUpdateRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|err| {
            ApiError::bad_request(&req_id, format!("invalid JSON request body: {err}"))
        })?
    };

    let target_tag = match payload
        .target_tag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(tag) => tag.to_owned(),
        None => fetch_latest_release_info(&req_id).await?.latest_tag,
    };

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: req_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(180),
            operation: AgentOperation::SelfUpdate {
                target_tag: target_tag.clone(),
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &req_id))?;

    match resp {
        AgentResponse::SelfUpdateApplied {
            target_tag: applied_tag,
            restarted,
            message,
        } => {
            if let Ok(audit) = AuditRepo::record(
                &state.db.writer,
                NewAuditEntry {
                    actor: actor.audit_actor(),
                    actor_type: actor.actor_type().to_owned(),
                    action: "system.update".to_owned(),
                    target_type: Some("system".to_owned()),
                    target_id: Some(applied_tag.clone()),
                    result: "ok".to_owned(),
                    request_id: req_id,
                    details_json: json!({
                        "target_tag": applied_tag,
                        "restarted": restarted,
                        "message": message,
                    }),
                },
            )
            .await
            {
                publish_audit_event(&state.events, &audit);
            }
            Ok(Json(json!({
                "ok": true,
                "target_tag": applied_tag,
                "restarted": restarted,
                "message": message,
            })))
        }
        other => Err(ApiError::internal(
            req_id,
            format!("unexpected response to SelfUpdate: {other:?}"),
        )),
    }
}

pub async fn optimize_system(
    actor: Actor,
    State(state): State<Arc<AppState>>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let payload: SystemOptimizeRequest = if body.iter().all(|b| b.is_ascii_whitespace()) {
        SystemOptimizeRequest {
            drop_caches: true,
            clear_swap: true,
            vacuum_journal: true,
            target_swap_mb: None,
            swappiness: None,
            prune_docker_cache: false,
            prune_unused_images: false,
        }
    } else {
        serde_json::from_slice(&body).map_err(|err| {
            ApiError::bad_request(&req_id, format!("invalid JSON request body: {err}"))
        })?
    };

    if let Some(mb) = payload.target_swap_mb
        && mb != 0
        && !(512..=16_384).contains(&mb)
    {
        return Err(ApiError::bad_request(
            &req_id,
            "target_swap_mb must be 0 (disable) or between 512 and 16384 MiB",
        ));
    }
    if let Some(sw) = payload.swappiness
        && sw > 100
    {
        return Err(ApiError::bad_request(
            &req_id,
            "swappiness must be between 0 and 100",
        ));
    }

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: req_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(180),
            operation: AgentOperation::OptimizeSystem(payload),
        })
        .await
        .map_err(|err| map_rpc_error(err, &req_id))?;

    match resp {
        AgentResponse::SystemOptimized(report) => {
            let _ = HostRepo::upsert_host_snapshot(&state.db.writer, &report.after).await;
            let now = now_rfc3339();
            state.events.publish(
                EVENT_HOST_METRICS,
                json!({
                    "host": report.after,
                    "last_seen_at": now,
                }),
            );

            let ram_reclaimed_bytes = report
                .after
                .mem_available_bytes
                .saturating_sub(report.before.mem_available_bytes);
            let swap_freed_bytes = report
                .before
                .swap_used_bytes
                .saturating_sub(report.after.swap_used_bytes);
            let disk_reclaimed_bytes = report
                .before
                .disk_root_used_bytes
                .saturating_sub(report.after.disk_root_used_bytes);

            if let Ok(audit) = AuditRepo::record(
                &state.db.writer,
                NewAuditEntry {
                    actor: actor.audit_actor(),
                    actor_type: actor.actor_type().to_owned(),
                    action: "system.optimize".to_owned(),
                    target_type: Some("host".to_owned()),
                    target_id: Some(report.after.hostname.clone()),
                    result: "ok".to_owned(),
                    request_id: req_id,
                    details_json: json!({
                        "actions": report.actions,
                        "warnings": report.warnings,
                        "ram_reclaimed_bytes": ram_reclaimed_bytes,
                        "swap_freed_bytes": swap_freed_bytes,
                        "disk_reclaimed_bytes": disk_reclaimed_bytes,
                        "swap_total_bytes": report.after.swap_total_bytes,
                        "swappiness": report.swappiness,
                    }),
                },
            )
            .await
            {
                publish_audit_event(&state.events, &audit);
            }

            Ok(Json(json!({
                "report": report,
                "ram_reclaimed_bytes": ram_reclaimed_bytes,
                "swap_freed_bytes": swap_freed_bytes,
                "disk_reclaimed_bytes": disk_reclaimed_bytes,
            })))
        }
        other => Err(ApiError::internal(
            req_id,
            format!("unexpected response to OptimizeSystem: {other:?}"),
        )),
    }
}

async fn fetch_latest_release_info(req_id: &str) -> Result<UpdateCheckResponse, ApiError> {
    let api_url =
        std::env::var("RUSTOPS_UPDATE_API_URL").unwrap_or_else(|_| UPDATE_RELEASES_API.to_owned());
    let allow_http =
        api_url.starts_with("http://127.0.0.1") || api_url.starts_with("http://localhost");

    let mut cmd = Command::new("curl");
    if allow_http {
        cmd.args([
            "-fsSL",
            "--max-time",
            "10",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: RustOps-Updater",
            &api_url,
        ]);
    } else {
        cmd.args([
            "-fsSL",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--max-time",
            "10",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: RustOps-Updater",
            &api_url,
        ]);
    }

    let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                "timeout",
                "timed out checking GitHub Releases for updates",
                req_id,
            )
        })?
        .map_err(|err| ApiError::internal(req_id, format!("failed executing curl: {err}")))?;

    if !out.status.success() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "update_check_failed",
            format!(
                "failed checking latest release: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            req_id,
        ));
    }

    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|err| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "update_parse_failed",
            format!("invalid release JSON from GitHub: {err}"),
            req_id,
        )
    })?;

    let latest_tag = parsed["tag_name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "update_parse_failed",
                "release JSON missing tag_name",
                req_id,
            )
        })?
        .to_owned();
    let latest_version = latest_tag
        .strip_prefix('v')
        .unwrap_or(&latest_tag)
        .to_owned();
    let current_version = env!("CARGO_PKG_VERSION").to_owned();
    let update_available = is_newer_version(&current_version, &latest_version);
    let release_url = parsed["html_url"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("https://github.com/l8PYGIT/RustOps/releases/tag/{latest_tag}"));
    let release_notes = parsed["body"]
        .as_str()
        .map(|s| s.chars().take(600).collect::<String>())
        .filter(|s| !s.trim().is_empty());
    let published_at = parsed["published_at"].as_str().map(str::to_owned);

    Ok(UpdateCheckResponse {
        current_version,
        latest_version,
        latest_tag,
        update_available,
        release_url,
        release_notes,
        published_at,
        checked_at: now_rfc3339(),
    })
}

pub fn parse_semver_triple(raw: &str) -> Option<(u64, u64, u64)> {
    let cleaned = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let core = cleaned.split('-').next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver_triple(current), parse_semver_triple(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions_accurately() {
        assert!(is_newer_version("1.3.2", "1.4.0"));
        assert!(is_newer_version("1.3.2", "v1.3.3"));
        assert!(is_newer_version("1.9.9", "2.0.0"));
        assert!(!is_newer_version("1.4.0", "1.4.0"));
        assert!(!is_newer_version("1.4.0", "1.3.9"));
        assert!(!is_newer_version("1.4.0", "invalid"));
    }
}
