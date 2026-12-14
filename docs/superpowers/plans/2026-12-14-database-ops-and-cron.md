# RustOps Database Operations Suite & Built-in Cron Jobs — Implementation Plan

## Phase 1: Database Operations Suite

### Step 1.1 — Protocol Types & RPC Variants (`crates/rustops-protocol`)
- Add `SqliteVolumeInfo` and `SqliteBackupInfo` structs + extend `InfraSnapshot` with `#[serde(default)]` fields (`sqlite_volumes`, `sqlite_backups`, `sqlite_backup_dir`).
- Add `AgentOperation` variants:
  - `DeletePostgresBackup { filename }`
  - `ImportPostgresBackup { staged_path, container_name, db_name, target_role, save_backup_name }`
  - `DumpExternalPostgres { external_url, label }`
  - `RestoreExternalPostgres { external_url, backup_filename }`
  - `DropPostgresDatabase { container_name, db_name, db_role, remove_dedicated_container, backup_first }`
  - `BackupSqliteVolume { project_slug, volume_name, db_path }`
  - `RestoreSqliteBackup { project_slug, volume_name, db_path, backup_filename }`
  - `ImportSqliteDatabase { project_slug, volume_name, db_path, staged_path }`
  - `DeleteSqliteBackup { filename }`
- Add matching `AgentResponse` variants and extend `RestorePostgresDatabase` with `#[serde(default)] target_role: Option<String>`.

### Step 1.2 — Agent Execution & Policy Enforcement (`crates/rustops-agent`)
- Implement all new DB operations in `crates/rustops-agent/src/infra/mod.rs`:
  - Postgres ownership reassignment helper (`reassign_public_ownership`) after `pg_restore`/`psql`.
  - Magic-byte checks (`PGDMP` for `.dump`, `SQLite format 3\0` for `.db`/`.sqlite`).
  - Staged file path validation via `policy.validate_path_within_roots` (including `DEFAULT_STAGING_ROOT`).
  - Safe SQLite volume backup/restore/import via `docker run --rm -i -v <vol>:/vol alpine:3` with stop/pre-backup/WAL-cleanup/restart lifecycle.
  - External Postgres dump & restore via `docker run --rm --network rustops-shared -e PGURL=... postgres:16-alpine` with URL redaction.
  - Safe Drop Postgres DB (+ optional pre-drop backup + optional dedicated container & volume removal).
  - Extend `inspect_infra_snapshot` to list `rustops_sqlite_*` Docker volumes and SQLite backups.
- Wire dispatch and long timeouts in `crates/rustops-agent/src/server.rs`.
- Add unit tests in `crates/rustops-agent/src/infra/mod.rs`.

### Step 1.3 — Server APIs, Migration Job & Tests (`crates/rustops-server`)
- Expose `staging_root()` on `JobRunner`.
- Add `crates/rustops-server/src/jobs/db_migrate.rs` implementing `database.migrate` job and dispatch it in `crates/rustops-server/src/jobs/mod.rs`.
- Add server API handlers in `crates/rustops-server/src/api/infra.rs` & wire routes in `crates/rustops-server/src/api/mod.rs` (with `DefaultBodyLimit::max(512 * 1024 * 1024)` strictly on the upload routes):
  - `GET /api/v1/projects/{id}/database/connection`
  - `POST /api/v1/projects/{id}/database/rotate-password`
  - `POST /api/v1/projects/{id}/database/migrate-target`
  - `POST /api/v1/projects/{id}/database/upload-sqlite`
  - `POST /api/v1/projects/{id}/database/upload-postgres`
  - `POST /api/v1/infra/postgres/drop`
  - `DELETE /api/v1/infra/postgres/backups/{filename}`
  - `POST /api/v1/infra/sqlite/backup`
  - `GET /api/v1/infra/sqlite/backups/{filename}`
  - `POST /api/v1/infra/sqlite/restore`
  - `DELETE /api/v1/infra/sqlite/backups/{filename}`
- Add integration tests covering connection reveal audit, password rotation, migration job, SQLite/Postgres upload validation, and drop confirmation.

### Step 1.4 — Phase 1 UI (`web/src`)
- Extend `web/src/lib/api.ts` with typed clients for all new endpoints and raw binary upload helpers (including CSRF header).
- Upgrade `web/src/lib/StackBuilderPanel.svelte`:
  - Add Cross-Project Connection String reveal/copy panel (internal URL, `${{alias.DATABASE_URL}}`, `shared_network` hint), Rotate Password action, Migrate Database modal (`Shared ↔ Dedicated ↔ External`), and Upload & Set SQLite / Postgres Backup panel.
- Upgrade `web/src/routes/Databases.svelte`:
  - Add SQLite Volumes & Backups section (Backup, Download, Restore, Delete).
  - Add Delete Backup and Drop Database (typed confirmation + backup-first checkbox) controls.

## Phase 2: Built-in Cron Jobs

### Step 2.1 — SQLite Schema, Cron Parser & Repo (`migrations/`, `crates/rustops-server`)
- Add `migrations/0014_cron_jobs.sql` (`cron_jobs`, `cron_runs`).
- Create `crates/rustops-server/src/cron/expr.rs` (5-field UTC cron parser + `next_after` + `preview_next_n`) with strict TDD unit tests.
- Create `crates/rustops-server/src/db/cron.rs` (`CronRepo` CRUD + due lookup + run history + active overlap check).

### Step 2.2 — Scheduler Loop, Job Executor & APIs (`crates/rustops-server`)
- Create `crates/rustops-server/src/cron/scheduler.rs` (15s tick loop + wakeup notify + overlap guard + `JobRunner` enqueue).
- Create `crates/rustops-server/src/jobs/cron.rs` executing `cron.execute` (`project_command`, `postgres_backup` + retention, `sqlite_backup` + retention) and updating `cron_jobs` + `cron_runs`.
- Wire scheduler startup in `crates/rustops-server/src/main.rs`.
- Create `crates/rustops-server/src/api/cron.rs` & wire `/api/v1/cron-jobs*` routes in `crates/rustops-server/src/api/mod.rs`.
- Add integration tests for cron CRUD, expression preview, manual trigger, scheduled execution, overlap skipping, and backup retention pruning.

### Step 2.3 — Cron Jobs UI (`web/src`)
- Add Cron API client types/methods in `web/src/lib/api.ts`.
- Create `web/src/routes/CronJobs.svelte` (list, create/edit modal with preset chips & live next-5-runs preview, enable/disable toggle, Run Now, delete, and run history modal).
- Register `/cron` route and sidebar item in `web/src/App.svelte`.

## Verification & Final Gate
- Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- Run `pnpm check` (`svelte-check`) and `pnpm build` in `web/`.
- Verify 4-crate compile-time privilege boundary (`cargo tree`).
- Boot local `rustops-server` and run live browser audit of Databases, Project DB Ops, and Cron Jobs pages.
- Clean local Git commit(s) and update memory graph.
