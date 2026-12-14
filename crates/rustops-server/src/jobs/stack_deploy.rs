use std::path::Path;
use std::time::Instant;

use chrono::Utc;
use rustops_protocol::{RpcError, RpcErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent_client::AgentClient;
use crate::crypto::SecretsCipher;
use crate::db::{
    AuditRepo, CredentialRepo, DbPools, DeploymentRepo, JobRecord, JobRepo, NewAuditEntry,
    NewDeployment, ProjectRecord, SecretRepo, StackRepo, new_id,
};
use crate::deploy::{
    effective_project_alias, remote_head_sha, resolve_project_environment_from_db,
};
use crate::events::{EVENT_AUDIT_CREATED, EVENT_JOB_UPDATED, EventBus};
use crate::jobs::JobRunnerError;
use crate::jobs::deploy::{DeployJobPayload, execute_deploy_payload};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackDeployJobPayload {
    pub stack_id: String,
    #[serde(default = "default_mode")]
    pub mode: String, // "smart" | "force"
    #[serde(default)]
    pub run_on_host_build: bool,
}

fn default_mode() -> String {
    "smart".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackDeployStepResult {
    pub project_id: String,
    pub slug: String,
    pub name: String,
    pub alias: String,
    pub deploy_order: i32,
    pub status: String, // queued | checking | deploying | skipped | succeeded | failed | aborted
    pub deployment_id: Option<String>,
    pub reason: Option<String>,
    pub duration_ms: Option<u64>,
}

/// Executes a stack deployment strictly sequentially in `(deploy_order ASC, slug ASC)` order
/// to protect constrained VPS RAM/CPU while enforcing fail-fast healthcheck gating.
pub async fn execute_stack_deploy(
    db: &DbPools,
    agent: &dyn AgentClient,
    events: &EventBus,
    cipher: &SecretsCipher,
    staging_root: &Path,
    job: &JobRecord,
    cancel: &CancellationToken,
) -> Result<serde_json::Value, JobRunnerError> {
    let payload: StackDeployJobPayload =
        serde_json::from_value(job.payload_json.clone()).map_err(|err| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!("invalid stack deploy payload: {err}"),
            })
        })?;

    let stack = StackRepo::get_by_id_or_slug(&db.reader, &payload.stack_id)
        .await?
        .ok_or_else(|| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::NotFound,
                message: format!("stack '{}' not found", payload.stack_id),
            })
        })?;

    let members = StackRepo::list_members(&db.reader, &stack.id).await?;
    if members.is_empty() {
        return Err(JobRunnerError::Agent(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("stack '{}' has no member projects to deploy", stack.slug),
        }));
    }

    let smart_mode = payload.mode.trim().eq_ignore_ascii_case("smart");
    let mut steps: Vec<StackDeployStepResult> = members
        .iter()
        .map(|p| StackDeployStepResult {
            project_id: p.id.clone(),
            slug: p.slug.clone(),
            name: p.name.clone(),
            alias: effective_project_alias(p),
            deploy_order: p.deploy_order,
            status: "queued".to_owned(),
            deployment_id: None,
            reason: None,
            duration_ms: None,
        })
        .collect();

    publish_stack_progress(
        db,
        events,
        &job.id,
        &stack.id,
        &stack.slug,
        &payload.mode,
        &steps,
    )
    .await;

    let mut deployed_count = 0usize;
    let mut skipped_count = 0usize;

    for idx in 0..members.len() {
        if cancel.is_cancelled() {
            for rem in &mut steps[idx..] {
                rem.status = "aborted".to_owned();
                rem.reason = Some("Cancelled".to_owned());
            }
            publish_stack_progress(
                db,
                events,
                &job.id,
                &stack.id,
                &stack.slug,
                &payload.mode,
                &steps,
            )
            .await;
            return Err(JobRunnerError::Cancelled);
        }

        let member = &members[idx];
        let step_started = Instant::now();

        if smart_mode {
            steps[idx].status = "checking".to_owned();
            publish_stack_progress(
                db,
                events,
                &job.id,
                &stack.id,
                &stack.slug,
                &payload.mode,
                &steps,
            )
            .await;

            if let Some(skip_reason) = should_skip_smart_member(db, cipher, member).await {
                steps[idx].status = "skipped".to_owned();
                steps[idx].reason = Some(skip_reason);
                steps[idx].duration_ms = Some(step_started.elapsed().as_millis() as u64);
                skipped_count += 1;
                publish_stack_progress(
                    db,
                    events,
                    &job.id,
                    &stack.id,
                    &stack.slug,
                    &payload.mode,
                    &steps,
                )
                .await;
                continue;
            }
        }

        let release_id = format!("rel-{}", Utc::now().format("%Y%m%d%H%M%S%3f"));
        let prev_release_id = DeploymentRepo::latest_succeeded(&db.reader, &member.id)
            .await?
            .map(|d| d.release_id);

        let dep = DeploymentRepo::create(
            &db.writer,
            NewDeployment {
                project_id: member.id.clone(),
                release_id: release_id.clone(),
                commit_sha: None,
                previous_release_id: prev_release_id.clone(),
                created_by: job.created_by.clone(),
            },
        )
        .await?;

        steps[idx].status = "deploying".to_owned();
        steps[idx].deployment_id = Some(dep.id.clone());
        steps[idx].reason = Some(format!("Deploying release {release_id}"));
        publish_stack_progress(
            db,
            events,
            &job.id,
            &stack.id,
            &stack.slug,
            &payload.mode,
            &steps,
        )
        .await;

        let member_payload = DeployJobPayload {
            deployment_id: dep.id.clone(),
            project_id: member.id.clone(),
            release_id,
            previous_release_id: prev_release_id,
            run_on_host_build: payload.run_on_host_build,
            compose_file: member.compose_file.clone(),
            systemd_unit: None,
            healthcheck_kind: None,
            healthcheck_target: None,
            fallback_tcp_healthcheck: true,
            rollback_on_failure: true,
        };

        let member_res = execute_deploy_payload(
            db,
            agent,
            events,
            cipher,
            staging_root,
            &format!("{}:{}", job.id, member.slug),
            &job.created_by,
            member_payload,
            cancel,
        )
        .await;

        let elapsed_ms = step_started.elapsed().as_millis() as u64;
        match member_res {
            Ok(_) => {
                steps[idx].status = "succeeded".to_owned();
                steps[idx].reason = Some("Deployed & healthy".to_owned());
                steps[idx].duration_ms = Some(elapsed_ms);
                deployed_count += 1;
                publish_stack_progress(
                    db,
                    events,
                    &job.id,
                    &stack.id,
                    &stack.slug,
                    &payload.mode,
                    &steps,
                )
                .await;
            }
            Err(JobRunnerError::Cancelled) => {
                steps[idx].status = "aborted".to_owned();
                steps[idx].reason = Some("Cancelled".to_owned());
                steps[idx].duration_ms = Some(elapsed_ms);
                for rem in &mut steps[idx + 1..] {
                    rem.status = "aborted".to_owned();
                    rem.reason = Some("Cancelled".to_owned());
                }
                publish_stack_progress(
                    db,
                    events,
                    &job.id,
                    &stack.id,
                    &stack.slug,
                    &payload.mode,
                    &steps,
                )
                .await;
                record_stack_audit(
                    db,
                    events,
                    &job.created_by,
                    "stack.deploy.cancelled",
                    &stack.id,
                    "cancelled",
                    json!({
                        "stack_slug": stack.slug,
                        "cancelled_member": member.slug,
                        "steps": steps,
                    }),
                )
                .await;
                return Err(JobRunnerError::Cancelled);
            }
            Err(err) => {
                let err_text = err.to_string();
                steps[idx].status = "failed".to_owned();
                steps[idx].reason = Some(err_text.clone());
                steps[idx].duration_ms = Some(elapsed_ms);
                for rem in &mut steps[idx + 1..] {
                    rem.status = "aborted".to_owned();
                    rem.reason = Some(format!(
                        "Halted (fail-fast): upstream member '{}' failed",
                        member.slug
                    ));
                }
                publish_stack_progress(
                    db,
                    events,
                    &job.id,
                    &stack.id,
                    &stack.slug,
                    &payload.mode,
                    &steps,
                )
                .await;
                record_stack_audit(
                    db,
                    events,
                    &job.created_by,
                    "stack.deploy.failed",
                    &stack.id,
                    "failed",
                    json!({
                        "stack_slug": stack.slug,
                        "failed_member": member.slug,
                        "error": err_text,
                        "steps": steps,
                    }),
                )
                .await;
                return Err(JobRunnerError::Agent(RpcError {
                    code: RpcErrorCode::RuntimeError,
                    message: format!(
                        "stack '{}' deploy halted at '{}': {err_text}",
                        stack.slug, member.slug
                    ),
                }));
            }
        }
    }

    let final_result = json!({
        "stack_id": stack.id,
        "stack_slug": stack.slug,
        "mode": payload.mode,
        "deployed": deployed_count,
        "skipped": skipped_count,
        "total": members.len(),
        "steps": steps,
    });

    record_stack_audit(
        db,
        events,
        &job.created_by,
        "stack.deploy.succeeded",
        &stack.id,
        "ok",
        final_result.clone(),
    )
    .await;

    Ok(final_result)
}

