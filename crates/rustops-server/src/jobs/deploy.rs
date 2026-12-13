use std::path::Path;

use rustops_protocol::{
    AgentOperation, AgentResponse, HealthcheckKind, PROTOCOL_VERSION, RpcError, RpcErrorCode,
    RpcRequestEnvelope,
};
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent_client::AgentClient;
use crate::crypto::SecretsCipher;
use crate::db::{
    AuditRepo, DbPools, DeploymentProgress, DeploymentRepo, JobRecord, NewAuditEntry, ProjectRepo,
    SecretRepo, new_id,
};
use crate::deploy::scan_directory_for_secrets;
use crate::events::{EVENT_AUDIT_CREATED, EVENT_DEPLOYMENT_UPDATED, EventBus};
use crate::jobs::JobRunnerError;

#[derive(Debug, Deserialize)]
pub struct DeployJobPayload {
    pub deployment_id: String,
    pub project_id: String,
    pub release_id: String,
    pub previous_release_id: Option<String>,
    #[serde(default)]
    pub run_on_host_build: bool,
    pub compose_file: Option<String>,
    pub systemd_unit: Option<String>,
    pub healthcheck_kind: Option<HealthcheckKind>,
    pub healthcheck_target: Option<String>,
    #[serde(default = "default_rollback")]
    pub rollback_on_failure: bool,
}

fn default_rollback() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct RollbackJobPayload {
    pub deployment_id: String,
    pub project_id: String,
    pub target_release_id: String,
    pub systemd_unit: Option<String>,
}

