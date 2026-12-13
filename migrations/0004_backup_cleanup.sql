CREATE TABLE IF NOT EXISTS backups (
    id TEXT PRIMARY KEY,
    project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
    kind TEXT NOT NULL,
    target_name TEXT NOT NULL,
    artifact_path TEXT NOT NULL,
    size_bytes INTEGER NOT NULL DEFAULT 0,
    sha256_hex TEXT NOT NULL,
    encrypted INTEGER NOT NULL DEFAULT 0,
    restore_verified INTEGER NOT NULL DEFAULT 0,
    restore_verified_at TEXT,
    state TEXT NOT NULL,
    error_message TEXT,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS cleanup_plans (
    id TEXT PRIMARY KEY,
    items_json TEXT NOT NULL,
    estimated_bytes INTEGER NOT NULL DEFAULT 0,
    expires_at TEXT NOT NULL,
    state TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    executed_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_backups_created ON backups(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_cleanup_plans_created ON cleanup_plans(created_at DESC);
