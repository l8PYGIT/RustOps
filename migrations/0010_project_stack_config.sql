-- Additive migration for project database wizard modes, shared networking, migration command, and multi-part stack components (v1.9.0)
ALTER TABLE projects ADD COLUMN db_mode TEXT NOT NULL DEFAULT 'auto';
ALTER TABLE projects ADD COLUMN db_env_key TEXT;
ALTER TABLE projects ADD COLUMN shared_network INTEGER NOT NULL DEFAULT 0;
ALTER TABLE projects ADD COLUMN network_alias TEXT;
ALTER TABLE projects ADD COLUMN migrate_command TEXT;
ALTER TABLE projects ADD COLUMN stack_services_json TEXT;
