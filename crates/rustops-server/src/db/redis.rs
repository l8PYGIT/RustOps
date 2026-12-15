use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::db::{DbError, now_rfc3339};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRedisConfigRecord {
    pub project_id: String,
    pub enabled: bool,
    pub mode: String,
    pub engine: String,
    pub image: String,
    pub connection: String,
    pub maxmemory: String,
    pub eviction_policy: String,
    pub persistence: bool,
    pub appendonly: bool,
    pub rdb_save: Option<String>,
    pub env_key: String,
    pub required: bool,
    pub unix_socket_path: Option<String>,
    pub database_index: u8,
    pub container_name: Option<String>,
    pub volume_name: Option<String>,
    pub acl_username: Option<String>,
    pub detected_service_name: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct UpsertProjectRedisConfig {
    pub project_id: String,
    pub enabled: bool,
    pub mode: String,
    pub engine: String,
    pub image: String,
    pub connection: String,
    pub maxmemory: String,
    pub eviction_policy: String,
    pub persistence: bool,
    pub appendonly: bool,
    pub rdb_save: Option<String>,
    pub env_key: String,
    pub required: bool,
    pub unix_socket_path: Option<String>,
    pub database_index: u8,
    pub container_name: Option<String>,
    pub volume_name: Option<String>,
    pub acl_username: Option<String>,
    pub detected_service_name: Option<String>,
}

pub struct ProjectRedisRepo;

impl ProjectRedisRepo {
    pub async fn get(
        pool: &SqlitePool,
        project_id: &str,
    ) -> Result<Option<ProjectRedisConfigRecord>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT project_id, enabled, mode, engine, image, connection, maxmemory,
                   eviction_policy, persistence, appendonly, rdb_save, env_key, required,
                   unix_socket_path, database_index, container_name, volume_name,
                   acl_username, detected_service_name, updated_at
            FROM project_redis_configs
            WHERE project_id = ?1
            "#,
        )
        .bind(project_id)
        .fetch_optional(pool)
        .await?;

        Ok(row.map(|r| row_to_record(&r)))
    }

    pub async fn list_all(pool: &SqlitePool) -> Result<Vec<ProjectRedisConfigRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT project_id, enabled, mode, engine, image, connection, maxmemory,
                   eviction_policy, persistence, appendonly, rdb_save, env_key, required,
                   unix_socket_path, database_index, container_name, volume_name,
                   acl_username, detected_service_name, updated_at
            FROM project_redis_configs
            ORDER BY updated_at DESC
            "#,
        )
        .fetch_all(pool)
        .await?;

        Ok(rows.iter().map(row_to_record).collect())
    }

    pub async fn upsert(
        pool: &SqlitePool,
        cfg: UpsertProjectRedisConfig,
    ) -> Result<ProjectRedisConfigRecord, DbError> {
        let now = now_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO project_redis_configs (
                project_id, enabled, mode, engine, image, connection, maxmemory,
                eviction_policy, persistence, appendonly, rdb_save, env_key, required,
                unix_socket_path, database_index, container_name, volume_name,
                acl_username, detected_service_name, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)
            ON CONFLICT(project_id) DO UPDATE SET
                enabled = excluded.enabled,
                mode = excluded.mode,
                engine = excluded.engine,
                image = excluded.image,
                connection = excluded.connection,
                maxmemory = excluded.maxmemory,
                eviction_policy = excluded.eviction_policy,
                persistence = excluded.persistence,
                appendonly = excluded.appendonly,
                rdb_save = excluded.rdb_save,
                env_key = excluded.env_key,
                required = excluded.required,
                unix_socket_path = excluded.unix_socket_path,
                database_index = excluded.database_index,
                container_name = excluded.container_name,
                volume_name = excluded.volume_name,
                acl_username = excluded.acl_username,
                detected_service_name = excluded.detected_service_name,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&cfg.project_id)
        .bind(i64::from(cfg.enabled))
        .bind(&cfg.mode)
        .bind(&cfg.engine)
        .bind(&cfg.image)
        .bind(&cfg.connection)
        .bind(&cfg.maxmemory)
        .bind(&cfg.eviction_policy)
        .bind(i64::from(cfg.persistence))
        .bind(i64::from(cfg.appendonly))
        .bind(&cfg.rdb_save)
        .bind(&cfg.env_key)
        .bind(i64::from(cfg.required))
        .bind(&cfg.unix_socket_path)
        .bind(i64::from(cfg.database_index))
        .bind(&cfg.container_name)
        .bind(&cfg.volume_name)
        .bind(&cfg.acl_username)
        .bind(&cfg.detected_service_name)
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(ProjectRedisConfigRecord {
            project_id: cfg.project_id,
            enabled: cfg.enabled,
            mode: cfg.mode,
            engine: cfg.engine,
            image: cfg.image,
            connection: cfg.connection,
            maxmemory: cfg.maxmemory,
            eviction_policy: cfg.eviction_policy,
            persistence: cfg.persistence,
            appendonly: cfg.appendonly,
            rdb_save: cfg.rdb_save,
            env_key: cfg.env_key,
            required: cfg.required,
            unix_socket_path: cfg.unix_socket_path,
            database_index: cfg.database_index,
            container_name: cfg.container_name,
            volume_name: cfg.volume_name,
            acl_username: cfg.acl_username,
            detected_service_name: cfg.detected_service_name,
            updated_at: now,
        })
    }

    pub async fn next_available_shared_db_index(pool: &SqlitePool) -> Result<u8, DbError> {
        let rows = sqlx::query(
            "SELECT database_index FROM project_redis_configs WHERE enabled = 1 AND mode = 'shared'",
        )
        .fetch_all(pool)
        .await?;
        let used: std::collections::HashSet<u8> = rows
            .iter()
            .filter_map(|r| r.try_get::<i64, _>("database_index").ok())
            .filter_map(|v| u8::try_from(v).ok())
            .collect();
        for idx in 0u8..=15u8 {
            if !used.contains(&idx) {
                return Ok(idx);
            }
        }
        Ok(0)
    }
}

fn row_to_record(r: &sqlx::sqlite::SqliteRow) -> ProjectRedisConfigRecord {
    ProjectRedisConfigRecord {
        project_id: r.get("project_id"),
        enabled: r.get::<i64, _>("enabled") != 0,
        mode: r.get("mode"),
        engine: r.get("engine"),
        image: r.get("image"),
        connection: r.get("connection"),
        maxmemory: r.get("maxmemory"),
        eviction_policy: r.get("eviction_policy"),
        persistence: r.get::<i64, _>("persistence") != 0,
        appendonly: r.get::<i64, _>("appendonly") != 0,
        rdb_save: r.get("rdb_save"),
        env_key: r.get("env_key"),
        required: r.get::<i64, _>("required") != 0,
        unix_socket_path: r.get("unix_socket_path"),
        database_index: u8::try_from(r.get::<i64, _>("database_index")).unwrap_or(0),
        container_name: r.get("container_name"),
        volume_name: r.get("volume_name"),
        acl_username: r.get("acl_username"),
        detected_service_name: r.get("detected_service_name"),
        updated_at: r.get("updated_at"),
    }
}
