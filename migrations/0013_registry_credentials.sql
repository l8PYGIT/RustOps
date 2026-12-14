CREATE TABLE IF NOT EXISTS registry_credentials (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    registry TEXT NOT NULL,
    username TEXT NOT NULL,
    ciphertext BLOB NOT NULL,
    nonce BLOB NOT NULL,
    key_version INTEGER NOT NULL DEFAULT 1,
    is_default INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_registry_credentials_registry
    ON registry_credentials(registry);

ALTER TABLE projects ADD COLUMN registry_credential_id TEXT REFERENCES registry_credentials(id) ON DELETE SET NULL;
ALTER TABLE projects ADD COLUMN reuse_git_credential_for_ghcr INTEGER NOT NULL DEFAULT 0;
