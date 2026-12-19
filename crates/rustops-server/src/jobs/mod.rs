pub mod cron;
pub mod db_migrate;
pub mod deploy;
pub mod discovery_scan;
pub mod stack_deploy;
pub mod system_check;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use rustops_protocol::{AgentOperation, JobState, PROTOCOL_VERSION, RpcError, RpcRequestEnvelope};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::agent_client::AgentClient;
use crate::crypto::SecretsCipher;
use crate::db::{
    AuditRecord, AuditRepo, DbError, DbPools, DeploymentRepo, JobRecord, JobRepo, NewAuditEntry,
    NewJob, ReconcileOutcome, new_id,
};
use crate::events::{EVENT_AUDIT_CREATED, EVENT_DEPLOYMENT_UPDATED, EVENT_JOB_UPDATED, EventBus};

pub const LEASE_TTL_SECS: u64 = 30;
pub const HEARTBEAT_INTERVAL_SECS: u64 = 10;
pub const POLL_INTERVAL_MS: u64 = 500;

const RECONCILE_FAIL_MSG: &str =
    "Server restarted while job was in progress; requires manual inspection";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub requeued: usize,
    pub failed: usize,
}

#[derive(Debug, Error)]
pub enum JobRunnerError {
    #[error("database error: {0}")]
    Db(#[from] DbError),
    #[error("agent error: {0}")]
    Agent(#[from] RpcError),
    #[error("job cancelled")]
    Cancelled,
    #[error("unsupported job kind: {0}")]
    UnsupportedKind(String),
}

#[derive(Clone)]
pub struct JobRunner {
    db: DbPools,
    agent: Arc<dyn AgentClient>,
    events: EventBus,
    cipher: SecretsCipher,
    staging_root: PathBuf,
    lease_owner: String,
    notify: Arc<Notify>,
    active_tokens: Arc<Mutex<HashMap<String, CancellationToken>>>,
}

impl JobRunner {
    pub fn new(db: DbPools, agent: Arc<dyn AgentClient>, events: EventBus) -> Self {
        Self {
            db,
            agent,
            events,
            cipher: SecretsCipher::ephemeral(),
            staging_root: PathBuf::from("/var/lib/rustops/staging"),
            lease_owner: format!("server-{}", Uuid::now_v7()),
            notify: Arc::new(Notify::new()),
            active_tokens: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_cipher(mut self, cipher: SecretsCipher) -> Self {
        self.cipher = cipher;
        self
    }

    pub fn with_staging_root(mut self, staging_root: impl Into<PathBuf>) -> Self {
        self.staging_root = staging_root.into();
        self
    }

    pub fn with_lease_owner(mut self, lease_owner: impl Into<String>) -> Self {
        self.lease_owner = lease_owner.into();
        self
    }

    pub fn lease_owner(&self) -> &str {
        &self.lease_owner
    }

    pub fn staging_root(&self) -> &std::path::Path {
        &self.staging_root
    }

    pub fn wake(&self) {
        self.notify.notify_one();
    }

    pub async fn enqueue_and_wake(&self, new_job: NewJob) -> Result<JobRecord, JobRunnerError> {
        let job = JobRepo::enqueue(&self.db.writer, new_job).await?;
        if job.state == JobState::Queued {
            self.publish_job_updated(&job);
            self.wake();
        }
        Ok(job)
    }

    pub async fn reconcile_on_startup(&self) -> Result<ReconcileReport, JobRunnerError> {
        let orphans =
            JobRepo::find_orphaned_active(&self.db.reader, Utc::now(), &self.lease_owner).await?;
        let mut report = ReconcileReport {
            requeued: 0,
            failed: 0,
        };

        for job in orphans {
            if !JobRepo::mark_reconciling(&self.db.writer, &job.id).await? {
                continue;
            }

            let mut reconciling_view = job.clone();
            reconciling_view.state = JobState::Reconciling;
            self.publish_job_updated(&reconciling_view);

            let is_requeueable = matches!(job.kind.as_str(), "system.check" | "discovery.scan")
                && job.attempts < job.max_attempts;
            let (outcome, outcome_label) = if is_requeueable {
                (ReconcileOutcome::Queued, "requeued")
            } else {
                (
                    ReconcileOutcome::Failed {
                        error_message: RECONCILE_FAIL_MSG.to_owned(),
                    },
                    "failed",
                )
            };

            let audit = AuditRepo::record(
                &self.db.writer,
                NewAuditEntry {
                    actor: "system".to_owned(),
                    actor_type: "system".to_owned(),
                    action: "job.reconcile".to_owned(),
                    target_type: Some("job".to_owned()),
                    target_id: Some(job.id.clone()),
                    result: outcome_label.to_owned(),
                    request_id: new_id(),
                    details_json: serde_json::json!({
                        "kind": job.kind,
                        "previous_state": job.state,
                        "previous_lease_owner": job.lease_owner,
                        "attempts": job.attempts,
                        "max_attempts": job.max_attempts,
                        "outcome": outcome_label,
                    }),
                },
            )
            .await?;
            self.publish_audit_created(&audit);

            if JobRepo::transition_reconcile(&self.db.writer, &job.id, outcome).await? {
                if is_requeueable {
                    report.requeued += 1;
                } else {
                    report.failed += 1;
                }
                if let Some(updated) = JobRepo::get_by_id(&self.db.reader, &job.id).await? {
                    self.publish_job_updated(&updated);
                }
            }
        }

        if report.requeued > 0 {
            self.wake();
        }

        let cleaned_staging = cleanup_orphaned_staging_dirs(&self.staging_root);
        if cleaned_staging > 0 {
            tracing::info!(
                removed = cleaned_staging,
                staging_root = %self.staging_root.display(),
                "cleaned up orphaned deploy staging directories on startup"
            );
        }

        Ok(report)
    }

    pub async fn cancel_job(&self, job_id: &str) -> Result<bool, JobRunnerError> {
        let token = {
            let guard = self
                .active_tokens
                .lock()
                .expect("active_tokens mutex poisoned");
            guard.get(job_id).cloned()
        };
        let was_active_local = token.is_some();
        let existing = JobRepo::get_by_id(&self.db.reader, job_id).await?;
        let cancelled = JobRepo::cancel(&self.db.writer, job_id).await?;

        if let Some(tok) = token {
            tok.cancel();
        }

        // Best-effort abort any in-flight privileged agent operation (e.g. docker compose build)
        // asynchronously so cancelling never blocks on a slow/unresponsive agent socket.
        if was_active_local
            || existing
                .as_ref()
                .is_some_and(|j| matches!(j.state, JobState::Leased | JobState::Running))
        {
            let agent = Arc::clone(&self.agent);
            let op_id = job_id.to_owned();
            tokio::spawn(async move {
                let _ = tokio::time::timeout(
                    Duration::from_secs(3),
                    agent.call(RpcRequestEnvelope {
                        version: PROTOCOL_VERSION,
                        request_id: format!("cancel-{op_id}"),
                        actor: "system".to_owned(),
                        timeout_secs: Some(3),
                        operation: AgentOperation::CancelOperation { op_id },
                    }),
                )
                .await;
            });
        }

        // Keep linked deployment row in sync when a deploy job is cancelled from /jobs or /deployments.
        if let Some(job) = existing.as_ref()
            && job.kind == "project.deploy"
            && let Some(dep_id) = job
                .payload_json
                .get("deployment_id")
                .and_then(|v| v.as_str())
            && DeploymentRepo::cancel(&self.db.writer, dep_id, "Cancelled by operator", None)
                .await?
            && let Some(dep) = DeploymentRepo::get_by_id(&self.db.reader, dep_id).await?
            && let Ok(val) = serde_json::to_value(&dep)
        {
            self.events.publish(EVENT_DEPLOYMENT_UPDATED, val);
        }

        if cancelled && let Some(updated) = JobRepo::get_by_id(&self.db.reader, job_id).await? {
            self.publish_job_updated(&updated);
        }
        Ok(cancelled)
    }

    pub fn spawn(self, shutdown: CancellationToken) -> JoinHandle<()> {
        tokio::spawn(async move {
            self.run_loop(shutdown).await;
        })
    }

    async fn run_loop(self, shutdown: CancellationToken) {
        loop {
            if shutdown.is_cancelled() {
                break;
            }

            let mut claimed_any = false;
            while !shutdown.is_cancelled() {
                match JobRepo::claim_next(&self.db.writer, &self.lease_owner, LEASE_TTL_SECS).await
                {
                    Ok(Some(job)) => {
                        claimed_any = true;
                        self.publish_job_updated(&job);
                        self.execute_claimed_job(job, &shutdown).await;
                    }
                    Ok(None) => break,
                    Err(err) => {
                        tracing::error!(error = %err, "failed to claim next job");
                        break;
                    }
                }
            }

            if shutdown.is_cancelled() {
                break;
            }

            if claimed_any {
                continue;
            }

            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = self.notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)) => {}
            }
        }
    }

    async fn execute_claimed_job(&self, job: JobRecord, shutdown: &CancellationToken) {
        let job_token = CancellationToken::new();
        {
            let mut guard = self
                .active_tokens
                .lock()
                .expect("active_tokens mutex poisoned");
            guard.insert(job.id.clone(), job_token.clone());
        }

        let running_job = match JobRepo::mark_running(
            &self.db.writer,
            &job.id,
            &self.lease_owner,
            LEASE_TTL_SECS,
        )
        .await
        {
            Ok(true) => {
                let mut updated = job.clone();
                updated.state = JobState::Running;
                let fetched = JobRepo::get_by_id(&self.db.reader, &job.id)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or(updated);
                self.publish_job_updated(&fetched);
                fetched
            }
            Ok(false) => {
                self.remove_active_token(&job.id);
                return;
            }
            Err(err) => {
                tracing::error!(job_id = %job.id, error = %err, "failed to mark job running");
                self.remove_active_token(&job.id);
                let _ = JobRepo::fail(&self.db.writer, &job.id, &err.to_string()).await;
                return;
            }
        };

        let hb_stop = CancellationToken::new();
        let hb_handle = self.spawn_heartbeat(&job.id, hb_stop.clone());

        let outcome = tokio::select! {
            biased;
            _ = shutdown.cancelled() => None,
            res = self.dispatch_job(&running_job, &job_token) => Some(res),
        };

        hb_stop.cancel();
        let _ = hb_handle.await;
        self.remove_active_token(&job.id);

        let Some(res) = outcome else {
            tracing::info!(job_id = %job.id, "server shutting down while job running; leaving for startup reconciliation");
            return;
        };

        match res {
            Ok(result_json) => {
                match JobRepo::complete(&self.db.writer, &job.id, result_json).await {
                    Ok(true) => {
                        if let Ok(Some(updated)) =
                            JobRepo::get_by_id(&self.db.reader, &job.id).await
                        {
                            self.publish_job_updated(&updated);
                        }
                    }
                    Ok(false) => {}
                    Err(err) => {
                        tracing::error!(job_id = %job.id, error = %err, "failed to record job completion");
                    }
                }
            }
            Err(JobRunnerError::Cancelled) => {
                match JobRepo::cancel(&self.db.writer, &job.id).await {
                    Ok(true) => {
                        if let Ok(Some(updated)) =
                            JobRepo::get_by_id(&self.db.reader, &job.id).await
                        {
                            self.publish_job_updated(&updated);
                        }
                    }
                    Ok(false) => {}
                    Err(err) => {
                        tracing::error!(job_id = %job.id, error = %err, "failed to record job cancellation");
                    }
                }
            }
            Err(err) => {
                let err_msg = err.to_string();
                match JobRepo::fail(&self.db.writer, &job.id, &err_msg).await {
                    Ok(true) => {
                        if let Ok(Some(updated)) =
                            JobRepo::get_by_id(&self.db.reader, &job.id).await
                        {
                            self.publish_job_updated(&updated);
                        }
                    }
                    Ok(false) => {}
                    Err(db_err) => {
                        tracing::error!(job_id = %job.id, error = %db_err, "failed to record job failure");
                    }
                }
            }
        }
    }

    async fn dispatch_job(
        &self,
        job: &JobRecord,
        cancel: &CancellationToken,
    ) -> Result<serde_json::Value, JobRunnerError> {
        if cancel.is_cancelled() {
            return Err(JobRunnerError::Cancelled);
        }

        match job.kind.as_str() {
            "system.check" => {
                system_check::execute(&self.db, self.agent.as_ref(), &self.events, job, cancel)
                    .await
            }
            "discovery.scan" => {
                discovery_scan::execute(&self.db, self.agent.as_ref(), &self.events, job, cancel)
                    .await
            }
            "project.deploy" => {
                deploy::execute_deploy(
                    &self.db,
                    self.agent.as_ref(),
                    &self.events,
                    &self.cipher,
                    &self.staging_root,
                    job,
                    cancel,
                )
                .await
            }
            "project.rollback" => {
                deploy::execute_rollback(
                    &self.db,
                    self.agent.as_ref(),
                    &self.events,
                    &self.cipher,
                    job,
                )
                .await
            }
            "stack.deploy" => {
                stack_deploy::execute_stack_deploy(
                    &self.db,
                    self.agent.as_ref(),
                    &self.events,
                    &self.cipher,
                    &self.staging_root,
                    job,
                    cancel,
                )
                .await
            }
            "database.migrate" => {
                db_migrate::execute_database_migrate(
                    &self.db,
                    self.agent.as_ref(),
                    &self.events,
                    &self.cipher,
                    self,
                    job,
                    cancel,
                )
                .await
            }
            "cron.execute" => {
                cron::execute_cron_job(
                    &self.db,
                    self.agent.as_ref(),
                    &self.events,
                    &self.cipher,
                    job,
                    cancel,
                )
                .await
            }
            other => Err(JobRunnerError::UnsupportedKind(other.to_owned())),
        }
    }

    fn spawn_heartbeat(&self, job_id: &str, stop: CancellationToken) -> JoinHandle<()> {
        let db = self.db.clone();
        let job_id = job_id.to_owned();
        let lease_owner = self.lease_owner.clone();

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(HEARTBEAT_INTERVAL_SECS));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;

            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = interval.tick() => {
                        match JobRepo::heartbeat(&db.writer, &job_id, &lease_owner, LEASE_TTL_SECS).await {
                            Ok(true) => {}
                            Ok(false) => break,
                            Err(err) => {
                                tracing::warn!(job_id = %job_id, error = %err, "job heartbeat update failed");
                            }
                        }
                    }
                }
            }
        })
    }

    fn remove_active_token(&self, job_id: &str) {
        let mut guard = self
            .active_tokens
            .lock()
            .expect("active_tokens mutex poisoned");
        guard.remove(job_id);
    }

    fn publish_job_updated(&self, job: &JobRecord) {
        if let Ok(payload) = serde_json::to_value(job) {
            self.events.publish(EVENT_JOB_UPDATED, payload);
        }
    }

    fn publish_audit_created(&self, audit: &AuditRecord) {
        if let Ok(payload) = serde_json::to_value(audit) {
            self.events.publish(EVENT_AUDIT_CREATED, payload);
        }
    }
}

