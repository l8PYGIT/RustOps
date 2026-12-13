use rustops_protocol::{Confidence, Ownership, Runtime, ServiceStatus};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::db::{DbError, new_id, now_rfc3339};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryItemRecord {
    pub id: String,
    pub external_id: String,
    pub runtime: Runtime,
    pub name: String,
    pub status: ServiceStatus,
    pub ownership: Ownership,
    pub working_dir: Option<String>,
    pub ports: Vec<u16>,
    pub evidence: Vec<String>,
    pub confidence: Confidence,
    pub metadata_json: serde_json::Value,
    pub last_seen_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DependencyRecord {
    pub id: String,
    pub source_type: String,
    pub source_id: String,
    pub target_type: String,
    pub target_id: String,
    pub relation: String,
    pub evidence: Vec<String>,
    pub confidence: Confidence,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct UpsertDiscoveryItem {
    pub external_id: String,
    pub runtime: Runtime,
    pub name: String,
    pub status: ServiceStatus,
    pub working_dir: Option<String>,
    pub ports: Vec<u16>,
    pub evidence: Vec<String>,
    pub confidence: Confidence,
    pub metadata_json: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct UpsertDependency {
    pub source_type: String,
    pub source_id: String,
    pub target_type: String,
    pub target_id: String,
    pub relation: String,
    pub evidence: Vec<String>,
    pub confidence: Confidence,
}

pub struct DiscoveryRepo;

impl DiscoveryRepo {
    /// Atomically upserts correlated discovery items and dependencies without creating duplicates
    /// and without overwriting existing `services.ownership` (preserving Adopted/Managed).
    pub async fn persist_scan(
        pool: &SqlitePool,
        items: &[UpsertDiscoveryItem],
        deps: &[UpsertDependency],
    ) -> Result<(usize, usize), DbError> {
        let now = now_rfc3339();
        let mut tx = pool.begin().await?;

        for item in items {
            let ports_json = serde_json::to_string(&item.ports)?;
            let evidence_json = serde_json::to_string(&item.evidence)?;
            let metadata_json = serde_json::to_string(&item.metadata_json)?;

            sqlx::query(
                r#"
                INSERT INTO discovery_items (
                    id, external_id, runtime, name, status, working_dir,
                    ports_json, evidence_json, confidence, metadata_json,
                    last_seen_at, created_at, updated_at
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?11)
                ON CONFLICT(external_id) DO UPDATE SET
                    runtime = excluded.runtime,
                    name = excluded.name,
                    status = excluded.status,
                    working_dir = excluded.working_dir,
                    ports_json = excluded.ports_json,
                    evidence_json = excluded.evidence_json,
                    confidence = excluded.confidence,
                    metadata_json = excluded.metadata_json,
                    last_seen_at = excluded.last_seen_at,
                    updated_at = excluded.updated_at
                "#,
            )
            .bind(new_id())
            .bind(&item.external_id)
            .bind(item.runtime.as_str())
            .bind(&item.name)
            .bind(item.status.as_str())
            .bind(&item.working_dir)
            .bind(&ports_json)
            .bind(&evidence_json)
            .bind(item.confidence.as_str())
            .bind(&metadata_json)
            .bind(&now)
            .execute(&mut *tx)
            .await?;

            // Keep `services` synced while NEVER downgrading existing ownership.
            sqlx::query(
                r#"
                INSERT INTO services (
                    id, project_id, runtime, external_id, name, ownership,
                    status, metadata_json, last_seen_at, created_at, updated_at
                )
                VALUES (?1, NULL, ?2, ?3, ?4, 'discovered', ?5, ?6, ?7, ?7, ?7)
                ON CONFLICT(external_id) DO UPDATE SET
                    name = excluded.name,
                    status = excluded.status,
                    metadata_json = excluded.metadata_json,
                    last_seen_at = excluded.last_seen_at,
                    updated_at = excluded.updated_at
                "#,
            )
            .bind(new_id())
            .bind(item.runtime.as_str())
            .bind(&item.external_id)
            .bind(&item.name)
            .bind(item.status.as_str())
            .bind(&metadata_json)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }

        for dep in deps {
            let evidence_json = serde_json::to_string(&dep.evidence)?;
            sqlx::query(
                r#"
                INSERT INTO dependencies (
                    id, source_type, source_id, target_type, target_id,
                    relation, evidence_json, confidence, created_at
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                ON CONFLICT(source_type, source_id, target_type, target_id, relation) DO UPDATE SET
                    evidence_json = excluded.evidence_json,
                    confidence = excluded.confidence
                "#,
            )
            .bind(new_id())
            .bind(&dep.source_type)
            .bind(&dep.source_id)
            .bind(&dep.target_type)
            .bind(&dep.target_id)
            .bind(&dep.relation)
            .bind(&evidence_json)
            .bind(dep.confidence.as_str())
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok((items.len(), deps.len()))
    }

    pub async fn list_items(
        pool: &SqlitePool,
        runtime_filter: Option<Runtime>,
    ) -> Result<Vec<DiscoveryItemRecord>, DbError> {
        let rows = if let Some(rt) = runtime_filter {
            sqlx::query(
                r#"
                SELECT
                    d.id, d.external_id, d.runtime, d.name, d.status,
                    COALESCE(s.ownership, 'discovered') AS ownership,
                    d.working_dir, d.ports_json, d.evidence_json,
                    d.confidence, d.metadata_json, d.last_seen_at
                FROM discovery_items d
                LEFT JOIN services s ON s.external_id = d.external_id
                WHERE d.runtime = ?1
                ORDER BY d.runtime ASC, d.name ASC
                "#,
            )
            .bind(rt.as_str())
            .fetch_all(pool)
            .await?
        } else {
            sqlx::query(
                r#"
                SELECT
                    d.id, d.external_id, d.runtime, d.name, d.status,
                    COALESCE(s.ownership, 'discovered') AS ownership,
                    d.working_dir, d.ports_json, d.evidence_json,
                    d.confidence, d.metadata_json, d.last_seen_at
                FROM discovery_items d
                LEFT JOIN services s ON s.external_id = d.external_id
                ORDER BY d.runtime ASC, d.name ASC
                "#,
            )
            .fetch_all(pool)
            .await?
        };

        rows.into_iter()
            .map(|row| {
                let rt_str: String = row.try_get("runtime")?;
                let st_str: String = row.try_get("status")?;
                let own_str: String = row.try_get("ownership")?;
                let conf_str: String = row.try_get("confidence")?;
                let ports_raw: String = row.try_get("ports_json")?;
                let ev_raw: String = row.try_get("evidence_json")?;
                let meta_raw: String = row.try_get("metadata_json")?;

                Ok(DiscoveryItemRecord {
                    id: row.try_get("id")?,
                    external_id: row.try_get("external_id")?,
                    runtime: rt_str
                        .parse()
                        .map_err(|_| DbError::InvalidDomainValue(rt_str))?,
                    name: row.try_get("name")?,
                    status: st_str
                        .parse()
                        .map_err(|_| DbError::InvalidDomainValue(st_str))?,
                    ownership: own_str
                        .parse()
                        .map_err(|_| DbError::InvalidDomainValue(own_str))?,
                    working_dir: row.try_get("working_dir")?,
                    ports: serde_json::from_str(&ports_raw)?,
                    evidence: serde_json::from_str(&ev_raw)?,
                    confidence: conf_str
                        .parse()
                        .map_err(|_| DbError::InvalidDomainValue(conf_str))?,
                    metadata_json: serde_json::from_str(&meta_raw)?,
                    last_seen_at: row.try_get("last_seen_at")?,
                })
            })
            .collect()
    }

    pub async fn list_dependencies(pool: &SqlitePool) -> Result<Vec<DependencyRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, source_type, source_id, target_type, target_id,
                   relation, evidence_json, confidence, created_at
            FROM dependencies
            ORDER BY created_at DESC
            "#,
        )
        .fetch_all(pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                let conf_str: String = row.try_get("confidence")?;
                let ev_raw: String = row.try_get("evidence_json")?;
                Ok(DependencyRecord {
                    id: row.try_get("id")?,
                    source_type: row.try_get("source_type")?,
                    source_id: row.try_get("source_id")?,
                    target_type: row.try_get("target_type")?,
                    target_id: row.try_get("target_id")?,
                    relation: row.try_get("relation")?,
                    evidence: serde_json::from_str(&ev_raw)?,
                    confidence: conf_str
                        .parse()
                        .map_err(|_| DbError::InvalidDomainValue(conf_str))?,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect()
    }
}
