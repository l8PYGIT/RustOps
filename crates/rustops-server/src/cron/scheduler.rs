use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::json;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::cron::CronExpr;
use crate::db::{CronRepo, DbPools, NewJob};
use crate::jobs::JobRunner;

const TICK_INTERVAL_SECS: u64 = 15;

#[derive(Clone)]
pub struct CronScheduler {
    db: DbPools,
    jobs: JobRunner,
}

impl CronScheduler {
    pub fn new(db: DbPools, jobs: JobRunner) -> Self {
        Self { db, jobs }
    }

    pub fn spawn(self, shutdown: CancellationToken) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(TICK_INTERVAL_SECS));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => {
                        tracing::info!("cron scheduler shutting down");
                        break;
                    }
                    _ = interval.tick() => {
                        if let Err(err) = self.tick_once(Utc::now()).await {
                            tracing::error!(error = %err, "cron scheduler tick failed");
                        }
                    }
                }
            }
        })
    }

    /// Evaluates all enabled cron jobs due at or before `now` and enqueues `cron.execute` jobs.
    /// Returns the number of jobs dispatched during this tick.
    pub async fn tick_once(&self, now: DateTime<Utc>) -> Result<usize, String> {
        let due = CronRepo::find_due(&self.db.reader, now)
            .await
            .map_err(|e| e.to_string())?;
        let mut dispatched = 0;

        for cron_job in due {
            let next_run = CronExpr::parse(&cron_job.schedule)
                .ok()
                .and_then(|expr| expr.next_after(now));

            // Always advance next_run_at first so a broken job cannot spin-loop every 15s.
            CronRepo::advance_next_run(&self.db.writer, &cron_job.id, next_run)
                .await
                .map_err(|e| e.to_string())?;

            if cron_job.prevent_overlap
                && CronRepo::has_active_run(&self.db.reader, &cron_job.id)
                    .await
                    .unwrap_or(false)
            {
                let msg = "Skipped scheduled run because previous execution is still active";
                let _ = CronRepo::create_run(
                    &self.db.writer,
                    &cron_job.id,
                    None,
                    "scheduled",
                    "skipped",
                    None,
                    Some(msg),
                    true,
                )
                .await;
                let _ = CronRepo::record_run_status(
                    &self.db.writer,
                    &cron_job.id,
                    "skipped",
                    None,
                    Some(msg),
                    now,
                )
                .await;
                continue;
            }

            let minute_bucket = now.timestamp() / 60;
            let idem_key = format!("cron:{}:{minute_bucket}", cron_job.id);
            let run = CronRepo::create_run(
                &self.db.writer,
                &cron_job.id,
                None,
                "scheduled",
                "queued",
                None,
                None,
                false,
            )
            .await
            .map_err(|e| e.to_string())?;

            let payload = json!({
                "cron_job_id": cron_job.id,
                "cron_run_id": run.id,
                "trigger_kind": "scheduled",
            });

            match self
                .jobs
                .enqueue_and_wake(NewJob {
                    kind: "cron.execute".to_owned(),
                    target_type: Some("cron_job".to_owned()),
                    target_id: Some(cron_job.id.clone()),
                    payload_json: payload,
                    created_by: "cron-scheduler".to_owned(),
                    idempotency_key: Some(idem_key),
                    max_attempts: 1,
                })
                .await
            {
                Ok(job) => {
                    let _ = CronRepo::record_run_status(
                        &self.db.writer,
                        &cron_job.id,
                        "running",
                        Some(&job.id),
                        None,
                        now,
                    )
                    .await;
                    dispatched += 1;
                }
                Err(err) => {
                    let err_msg = format!("failed enqueueing cron job: {err}");
                    let _ = CronRepo::update_run(
                        &self.db.writer,
                        &run.id,
                        "failed",
                        None,
                        Some(&err_msg),
                        true,
                    )
                    .await;
                    let _ = CronRepo::record_run_status(
                        &self.db.writer,
                        &cron_job.id,
                        "failed",
                        None,
                        Some(&err_msg),
                        now,
                    )
                    .await;
                }
            }
        }

        Ok(dispatched)
    }
}
