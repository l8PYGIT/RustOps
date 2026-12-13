use rustops_protocol::{
    AgentOperation, AgentResponse, PROTOCOL_VERSION, RpcError, RpcErrorCode, RpcRequestEnvelope,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent_client::AgentClient;
use crate::db::{AuditRepo, DbPools, HostRepo, JobRecord, NewAuditEntry};
use crate::events::{EVENT_AUDIT_CREATED, EVENT_HOST_METRICS, EventBus};

use super::JobRunnerError;

pub async fn execute(
    db: &DbPools,
    agent: &dyn AgentClient,
    events: &EventBus,
    job: &JobRecord,
    cancel: &CancellationToken,
) -> Result<serde_json::Value, JobRunnerError> {
    let request_id = job
        .payload_json
        .get("request_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&job.id)
        .to_owned();
    let actor = job.created_by.clone();
    let actor_type = actor_type_for(&actor).to_owned();

    let run_result = run_agent_checks(agent, &request_id, &actor, cancel).await;

    let (agent_version, protocol_version, uptime_secs, host_snapshot, policy_summary) =
        match run_result {
            Ok(data) => data,
            Err(JobRunnerError::Cancelled) => return Err(JobRunnerError::Cancelled),
            Err(err) => {
                let audit = AuditRepo::record(
                    &db.writer,
                    NewAuditEntry {
                        actor,
                        actor_type,
                        action: "system.check".to_owned(),
                        target_type: Some("job".to_owned()),
                        target_id: Some(job.id.clone()),
                        result: "error".to_owned(),
                        request_id,
                        details_json: json!({
                            "job_id": job.id,
                            "error": err.to_string(),
                        }),
                    },
                )
                .await?;
                if let Ok(payload) = serde_json::to_value(&audit) {
                    events.publish(EVENT_AUDIT_CREATED, payload);
                }
                return Err(err);
            }
        };

    let host_record = HostRepo::upsert_host_snapshot(&db.writer, &host_snapshot).await?;

    events.publish(
        EVENT_HOST_METRICS,
        json!({
            "host": host_snapshot,
            "last_seen_at": host_record.last_seen_at,
            "agent": {
                "connected": true,
                "version": agent_version,
                "protocol_version": protocol_version,
                "uptime_secs": uptime_secs,
            },
            "policy": policy_summary,
        }),
    );

    let audit = AuditRepo::record(
        &db.writer,
        NewAuditEntry {
            actor,
            actor_type,
            action: "system.check".to_owned(),
            target_type: Some("host".to_owned()),
            target_id: Some(host_record.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "job_id": job.id,
                "hostname": host_snapshot.hostname,
                "agent_version": agent_version,
                "uptime_secs": uptime_secs,
            }),
        },
    )
    .await?;
    if let Ok(payload) = serde_json::to_value(&audit) {
        events.publish(EVENT_AUDIT_CREATED, payload);
    }

    Ok(json!({
        "agent_version": agent_version,
        "protocol_version": protocol_version,
        "uptime_secs": uptime_secs,
        "host": host_snapshot,
        "policy": policy_summary,
    }))
}

async fn run_agent_checks(
    agent: &dyn AgentClient,
    request_id: &str,
    actor: &str,
    cancel: &CancellationToken,
) -> Result<
    (
        String,
        u16,
        u64,
        rustops_protocol::HostInfoSnapshot,
        rustops_protocol::PolicySummaryView,
    ),
    JobRunnerError,
> {
    let pong = call_agent(
        agent,
        RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.to_owned(),
            actor: actor.to_owned(),
            timeout_secs: None,
            operation: AgentOperation::Ping,
        },
        cancel,
    )
    .await?;

    let (agent_version, protocol_version, uptime_secs) = match pong {
        AgentResponse::Pong {
            agent_version,
            protocol_version,
            uptime_secs,
        } => (agent_version, protocol_version, uptime_secs),
        other => {
            return Err(JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("unexpected agent response to Ping: {other:?}"),
            }));
        }
    };

    let host_resp = call_agent(
        agent,
        RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.to_owned(),
            actor: actor.to_owned(),
            timeout_secs: None,
            operation: AgentOperation::HostInfo,
        },
        cancel,
    )
    .await?;

    let host_snapshot = match host_resp {
        AgentResponse::HostInfo(snapshot) => snapshot,
        other => {
            return Err(JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("unexpected agent response to HostInfo: {other:?}"),
            }));
        }
    };

    let policy_resp = call_agent(
        agent,
        RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.to_owned(),
            actor: actor.to_owned(),
            timeout_secs: None,
            operation: AgentOperation::PolicySummary,
        },
        cancel,
    )
    .await?;

    let policy_summary = match policy_resp {
        AgentResponse::PolicySummary(summary) => summary,
        other => {
            return Err(JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("unexpected agent response to PolicySummary: {other:?}"),
            }));
        }
    };

    Ok((
        agent_version,
        protocol_version,
        uptime_secs,
        host_snapshot,
        policy_summary,
    ))
}

async fn call_agent(
    agent: &dyn AgentClient,
    req: RpcRequestEnvelope,
    cancel: &CancellationToken,
) -> Result<AgentResponse, JobRunnerError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(JobRunnerError::Cancelled),
        res = agent.call(req) => res.map_err(JobRunnerError::Agent),
    }
}

fn actor_type_for(actor: &str) -> &'static str {
    if actor.starts_with("cli:") {
        "cli"
    } else if actor == "system" {
        "system"
    } else {
        "web"
    }
}
