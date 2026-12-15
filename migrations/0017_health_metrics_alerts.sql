-- Additive migration for Service Health & Self-Healing, Bounded Historical Metrics,
-- Interactive Dependency Topology Links, and Multi-Channel Alerts & Notifications (v2.4.0)

CREATE TABLE IF NOT EXISTS service_health_policies (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    service_name TEXT NOT NULL,
    probe_kind TEXT NOT NULL DEFAULT 'docker_native',
    probe_target TEXT NOT NULL DEFAULT '',
    required INTEGER NOT NULL DEFAULT 1,
    auto_recover INTEGER NOT NULL DEFAULT 0,
    max_restarts INTEGER NOT NULL DEFAULT 3,
    backoff_base_secs INTEGER NOT NULL DEFAULT 10,
    cooldown_secs INTEGER NOT NULL DEFAULT 300,
    crash_loop_threshold INTEGER NOT NULL DEFAULT 5,
    maintenance_mode INTEGER NOT NULL DEFAULT 0,
    intentionally_stopped INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    UNIQUE(project_id, service_name)
);

CREATE TABLE IF NOT EXISTS recovery_history (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    service_name TEXT NOT NULL,
    trigger_reason TEXT NOT NULL,
    action_taken TEXT NOT NULL,
    attempt_number INTEGER NOT NULL DEFAULT 0,
    oom_detected INTEGER NOT NULL DEFAULT 0,
    crash_loop_detected INTEGER NOT NULL DEFAULT 0,
    succeeded INTEGER NOT NULL DEFAULT 0,
    detail TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_recovery_history_project
    ON recovery_history(project_id, created_at DESC);

CREATE TABLE IF NOT EXISTS metrics_samples (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    scope TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    bucket_secs INTEGER NOT NULL DEFAULT 60,
    ts_epoch INTEGER NOT NULL,
    cpu_pct REAL NOT NULL DEFAULT 0,
    mem_bytes INTEGER NOT NULL DEFAULT 0,
    swap_bytes INTEGER NOT NULL DEFAULT 0,
    disk_pct REAL NOT NULL DEFAULT 0,
    net_rx_bytes INTEGER NOT NULL DEFAULT 0,
    net_tx_bytes INTEGER NOT NULL DEFAULT 0,
    restarts INTEGER NOT NULL DEFAULT 0,
    deploy_duration_ms INTEGER NOT NULL DEFAULT 0,
    availability_pct REAL NOT NULL DEFAULT 100.0,
    db_connections INTEGER NOT NULL DEFAULT 0,
    redis_hit_rate REAL NOT NULL DEFAULT 0.0
);

CREATE INDEX IF NOT EXISTS idx_metrics_samples_query
    ON metrics_samples(scope, entity_id, bucket_secs, ts_epoch DESC);

CREATE TABLE IF NOT EXISTS notification_channels (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    project_id TEXT NULL REFERENCES projects(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL DEFAULT 1,
    min_severity TEXT NOT NULL DEFAULT 'warning',
    cooldown_secs INTEGER NOT NULL DEFAULT 300,
    events_json TEXT NOT NULL DEFAULT '[]',
    config_ciphertext BLOB NOT NULL,
    config_nonce BLOB NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS alert_events (
    id TEXT PRIMARY KEY,
    dedup_key TEXT NOT NULL,
    event_type TEXT NOT NULL,
    severity TEXT NOT NULL,
    project_id TEXT NULL,
    service_name TEXT NULL,
    state TEXT NOT NULL DEFAULT 'firing',
    title TEXT NOT NULL,
    message TEXT NOT NULL,
    last_sent_at TEXT NOT NULL,
    resolved_at TEXT NULL,
    delivery_status TEXT NOT NULL DEFAULT 'pending',
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_alert_events_dedup
    ON alert_events(dedup_key, state, last_sent_at DESC);

CREATE TABLE IF NOT EXISTS topology_links (
    id TEXT PRIMARY KEY,
    source_project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    target_kind TEXT NOT NULL,
    target_ref TEXT NOT NULL,
    network_name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(source_project_id, target_kind, target_ref)
);
