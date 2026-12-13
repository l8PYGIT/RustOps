use rustops_protocol::HostInfoSnapshot;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};

use super::{DbError, new_id, now_rfc3339};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRecord {
    pub id: String,
    pub hostname: String,
    pub os_pretty: String,
    pub kernel: String,
    pub arch: String,
    pub snapshot: HostInfoSnapshot,
    pub last_seen_at: String,
    pub created_at: String,
}

#[derive(Debug, FromRow)]
struct HostRow {
    id: String,
    hostname: String,
    os_pretty: String,
    kernel: String,
    arch: String,
    capabilities_json: String,
    last_seen_at: String,
    created_at: String,
}

impl TryFrom<HostRow> for HostRecord {
    type Error = DbError;

    fn try_from(row: HostRow) -> Result<Self, Self::Error> {
        let snapshot: HostInfoSnapshot = serde_json::from_str(&row.capabilities_json)?;
        Ok(Self {
            id: row.id,
            hostname: row.hostname,
            os_pretty: row.os_pretty,
            kernel: row.kernel,
            arch: row.arch,
            snapshot,
            last_seen_at: row.last_seen_at,
            created_at: row.created_at,
        })
    }
}

pub struct HostRepo;

impl HostRepo {
    pub async fn upsert_host_snapshot(
        pool: &SqlitePool,
        snapshot: &HostInfoSnapshot,
    ) -> Result<HostRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        let capabilities_json = serde_json::to_string(snapshot)?;

        let row = sqlx::query_as::<_, HostRow>(
            "INSERT INTO hosts (
                id, hostname, os_pretty, kernel, arch, capabilities_json, last_seen_at, created_at
             )
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(hostname) DO UPDATE SET
                os_pretty = excluded.os_pretty,
                kernel = excluded.kernel,
                arch = excluded.arch,
                capabilities_json = excluded.capabilities_json,
                last_seen_at = excluded.last_seen_at
             RETURNING id, hostname, os_pretty, kernel, arch, capabilities_json, last_seen_at, created_at",
        )
        .bind(&id)
        .bind(&snapshot.hostname)
        .bind(&snapshot.os_pretty)
        .bind(&snapshot.kernel)
        .bind(&snapshot.arch)
        .bind(&capabilities_json)
        .bind(&now)
        .bind(&now)
        .fetch_one(pool)
        .await?;

        HostRecord::try_from(row)
    }

    pub async fn get_primary_host(pool: &SqlitePool) -> Result<Option<HostRecord>, DbError> {
        let row = sqlx::query_as::<_, HostRow>(
            "SELECT id, hostname, os_pretty, kernel, arch, capabilities_json, last_seen_at, created_at
             FROM hosts
             ORDER BY last_seen_at DESC, created_at DESC, id DESC
             LIMIT 1",
        )
        .fetch_optional(pool)
        .await?;

        row.map(HostRecord::try_from).transpose()
    }
}
