-- Additive migration for Native Managed Redis/Valkey configuration & volume backup metadata (v2.4.0)

CREATE TABLE IF NOT EXISTS project_redis_configs (
    project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL DEFAULT 0,
    mode TEXT NOT NULL DEFAULT 'existing',
    engine TEXT NOT NULL DEFAULT 'redis',
    image TEXT NOT NULL DEFAULT 'redis:7.4-alpine',
    connection TEXT NOT NULL DEFAULT 'tcp',
    maxmemory TEXT NOT NULL DEFAULT '64mb',
    eviction_policy TEXT NOT NULL DEFAULT 'allkeys-lru',
    persistence INTEGER NOT NULL DEFAULT 0,
    appendonly INTEGER NOT NULL DEFAULT 0,
    rdb_save TEXT NULL,
    env_key TEXT NOT NULL DEFAULT 'REDIS_URL',
    required INTEGER NOT NULL DEFAULT 0,
    unix_socket_path TEXT NULL,
    database_index INTEGER NOT NULL DEFAULT 0,
    container_name TEXT NULL,
    volume_name TEXT NULL,
    acl_username TEXT NULL,
    detected_service_name TEXT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_project_redis_mode
    ON project_redis_configs(enabled, mode);
