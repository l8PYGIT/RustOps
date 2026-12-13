use rustops_protocol::{AgentOperation, AgentResponse, PROTOCOL_VERSION, RpcRequestEnvelope};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent_client::AgentClient;
use crate::db::{AuditRepo, DbPools, DiscoveryRepo, JobRecord, NewAuditEntry, new_id};
use crate::discovery::correlate_snapshot;
use crate::events::{EVENT_AUDIT_CREATED, EVENT_DISCOVERY_UPDATED, EventBus};
use crate::jobs::JobRunnerError;

pub async fn execute(
    db: &DbPools,
    agent: &dyn AgentClient,
    events: &EventBus,
    job: &JobRecord,
    cancel: &CancellationToken,
) -> Result<serde_json::Value, JobRunnerError> {
    if cancel.is_cancelled() {
        return Err(JobRunnerError::Cancelled);
    }

    let req = RpcRequestEnvelope {
        version: PROTOCOL_VERSION,
        request_id: job.id.clone(),
        actor: job.created_by.clone(),
        timeout_secs: Some(30),
        operation: AgentOperation::DiscoverAll,
    };

    let response = agent.call(req).await?;
    if cancel.is_cancelled() {
        return Err(JobRunnerError::Cancelled);
    }

    let snapshot = match response {
        AgentResponse::DiscoverySnapshot(s) => s,
        other => {
            return Err(JobRunnerError::Agent(rustops_protocol::RpcError {
                code: rustops_protocol::RpcErrorCode::RuntimeError,
                message: format!("unexpected response to DiscoverAll: {other:?}"),
            }));
        }
    };

    let correlated = correlate_snapshot(&snapshot);
    let (items_count, deps_count) =
        DiscoveryRepo::persist_scan(&db.writer, &correlated.items, &correlated.dependencies)
            .await?;

    let summary = json!({
        "items_count": items_count,
        "dependencies_count": deps_count,
        "ports_count": snapshot.ports.len(),
        "nginx_sites_count": snapshot.nginx.len(),
        "directories_count": snapshot.directories.len(),
        "warnings": snapshot.warnings,
    });

    let audit = AuditRepo::record(
        &db.writer,
        NewAuditEntry {
            actor: job.created_by.clone(),
            actor_type: "system".to_owned(),
            action: "discovery.scan".to_owned(),
            target_type: Some("host".to_owned()),
            target_id: None,
            result: "ok".to_owned(),
            request_id: new_id(),
            details_json: summary.clone(),
        },
    )
    .await?;

    if let Ok(payload) = serde_json::to_value(&audit) {
        events.publish(EVENT_AUDIT_CREATED, payload);
    }
    events.publish(EVENT_DISCOVERY_UPDATED, summary.clone());

    Ok(summary)
}
