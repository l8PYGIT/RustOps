use std::str::FromStr;

use chrono::{DateTime, TimeDelta, Utc};
use rustops_protocol::JobState;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};

use super::{DbError, format_utc, new_id, now_rfc3339};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: String,
    pub kind: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub state: JobState,
    pub idempotency_key: Option<String>,
    pub payload_json: serde_json::Value,
    pub result_json: Option<serde_json::Value>,
    pub error_message: Option<String>,
    pub lease_owner: Option<String>,
    pub lease_expires_at: Option<String>,
    pub heartbeat_at: Option<String>,
    pub attempts: i64,
    pub max_attempts: i64,
    pub created_by: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewJob {
    pub kind: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub idempotency_key: Option<String>,
    pub payload_json: serde_json::Value,
    pub max_attempts: i64,
    pub created_by: String,
}

impl NewJob {
    pub fn new(kind: impl Into<String>, created_by: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            target_type: None,
            target_id: None,
            idempotency_key: None,
            payload_json: serde_json::Value::Object(Default::default()),
            max_attempts: 3,
            created_by: created_by.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReconcileOutcome {
    Queued,
    Failed {
        error_message: String,
    },
    Succeeded {
        result_json: Option<serde_json::Value>,
    },
}

#[derive(Debug, FromRow)]
struct JobRow {
    id: String,
    kind: String,
    target_type: Option<String>,
    target_id: Option<String>,
    state: String,
    idempotency_key: Option<String>,
    payload_json: String,
    result_json: Option<String>,
    error_message: Option<String>,
    lease_owner: Option<String>,
    lease_expires_at: Option<String>,
    heartbeat_at: Option<String>,
    attempts: i64,
    max_attempts: i64,
    created_by: String,
    created_at: String,
    started_at: Option<String>,
    finished_at: Option<String>,
}

impl TryFrom<JobRow> for JobRecord {
    type Error = DbError;

    fn try_from(row: JobRow) -> Result<Self, Self::Error> {
        let state = JobState::from_str(&row.state)
            .map_err(|_| DbError::InvalidDomainValue(format!("job.state={}", row.state)))?;
        let payload_json: serde_json::Value = serde_json::from_str(&row.payload_json)?;
        let result_json = row
            .result_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?;

        Ok(Self {
            id: row.id,
            kind: row.kind,
            target_type: row.target_type,
            target_id: row.target_id,
            state,
            idempotency_key: row.idempotency_key,
            payload_json,
            result_json,
            error_message: row.error_message,
            lease_owner: row.lease_owner,
            lease_expires_at: row.lease_expires_at,
            heartbeat_at: row.heartbeat_at,
            attempts: row.attempts,
            max_attempts: row.max_attempts,
            created_by: row.created_by,
            created_at: row.created_at,
            started_at: row.started_at,
            finished_at: row.finished_at,
        })
    }
}

const JOB_COLUMNS: &str = "id, kind, target_type, target_id, state, idempotency_key, \
    payload_json, result_json, error_message, lease_owner, lease_expires_at, heartbeat_at, \
    attempts, max_attempts, created_by, created_at, started_at, finished_at";

pub struct JobRepo;

impl JobRepo {
    pub async fn enqueue(pool: &SqlitePool, new_job: NewJob) -> Result<JobRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        let payload_str = serde_json::to_string(&new_job.payload_json)?;
        let state = JobState::Queued.as_str();

        let insert_sql = format!(
            "INSERT INTO jobs (
                id, kind, target_type, target_id, state, idempotency_key,
                payload_json, result_json, error_message, lease_owner, lease_expires_at,
                heartbeat_at, attempts, max_attempts, created_by, created_at, started_at, finished_at
             )
             VALUES (?, ?, ?, ?, ?, ?, ?, NULL, NULL, NULL, NULL, NULL, 0, ?, ?, ?, NULL, NULL)
             ON CONFLICT(idempotency_key) DO NOTHING
             RETURNING {JOB_COLUMNS}"
        );

        let inserted = sqlx::query_as::<_, JobRow>(&insert_sql)
            .bind(&id)
            .bind(&new_job.kind)
            .bind(&new_job.target_type)
            .bind(&new_job.target_id)
            .bind(state)
            .bind(&new_job.idempotency_key)
            .bind(&payload_str)
            .bind(new_job.max_attempts)
            .bind(&new_job.created_by)
            .bind(&now)
            .fetch_optional(pool)
            .await?;

        if let Some(row) = inserted {
            return JobRecord::try_from(row);
        }

        let key = new_job.idempotency_key.as_deref().ok_or_else(|| {
            DbError::InvalidDomainValue("insert conflict without idempotency_key".to_owned())
        })?;
        let select_sql = format!("SELECT {JOB_COLUMNS} FROM jobs WHERE idempotency_key = ?");
        let existing = sqlx::query_as::<_, JobRow>(&select_sql)
            .bind(key)
            .fetch_one(pool)
            .await?;
        JobRecord::try_from(existing)
    }

