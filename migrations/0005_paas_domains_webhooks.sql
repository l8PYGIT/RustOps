CREATE TABLE IF NOT EXISTS domains (
    id TEXT PRIMARY KEY,
    project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
    domain TEXT NOT NULL UNIQUE,
    upstream TEXT NOT NULL,
    ssl_enabled INTEGER NOT NULL DEFAULT 0,
    config_path TEXT NOT NULL,
    owner TEXT NOT NULL DEFAULT 'rustops',
    state TEXT NOT NULL DEFAULT 'active',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS webhook_deliveries (
    delivery_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    received_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_domains_project ON domains(project_id);
CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_project ON webhook_deliveries(project_id, received_at DESC);