pub async fn execute_deploy(
    db: &DbPools,
    agent: &dyn AgentClient,
    events: &EventBus,
    cipher: &SecretsCipher,
    job: &JobRecord,
    cancel: &CancellationToken,
) -> Result<serde_json::Value, JobRunnerError> {
    let payload: DeployJobPayload =
        serde_json::from_value(job.payload_json.clone()).map_err(|err| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!("invalid deploy job payload: {err}"),
            })
        })?;

    let project = ProjectRepo::get_by_id_or_slug(&db.reader, &payload.project_id)
        .await?
        .ok_or_else(|| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::NotFound,
                message: format!("project '{}' not found", payload.project_id),
            })
        })?;

    // 1. Secret scan on staging working_dir before staging release (zero secret leakage).
    let findings = scan_directory_for_secrets(Path::new(&project.working_dir));
    if !findings.is_empty() {
        let msg = format!(
            "deployment blocked: {} potential secret finding(s) in staging tree",
            findings.len()
        );
        let _ = DeploymentRepo::update_progress(
            &db.writer,
            &payload.deployment_id,
            DeploymentProgress {
                state: "failed",
                error_message: Some(&msg),
                finished: true,
                ..Default::default()
            },
        )
        .await;
        publish_deployment(db, events, &payload.deployment_id).await;
        return Err(JobRunnerError::Agent(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: msg,
        }));
    }

    if cancel.is_cancelled() {
        return Err(JobRunnerError::Cancelled);
    }

    // 2. Decrypt project env secrets ONLY in memory right before RPC call.
    let env_vars = SecretRepo::decrypt_all_for_project(&db.reader, cipher, &project.id).await?;

    let _ = DeploymentRepo::update_progress(
        &db.writer,
        &payload.deployment_id,
        DeploymentProgress {
            state: "staging",
            ..Default::default()
        },
    )
    .await;
    publish_deployment(db, events, &payload.deployment_id).await;

    let stage_resp = agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: job.id.clone(),
            actor: job.created_by.clone(),
            timeout_secs: Some(600),
            operation: AgentOperation::StageRelease {
                project_slug: project.slug.clone(),
                release_id: payload.release_id.clone(),
                source_dir: project.working_dir.clone(),
                env_vars,
                run_on_host_build: payload.run_on_host_build,
                compose_file: payload.compose_file.clone(),
            },
        })
        .await;

    let (release_path, artifact_digest) = match stage_resp {
        Ok(AgentResponse::ReleaseStaged {
            release_path,
            artifact_digest,
        }) => (release_path, artifact_digest),
        Ok(other) => {
            return fail_deploy(
                db,
                events,
                &payload.deployment_id,
                format!("unexpected response to StageRelease: {other:?}"),
            )
            .await;
        }
        Err(err) => {
            return fail_deploy(db, events, &payload.deployment_id, err.to_string()).await;
        }
    };

    // 3. Activate release atomically.
    let _ = DeploymentRepo::update_progress(
        &db.writer,
        &payload.deployment_id,
        DeploymentProgress {
            state: "activating",
            artifact_digest: Some(&artifact_digest),
            release_path: Some(&release_path),
            ..Default::default()
        },
    )
    .await;
    publish_deployment(db, events, &payload.deployment_id).await;

    if let Err(err) = agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: job.id.clone(),
            actor: job.created_by.clone(),
            timeout_secs: Some(30),
            operation: AgentOperation::ActivateRelease {
                project_slug: project.slug.clone(),
                release_id: payload.release_id.clone(),
                systemd_unit: payload.systemd_unit.clone(),
            },
        })
        .await
    {
        return fail_deploy(db, events, &payload.deployment_id, err.to_string()).await;
    }

    // 4. Optional SSRF-safe healthcheck with automatic rollback to previous_release_id on failure!
    let mut health_summary = "skipped".to_owned();
    if let (Some(kind), Some(target)) = (
        payload.healthcheck_kind,
        payload.healthcheck_target.as_deref(),
    ) {
        let hc_res = agent
            .call(RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: job.id.clone(),
                actor: job.created_by.clone(),
                timeout_secs: Some(20),
                operation: AgentOperation::RunHealthcheck {
                    kind,
                    target: target.to_owned(),
                    timeout_secs: 5,
                },
            })
            .await;

        let (healthy, detail) = match hc_res {
            Ok(AgentResponse::HealthcheckResult { healthy, detail }) => (healthy, detail),
            Ok(other) => (false, format!("unexpected healthcheck response: {other:?}")),
            Err(err) => (false, err.to_string()),
        };
        health_summary = detail.clone();

        if !healthy {
            if payload.rollback_on_failure
                && let Some(prev_rel) = payload.previous_release_id.as_deref()
            {
                let _ = agent
                    .call(RpcRequestEnvelope {
                        version: PROTOCOL_VERSION,
                        request_id: job.id.clone(),
                        actor: job.created_by.clone(),
                        timeout_secs: Some(30),
                        operation: AgentOperation::ActivateRelease {
                            project_slug: project.slug.clone(),
                            release_id: prev_rel.to_owned(),
                            systemd_unit: payload.systemd_unit.clone(),
                        },
                    })
                    .await;

                let msg = format!("healthcheck failed ({detail}); rolled back to {prev_rel}");
                let _ = DeploymentRepo::update_progress(
                    &db.writer,
                    &payload.deployment_id,
                    DeploymentProgress {
                        state: "rolled_back",
                        artifact_digest: Some(&artifact_digest),
                        release_path: Some(&release_path),
                        health_result: Some(&detail),
                        error_message: Some(&msg),
                        finished: true,
                    },
                )
                .await;
                record_deploy_audit(
                    db,
                    events,
                    &job.created_by,
                    "deployment.rollback",
                    &payload.deployment_id,
                    "ok",
                    json!({"reason": msg}),
                )
                .await;
                publish_deployment(db, events, &payload.deployment_id).await;
                return Err(JobRunnerError::Agent(RpcError {
                    code: RpcErrorCode::RuntimeError,
                    message: msg,
                }));
            }
            return fail_deploy(
                db,
                events,
                &payload.deployment_id,
                format!("healthcheck failed: {detail}"),
            )
            .await;
        }
    }

    let _ = DeploymentRepo::update_progress(
        &db.writer,
        &payload.deployment_id,
        DeploymentProgress {
            state: "succeeded",
            artifact_digest: Some(&artifact_digest),
            release_path: Some(&release_path),
            health_result: Some(&health_summary),
            finished: true,
            ..Default::default()
        },
    )
    .await;

    let result = json!({
        "deployment_id": payload.deployment_id,
        "release_id": payload.release_id,
        "artifact_digest": artifact_digest,
        "health": health_summary,
    });
    record_deploy_audit(
        db,
        events,
        &job.created_by,
        "deployment.succeeded",
        &payload.deployment_id,
        "ok",
        result.clone(),
    )
    .await;
    publish_deployment(db, events, &payload.deployment_id).await;
    Ok(result)
}

