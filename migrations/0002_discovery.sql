CREATE TABLE IF NOT EXISTS discovery_items (
    id TEXT PRIMARY KEY,
    external_id TEXT NOT NULL UNIQUE,
    runtime TEXT NOT NULL,
    name TEXT NOT NULL,
    status TEXT NOT NULL,
    working_dir TEXT,
    ports_json TEXT NOT NULL,
    evidence_json TEXT NOT NULL,
    confidence TEXT NOT NULL,
    metadata_json TEXT NOT NULL,
    last_seen_at TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS dependencies (
    id TEXT PRIMARY KEY,
    source_type TEXT NOT NULL,
    source_id TEXT NOT NULL,
    target_type TEXT NOT NULL,
    target_id TEXT NOT NULL,
    relation TEXT NOT NULL,
    evidence_json TEXT NOT NULL,
    confidence TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(source_type, source_id, target_type, target_id, relation)
);

CREATE INDEX IF NOT EXISTS idx_discovery_items_runtime ON discovery_items(runtime);
CREATE INDEX IF NOT EXISTS idx_discovery_items_last_seen ON discovery_items(last_seen_at DESC);
CREATE INDEX IF NOT EXISTS idx_dependencies_source ON dependencies(source_type, source_id);
