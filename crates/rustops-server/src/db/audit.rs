use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};

use super::{DbError, new_id, now_rfc3339};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditRecord {
    pub id: String,
    pub actor: String,
    pub actor_type: String,
    pub action: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub result: String,
    pub request_id: String,
    pub details_json: serde_json::Value,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct NewAuditEntry {
    pub actor: String,
    pub actor_type: String,
    pub action: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub result: String,
    pub request_id: String,
    pub details_json: serde_json::Value,
}

#[derive(Debug, FromRow)]
struct AuditRow {
    id: String,
    actor: String,
    actor_type: String,
    action: String,
    target_type: Option<String>,
    target_id: Option<String>,
    result: String,
    request_id: String,
    details_json: String,
    created_at: String,
}

impl TryFrom<AuditRow> for AuditRecord {
    type Error = DbError;

    fn try_from(row: AuditRow) -> Result<Self, Self::Error> {
        let details_json: serde_json::Value = serde_json::from_str(&row.details_json)?;
        Ok(Self {
            id: row.id,
            actor: row.actor,
            actor_type: row.actor_type,
            action: row.action,
            target_type: row.target_type,
            target_id: row.target_id,
            result: row.result,
            request_id: row.request_id,
            details_json,
            created_at: row.created_at,
        })
    }
}

pub struct AuditRepo;

impl AuditRepo {
    pub async fn record(pool: &SqlitePool, entry: NewAuditEntry) -> Result<AuditRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        let details_str = serde_json::to_string(&entry.details_json)?;

        let row = sqlx::query_as::<_, AuditRow>(
            "INSERT INTO audit_logs (
                id, actor, actor_type, action, target_type, target_id,
                result, request_id, details_json, created_at
             )
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             RETURNING id, actor, actor_type, action, target_type, target_id,
                       result, request_id, details_json, created_at",
        )
        .bind(&id)
        .bind(&entry.actor)
        .bind(&entry.actor_type)
        .bind(&entry.action)
        .bind(&entry.target_type)
        .bind(&entry.target_id)
        .bind(&entry.result)
        .bind(&entry.request_id)
        .bind(&details_str)
        .bind(&now)
        .fetch_one(pool)
        .await?;

        AuditRecord::try_from(row)
    }

    pub async fn list(
        pool: &SqlitePool,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<AuditRecord>, i64), DbError> {
        let limit = limit.clamp(1, 500);
        let offset = offset.max(0);

        let rows = sqlx::query_as::<_, AuditRow>(
            "SELECT id, actor, actor_type, action, target_type, target_id,
                    result, request_id, details_json, created_at
             FROM audit_logs
             ORDER BY created_at DESC, id DESC
             LIMIT ? OFFSET ?",
        )
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await?;

        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_logs")
            .fetch_one(pool)
            .await?;

        let items = rows
            .into_iter()
            .map(AuditRecord::try_from)
            .collect::<Result<Vec<_>, _>>()?;

        Ok((items, total))
    }
}
