CREATE TABLE IF NOT EXISTS supervisor_instances (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    url TEXT NOT NULL,
    username TEXT,
    password_ciphertext BLOB,
    password_nonce BLOB,
    key_version INTEGER NOT NULL DEFAULT 1,
    tags TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
