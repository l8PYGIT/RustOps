-- Additive migration for GitHub Actions CI/CD triggers, immutable image digests,
-- granular deployment phases, and deployment reliability policies (v2.4.0)

CREATE TABLE IF NOT EXISTS project_deploy_policies (
    project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    trigger_mode TEXT NOT NULL DEFAULT 'git_push',
    ci_workflow_name TEXT NULL,
    ci_branch TEXT NULL,
    image_tag_strategy TEXT NOT NULL DEFAULT 'latest',
    polling_bot_guard INTEGER NOT NULL DEFAULT 1,
    zero_downtime_enabled INTEGER NOT NULL DEFAULT 0,
    graceful_shutdown_secs INTEGER NOT NULL DEFAULT 20,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deployment_metadata (
    deployment_id TEXT PRIMARY KEY REFERENCES deployments(id) ON DELETE CASCADE,
    phase TEXT NOT NULL DEFAULT 'ready',
    resolved_image_digests_json TEXT NOT NULL DEFAULT '[]',
    previous_image_digests_json TEXT NOT NULL DEFAULT '[]',
    trigger_source TEXT NOT NULL DEFAULT 'manual',
    ci_run_id TEXT NULL,
    ci_workflow TEXT NULL,
    env_fingerprint TEXT NULL,
    duration_ms INTEGER NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS ci_webhook_runs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    delivery_id TEXT NOT NULL UNIQUE,
    event_type TEXT NOT NULL,
    workflow_name TEXT NULL,
    branch TEXT NULL,
    commit_sha TEXT NULL,
    run_number INTEGER NULL,
    status TEXT NOT NULL,
    conclusion TEXT NULL,
    image_digest TEXT NULL,
    deployment_id TEXT NULL REFERENCES deployments(id) ON DELETE SET NULL,
    received_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_ci_webhook_runs_project
    ON ci_webhook_runs(project_id, received_at DESC);
