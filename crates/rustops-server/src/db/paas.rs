use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::db::{DbError, new_id, now_rfc3339};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DomainRecord {
    pub id: String,
    pub project_id: Option<String>,
    pub domain: String,
    pub upstream: String,
    pub ssl_enabled: bool,
    pub config_path: String,
    pub owner: String,
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct UpsertDomain {
    pub project_id: Option<String>,
    pub domain: String,
    pub upstream: String,
    pub ssl_enabled: bool,
    pub config_path: String,
}

pub struct DomainRepo;

impl DomainRepo {
    pub async fn upsert(pool: &SqlitePool, item: UpsertDomain) -> Result<DomainRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO domains (
                id, project_id, domain, upstream, ssl_enabled, config_path,
                owner, state, created_at, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'rustops', 'active', ?7, ?7)
            ON CONFLICT(domain) DO UPDATE SET
                project_id = excluded.project_id,
                upstream = excluded.upstream,
                ssl_enabled = excluded.ssl_enabled,
                config_path = excluded.config_path,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&id)
        .bind(&item.project_id)
        .bind(&item.domain)
        .bind(&item.upstream)
        .bind(if item.ssl_enabled { 1i64 } else { 0i64 })
        .bind(&item.config_path)
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(DomainRecord {
            id,
            project_id: item.project_id,
            domain: item.domain,
            upstream: item.upstream,
            ssl_enabled: item.ssl_enabled,
            config_path: item.config_path,
            owner: "rustops".to_owned(),
            state: "active".to_owned(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn list(pool: &SqlitePool) -> Result<Vec<DomainRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, domain, upstream, ssl_enabled, config_path,
                   owner, state, created_at, updated_at
            FROM domains
            ORDER BY domain ASC
            "#,
        )
        .fetch_all(pool)
        .await?;

        rows.into_iter().map(row_to_domain).collect()
    }

    pub async fn list_for_project(
        pool: &SqlitePool,
        project_id: &str,
    ) -> Result<Vec<DomainRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, domain, upstream, ssl_enabled, config_path,
                   owner, state, created_at, updated_at
            FROM domains
            WHERE project_id = ?1
            ORDER BY domain ASC
            "#,
        )
        .bind(project_id)
        .fetch_all(pool)
        .await?;

        rows.into_iter().map(row_to_domain).collect()
    }
}

fn row_to_domain(r: sqlx::sqlite::SqliteRow) -> Result<DomainRecord, DbError> {
    let ssl: i64 = r.try_get("ssl_enabled")?;
    Ok(DomainRecord {
        id: r.try_get("id")?,
        project_id: r.try_get("project_id")?,
        domain: r.try_get("domain")?,
        upstream: r.try_get("upstream")?,
        ssl_enabled: ssl != 0,
        config_path: r.try_get("config_path")?,
        owner: r.try_get("owner")?,
        state: r.try_get("state")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

pub struct WebhookDeliveryRepo;

impl WebhookDeliveryRepo {
    /// Atomically inserts a delivery_id; returns `Ok(false)` if already seen (replay detected!).
    pub async fn record_once(
        pool: &SqlitePool,
        delivery_id: &str,
        project_id: &str,
    ) -> Result<bool, DbError> {
        let now = now_rfc3339();
        let res = sqlx::query(
            r#"
            INSERT OR IGNORE INTO webhook_deliveries (delivery_id, project_id, received_at)
            VALUES (?1, ?2, ?3)
            "#,
        )
        .bind(delivery_id)
        .bind(project_id)
        .bind(&now)
        .execute(pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }
}