pub async fn execute_rollback(
    db: &DbPools,
    agent: &dyn AgentClient,
    events: &EventBus,
    job: &JobRecord,
) -> Result<serde_json::Value, JobRunnerError> {
    let payload: RollbackJobPayload =
        serde_json::from_value(job.payload_json.clone()).map_err(|err| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!("invalid rollback payload: {err}"),
            })
        })?;

    let project = ProjectRepo::get_by_id_or_slug(&db.reader, &payload.project_id)
        .await?
        .ok_or_else(|| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::NotFound,
                message: format!("project '{}' not found", payload.project_id),
            })
        })?;

    agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: job.id.clone(),
            actor: job.created_by.clone(),
            timeout_secs: Some(30),
            operation: AgentOperation::ActivateRelease {
                project_slug: project.slug.clone(),
                release_id: payload.target_release_id.clone(),
                systemd_unit: payload.systemd_unit.clone(),
            },
        })
        .await?;

    let _ = DeploymentRepo::update_progress(
        &db.writer,
        &payload.deployment_id,
        DeploymentProgress {
            state: "rolled_back",
            health_result: Some("manual rollback"),
            finished: true,
            ..Default::default()
        },
    )
    .await;

    let res = json!({
        "deployment_id": payload.deployment_id,
        "rolled_back_to": payload.target_release_id,
    });
    record_deploy_audit(
        db,
        events,
        &job.created_by,
        "deployment.manual_rollback",
        &payload.deployment_id,
        "ok",
        res.clone(),
    )
    .await;
    publish_deployment(db, events, &payload.deployment_id).await;
    Ok(res)
}

async fn fail_deploy(
    db: &DbPools,
    events: &EventBus,
    deployment_id: &str,
    msg: String,
) -> Result<serde_json::Value, JobRunnerError> {
    let _ = DeploymentRepo::update_progress(
        &db.writer,
        deployment_id,
        DeploymentProgress {
            state: "failed",
            error_message: Some(&msg),
            finished: true,
            ..Default::default()
        },
    )
    .await;
    publish_deployment(db, events, deployment_id).await;
    Err(JobRunnerError::Agent(RpcError {
        code: RpcErrorCode::RuntimeError,
        message: msg,
    }))
}

async fn publish_deployment(db: &DbPools, events: &EventBus, deployment_id: &str) {
    if let Ok(Some(dep)) = DeploymentRepo::get_by_id(&db.reader, deployment_id).await
        && let Ok(val) = serde_json::to_value(&dep)
    {
        events.publish(EVENT_DEPLOYMENT_UPDATED, val);
    }
}

async fn record_deploy_audit(
    db: &DbPools,
    events: &EventBus,
    actor: &str,
    action: &str,
    deployment_id: &str,
    result: &str,
    details_json: serde_json::Value,
) {
    if let Ok(audit) = AuditRepo::record(
        &db.writer,
        NewAuditEntry {
            actor: actor.to_owned(),
            actor_type: "system".to_owned(),
            action: action.to_owned(),
            target_type: Some("deployment".to_owned()),
            target_id: Some(deployment_id.to_owned()),
            result: result.to_owned(),
            request_id: new_id(),
            details_json,
        },
    )
    .await
        && let Ok(val) = serde_json::to_value(&audit)
    {
        events.publish(EVENT_AUDIT_CREATED, val);
    }
}
