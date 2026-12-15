use rustops_protocol::ResolvedImageDigest;
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::db::{DbError, new_id, now_rfc3339};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectDeployPolicyRecord {
    pub project_id: String,
    pub trigger_mode: String,
    pub ci_workflow_name: Option<String>,
    pub ci_branch: Option<String>,
    pub image_tag_strategy: String,
    pub polling_bot_guard: bool,
    pub zero_downtime_enabled: bool,
    pub graceful_shutdown_secs: u32,
    pub updated_at: String,
}

impl ProjectDeployPolicyRecord {
    pub fn default_for(project_id: &str) -> Self {
        Self {
            project_id: project_id.to_owned(),
            trigger_mode: "git_push".to_owned(),
            ci_workflow_name: None,
            ci_branch: None,
            image_tag_strategy: "latest".to_owned(),
            polling_bot_guard: true,
            zero_downtime_enabled: false,
            graceful_shutdown_secs: 20,
            updated_at: now_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentMetadataRecord {
    pub deployment_id: String,
    pub phase: String,
    pub resolved_image_digests: Vec<ResolvedImageDigest>,
    pub previous_image_digests: Vec<ResolvedImageDigest>,
    pub trigger_source: String,
    pub ci_run_id: Option<String>,
    pub ci_workflow: Option<String>,
    pub env_fingerprint: Option<String>,
    pub duration_ms: Option<i64>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiWebhookRunRecord {
    pub id: String,
    pub project_id: String,
    pub delivery_id: String,
    pub event_type: String,
    pub workflow_name: Option<String>,
    pub branch: Option<String>,
    pub commit_sha: Option<String>,
    pub run_number: Option<i64>,
    pub status: String,
    pub conclusion: Option<String>,
    pub image_digest: Option<String>,
    pub deployment_id: Option<String>,
    pub received_at: String,
}

pub struct ProjectDeployPolicyRepo;

impl ProjectDeployPolicyRepo {
    pub async fn get(
        pool: &SqlitePool,
        project_id: &str,
    ) -> Result<ProjectDeployPolicyRecord, DbError> {
        let row = sqlx::query(
            r#"
            SELECT project_id, trigger_mode, ci_workflow_name, ci_branch, image_tag_strategy,
                   polling_bot_guard, zero_downtime_enabled, graceful_shutdown_secs, updated_at
            FROM project_deploy_policies
            WHERE project_id = ?1
            "#,
        )
        .bind(project_id)
        .fetch_optional(pool)
        .await?;

        Ok(match row {
            Some(r) => ProjectDeployPolicyRecord {
                project_id: r.get("project_id"),
                trigger_mode: r.get("trigger_mode"),
                ci_workflow_name: r.get("ci_workflow_name"),
                ci_branch: r.get("ci_branch"),
                image_tag_strategy: r.get("image_tag_strategy"),
                polling_bot_guard: r.get::<i64, _>("polling_bot_guard") != 0,
                zero_downtime_enabled: r.get::<i64, _>("zero_downtime_enabled") != 0,
                graceful_shutdown_secs: u32::try_from(r.get::<i64, _>("graceful_shutdown_secs"))
                    .unwrap_or(20),
                updated_at: r.get("updated_at"),
            },
            None => ProjectDeployPolicyRecord::default_for(project_id),
        })
    }

    pub async fn upsert(
        pool: &SqlitePool,
        rec: ProjectDeployPolicyRecord,
    ) -> Result<ProjectDeployPolicyRecord, DbError> {
        let now = now_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO project_deploy_policies (
                project_id, trigger_mode, ci_workflow_name, ci_branch, image_tag_strategy,
                polling_bot_guard, zero_downtime_enabled, graceful_shutdown_secs, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(project_id) DO UPDATE SET
                trigger_mode = excluded.trigger_mode,
                ci_workflow_name = excluded.ci_workflow_name,
                ci_branch = excluded.ci_branch,
                image_tag_strategy = excluded.image_tag_strategy,
                polling_bot_guard = excluded.polling_bot_guard,
                zero_downtime_enabled = excluded.zero_downtime_enabled,
                graceful_shutdown_secs = excluded.graceful_shutdown_secs,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&rec.project_id)
        .bind(&rec.trigger_mode)
        .bind(&rec.ci_workflow_name)
        .bind(&rec.ci_branch)
        .bind(&rec.image_tag_strategy)
        .bind(i64::from(rec.polling_bot_guard))
        .bind(i64::from(rec.zero_downtime_enabled))
        .bind(i64::from(rec.graceful_shutdown_secs))
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(ProjectDeployPolicyRecord {
            updated_at: now,
            ..rec
        })
    }
}

pub struct DeploymentMetadataRepo;

impl DeploymentMetadataRepo {
    pub async fn get(
        pool: &SqlitePool,
        deployment_id: &str,
    ) -> Result<Option<DeploymentMetadataRecord>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT deployment_id, phase, resolved_image_digests_json, previous_image_digests_json,
                   trigger_source, ci_run_id, ci_workflow, env_fingerprint, duration_ms, updated_at
            FROM deployment_metadata
            WHERE deployment_id = ?1
            "#,
        )
        .bind(deployment_id)
        .fetch_optional(pool)
        .await?;

        Ok(row.map(|r| {
            let resolved_raw: String = r.get("resolved_image_digests_json");
            let prev_raw: String = r.get("previous_image_digests_json");
            DeploymentMetadataRecord {
                deployment_id: r.get("deployment_id"),
                phase: r.get("phase"),
                resolved_image_digests: serde_json::from_str(&resolved_raw).unwrap_or_default(),
                previous_image_digests: serde_json::from_str(&prev_raw).unwrap_or_default(),
                trigger_source: r.get("trigger_source"),
                ci_run_id: r.get("ci_run_id"),
                ci_workflow: r.get("ci_workflow"),
                env_fingerprint: r.get("env_fingerprint"),
                duration_ms: r.get("duration_ms"),
                updated_at: r.get("updated_at"),
            }
        }))
    }

    pub async fn upsert(
        pool: &SqlitePool,
        rec: DeploymentMetadataRecord,
    ) -> Result<DeploymentMetadataRecord, DbError> {
        let now = now_rfc3339();
        let resolved_json = serde_json::to_string(&rec.resolved_image_digests)?;
        let prev_json = serde_json::to_string(&rec.previous_image_digests)?;
        sqlx::query(
            r#"
            INSERT INTO deployment_metadata (
                deployment_id, phase, resolved_image_digests_json, previous_image_digests_json,
                trigger_source, ci_run_id, ci_workflow, env_fingerprint, duration_ms, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(deployment_id) DO UPDATE SET
                phase = excluded.phase,
                resolved_image_digests_json = excluded.resolved_image_digests_json,
                previous_image_digests_json = excluded.previous_image_digests_json,
                trigger_source = excluded.trigger_source,
                ci_run_id = excluded.ci_run_id,
                ci_workflow = excluded.ci_workflow,
                env_fingerprint = excluded.env_fingerprint,
                duration_ms = excluded.duration_ms,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&rec.deployment_id)
        .bind(&rec.phase)
        .bind(&resolved_json)
        .bind(&prev_json)
        .bind(&rec.trigger_source)
        .bind(&rec.ci_run_id)
        .bind(&rec.ci_workflow)
        .bind(&rec.env_fingerprint)
        .bind(rec.duration_ms)
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(DeploymentMetadataRecord {
            updated_at: now,
            ..rec
        })
    }

    pub async fn latest_digests_for_project(
        pool: &SqlitePool,
        project_id: &str,
    ) -> Result<Vec<ResolvedImageDigest>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT dm.resolved_image_digests_json
            FROM deployment_metadata dm
            JOIN deployments d ON d.id = dm.deployment_id
            WHERE d.project_id = ?1 AND d.state IN ('succeeded', 'ready')
            ORDER BY d.created_at DESC
            LIMIT 1
            "#,
        )
        .bind(project_id)
        .fetch_optional(pool)
        .await?;

        Ok(row
            .and_then(|r| {
                let raw: String = r.get("resolved_image_digests_json");
                serde_json::from_str::<Vec<ResolvedImageDigest>>(&raw).ok()
            })
            .unwrap_or_default())
    }
}

pub struct CiWebhookRunRepo;

impl CiWebhookRunRepo {
    #[allow(clippy::too_many_arguments)]
    pub async fn record(
        pool: &SqlitePool,
        project_id: &str,
        delivery_id: &str,
        event_type: &str,
        workflow_name: Option<&str>,
        branch: Option<&str>,
        commit_sha: Option<&str>,
        run_number: Option<i64>,
        status: &str,
        conclusion: Option<&str>,
        image_digest: Option<&str>,
        deployment_id: Option<&str>,
    ) -> Result<CiWebhookRunRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO ci_webhook_runs (
                id, project_id, delivery_id, event_type, workflow_name, branch,
                commit_sha, run_number, status, conclusion, image_digest, deployment_id, received_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
            "#,
        )
        .bind(&id)
        .bind(project_id)
        .bind(delivery_id)
        .bind(event_type)
        .bind(workflow_name)
        .bind(branch)
        .bind(commit_sha)
        .bind(run_number)
        .bind(status)
        .bind(conclusion)
        .bind(image_digest)
        .bind(deployment_id)
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(CiWebhookRunRecord {
            id,
            project_id: project_id.to_owned(),
            delivery_id: delivery_id.to_owned(),
            event_type: event_type.to_owned(),
            workflow_name: workflow_name.map(str::to_owned),
            branch: branch.map(str::to_owned),
            commit_sha: commit_sha.map(str::to_owned),
            run_number,
            status: status.to_owned(),
            conclusion: conclusion.map(str::to_owned),
            image_digest: image_digest.map(str::to_owned),
            deployment_id: deployment_id.map(str::to_owned),
            received_at: now,
        })
    }

