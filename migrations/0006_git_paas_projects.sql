-- Additive migration for Git-to-Deploy PaaS projects and deployment build logs (v1.1.0)
ALTER TABLE projects ADD COLUMN runtime TEXT NOT NULL DEFAULT 'auto';
ALTER TABLE projects ADD COLUMN port INTEGER;
ALTER TABLE projects ADD COLUMN auto_deploy INTEGER NOT NULL DEFAULT 0;
ALTER TABLE projects ADD COLUMN compose_file TEXT;
ALTER TABLE projects ADD COLUMN healthcheck_path TEXT;

ALTER TABLE deployments ADD COLUMN build_log TEXT;