/// Returns true only for RustOps-generated release staging directories (`rel-<8..20 lower-hex>`),
/// preventing accidental deletion of manual project `working_dir` folders under `staging_root`.
fn is_rustops_staging_release_dir(name: &str) -> bool {
    let Some(suffix) = name.strip_prefix("rel-") else {
        return false;
    };
    (8..=20).contains(&suffix.len())
        && suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Removes leftover `<staging_root>/<project_slug>/<release_id>` directories left behind by
/// crashed/interrupted deploys. Strictly skips `<staging_root>/uploads` (used for backup imports),
/// non-`rel-*` directories (e.g. manual `working_dir` trees), symlinks, and recently modified
/// directories (< 10 minutes old).
pub fn cleanup_orphaned_staging_dirs(staging_root: &std::path::Path) -> usize {
    if !staging_root.is_dir() {
        return 0;
    }
    let min_age = Duration::from_secs(10 * 60);
    let now = std::time::SystemTime::now();
    let mut removed = 0usize;

    let Ok(project_entries) = std::fs::read_dir(staging_root) else {
        return 0;
    };
    for proj_entry in project_entries.flatten() {
        let name = proj_entry.file_name();
        if name == "uploads" {
            continue;
        }
        let proj_path = proj_entry.path();
        let Ok(proj_meta) = std::fs::symlink_metadata(&proj_path) else {
            continue;
        };
        if proj_meta.file_type().is_symlink() || !proj_meta.is_dir() {
            continue;
        }
        let Ok(rel_entries) = std::fs::read_dir(&proj_path) else {
            continue;
        };
        for rel_entry in rel_entries.flatten() {
            let rel_name = rel_entry.file_name();
            if !is_rustops_staging_release_dir(&rel_name.to_string_lossy()) {
                continue;
            }
            let rel_path = rel_entry.path();
            let Ok(rel_meta) = std::fs::symlink_metadata(&rel_path) else {
                continue;
            };
            if rel_meta.file_type().is_symlink() || !rel_meta.is_dir() {
                continue;
            }
            let is_stale = rel_meta
                .modified()
                .ok()
                .and_then(|mtime| now.duration_since(mtime).ok())
                .is_some_and(|age| age >= min_age);
            if is_stale && std::fs::remove_dir_all(&rel_path).is_ok() {
                removed += 1;
            }
        }
        // Remove empty project staging directory if all stale releases are gone.
        if std::fs::read_dir(&proj_path).is_ok_and(|mut it| it.next().is_none()) {
            let _ = std::fs::remove_dir(&proj_path);
        }
    }
    removed
}

#[cfg(test)]
mod staging_cleanup_tests {
    use super::*;

    #[test]
    fn cleanup_orphaned_staging_skips_uploads_and_recent_dirs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();

        let uploads = root.join("uploads").join("import-1");
        let stale_rel = root.join("demo").join("rel-0123456789ab");
        let manual_src = root.join("demo").join("src");
        let fresh_rel = root.join("demo").join("rel-fedcba987654");
        std::fs::create_dir_all(&uploads).unwrap();
        std::fs::create_dir_all(&stale_rel).unwrap();
        std::fs::create_dir_all(&manual_src).unwrap();
        std::fs::create_dir_all(&fresh_rel).unwrap();

        let old_time = std::time::SystemTime::now() - Duration::from_secs(3600);
        for d in [&stale_rel, &manual_src, &uploads] {
            if let Ok(f) = std::fs::File::open(d) {
                let _ = f.set_modified(old_time);
            }
        }

        let removed = cleanup_orphaned_staging_dirs(root);
        assert_eq!(removed, 1);
        assert!(
            !stale_rel.exists(),
            "stale orphaned release staging dir must be removed"
        );
        assert!(
            manual_src.is_dir(),
            "non-release manual directory under staging_root must never be deleted"
        );
        assert!(fresh_rel.is_dir(), "fresh staging dir must be preserved");
        assert!(uploads.is_dir(), "uploads directory must never be touched");
    }
}
