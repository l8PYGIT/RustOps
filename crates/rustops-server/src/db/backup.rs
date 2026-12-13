use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::db::{DbError, new_id, now_rfc3339};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupRecord {
    pub id: String,
    pub project_id: Option<String>,
    pub kind: String,
    pub target_name: String,
    pub artifact_path: String,
    pub size_bytes: i64,
    pub sha256_hex: String,
    pub encrypted: bool,
    pub restore_verified: bool,
    pub restore_verified_at: Option<String>,
    pub state: String,
    pub error_message: Option<String>,
    pub created_by: String,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct NewBackup {
    pub project_id: Option<String>,
    pub kind: String,
    pub target_name: String,
    pub artifact_path: String,
    pub size_bytes: i64,
    pub sha256_hex: String,
    pub encrypted: bool,
    pub created_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupItem {
    pub id: String,
    pub kind: String,
    pub path_or_target: String,
    pub estimated_bytes: u64,
    pub risk: String,
    pub reason: String,
    pub protected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupPlanRecord {
    pub id: String,
    pub items: Vec<CleanupItem>,
    pub estimated_bytes: i64,
    pub expires_at: String,
    pub state: String,
    pub created_by: String,
    pub created_at: String,
    pub executed_at: Option<String>,
}

pub struct BackupRepo;

impl BackupRepo {
    pub async fn create(pool: &SqlitePool, new: NewBackup) -> Result<BackupRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO backups (
                id, project_id, kind, target_name, artifact_path, size_bytes,
                sha256_hex, encrypted, restore_verified, state, created_by, created_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, 'completed', ?9, ?10)
            "#,
        )
        .bind(&id)
        .bind(&new.project_id)
        .bind(&new.kind)
        .bind(&new.target_name)
        .bind(&new.artifact_path)
        .bind(new.size_bytes)
        .bind(&new.sha256_hex)
        .bind(if new.encrypted { 1i64 } else { 0i64 })
        .bind(&new.created_by)
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(BackupRecord {
            id,
            project_id: new.project_id,
            kind: new.kind,
            target_name: new.target_name,
            artifact_path: new.artifact_path,
            size_bytes: new.size_bytes,
            sha256_hex: new.sha256_hex,
            encrypted: new.encrypted,
            restore_verified: false,
            restore_verified_at: None,
            state: "completed".to_owned(),
            error_message: None,
            created_by: new.created_by,
            created_at: now,
        })
    }

    pub async fn mark_restore_verified(
        pool: &SqlitePool,
        backup_id: &str,
        verified: bool,
        error_message: Option<&str>,
    ) -> Result<(), DbError> {
        let now = now_rfc3339();
        sqlx::query(
            r#"
            UPDATE backups
            SET restore_verified = ?2,
                restore_verified_at = CASE WHEN ?2 = 1 THEN ?3 ELSE restore_verified_at END,
                error_message = ?4
            WHERE id = ?1
            "#,
        )
        .bind(backup_id)
        .bind(if verified { 1i64 } else { 0i64 })
        .bind(&now)
        .bind(error_message)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn get_by_id(pool: &SqlitePool, id: &str) -> Result<Option<BackupRecord>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT id, project_id, kind, target_name, artifact_path, size_bytes,
                   sha256_hex, encrypted, restore_verified, restore_verified_at,
                   state, error_message, created_by, created_at
            FROM backups
            WHERE id = ?1
            LIMIT 1
            "#,
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        row.map(row_to_backup).transpose()
    }

    pub async fn list(pool: &SqlitePool, limit: i64) -> Result<Vec<BackupRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, kind, target_name, artifact_path, size_bytes,
                   sha256_hex, encrypted, restore_verified, restore_verified_at,
                   state, error_message, created_by, created_at
            FROM backups
            ORDER BY created_at DESC
            LIMIT ?1
            "#,
        )
        .bind(limit.clamp(1, 200))
        .fetch_all(pool)
        .await?;
        rows.into_iter().map(row_to_backup).collect()
    }
}