    pub async fn highest_deployed_run_number(
        pool: &SqlitePool,
        project_id: &str,
        workflow_name: Option<&str>,
    ) -> Result<Option<i64>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT MAX(run_number) AS max_run
            FROM ci_webhook_runs
            WHERE project_id = ?1
              AND deployment_id IS NOT NULL
              AND (?2 IS NULL OR workflow_name = ?2)
            "#,
        )
        .bind(project_id)
        .bind(workflow_name)
        .fetch_optional(pool)
        .await?;
        Ok(row.and_then(|r| r.try_get::<Option<i64>, _>("max_run").ok().flatten()))
    }

    pub async fn list_for_project(
        pool: &SqlitePool,
        project_id: &str,
        limit: i64,
    ) -> Result<Vec<CiWebhookRunRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, delivery_id, event_type, workflow_name, branch,
                   commit_sha, run_number, status, conclusion, image_digest, deployment_id, received_at
            FROM ci_webhook_runs
            WHERE project_id = ?1
            ORDER BY received_at DESC
            LIMIT ?2
            "#,
        )
        .bind(project_id)
        .bind(limit.clamp(1, 200))
        .fetch_all(pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| CiWebhookRunRecord {
                id: r.get("id"),
                project_id: r.get("project_id"),
                delivery_id: r.get("delivery_id"),
                event_type: r.get("event_type"),
                workflow_name: r.get("workflow_name"),
                branch: r.get("branch"),
                commit_sha: r.get("commit_sha"),
                run_number: r.get("run_number"),
                status: r.get("status"),
                conclusion: r.get("conclusion"),
                image_digest: r.get("image_digest"),
                deployment_id: r.get("deployment_id"),
                received_at: r.get("received_at"),
            })
            .collect())
    }
}
