use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::db::{DbError, format_utc, new_id, parse_utc};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronJobRecord {
    pub id: String,
    pub name: String,
    pub schedule: String,
    pub timezone: String,
    pub enabled: bool,
    pub action_kind: String,
    pub project_id: Option<String>,
    pub payload_json: serde_json::Value,
    pub prevent_overlap: bool,
    pub last_run_at: Option<DateTime<Utc>>,
    pub next_run_at: Option<DateTime<Utc>>,
    pub last_status: Option<String>,
    pub last_job_id: Option<String>,
    pub last_error: Option<String>,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronRunRecord {
    pub id: String,
    pub cron_job_id: String,
    pub job_id: Option<String>,
    pub trigger_kind: String,
    pub status: String,
    pub output_snippet: Option<String>,
    pub error_message: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct NewCronJob {
    pub name: String,
    pub schedule: String,
    pub enabled: bool,
    pub action_kind: String,
    pub project_id: Option<String>,
    pub payload_json: serde_json::Value,
    pub prevent_overlap: bool,
    pub next_run_at: Option<DateTime<Utc>>,
    pub created_by: String,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateCronJob {
    pub name: Option<String>,
    pub schedule: Option<String>,
    pub enabled: Option<bool>,
    pub project_id: Option<Option<String>>,
    pub payload_json: Option<serde_json::Value>,
    pub prevent_overlap: Option<bool>,
    pub next_run_at: Option<Option<DateTime<Utc>>>,
}

pub struct CronRepo;

impl CronRepo {
    pub async fn create(pool: &SqlitePool, new: NewCronJob) -> Result<CronJobRecord, DbError> {
        let id = new_id();
        let now = Utc::now();
        let now_str = format_utc(now);
        let next_str = new.next_run_at.map(format_utc);
        let payload_str = serde_json::to_string(&new.payload_json)?;

        sqlx::query(
            r#"
            INSERT INTO cron_jobs (
                id, name, schedule, timezone, enabled, action_kind, project_id,
                payload_json, prevent_overlap, next_run_at, created_by, created_at, updated_at
            )
            VALUES (?1, ?2, ?3, 'UTC', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)
            "#,
        )
        .bind(&id)
        .bind(&new.name)
        .bind(&new.schedule)
        .bind(if new.enabled { 1_i64 } else { 0_i64 })
        .bind(&new.action_kind)
        .bind(&new.project_id)
        .bind(&payload_str)
        .bind(if new.prevent_overlap { 1_i64 } else { 0_i64 })
        .bind(&next_str)
        .bind(&new.created_by)
        .bind(&now_str)
        .execute(pool)
        .await?;

        Self::get_by_id(pool, &id)
            .await?
            .ok_or_else(|| DbError::InvalidDomainValue("created cron_job missing".to_owned()))
    }

    pub async fn list(pool: &SqlitePool) -> Result<Vec<CronJobRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, name, schedule, timezone, enabled, action_kind, project_id,
                   payload_json, prevent_overlap, last_run_at, next_run_at,
                   last_status, last_job_id, last_error, created_by, created_at, updated_at
            FROM cron_jobs
            ORDER BY created_at DESC, id DESC
            "#,
        )
        .fetch_all(pool)
        .await?;

        rows.into_iter().map(row_to_cron_job).collect()
    }

    pub async fn get_by_id(pool: &SqlitePool, id: &str) -> Result<Option<CronJobRecord>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT id, name, schedule, timezone, enabled, action_kind, project_id,
                   payload_json, prevent_overlap, last_run_at, next_run_at,
                   last_status, last_job_id, last_error, created_by, created_at, updated_at
            FROM cron_jobs
            WHERE id = ?1
            "#,
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;

        row.map(row_to_cron_job).transpose()
    }

    pub async fn update(
        pool: &SqlitePool,
        id: &str,
        patch: UpdateCronJob,
    ) -> Result<Option<CronJobRecord>, DbError> {
        let Some(existing) = Self::get_by_id(pool, id).await? else {
            return Ok(None);
        };
        let name = patch.name.unwrap_or(existing.name);
        let schedule = patch.schedule.unwrap_or(existing.schedule);
        let enabled = patch.enabled.unwrap_or(existing.enabled);
        let project_id = patch.project_id.unwrap_or(existing.project_id);
        let payload_json = patch.payload_json.unwrap_or(existing.payload_json);
        let prevent_overlap = patch.prevent_overlap.unwrap_or(existing.prevent_overlap);
        let next_run_at = patch.next_run_at.unwrap_or(existing.next_run_at);

        let now_str = format_utc(Utc::now());
        let payload_str = serde_json::to_string(&payload_json)?;
        let next_str = next_run_at.map(format_utc);

        sqlx::query(
            r#"
            UPDATE cron_jobs
            SET name = ?2,
                schedule = ?3,
                enabled = ?4,
                project_id = ?5,
                payload_json = ?6,
                prevent_overlap = ?7,
                next_run_at = ?8,
                updated_at = ?9
            WHERE id = ?1
            "#,
        )
        .bind(id)
        .bind(&name)
        .bind(&schedule)
        .bind(if enabled { 1_i64 } else { 0_i64 })
        .bind(&project_id)
        .bind(&payload_str)
        .bind(if prevent_overlap { 1_i64 } else { 0_i64 })
        .bind(&next_str)
        .bind(&now_str)
        .execute(pool)
        .await?;

        Self::get_by_id(pool, id).await
    }

    pub async fn delete(pool: &SqlitePool, id: &str) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM cron_jobs WHERE id = ?1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn find_due(
        pool: &SqlitePool,
        now: DateTime<Utc>,
    ) -> Result<Vec<CronJobRecord>, DbError> {
        let now_str = format_utc(now);
        let rows = sqlx::query(
            r#"
            SELECT id, name, schedule, timezone, enabled, action_kind, project_id,
                   payload_json, prevent_overlap, last_run_at, next_run_at,
                   last_status, last_job_id, last_error, created_by, created_at, updated_at
            FROM cron_jobs
            WHERE enabled = 1
              AND next_run_at IS NOT NULL
              AND next_run_at <= ?1
            ORDER BY next_run_at ASC
            "#,
        )
        .bind(&now_str)
        .fetch_all(pool)
        .await?;

        rows.into_iter().map(row_to_cron_job).collect()
    }

    pub async fn advance_next_run(
        pool: &SqlitePool,
        id: &str,
        next_run_at: Option<DateTime<Utc>>,
    ) -> Result<(), DbError> {
        let now_str = format_utc(Utc::now());
        let next_str = next_run_at.map(format_utc);
        sqlx::query("UPDATE cron_jobs SET next_run_at = ?2, updated_at = ?3 WHERE id = ?1")
            .bind(id)
            .bind(&next_str)
            .bind(&now_str)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn record_run_status(
        pool: &SqlitePool,
        cron_job_id: &str,
        status: &str,
        job_id: Option<&str>,
        error: Option<&str>,
        ran_at: DateTime<Utc>,
    ) -> Result<(), DbError> {
        let ts = format_utc(ran_at);
        sqlx::query(
            r#"
            UPDATE cron_jobs
            SET last_run_at = ?2,
                last_status = ?3,
                last_job_id = COALESCE(?4, last_job_id),
                last_error = ?5,
                updated_at = ?2
            WHERE id = ?1
            "#,
        )
        .bind(cron_job_id)
        .bind(&ts)
        .bind(status)
        .bind(job_id)
        .bind(error)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn has_active_run(pool: &SqlitePool, cron_job_id: &str) -> Result<bool, DbError> {
        let count: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*)
            FROM cron_runs
            WHERE cron_job_id = ?1 AND status IN ('queued', 'running')
            "#,
        )
        .bind(cron_job_id)
        .fetch_one(pool)
        .await?;
        Ok(count > 0)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_run(
        pool: &SqlitePool,
        cron_job_id: &str,
        job_id: Option<&str>,
        trigger_kind: &str,
        status: &str,
        output_snippet: Option<&str>,
        error_message: Option<&str>,
        finished: bool,
    ) -> Result<CronRunRecord, DbError> {
        let id = new_id();
        let now = Utc::now();
        let now_str = format_utc(now);
        let finished_str = if finished {
            Some(now_str.clone())
        } else {
            None
        };

        sqlx::query(
            r#"
            INSERT INTO cron_runs (
                id, cron_job_id, job_id, trigger_kind, status,
                output_snippet, error_message, started_at, finished_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            "#,
        )
        .bind(&id)
        .bind(cron_job_id)
        .bind(job_id)
        .bind(trigger_kind)
        .bind(status)
        .bind(output_snippet)
        .bind(error_message)
        .bind(&now_str)
        .bind(&finished_str)
        .execute(pool)
        .await?;

        Ok(CronRunRecord {
            id,
            cron_job_id: cron_job_id.to_owned(),
            job_id: job_id.map(ToOwned::to_owned),
            trigger_kind: trigger_kind.to_owned(),
            status: status.to_owned(),
            output_snippet: output_snippet.map(ToOwned::to_owned),
            error_message: error_message.map(ToOwned::to_owned),
            started_at: now,
            finished_at: if finished { Some(now) } else { None },
        })
    }

    pub async fn update_run(
        pool: &SqlitePool,
        run_id: &str,
        status: &str,
        output_snippet: Option<&str>,
        error_message: Option<&str>,
        finished: bool,
    ) -> Result<(), DbError> {
        let finished_str = if finished {
            Some(format_utc(Utc::now()))
        } else {
            None
        };
        sqlx::query(
            r#"
            UPDATE cron_runs
            SET status = ?2,
                output_snippet = COALESCE(?3, output_snippet),
                error_message = ?4,
                finished_at = COALESCE(?5, finished_at)
            WHERE id = ?1
            "#,
        )
        .bind(run_id)
        .bind(status)
        .bind(output_snippet)
        .bind(error_message)
        .bind(&finished_str)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn list_runs(
        pool: &SqlitePool,
        cron_job_id: &str,
        limit: i64,
    ) -> Result<Vec<CronRunRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, cron_job_id, job_id, trigger_kind, status,
                   output_snippet, error_message, started_at, finished_at
            FROM cron_runs
            WHERE cron_job_id = ?1
            ORDER BY started_at DESC, id DESC
            LIMIT ?2
            "#,
        )
        .bind(cron_job_id)
        .bind(limit.clamp(1, 200))
        .fetch_all(pool)
        .await?;

        rows.into_iter().map(row_to_cron_run).collect()
    }
}

fn row_to_cron_job(row: sqlx::sqlite::SqliteRow) -> Result<CronJobRecord, DbError> {
    let payload_raw: String = row.try_get("payload_json")?;
    let payload_json = serde_json::from_str(&payload_raw)?;
    let last_run_at = row
        .try_get::<Option<String>, _>("last_run_at")?
        .map(|s| parse_utc(&s))
        .transpose()?;
    let next_run_at = row
        .try_get::<Option<String>, _>("next_run_at")?
        .map(|s| parse_utc(&s))
        .transpose()?;
    Ok(CronJobRecord {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        schedule: row.try_get("schedule")?,
        timezone: row.try_get("timezone")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        action_kind: row.try_get("action_kind")?,
        project_id: row.try_get("project_id")?,
        payload_json,
        prevent_overlap: row.try_get::<i64, _>("prevent_overlap")? != 0,
        last_run_at,
        next_run_at,
        last_status: row.try_get("last_status")?,
        last_job_id: row.try_get("last_job_id")?,
        last_error: row.try_get("last_error")?,
        created_by: row.try_get("created_by")?,
        created_at: parse_utc(&row.try_get::<String, _>("created_at")?)?,
        updated_at: parse_utc(&row.try_get::<String, _>("updated_at")?)?,
    })
}

fn row_to_cron_run(row: sqlx::sqlite::SqliteRow) -> Result<CronRunRecord, DbError> {
    let finished_at = row
        .try_get::<Option<String>, _>("finished_at")?
        .map(|s| parse_utc(&s))
        .transpose()?;
    Ok(CronRunRecord {
        id: row.try_get("id")?,
        cron_job_id: row.try_get("cron_job_id")?,
        job_id: row.try_get("job_id")?,
        trigger_kind: row.try_get("trigger_kind")?,
        status: row.try_get("status")?,
        output_snippet: row.try_get("output_snippet")?,
        error_message: row.try_get("error_message")?,
        started_at: parse_utc(&row.try_get::<String, _>("started_at")?)?,
        finished_at,
    })
}