pub struct CleanupPlanRepo;

impl CleanupPlanRepo {
    pub async fn create(
        pool: &SqlitePool,
        items: Vec<CleanupItem>,
        expires_at: String,
        created_by: String,
    ) -> Result<CleanupPlanRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        let estimated_bytes: i64 = items
            .iter()
            .filter(|i| !i.protected)
            .map(|i| i.estimated_bytes as i64)
            .sum();
        let items_json = serde_json::to_string(&items)?;
        sqlx::query(
            r#"
            INSERT INTO cleanup_plans (id, items_json, estimated_bytes, expires_at, state, created_by, created_at)
            VALUES (?1, ?2, ?3, ?4, 'planned', ?5, ?6)
            "#,
        )
        .bind(&id)
        .bind(&items_json)
        .bind(estimated_bytes)
        .bind(&expires_at)
        .bind(&created_by)
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(CleanupPlanRecord {
            id,
            items,
            estimated_bytes,
            expires_at,
            state: "planned".to_owned(),
            created_by,
            created_at: now,
            executed_at: None,
        })
    }

    pub async fn get_by_id(
        pool: &SqlitePool,
        id: &str,
    ) -> Result<Option<CleanupPlanRecord>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT id, items_json, estimated_bytes, expires_at, state, created_by, created_at, executed_at
            FROM cleanup_plans
            WHERE id = ?1
            LIMIT 1
            "#,
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        row.map(row_to_plan).transpose()
    }

    pub async fn mark_executed(pool: &SqlitePool, id: &str) -> Result<bool, DbError> {
        let now = now_rfc3339();
        let res = sqlx::query(
            "UPDATE cleanup_plans SET state = 'executed', executed_at = ?2 WHERE id = ?1 AND state = 'planned'",
        )
        .bind(id)
        .bind(&now)
        .execute(pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn list(pool: &SqlitePool, limit: i64) -> Result<Vec<CleanupPlanRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, items_json, estimated_bytes, expires_at, state, created_by, created_at, executed_at
            FROM cleanup_plans
            ORDER BY created_at DESC
            LIMIT ?1
            "#,
        )
        .bind(limit.clamp(1, 100))
        .fetch_all(pool)
        .await?;
        rows.into_iter().map(row_to_plan).collect()
    }
}

fn row_to_backup(r: sqlx::sqlite::SqliteRow) -> Result<BackupRecord, DbError> {
    let enc: i64 = r.try_get("encrypted")?;
    let ver: i64 = r.try_get("restore_verified")?;
    Ok(BackupRecord {
        id: r.try_get("id")?,
        project_id: r.try_get("project_id")?,
        kind: r.try_get("kind")?,
        target_name: r.try_get("target_name")?,
        artifact_path: r.try_get("artifact_path")?,
        size_bytes: r.try_get("size_bytes")?,
        sha256_hex: r.try_get("sha256_hex")?,
        encrypted: enc != 0,
        restore_verified: ver != 0,
        restore_verified_at: r.try_get("restore_verified_at")?,
        state: r.try_get("state")?,
        error_message: r.try_get("error_message")?,
        created_by: r.try_get("created_by")?,
        created_at: r.try_get("created_at")?,
    })
}

fn row_to_plan(r: sqlx::sqlite::SqliteRow) -> Result<CleanupPlanRecord, DbError> {
    let items_raw: String = r.try_get("items_json")?;
    Ok(CleanupPlanRecord {
        id: r.try_get("id")?,
        items: serde_json::from_str(&items_raw)?,
        estimated_bytes: r.try_get("estimated_bytes")?,
        expires_at: r.try_get("expires_at")?,
        state: r.try_get("state")?,
        created_by: r.try_get("created_by")?,
        created_at: r.try_get("created_at")?,
        executed_at: r.try_get("executed_at")?,
    })
}
