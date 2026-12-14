-- Additive migration for App Stacks 2.0: multi-repo project stacks, encrypted shared stack secrets,
-- ordered deployment waves, and resolved env fingerprint drift detection (v2.0.0)

CREATE TABLE IF NOT EXISTS project_stacks (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    description TEXT,
    network_mode TEXT NOT NULL DEFAULT 'isolated',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS stack_secrets (
    id TEXT PRIMARY KEY,
    stack_id TEXT NOT NULL REFERENCES project_stacks(id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    ciphertext BLOB NOT NULL,
    nonce BLOB NOT NULL,
    key_version INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(stack_id, key)
);

ALTER TABLE projects ADD COLUMN stack_id TEXT REFERENCES project_stacks(id) ON DELETE SET NULL;
ALTER TABLE projects ADD COLUMN deploy_order INTEGER NOT NULL DEFAULT 100;
ALTER TABLE projects ADD COLUMN active_env_fingerprint TEXT;

CREATE INDEX IF NOT EXISTS idx_projects_stack_order ON projects(stack_id, deploy_order, slug);
CREATE INDEX IF NOT EXISTS idx_stack_secrets_stack_id ON stack_secrets(stack_id, key);