async fn should_skip_smart_member(
    db: &DbPools,
    cipher: &SecretsCipher,
    member: &ProjectRecord,
) -> Option<String> {
    // Never skip if there is no previous successful deployment or no recorded env fingerprint.
    let latest_ok = DeploymentRepo::latest_succeeded(&db.reader, &member.id)
        .await
        .ok()??;
    let active_fp = member.active_env_fingerprint.as_deref()?;

    // Compare current resolved env fingerprint against active deployed fingerprint.
    let (_, resolved, _) = resolve_project_environment_from_db(&db.reader, cipher, member)
        .await
        .ok()?;
    if resolved.env_fingerprint != active_fp {
        return None;
    }

    // If project is Git-backed, verify remote branch HEAD matches the deployed commit SHA.
    let Some(repo_url) = member
        .repository_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        // Non-Git local directory project: cannot reliably hash working_dir remotely, so rebuild.
        return None;
    };
    let latest_sha = latest_ok
        .commit_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let branch = member
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("main");

    let git_auth: Option<(String, String)> = match member.credential_id.as_deref() {
        Some(cid) => CredentialRepo::decrypt_git_auth(&db.reader, cipher, cid)
            .await
            .ok()
            .flatten(),
        None => SecretRepo::decrypt_all_for_project(&db.reader, cipher, &member.id)
            .await
            .ok()
            .and_then(|secrets| {
                secrets
                    .into_iter()
                    .find(|(k, _)| k == "GIT_TOKEN")
                    .map(|(_, v)| ("x-access-token".to_owned(), v))
            }),
    };
    let auth_ref = git_auth.as_ref().map(|(u, t)| (u.as_str(), t.as_str()));
    let remote_sha = remote_head_sha(repo_url, branch, auth_ref).await.ok()??;

    if remote_sha == latest_sha {
        Some(format!("Up-to-date ({latest_sha}, env unchanged)"))
    } else {
        None
    }
}