    pub async fn get_by_id(pool: &SqlitePool, id: &str) -> Result<Option<JobRecord>, DbError> {
        let sql = format!("SELECT {JOB_COLUMNS} FROM jobs WHERE id = ?");
        let row = sqlx::query_as::<_, JobRow>(&sql)
            .bind(id)
            .fetch_optional(pool)
            .await?;
        row.map(JobRecord::try_from).transpose()
    }

    pub async fn update_progress_result(
        pool: &SqlitePool,
        id: &str,
        result_json: serde_json::Value,
    ) -> Result<(), DbError> {
        let result_str = serde_json::to_string(&result_json)?;
        sqlx::query("UPDATE jobs SET result_json = ?2 WHERE id = ?1")
            .bind(id)
            .bind(&result_str)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn latest_for_target(
        pool: &SqlitePool,
        kind: &str,
        target_id: &str,
    ) -> Result<Option<JobRecord>, DbError> {
        let sql = format!(
            "SELECT {JOB_COLUMNS} FROM jobs WHERE kind = ?1 AND target_id = ?2 ORDER BY created_at DESC LIMIT 1"
        );
        let row = sqlx::query_as::<_, JobRow>(&sql)
            .bind(kind)
            .bind(target_id)
            .fetch_optional(pool)
            .await?;
        row.map(JobRecord::try_from).transpose()
    }

    pub async fn list(
        pool: &SqlitePool,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<JobRecord>, DbError> {
        let limit = limit.clamp(1, 500);
        let offset = offset.max(0);
        let sql = format!(
            "SELECT {JOB_COLUMNS} FROM jobs
             ORDER BY created_at DESC, id DESC
             LIMIT ? OFFSET ?"
        );
        let rows = sqlx::query_as::<_, JobRow>(&sql)
            .bind(limit)
            .bind(offset)
            .fetch_all(pool)
            .await?;
        rows.into_iter().map(JobRecord::try_from).collect()
    }

    pub async fn list_with_total(
        pool: &SqlitePool,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<JobRecord>, i64), DbError> {
        let items = Self::list(pool, limit, offset).await?;
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs")
            .fetch_one(pool)
            .await?;
        Ok((items, total))
    }

    pub async fn claim_next(
        pool: &SqlitePool,
        lease_owner: &str,
        lease_secs: u64,
    ) -> Result<Option<JobRecord>, DbError> {
        let now = Utc::now();
        let now_str = format_utc(now);
        let lease_delta = TimeDelta::seconds(i64::try_from(lease_secs).unwrap_or(30).max(1));
        let lease_expires_str = format_utc(now + lease_delta);

        let sql = format!(
            "UPDATE jobs
             SET state = 'leased',
                 lease_owner = ?,
                 lease_expires_at = ?,
                 heartbeat_at = ?,
                 started_at = COALESCE(started_at, ?),
                 attempts = attempts + 1
             WHERE id = (
                 SELECT id FROM jobs
                 WHERE state = 'queued'
                 ORDER BY created_at ASC, id ASC
                 LIMIT 1
             )
               AND state = 'queued'
             RETURNING {JOB_COLUMNS}"
        );

        let row = sqlx::query_as::<_, JobRow>(&sql)
            .bind(lease_owner)
            .bind(&lease_expires_str)
            .bind(&now_str)
            .bind(&now_str)
            .fetch_optional(pool)
            .await?;

        row.map(JobRecord::try_from).transpose()
    }

    pub async fn mark_running(
        pool: &SqlitePool,
        job_id: &str,
        lease_owner: &str,
        lease_secs: u64,
    ) -> Result<bool, DbError> {
        let now = Utc::now();
        let now_str = format_utc(now);
        let lease_delta = TimeDelta::seconds(i64::try_from(lease_secs).unwrap_or(30).max(1));
        let lease_expires_str = format_utc(now + lease_delta);

        let res = sqlx::query(
            "UPDATE jobs
             SET state = 'running',
                 lease_expires_at = ?,
                 heartbeat_at = ?,
                 started_at = COALESCE(started_at, ?)
             WHERE id = ? AND state = 'leased' AND lease_owner = ?",
        )
        .bind(&lease_expires_str)
        .bind(&now_str)
        .bind(&now_str)
        .bind(job_id)
        .bind(lease_owner)
        .execute(pool)
        .await?;

        Ok(res.rows_affected() > 0)
    }

    pub async fn heartbeat(
        pool: &SqlitePool,
        job_id: &str,
        lease_owner: &str,
        lease_secs: u64,
    ) -> Result<bool, DbError> {
        let now = Utc::now();
        let now_str = format_utc(now);
        let lease_delta = TimeDelta::seconds(i64::try_from(lease_secs).unwrap_or(30).max(1));
        let lease_expires_str = format_utc(now + lease_delta);

        let res = sqlx::query(
            "UPDATE jobs
             SET lease_expires_at = ?,
                 heartbeat_at = ?
             WHERE id = ?
               AND state IN ('leased', 'running')
               AND lease_owner = ?",
        )
        .bind(&lease_expires_str)
        .bind(&now_str)
        .bind(job_id)
        .bind(lease_owner)
        .execute(pool)
        .await?;

        Ok(res.rows_affected() > 0)
    }

    pub async fn complete(
        pool: &SqlitePool,
        job_id: &str,
        result_json: serde_json::Value,
    ) -> Result<bool, DbError> {
        let now_str = now_rfc3339();
        let result_str = serde_json::to_string(&result_json)?;

        let res = sqlx::query(
            "UPDATE jobs
             SET state = 'succeeded',
                 result_json = ?,
                 finished_at = ?,
                 lease_owner = NULL,
                 lease_expires_at = NULL
             WHERE id = ? AND state IN ('leased', 'running')",
        )
        .bind(&result_str)
        .bind(&now_str)
        .bind(job_id)
        .execute(pool)
        .await?;

        Ok(res.rows_affected() > 0)
    }

    pub async fn fail(
        pool: &SqlitePool,
        job_id: &str,
        error_message: &str,
    ) -> Result<bool, DbError> {
        let now_str = now_rfc3339();

        let res = sqlx::query(
            "UPDATE jobs
             SET state = 'failed',
                 error_message = ?,
                 finished_at = ?,
                 lease_owner = NULL,
                 lease_expires_at = NULL
             WHERE id = ? AND state IN ('leased', 'running')",
        )
        .bind(error_message)
        .bind(&now_str)
        .bind(job_id)
        .execute(pool)
        .await?;

        Ok(res.rows_affected() > 0)
    }

    pub async fn cancel(pool: &SqlitePool, job_id: &str) -> Result<bool, DbError> {
        let now_str = now_rfc3339();

        let res = sqlx::query(
            "UPDATE jobs
             SET state = 'cancelled',
                 finished_at = ?,
                 lease_owner = NULL,
                 lease_expires_at = NULL
             WHERE id = ? AND state IN ('queued', 'leased', 'running')",
        )
        .bind(&now_str)
        .bind(job_id)
        .execute(pool)
        .await?;

        Ok(res.rows_affected() > 0)
    }

    pub async fn find_active_for_deployment(
        pool: &SqlitePool,
        deployment_id: &str,
    ) -> Result<Option<JobRecord>, DbError> {
        let direct_sql = format!(
            "SELECT {JOB_COLUMNS} FROM jobs
             WHERE kind = 'project.deploy'
               AND state IN ('queued', 'leased', 'running')
               AND json_extract(payload_json, '$.deployment_id') = ?1
             ORDER BY created_at DESC
             LIMIT 1"
        );
        if let Some(row) = sqlx::query_as::<_, JobRow>(&direct_sql)
            .bind(deployment_id)
            .fetch_optional(pool)
            .await?
        {
            return Ok(Some(JobRecord::try_from(row)?));
        }

        let stack_sql = format!(
            "SELECT {JOB_COLUMNS} FROM jobs
             WHERE kind = 'stack.deploy'
               AND state IN ('queued', 'leased', 'running')
             ORDER BY created_at DESC"
        );
        let stack_rows = sqlx::query_as::<_, JobRow>(&stack_sql)
            .fetch_all(pool)
            .await?;
        for row in stack_rows {
            let job = JobRecord::try_from(row)?;
            let matches_step = job
                .result_json
                .as_ref()
                .and_then(|v| v.get("steps"))
                .and_then(|s| s.as_array())
                .is_some_and(|steps| {
                    steps.iter().any(|step| {
                        step.get("deployment_id").and_then(|id| id.as_str()) == Some(deployment_id)
                    })
                });
            if matches_step {
                return Ok(Some(job));
            }
        }
        Ok(None)
    }

    pub async fn find_orphaned_active(
        pool: &SqlitePool,
        now: DateTime<Utc>,
        current_lease_owner: &str,
    ) -> Result<Vec<JobRecord>, DbError> {
        let now_str = format_utc(now);
        let sql = format!(
            "SELECT {JOB_COLUMNS} FROM jobs
             WHERE state IN ('leased', 'running')
               AND (
                   lease_expires_at IS NULL
                   OR lease_expires_at <= ?
                   OR lease_owner IS NULL
                   OR lease_owner != ?
               )
             ORDER BY created_at ASC, id ASC"
        );
        let rows = sqlx::query_as::<_, JobRow>(&sql)
            .bind(&now_str)
            .bind(current_lease_owner)
            .fetch_all(pool)
            .await?;
        rows.into_iter().map(JobRecord::try_from).collect()
    }

    pub async fn mark_reconciling(pool: &SqlitePool, job_id: &str) -> Result<bool, DbError> {
        let res = sqlx::query(
            "UPDATE jobs
             SET state = 'reconciling'
             WHERE id = ? AND state IN ('leased', 'running')",
        )
        .bind(job_id)
        .execute(pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn transition_reconcile(
        pool: &SqlitePool,
        job_id: &str,
        outcome: ReconcileOutcome,
    ) -> Result<bool, DbError> {
        let now_str = now_rfc3339();
        let res = match outcome {
            ReconcileOutcome::Queued => {
                sqlx::query(
                    "UPDATE jobs
                     SET state = 'queued',
                         lease_owner = NULL,
                         lease_expires_at = NULL,
                         heartbeat_at = NULL
                     WHERE id = ? AND state = 'reconciling'",
                )
                .bind(job_id)
                .execute(pool)
                .await?
            }
            ReconcileOutcome::Failed { error_message } => {
                sqlx::query(
                    "UPDATE jobs
                     SET state = 'failed',
                         error_message = ?,
                         finished_at = ?,
                         lease_owner = NULL,
                         lease_expires_at = NULL
                     WHERE id = ? AND state = 'reconciling'",
                )
                .bind(&error_message)
                .bind(&now_str)
                .bind(job_id)
                .execute(pool)
                .await?
            }
            ReconcileOutcome::Succeeded { result_json } => {
                let result_str = result_json
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?;
                sqlx::query(
                    "UPDATE jobs
                     SET state = 'succeeded',
                         result_json = COALESCE(?, result_json),
                         finished_at = ?,
                         lease_owner = NULL,
                         lease_expires_at = NULL
                     WHERE id = ? AND state = 'reconciling'",
                )
                .bind(&result_str)
                .bind(&now_str)
                .bind(job_id)
                .execute(pool)
                .await?
            }
        };

        Ok(res.rows_affected() > 0)
    }
}
