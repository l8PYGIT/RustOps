use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::crypto::SecretsCipher;
use crate::db::{DbError, new_id, now_rfc3339};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretMetadata {
    pub id: String,
    pub project_id: String,
    pub key: String,
    pub key_version: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentRecord {
    pub id: String,
    pub project_id: String,
    pub release_id: String,
    pub commit_sha: Option<String>,
    pub artifact_digest: Option<String>,
    pub release_path: Option<String>,
    pub previous_release_id: Option<String>,
    pub state: String,
    pub health_result: Option<String>,
    pub error_message: Option<String>,
    pub build_log: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewDeployment {
    pub project_id: String,
    pub release_id: String,
    pub commit_sha: Option<String>,
    pub previous_release_id: Option<String>,
    pub created_by: String,
}

pub struct SecretRepo;

impl SecretRepo {
    pub async fn upsert(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        project_id: &str,
        key: &str,
        plaintext_value: &str,
    ) -> Result<SecretMetadata, DbError> {
        let (ct, nonce) = cipher
            .encrypt(plaintext_value.as_bytes())
            .map_err(|e| DbError::InvalidDomainValue(e.to_string()))?;
        let id = new_id();
        let now = now_rfc3339();
        let key_version = cipher.key_version();

        sqlx::query(
            r#"
            INSERT INTO secrets (id, project_id, key, ciphertext, nonce, key_version, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
            ON CONFLICT(project_id, key) DO UPDATE SET
                ciphertext = excluded.ciphertext,
                nonce = excluded.nonce,
                key_version = excluded.key_version,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&id)
        .bind(project_id)
        .bind(key)
        .bind(&ct)
        .bind(nonce.as_slice())
        .bind(key_version)
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(SecretMetadata {
            id,
            project_id: project_id.to_owned(),
            key: key.to_owned(),
            key_version,
            updated_at: now,
        })
    }

    pub async fn list_metadata(
        pool: &SqlitePool,
        project_id: &str,
    ) -> Result<Vec<SecretMetadata>, DbError> {
        let rows = sqlx::query(
            "SELECT id, project_id, key, key_version, updated_at FROM secrets WHERE project_id = ?1 ORDER BY key ASC",
        )
        .bind(project_id)
        .fetch_all(pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                Ok(SecretMetadata {
                    id: r.try_get("id")?,
                    project_id: r.try_get("project_id")?,
                    key: r.try_get("key")?,
                    key_version: r.try_get("key_version")?,
                    updated_at: r.try_get("updated_at")?,
                })
            })
            .collect()
    }

    pub async fn decrypt_all_for_project(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        project_id: &str,
    ) -> Result<Vec<(String, String)>, DbError> {
        let rows = sqlx::query(
            "SELECT key, ciphertext, nonce FROM secrets WHERE project_id = ?1 ORDER BY key ASC",
        )
        .bind(project_id)
        .fetch_all(pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let key: String = row.try_get("key")?;
            let ct: Vec<u8> = row.try_get("ciphertext")?;
            let nonce: Vec<u8> = row.try_get("nonce")?;
            let plain = cipher
                .decrypt(&ct, &nonce)
                .map_err(|e| DbError::InvalidDomainValue(e.to_string()))?;
            let val = String::from_utf8(plain)
                .map_err(|_| DbError::InvalidDomainValue("non-UTF8 secret".to_owned()))?;
            out.push((key, val));
        }
        Ok(out)
    }

    pub async fn delete(pool: &SqlitePool, project_id: &str, key: &str) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM secrets WHERE project_id = ?1 AND key = ?2")
            .bind(project_id)
            .bind(key)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}

pub struct DeploymentRepo;

#[derive(Debug, Default, Clone)]
pub struct DeploymentProgress<'a> {
    pub state: &'a str,
    pub commit_sha: Option<&'a str>,
    pub artifact_digest: Option<&'a str>,
    pub release_path: Option<&'a str>,
    pub health_result: Option<&'a str>,
    pub error_message: Option<&'a str>,
    pub build_log: Option<&'a str>,
    pub finished: bool,
}

impl DeploymentRepo {
    pub async fn create(
        pool: &SqlitePool,
        new: NewDeployment,
    ) -> Result<DeploymentRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO deployments (
                id, project_id, release_id, commit_sha, previous_release_id,
                state, created_by, created_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6, ?7)
            "#,
        )
        .bind(&id)
        .bind(&new.project_id)
        .bind(&new.release_id)
        .bind(&new.commit_sha)
        .bind(&new.previous_release_id)
        .bind(&new.created_by)
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(DeploymentRecord {
            id,
            project_id: new.project_id,
            release_id: new.release_id,
            commit_sha: new.commit_sha,
            artifact_digest: None,
            release_path: None,
            previous_release_id: new.previous_release_id,
            state: "queued".to_owned(),
            health_result: None,
            error_message: None,
            build_log: None,
            created_by: new.created_by,
            created_at: now,
            finished_at: None,
        })
    }

    pub async fn update_progress(
        pool: &SqlitePool,
        deployment_id: &str,
        progress: DeploymentProgress<'_>,
    ) -> Result<(), DbError> {
        let finished_at = if progress.finished {
            Some(now_rfc3339())
        } else {
            None
        };
        sqlx::query(
            r#"
            UPDATE deployments
            SET state = ?2,
                commit_sha = COALESCE(?3, commit_sha),
                artifact_digest = COALESCE(?4, artifact_digest),
                release_path = COALESCE(?5, release_path),
                health_result = COALESCE(?6, health_result),
                error_message = COALESCE(?7, error_message),
                build_log = COALESCE(?8, build_log),
                finished_at = COALESCE(?9, finished_at)
            WHERE id = ?1
              AND state != 'cancelled'
            "#,
        )
        .bind(deployment_id)
        .bind(progress.state)
        .bind(progress.commit_sha)
        .bind(progress.artifact_digest)
        .bind(progress.release_path)
        .bind(progress.health_result)
        .bind(progress.error_message)
        .bind(progress.build_log)
        .bind(finished_at)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn latest_succeeded(
        pool: &SqlitePool,
        project_id: &str,
    ) -> Result<Option<DeploymentRecord>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT id, project_id, release_id, commit_sha, artifact_digest, release_path,
                   previous_release_id, state, health_result, error_message, build_log,
                   created_by, created_at, finished_at
            FROM deployments
            WHERE project_id = ?1 AND state = 'succeeded'
            ORDER BY created_at DESC
            LIMIT 1
            "#,
        )
        .bind(project_id)
        .fetch_optional(pool)
        .await?;
        row.map(row_to_deployment).transpose()
    }

    pub async fn get_by_id(
        pool: &SqlitePool,
        id: &str,
    ) -> Result<Option<DeploymentRecord>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT id, project_id, release_id, commit_sha, artifact_digest, release_path,
                   previous_release_id, state, health_result, error_message, build_log,
                   created_by, created_at, finished_at
            FROM deployments
            WHERE id = ?1
            LIMIT 1
            "#,
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        row.map(row_to_deployment).transpose()
    }

    pub async fn list(pool: &SqlitePool, limit: i64) -> Result<Vec<DeploymentRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, release_id, commit_sha, artifact_digest, release_path,
                   previous_release_id, state, health_result, error_message, build_log,
                   created_by, created_at, finished_at
            FROM deployments
            ORDER BY created_at DESC
            LIMIT ?1
            "#,
        )
        .bind(limit.clamp(1, 200))
        .fetch_all(pool)
        .await?;
        rows.into_iter().map(row_to_deployment).collect()
    }

    pub async fn list_for_project(
        pool: &SqlitePool,
        project_id: &str,
        limit: i64,
    ) -> Result<Vec<DeploymentRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, release_id, commit_sha, artifact_digest, release_path,
                   previous_release_id, state, health_result, error_message, build_log,
                   created_by, created_at, finished_at
            FROM deployments
            WHERE project_id = ?1
            ORDER BY created_at DESC
            LIMIT ?2
            "#,
        )
        .bind(project_id)
        .bind(limit.clamp(1, 100))
        .fetch_all(pool)
        .await?;
        rows.into_iter().map(row_to_deployment).collect()
    }

    pub async fn cancel(
        pool: &SqlitePool,
        deployment_id: &str,
        reason: &str,
        build_log: Option<&str>,
    ) -> Result<bool, DbError> {
        let now = now_rfc3339();
        let res = sqlx::query(
            r#"
            UPDATE deployments
            SET state = 'cancelled',
                error_message = COALESCE(error_message, ?2),
                build_log = COALESCE(?3, build_log),
                finished_at = COALESCE(finished_at, ?4)
            WHERE id = ?1
              AND state IN ('queued', 'cloning', 'staging', 'activating')
            "#,
        )
        .bind(deployment_id)
        .bind(reason)
        .bind(build_log)
        .bind(&now)
        .execute(pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn delete_by_id(pool: &SqlitePool, deployment_id: &str) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM deployments WHERE id = ?1")
            .bind(deployment_id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn list_queued(
        pool: &SqlitePool,
        project_id: Option<&str>,
    ) -> Result<Vec<DeploymentRecord>, DbError> {
        let rows = if let Some(pid) = project_id {
            sqlx::query(
                r#"
                SELECT id, project_id, release_id, commit_sha, artifact_digest, release_path,
                       previous_release_id, state, health_result, error_message, build_log,
                       created_by, created_at, finished_at
                FROM deployments
                WHERE state = 'queued' AND project_id = ?1
                ORDER BY created_at ASC
                "#,
            )
            .bind(pid)
            .fetch_all(pool)
            .await?
        } else {
            sqlx::query(
                r#"
                SELECT id, project_id, release_id, commit_sha, artifact_digest, release_path,
                       previous_release_id, state, health_result, error_message, build_log,
                       created_by, created_at, finished_at
                FROM deployments
                WHERE state = 'queued'
                ORDER BY created_at ASC
                "#,
            )
            .fetch_all(pool)
            .await?
        };
        rows.into_iter().map(row_to_deployment).collect()
    }
}

fn row_to_deployment(r: sqlx::sqlite::SqliteRow) -> Result<DeploymentRecord, DbError> {
    Ok(DeploymentRecord {
        id: r.try_get("id")?,
        project_id: r.try_get("project_id")?,
        release_id: r.try_get("release_id")?,
        commit_sha: r.try_get("commit_sha")?,
        artifact_digest: r.try_get("artifact_digest")?,
        release_path: r.try_get("release_path")?,
        previous_release_id: r.try_get("previous_release_id")?,
        state: r.try_get("state")?,
        health_result: r.try_get("health_result")?,
        error_message: r.try_get("error_message")?,
        build_log: r.try_get("build_log")?,
        created_by: r.try_get("created_by")?,
        created_at: r.try_get("created_at")?,
        finished_at: r.try_get("finished_at")?,
    })
}
