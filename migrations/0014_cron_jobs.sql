CREATE TABLE IF NOT EXISTS cron_jobs (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    schedule TEXT NOT NULL,
    timezone TEXT NOT NULL DEFAULT 'UTC',
    enabled INTEGER NOT NULL DEFAULT 1,
    action_kind TEXT NOT NULL,
    project_id TEXT NULL REFERENCES projects(id) ON DELETE CASCADE,
    payload_json TEXT NOT NULL DEFAULT '{}',
    prevent_overlap INTEGER NOT NULL DEFAULT 1,
    last_run_at TEXT NULL,
    next_run_at TEXT NULL,
    last_status TEXT NULL,
    last_job_id TEXT NULL,
    last_error TEXT NULL,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_cron_jobs_due
    ON cron_jobs (enabled, next_run_at);

CREATE INDEX IF NOT EXISTS idx_cron_jobs_project
    ON cron_jobs (project_id);

CREATE TABLE IF NOT EXISTS cron_runs (
    id TEXT PRIMARY KEY,
    cron_job_id TEXT NOT NULL REFERENCES cron_jobs(id) ON DELETE CASCADE,
    job_id TEXT NULL,
    trigger_kind TEXT NOT NULL,
    status TEXT NOT NULL,
    output_snippet TEXT NULL,
    error_message TEXT NULL,
    started_at TEXT NOT NULL,
    finished_at TEXT NULL
);

CREATE INDEX IF NOT EXISTS idx_cron_runs_job_started
    ON cron_runs (cron_job_id, started_at DESC);
