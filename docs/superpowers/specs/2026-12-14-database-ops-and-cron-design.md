# RustOps Database Operations Suite & Built-in Cron Jobs — Design Spec

Date: 2026-12-14
Status: Approved (Architecture Contract signed off by user)

## 1. Intent & Goals

Give RustOps operators complete, zero-friction database lifecycle management and built-in scheduled automation on constrained VPS hosts while strictly preserving the 4-crate compile-time privilege boundary (`rustops-protocol`, `rustops-agent`, `rustops-server`, `rustops-cli`) and systemd hardening (`ProtectSystem=strict`, `PrivateTmp=yes`, no public DB ports).

### Phase 1 — Database Operations Suite
1. **PostgreSQL Data Migration (`Shared ↔ Dedicated` & `Managed ↔ External`):**
   - Durable async `JobRunner` job (`database.migrate`) that optionally stops the app container for consistency, dumps the source DB (`pg_dump -Fc`, saved as a rollback backup), provisions the target DB/container (if managed), restores with ownership reassigned to the project's role, updates `projects.db_mode` + encrypted `SecretRepo` (`DATABASE_URL`), and triggers a project redeploy when applicable.
   - Never auto-drops the source DB; operator verifies and explicitly drops when ready.
2. **SQLite & PostgreSQL Upload/Seed, Backup, Download, Restore & Delete:**
   - Upload a `.db`/`.sqlite`/`.sqlite3` file directly onto a project: server streams upload to `staging_root/uploads/` (512 MiB cap, `SQLite format 3\0` magic-byte verification, O(1) memory), agent stops running app container, takes a pre-overwrite snapshot if an existing file is present, atomically installs the uploaded file into named volume `rustops_sqlite_<slug>` via ephemeral `alpine:3` stdin streaming (cleaning stale `-wal`/`-shm` sidecars), sets `db_mode = "sqlite"` + env var, and restarts the app if it was running.
   - SQLite backup/download/restore/delete via `rustops-agent` storing `0640 root:rustops` snapshots in `<infra_root>/sqlite/backups/`.
   - PostgreSQL `.dump`/`.sql` upload & direct restore onto a project (auto-provisioning DB if not yet created) + backup deletion.
3. **Cross-Project Connection Strings (Private `rustops-shared` Sharing):**
   - Audited reveal & copy endpoint (`GET /api/v1/projects/{id}/database/connection`) returning the decrypted internal `DATABASE_URL` (`rustops-postgres:5432` or `rustops-pg-<slug>:5432`), the App Stack reference (`${{<alias>.DATABASE_URL}}`), and network attachment guidance (`shared_network = true`). No host/internet DB port exposure.
4. **Password Rotation & Safe Database Drop:**
   - Rotate managed Postgres role password (`ALTER ROLE` + `SecretRepo` update + audit log).
   - Safe Drop Database / Remove Dedicated Container with explicit typed confirmation and optional final pre-drop backup.

### Phase 2 — Built-in Cron Jobs
1. **In-Process Scheduler + Durable `JobRunner` Execution:**
   - SQLite tables (`migrations/0014_cron_jobs.sql`): `cron_jobs` and `cron_runs`.
   - Zero-dependency 5-field UTC cron expression parser (`*`, `*/n`, ranges, lists, `@hourly`, `@daily`, `@weekly`, `@monthly`) with live next-5-runs preview.
   - Lightweight 15s tick scheduler in `rustops-server` with minute-bucket idempotency keys and optional overlap prevention (`prevent_overlap`).
   - Action kinds:
     - `project_command`: executes command inside project's primary/selected Compose service via `AgentOperation::RunProjectCommand`.
     - `postgres_backup`: online `pg_dump -Fc` + automatic retention pruning (`retention_count`).
     - `sqlite_backup`: volume snapshot + automatic retention pruning (`retention_count`).
   - Full CRUD, Run Now, enable/disable toggle, and run history UI on `/cron`.

## 2. Explicit Non-Goals
- Automatic 1-click cross-engine conversion (`SQLite ↔ PostgreSQL`): rejected due to ORM/driver/type/migration-table coupling; operators use SQLite/Postgres upload + export instead.
- Exposing PostgreSQL on public host ports (`0.0.0.0:5432`): databases remain private to `rustops-shared`.
- Editing host `/etc/crontab` or user crontabs: all schedules stay isolated in RustOps SQLite + `JobRunner`.

## 3. Trust Boundaries & Failure Modes
- **Systemd Hardening (`PrivateTmp=yes`, `ProtectSystem=strict`):**
  - Uploads stage in `staging_root/uploads/` (writable by `rustops-server`, readable by `root` `rustops-agent`, cleaned up via RAII `Drop` guard).
  - SQLite volume access goes exclusively through Docker CLI (`docker run --rm -i -v <vol>:/vol alpine:3 ...`), never direct host writes to `/var/lib/docker/volumes`.
  - Backups are written `0640` under `/srv/rustops/infra/{postgres,sqlite}/backups/` so `rustops-server` (group `rustops`) can stream downloads.
- **Secret Redaction:** External Postgres URLs and rotated passwords are passed via env vars (`-e`), never CLI argv, and scrubbed from all error messages and job logs.
- **Migration Failure Recovery:** If `database.migrate` stopped the app container and fails before switching `DATABASE_URL`, it best-effort restarts the app container so downtime is minimized; source DB remains untouched.
- **Strict-Deny Fallback:** All new mutating agent operations honor `policy.strict_deny_mode()`.

## 4. Approaches Considered
1. **Selected — Durable `JobRunner` + Streaming Disk Staging + In-Process Cron Scheduler:** Zero new Rust crates, O(1) memory uploads, survives browser disconnect, respects 4-crate boundary and systemd hardening.
2. **Rejected — Synchronous HTTP Migrations & Base64-in-JSON Uploads:** Times out on large DBs and spikes VPS RAM on upload.
3. **Rejected — Host `crontab` + `pgloader` Container:** Breaks isolation boundary, bloats VPS RAM/disk, and fails on PG16 `scram-sha-256` / ORM schema divergence.