async fn publish_stack_progress(
    db: &DbPools,
    events: &EventBus,
    job_id: &str,
    stack_id: &str,
    stack_slug: &str,
    mode: &str,
    steps: &[StackDeployStepResult],
) {
    let snapshot = json!({
        "stack_id": stack_id,
        "stack_slug": stack_slug,
        "mode": mode,
        "total": steps.len(),
        "steps": steps,
    });
    let _ = JobRepo::update_progress_result(&db.writer, job_id, snapshot).await;
    if let Ok(Some(updated)) = JobRepo::get_by_id(&db.reader, job_id).await {
        events.publish(
            EVENT_JOB_UPDATED,
            serde_json::to_value(updated).unwrap_or_default(),
        );
    }
}

async fn record_stack_audit(
    db: &DbPools,
    events: &EventBus,
    actor: &str,
    action: &str,
    target_id: &str,
    result: &str,
    details: serde_json::Value,
) {
    if let Ok(rec) = AuditRepo::record(
        &db.writer,
        NewAuditEntry {
            actor: actor.to_owned(),
            actor_type: "job".to_owned(),
            action: action.to_owned(),
            target_type: Some("stack".to_owned()),
            target_id: Some(target_id.to_owned()),
            result: result.to_owned(),
            request_id: new_id(),
            details_json: details,
        },
    )
    .await
    {
        events.publish(
            EVENT_AUDIT_CREATED,
            serde_json::to_value(rec).unwrap_or_default(),
        );
    }
}
