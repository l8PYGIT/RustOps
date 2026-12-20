# Changelog

All notable changes to RustOps are documented in this file.

## [2.5.2] - 2026-12-20 — Credential Token Reveal, Optimizer Safety Warnings & Retention Guards

### Added
- **Audited Credential & Registry Token Reveal (`Credentials.svelte`, `api/credentials.rs`, `api/mod.rs`, `web/src/lib/api.ts`):** Added CSRF-protected `POST /api/v1/credentials/{id}/reveal` and `POST /api/v1/registry-credentials/{id}/reveal` endpoints (`Cache-Control: no-store`, metadata-only `credential.reveal` and `registry_credential.reveal` audit entries without logging secret values) and an inline `Reveal`/`Hide` sub-row plus `Copy token` action in `Credentials & Registries` while keeping list/create/update responses masked by default.
- **Explicit Risk Badges & Inline Warnings (`Overview.svelte`):** Added `Safe`, `Logs`, and `Caution` badges to System Optimizer toggles, immediate warning callouts when `Remove unused Docker images` (digest-pinned rollback/base image re-pull risk) or `Trim Journal logs` is checked, and explicit `/swapfile` disable/resize warnings before confirmation.

### Fixed
- **Preserve Previous Live Release on Retention (`deploy/mod.rs`):** Captures the previous `current` symlink target inside `releases/` before swapping symlinks and passes it into `prune_old_releases`, preventing rollback targets from being evicted after multiple consecutive failed deploys.
- **Staging Cleanup Release-ID Guard (`jobs/mod.rs`):** Restricts `cleanup_orphaned_staging_dirs` to generated `rel-<8..20 lower-hex>` directories so manual `working_dir` folders under `/var/lib/rustops/staging` can never be deleted on startup.

## [2.5.1] - 2026-12-19 — Safe Disk Hygiene, Release Retention & UI Form Fixes

### Added
- **Opt-In Docker Cleanup in System Optimizer (`Overview.svelte`, `optimize.rs`, `api/system.rs`):** Added two unchecked-by-default options to reclaim Docker build cache & dangling layers (`docker builder prune -af` + `docker image prune -f`) and remove unused Docker images (with a two-step confirmation prompt; running containers, volumes, and databases stay untouched), plus `Disk Freed` telemetry in optimization reports.
- **Automatic Post-Deploy Hygiene & Release Retention (`deploy/mod.rs`):** After each successful Compose activation, RustOps best-effort prunes dangling `<none>` images and caps BuildKit cache at `2GB` (leaving tagged rollback images and volumes intact). Also keeps `current` + newest release directories up to `3` total per project and deletes older/failed/cancelled release directories.
- **Orphaned Staging Cleanup (`jobs/mod.rs`):** On server startup, cleans stale deploy staging directories older than 10 minutes while strictly skipping `uploads/` and symlinks.
- **Default Container Log Rotation (`deploy/mod.rs`):** RustOps-generated Compose files now include `logging: json-file` (`max-size: "10m"`, `max-file: "3"`).

### Fixed
- **Digest Pinning Path Bug (`deploy_digests.rs`):** Fixed `pin_release_digests` to write `docker-compose.rustops-digests.yml` under `<project>/releases/<release_id>/` so `activate_release` actually picks it up.
- **Web Form Styling & Autofill (`app.css`, `Alerts.svelte`, `Credentials.svelte`, `CronJobs.svelte`, `Databases.svelte`, `Projects.svelte`, `RedisWizardPanel.svelte`, `StackBuilderPanel.svelte`):** Replaced undefined `.ro-input` with `.field-input`, added modal overflow scrolling, and prevented Chrome autofill on non-login secret fields.

## [2.5.0] - 2026-12-15 — Railway & n8n Spatial Board + Panel-Wide UI/UX Overhaul

### Added
- **Freeform Magnetic Spatial Service Board (`SpatialServiceBoard.svelte`, `ProjectRuntimeServicesTab.svelte`):** Replaces cluttered inline service cards with a Railway/n8n-inspired 2D dot-grid canvas featuring pan & zoom, pointer-driven node dragging with `20px` magnetic snapping, live SVG Bezier dependency connectors, freeform color-coded sticky notes (`+ Note`), instant search with match highlighting & jump-to-focus, viewport-aware `Arrange` (up to 6 columns with collision-free note placement below service rows), `Fit` view, and a `Canvas | Grid` toggle for large stacks.
- **Public Domains & Internal Addresses on Runtime Services (`ProjectRuntimeServicesTab.svelte`, `SpatialServiceBoard.svelte`):** Matches public domains from `/api/v1/domains` directly onto each service node and inspector drawer (clickable `https://`/`http://` links + copy) alongside one-click copyable internal Docker/network addresses (`service:port`, stack `network_alias:port`, Unix socket, and `127.0.0.1:host_port`).
- **Shared Railway UI Primitives (`SlideDrawer.svelte`, `ActionMenu.svelte`, `app.css`):** Introduced a reusable right-hand slide-over inspector drawer (`SlideDrawer` with layered `Escape` handling over native `<dialog>` modals and `prefers-reduced-motion` support), upgraded `ActionMenu` with full keyboard navigation (`ArrowUp`/`ArrowDown`/`Home`/`End`/`Escape`), `<hr>` section dividers, and `document.body` portaling so menus anchor accurately inside transformed or zoomed canvas nodes.
- **Project UI Design Rules (`DESIGN.md`, `AGENTS.md`):** Recorded durable panel UI/UX guidelines for future development.

### Changed
- **Panel-Wide Action Budget & Progressive Disclosure:** Eliminated multi-button walls and wrapped metadata paragraphs across **Projects & App Stacks** (`StackCard.svelte`, `Projects.svelte`, `StackBuilderPanel.svelte`), **Volumes & Storage** (`Volumes.svelte` upgraded to Railway canvas + `SlideDrawer`), **Services** (`Services.svelte` with `SlideDrawer` log/metrics inspector), **Deployments** (`Deployments.svelte` with `SlideDrawer` build logs), **Domains** (`Domains.svelte`), **Supervisor** (`Supervisor.svelte`), **Cron Jobs** (`CronJobs.svelte`), **Databases** (`Databases.svelte`), **Credentials** (`Credentials.svelte`), and **Overview** (`Overview.svelte`).

## [2.4.1] - 2026-12-15 — Compose Runtime Services Primary Promotion & Phantom App Fix

### Fixed
- **Eliminate Phantom `app` (`Missing`) Service on Compose Projects (`api/runtime_services.rs`, `agent/runtime_services.rs`):** Stops `rustops-server` from synthesizing a fallback `app` (`rustops-app-<slug>`) container for `compose` and unresolved `auto` projects when `working_dir` is unreadable or releases live under `current/`, strips stale fallback `app` entries in `rustops-agent` when the active release Compose file defines real services, reads `current/rustops.toml` (`[compose].service` and `[[components]] primary = true`), and promotes the authoritative Compose or component service to `Primary` while preserving single-container (`docker`/`static`) `rustops-app-<slug>` tracking.
- **Managed PostgreSQL `db_mode` Consistency in Runtime Services & Topology (`api/runtime_services.rs`, `observability.rs`):** Recognizes canonical `"shared_postgres"` and `"dedicated_postgres"` database modes (plus `<working_dir>/current` active releases) in both Runtime Services discovery and Topology graph construction.
- **`rustops-ready` Skill v2.4 Templates (`skills/rustops-ready/SKILL.md`):** Added copy-paste `[services.redis]` and extended `[[components]]` templates and updated pre-flight checks for v2.4.

## [2.4.0] - 2026-12-15 — Unified Runtime Services, Managed Redis/Valkey, CI Digests & Observability

### Added
- **Unified Project Runtime Services (`ProjectRuntimeServicesTab.svelte`, `api/runtime_services.rs`, `agent/runtime_services.rs`):** Reconciles repository Compose files (`docker-compose.yml`/`.yaml`, `compose.yml`/`.yaml`), `rustops.toml` components, UI-generated components, RustOps-managed PostgreSQL/Redis infrastructure, and active Docker containers with clear origin & health states (`Running`, `Stopped`, `Missing`, `Orphaned`, `Drift`, `Degraded`, `Failed`), bounded stats concurrency, isolated per-service lifecycle actions (`start`, `stop`, `restart`, `recreate`, `pull`, `rebuild` using `--no-deps`), and sanitized runtime inspection.
- **Centralized Project Logs (`ProjectLogsPanel.svelte`, `/api/v1/projects/{id}/logs{,/stream}`):** Live SSE streaming and historical query across combined or per-service logs with pause/resume, search, service/level/timestamp filters, previous container logs, sanitized download, deployment correlation, crash timeline, and preserved secret redaction.
- **Native Managed Redis & Valkey (`migrations/0015_redis_and_storage.sql`, `RedisWizardPanel.svelte`, `api/redis_volumes.rs`, `agent/redis_storage.rs`):** First-class private Redis/Valkey support (`existing`, `dedicated`, `shared`, `external`, `unix`, `valkey`), automatic repository Redis/Valkey detection regardless of Compose service name (`cache`, `redis`, `queue`, `session-store`) preventing duplicate provisioning (`409 duplicate_redis_prevented`), 13 live Redis metrics (`parse_redis_info_all`), connection testing, password rotation, persistent backup/restore, and safe mode migration.
- **Advanced `rustops.toml` Manifest & Provenance Preview (`compose.rs`, `manifest.rs`, `api/manifest.rs`):** Backwards-compatible `[services.redis]`, extended `[[components]]` (CPU/RAM limits & reservations, restart policy, healthchecks, `depends_on_conditions`, `env_allowlist`, `:ro` named volumes, graceful shutdown, pull policy, replicas), new healthcheck kinds (`docker_native`, `redis_ping`, `postgres_ready`, `unix_socket`), selective sidecar network isolation (sidecars like `cache` stay off shared/stack bridges unless explicitly linked), and `/manifest/validate` + `/manifest/preview` provenance APIs.
- **GitHub Actions & Image-Aware Deployment Reliability (`migrations/0016_ci_deploy_reliability.sql`, `deploy_ci.rs`, `DeployPolicyAndDryRun.svelte`, `api/paas.rs`):** Supports `git_push`, `github_workflow` (`workflow_run`), `container_registry` (`package`/`registry_package`), `manual`, and `scheduled` triggers; `waiting_for_ci` gating; out-of-order/cancelled build handling; immutable image digest resolution, persistence & digest-pinned rollback (`docker-compose.rustops-digests.yml`); non-destructive **Dry-Run** preview (config/image/masked-env diff, dependency readiness, resource estimate); deployment comparison; and **Single-Instance Polling Guard** for Telegram polling bots.
- **Service Health, Self-Healing, Bounded Metrics, Interactive Topology & Multi-Channel Alerts (`migrations/0017_health_metrics_alerts.sql`, `observability.rs`, `Monitoring.svelte`, `Topology.svelte`, `Alerts.svelte`):** Per-service health policies distinguishing required vs optional (`Degraded`) dependencies, bounded exponential-backoff auto-recovery with crash-loop/OOM detection, maintenance mode, and `intentionally_stopped` protection; bounded SQLite historical metrics (`5m`–`30d`) with dynamic rollups and retention pruning; interactive dependency graph with drift/missing-dep detection and selective private linking; and deduplicated, cooldown-governed Telegram/Discord/Webhook/Email alerting with automatic test-mode suppression.
- **Dedicated Volumes & Storage Management (`Volumes.svelte`, `/api/v1/volumes/*`):** Lists Docker volumes with project ownership, attached containers, mount paths, storage usage, backup status, and orphaned status; provides backup, restore, migrate, cleanup preview with estimated reclaimable space, explicit confirmation for prune, and hard protection against deleting persistent database/application volumes.
- **`selfl8py-userbot` Compatibility Verification & Documentation:** Verified end-to-end against `selfl8py-userbot` (`selfl8-server` + private Unix-socket Redis `cache` + shared PostgreSQL + isolated App Stack) with zero extra repository config, and added [`docs/rustops-toml.md`](docs/rustops-toml.md), [`docs/api.md`](docs/api.md), and [`docs/upgrading-v2.4.md`](docs/upgrading-v2.4.md).

## [2.3.1] - 2026-12-14 — App Stack Alias Sync, Network Drift Detection & Compose Override Fixes

### Fixed
- **Preserve `rustops.toml` `[network].alias` in Database Wizard & Deploy Sync (`DatabaseWizardModal.svelte`, `jobs/deploy.rs`):** Stops pre-filling `project.slug` into `network_alias` (which permanently shadowed manifest aliases like `alias = "drive"` in SQLite), omits `network_alias` when `shared_network` is disabled so isolated stack aliases are never wiped, and validates `m.network.alias` directly during post-deploy sync.
- **Detect Stack `network_mode` & Project `shared_network` Drift (`db/stacks.rs`, `db/services.rs`):** Marks deployed members' `active_env_fingerprint` as stale (`stale:network_mode` / `stale:network_config`) whenever a stack switches between `shared` and `isolated` or a project toggles `shared_network`, ensuring UI drift badges and **Smart Stack Deploy** redeploy containers onto the updated Docker network instead of skipping them.
- **Enforce Stack-Scoped Alias Uniqueness on Project Create/Update (`api/services.rs`):** Checks `ProjectRepo::find_alias_conflict` in `POST /api/v1/projects` and `PATCH /api/v1/projects/{id}` when assigning `stack_id` or updating `network_alias`, returning `409 Conflict` (`alias_conflict`) on sibling collisions.
- **Preserve RustOps Compose Project & Network Override in `Runtime::Compose` (`crates/rustops-agent/src/runtime/mod.rs`):** Passes `-p rustops-<slug>` and `-f docker-compose.rustops-network.yml` for RustOps release compose actions (`start`/`stop`/`restart`) and `logs` triggered from Services.

## [2.3.0] - 2026-12-14 — Real Deploy Cancellation, Queued Deploy Cleanup & BuildKit Acceleration

### Added
- **Deploy Cancellation & Queue Management API (`POST /api/v1/deployments/{id}/cancel`, `DELETE /api/v1/deployments/{id}`, `POST /api/v1/deployments/clear-queued`):** Cancel active or queued deployments, delete individual `queued`/`cancelled`/`failed`/`rolled_back` deployment records (preserving `succeeded` release history with `409 Conflict`), and bulk-clear all queued deployments globally or scoped to a single `project_id`.
- **Real Child-Process Cancellation in `rustops-agent` & `rustops-server` (`ops.rs`, `server.rs`, `deploy/mod.rs`, `deploy/git.rs`, `jobs/deploy.rs`, `jobs/stack_deploy.rs`):** Tracks `StageRelease` and `ActivateRelease` in `OperationRegistry` by `request_id` (including prefix matching for `stack.deploy` members), spawns `git clone`, `docker compose up -d --build`, and `systemd-run` with `kill_on_drop(true)` and immediate child termination on `CancelOperation`, and aborts `stack.deploy` steps cleanly on cancellation.
- **Deployments & Projects UI Queue Controls (`Deployments.svelte`, `Projects.svelte`):** Added **Cancel**, **Remove**, and **Clear Queued (N)** actions with per-row busy guards and live SSE updates in both `/deployments` and **Project → Deployments**.
- **Updated `rustops-ready` Skill (`skills/rustops-ready/SKILL.md`):** Updated to `v2.3+` covering `v2.2` Database Operations & Built-in Cron Jobs, `v2.3` BuildKit caching + Rust/Go cache-mount guidance, and real deploy cancellation / queue cleanup.

### Fixed & Improved
- **Deployment/Job Cancellation Sync & Race Guard (`jobs/mod.rs`, `db/deploy.rs`):** Cancelling a `project.deploy` job from `/jobs` now syncs the linked `deployments` record to `cancelled` (no orphaned `queued` rows), dispatches `CancelOperation` asynchronously without blocking the HTTP cancel request, and guards `DeploymentRepo::update_progress` with `AND state != 'cancelled'` so racing unwinds cannot overwrite a cancelled deploy.
- **Faster Deploy Builds (`crates/rustops-agent/src/deploy/mod.rs`):** Explicitly enables `DOCKER_BUILDKIT=1` and `COMPOSE_DOCKER_CLI_BUILD=1`, persists `XDG_CACHE_HOME` under `<base_root>/.docker-cache`, preserves source file `mtime` during `copy_dir_no_symlinks` release staging, and adds `--prefer-offline --no-audit --no-fund` to auto-generated Node.js Dockerfiles.
- **Faster Local Dev Builds (`Cargo.toml`):** Sets portable `[profile.dev] debug = "line-tables-only"` to shrink debuginfo size and link time while keeping full file:line backtraces.

## [2.2.0] - 2026-12-14 — Database Operations Suite & Built-in Cron Jobs

### Added
- **Durable PostgreSQL Migration (`POST /api/v1/projects/{id}/database/migrate-target`, `jobs/db_migrate.rs`):** Migrate project databases between **Shared PostgreSQL**, **Dedicated PostgreSQL**, and **External PostgreSQL** via a durable `database.migrate` background job (optional brief app stop, `pg_dump -Fc` rollback backup, target provisioning, `pg_restore --no-owner --no-privileges` with automatic `public` schema/table/sequence ownership reassignment, encrypted `DATABASE_URL` update, and optional redeploy). Source databases are preserved until explicitly dropped.
- **Direct SQLite & PostgreSQL Upload/Seed (`upload-sqlite`, `upload-postgres`):** Stream `.db`/`.sqlite`/`.sqlite3` files (up to 512 MiB in `O(1)` memory, `SQLite format 3\0` magic-byte validation) directly into a project's persistent `rustops_sqlite_<slug>` volume via `alpine:3` stdin streaming (compatible with `ProtectSystem=strict`, pre-overwrite snapshot, stale `-wal`/`-shm` cleanup, auto-configures `db_mode = "sqlite"` and env var). Upload PostgreSQL `.dump` (`PGDMP`) or `.sql` backups directly onto a project (auto-provisioning managed Postgres when needed).
- **SQLite Volumes & Backups Management (`/api/v1/infra/sqlite/*`, `Databases.svelte`):** Inspect managed `rustops_sqlite_*` volumes, create online snapshots, download `.db` backups, restore with confirmation, and delete old SQLite or PostgreSQL backups.
- **Cross-Project Connection String Sharing, Password Rotation & Safe Drop (`StackBuilderPanel.svelte`, `Databases.svelte`):** Audited masked-by-default Connection String reveal (`GET /api/v1/projects/{id}/database/connection`) with Internal URL, App Stack `${{alias.DATABASE_URL}}` reference, and `rustops-shared` attachment guidance (zero public DB ports); 1-click managed Postgres password rotation (`ALTER ROLE` + encrypted `SecretRepo` update); and typed-confirmation Safe Drop DB (`POST /api/v1/infra/postgres/drop`) with optional pre-drop backup and dedicated container/volume removal.
- **Built-in Cron Jobs (`migrations/0014_cron_jobs.sql`, `/api/v1/cron-jobs/*`, `CronJobs.svelte`):** In-process 15s UTC scheduler (`CronScheduler`) with zero-dependency 5-field cron parser (`*`, `*/n`, ranges, lists, `@hourly`/`@daily`/`@weekly`/`@monthly`), live next-5-runs preview, minute-bucket idempotency, overlap prevention (`prevent_overlap`), manual **Run Now**, run history viewer, and support for `project_command`, `postgres_backup` (with `retention_count` pruning), and `sqlite_backup` (with `retention_count` pruning).

## [2.1.0] - 2026-12-14 — Private Container Registry Auth, Stack Isolation & Healthcheck Hardening

### Added
- **Native Private Container Registry Authentication (`migrations/0013_registry_credentials.sql`, `/api/v1/registry-credentials/*`):** Store encrypted GHCR, Docker Hub, and custom container registry credentials (`XChaCha20-Poly1305`) with optional Global Default fallbacks, per-project registry selector, and **"Reuse project's GitHub Git Credential for `ghcr.io`"** toggle under **Credentials & Registries** and **Project → Git & Webhook (Settings)**.
- **Ephemeral Scoped Docker Auth in `rustops-agent` (`crates/rustops-agent/src/deploy/mod.rs`):** Passes decrypted registry auth strictly over the authenticated server → agent `ActivateRelease` RPC (never written to `.env` or repo release directories), writes a per-activation `0600` `$DOCKER_CONFIG/config.json` (normalizing `docker.io` → `https://index.docker.io/v1/`), redacts raw and base64 tokens from logs, and zeroes + deletes the scoped auth directory automatically on drop (success or failure).
- **Configurable SQLite URL Format & Failed Healthcheck Crash Logs (`migrations/0012_sqlite_format.sql`):** Supports explicit SQLite URL formatting (`file:`, `sqlite:///`, `sqlite+aiosqlite:///`, raw path) in `rustops.toml` and the Database Wizard, and automatically captures redacted container crash logs before rollback when a healthcheck fails.
- **Deploy Order in `+ New Project` (`web/src/routes/Projects.svelte`):** Exposes optional `Deploy Order` (`1..=9999`) directly when assigning a new project to an App Stack and defaults Loopback Port to blank so `rustops.toml` ports are honored automatically.

### Fixed
- **Least-Privilege Isolated Stack DB Leg (`crates/rustops-server/src/jobs/deploy.rs`):** Isolated stack members using `[services.postgres]` in `rustops.toml` without `network.shared_network = true` now attach strictly aliasless DB-only legs to `rustops-shared` instead of leaking global aliases.
- **Manifest `port` & `alias` Sync for `${{alias.*}}` References (`crates/rustops-server/src/db/services.rs`, `deploy.rs`):** Syncs unset `port` and `network_alias` values from `rustops.toml` back into `projects` via `COALESCE` on successful deploy and aligns `RUSTOPS_SERVICE_ALIAS` before fingerprinting (preventing false `env_fingerprint` drift in `Deploy Changed`).
- **Healthcheck Startup Window & Stack Deploy HTTP Preservation (`deploy.rs`, `stack_deploy.rs`):** Stack deploys no longer override `rustops.toml` HTTP `/healthz` checks with TCP fallback, transient startup errors (`Connection refused`, `HTTP status 0/502/503`, timeouts) retry across the full manifest `timeout_secs` window, and agent RPC timeouts scale to `probe_timeout_secs + 5s`.

## [2.0.0] - 2026-12-14 — App Stacks 2.0 (Multi-Repo Stacks, Isolated Stack Networks, `${{alias.PROP}}` Reference Variables & Smart Ordered Deploy)

### Added
- **App Stacks Data Model & API (`migrations/0011_project_stacks.sql`, `/api/v1/stacks/*`):** Group 2+ independent Git repositories into a named **App Stack** with ordered `deploy_order`, encrypted Stack Shared Secrets (`stack_secrets`, `XChaCha20-Poly1305`), `ON DELETE SET NULL` safe detach, and both stack-level and per-project lifecycle controls (`POST /api/v1/projects/{id}/{start|stop|restart}` + `POST /api/v1/stacks/{id}/{start|stop|restart}` with reverse-order `stop`).
- **Least-Privilege Dual-Network Isolation (`rustops-stack-<slug>`):** Isolated stacks get their own Docker bridge (`rustops-stack-<slug>`) created/cleaned by `rustops-agent`, with stack-scoped DNS aliases (eliminating cross-stack alias collisions and fixing global `network_alias` collision checks). Managed PostgreSQL members attach an aliasless DB-only leg to `rustops-shared`.
- **Cross-Project Reference Variables & Drift Detection (`deploy/env_resolver.rs`, `GET /api/v1/projects/{id}/env-references`):** Single-pass same-stack `${{shared.KEY}}` and `${{alias.INTERNAL_URL|HOST|PORT|HOSTPORT|PUBLIC_URL|<SECRET>}}` resolution (e.g. `${{api.DATABASE_URL}}`), log redaction, automatic topology wiring extraction, and SHA-256 `active_env_fingerprint` (`stale_env`) drift indicators.
- **VPS-Safe Sequential Smart Stack Deploy (`jobs/stack_deploy.rs`):** Deploys stack members strictly sequentially by `(deploy_order ASC, slug ASC)` with `git ls-remote` + `env_fingerprint` skipping in `smart` mode, `force` rebuild option, fail-fast healthcheck gating, and live SSE step progress.
- **Grouped Projects & Stacks UI (`StackCard.svelte`, `StackModals.svelte`, `ActionMenu.svelte`, `Projects.svelte`):** Unified `/projects` view with `Grouped / All` toggle, calm 1-row stack cards with progressive-disclosure `⋯` action menus (also applied to Project Detail & Supervisor headers), auto-rendered Wiring strip, live deploy progress rail, native `<dialog>` confirmations, 1-click `${{...}}` reference chips in Project → Environment, and renamed inner `Database & Services` tab.
- **Updated `rustops-ready` Skill (`skills/rustops-ready/SKILL.md`):** Documented `v2.0+` multi-repo App Stacks (`Scenario G`), isolated `rustops-stack-<slug>` dual networking, and `${{alias.*}}` / `${{shared.*}}` wiring.

### Fixed
- **Tailwind v4 `.table-row` Flex Collision (`app.css`, `StackCard.svelte`, `Supervisor.svelte`):** Separated non-table flex list rows into `.list-row` so row padding and horizontal alignment render properly across desktop and mobile (`375px`).
- **Motion & Popover Polish (`ActionMenu.svelte`, `app.css`):** Trigger-anchored `transform-origin` for `ActionMenu` popovers across all viewport widths, instant high-frequency row/tab/menu highlights, GPU-only focus styling, and `prefers-reduced-motion` coverage on `dialog::backdrop`.

## [1.9.0] - 2026-12-14 — Databases & Network Manager, 5-Mode Database Wizard, Persistent SQLite, Multi-Part Stacks & Migrations

### Added
- **Databases & Shared Network UI (`/databases` + `/api/v1/infra/*`):** Dedicated Infrastructure dashboard inspecting `rustops-postgres` (shared), `rustops-pg-*` (dedicated), database sizes & active connections, online `pg_dump -Fc` backups, direct `.dump` downloads, `<dialog>`-confirmed `pg_restore`, and a live visual map of `rustops-shared` container IPs and DNS aliases.
- **3-Step Database Wizard (`DatabaseWizardModal.svelte` + `POST /api/v1/projects/{id}/database/apply`):** Per-project wizard supporting 5 database modes — **Shared PostgreSQL**, **Dedicated PostgreSQL** (`rustops-pg-<slug>` with its own named volume), **Persistent SQLite** (auto-mounted `rustops_sqlite_<slug>` volume across immutable releases + Prisma/SQLAlchemy/raw path presets), **External Database URL**, and **No Database** — plus internal DNS alias config, migration presets, live `rustops.toml` preview, and immediate provisioning.
- **Multi-Part / Multi-Service Projects (`[[components]]` + `StackBuilderPanel.svelte`):** Define Docker Compose-like multi-part stacks (`api`, `worker`, `web`, `redis`, etc.) visually in **Project → Database & Stack** or in `rustops.toml`, with repo builds or prebuilt images, loopback ports, custom commands, named volumes (host binds blocked), `depends_on`, and primary DNS alias selection.
- **Schema Migrations (`[deployment].migrate_command` + `POST /api/v1/projects/{id}/migrate`):** Runs automatically inside the primary app container post-activate (with redacted logs) and on-demand via **Run Migration Now**.
- **Comprehensive `rustops-ready` Skill (`skills/rustops-ready/SKILL.md`):** Updated with a full decision matrix and ready-to-use `rustops.toml` templates covering every database, networking, migration, and multi-part stack scenario.

## [1.8.0] - 2026-12-14 — Shared Docker Networking & Managed PostgreSQL via `rustops.toml`

### Added
- **Shared Internal Docker Network (`rustops-shared`):** Projects can opt in via `[network] shared_network = true` and optional `alias = "<name>"` in `rustops.toml` (auto-enabled when managed PostgreSQL is requested). `rustops-agent` creates `rustops-shared` idempotently and attaches both single-`Dockerfile` stacks and custom `compose.yml` stacks (via non-invasive per-release `docker-compose.rustops-network.yml` overrides, with optional `[compose] service = "<name>"`) so projects talk over private internal DNS (`http://<alias>:<port>`).
- **Auto-Provisioned Shared PostgreSQL (`rustops-postgres`):** Setting `[services] postgres = true` (or `[services.postgres]` with custom `env`) in `rustops.toml` automatically boots a single memory-tuned `postgres:16-alpine` container on `rustops-shared` (volume `rustops_shared_pgdata`, no host port conflict, protected by `PolicyEngine`), creates an isolated database and role (`app_<slug>_<6hex>`) with `REVOKE ALL FROM PUBLIC`, encrypts and stores `DATABASE_URL` in project secrets, and injects it before `[env].required` validation. Manual external `DATABASE_URL` values are preserved without overwriting.
- **Cross-Project Guardrails:** Reserved infrastructure DNS aliases (`rustops-*`, `postgres`, `localhost`, etc.) and cross-project slug alias collisions are blocked at manifest/deploy time, and database credentials are redacted prior to agent RPC calls.
- **Updated `rustops-ready` Skill (`skills/rustops-ready/SKILL.md`):** Documented `v1.8+` shared networking, `[compose].service`, and managed PostgreSQL provisioning.

## [1.4.0] - 2026-12-13 — In-Panel Update Checker & Verified 1-Click Self-Update

### Added
- **Update Checker (`GET /api/v1/system/update/check`):** Compares running version against latest GitHub Release (`l8PYGIT/RustOps`), displays a non-intrusive update badge in the sidebar when a newer version is available, and provides a **Panel Updates** card on Overview with release notes link and manual **Check for Updates**.
- **Verified 1-Click Self-Update (`POST /api/v1/system/update/apply` → `AgentOperation::SelfUpdate`):** Hardcoded official repo (`l8PYGIT/RustOps`) in `rustops-agent`, strict semver tag validation, TLS 1.2+ download, mandatory `SHA256SUMS.txt` verification before extraction, atomic binary install (`install -m 0755`), unit refresh + `systemctl daemon-reload`, detached post-reply service restart, and automatic browser reconnect/reload.
- Added `-/usr/local/bin` to `ReadWritePaths` in `packaging/systemd/rustops-agent.service` so future updates run directly from the panel without CLI access.

## [1.3.2] - 2026-12-13 — Live `.env` Load, Edit & Sync

### Added
- **Load & Edit Existing `.env` (`GET /api/v1/projects/{id}/secrets/dotenv` + `replace_all` sync on `POST /api/v1/projects/{id}/secrets/bulk`):** Click **Load Current .env** inside **Project → Environment → Bulk .env Editor** to load decrypted runtime variables into the editor (audited without logging values, excluding `GIT_TOKEN`/`WEBHOOK_SECRET`), edit or remove lines freely, and click **Save .env** with optional **Replace all** sync.

## [1.3.1] - 2026-12-13 — Docker BuildKit `ProtectHome` Fix & Bulk `.env` Editor

### Fixed
- **Docker Compose builds under systemd `ProtectHome=yes` (`crates/rustops-agent/src/deploy/mod.rs`):** Sets private writable `HOME`, `DOCKER_CONFIG`, `XDG_CONFIG_HOME`, and `XDG_CACHE_HOME` under `/run/rustops-agent/docker-home` (`0700`) before running `docker compose up -d --build`, eliminating `mkdir /root/.docker: read-only file system` without weakening systemd hardening.

### Added
- **Bulk `.env` Editor (`POST /api/v1/projects/{id}/secrets/bulk` + `Projects.svelte`):** Paste full `.env` files (supports `# comments`, `export KEY=VAL`, quoted values, and `=` inside values) to encrypt and import up to 200 variables at once, with live variable count and immediate plaintext clear on import.

## [1.3.0] - 2026-12-13 — GitHub/GitLab Repo Auto-Import & `rustops.toml` Manifest Engine

### Added
- **Automatic Repository Listing (`GET /api/v1/credentials/{id}/repos`):** Selecting a saved GitHub or GitLab credential in **Projects → + New Project** automatically loads accessible repositories (auth header sent strictly over `curl --config -` stdin — never CLI args or logs) with instant search and 1-click **Import** that auto-fills Name, Slug, Repository URL, and default Branch.
- **Live `rustops.toml` Manifest Auto-Apply (`crates/rustops-protocol/src/manifest.rs`, `crates/rustops-server/src/jobs/deploy.rs`):** Projects can now commit a `rustops.toml` (`schema_version = 1`) declaring `[project].runtime`, `[network].port`, `[compose].file`, `[healthcheck]` (`type`, `path` or `target`, `timeout_secs`), `[env].required` (fails fast before build if any required secret is missing), and `[deployment].rollback_on_failure`.
- **Updated `rustops-ready` Skill (`skills/rustops-ready/SKILL.md`):** Now generates and validates `rustops.toml` manifests alongside Dockerfiles, loopback Compose files, `.dockerignore`, and `.env.example`.

## [1.2.0] - 2026-12-13 — Reusable Git Credentials & `rustops-ready` Skill

### Added
- **Reusable Encrypted Git Credentials (`migrations/0007_credentials.sql`, `api/credentials.rs`, `db/credentials.rs`):** Save GitHub, GitLab, Gitea, or Generic Git Personal Access Tokens once (`XChaCha20-Poly1305` encrypted at rest, never returned to the browser or logged) and link any number of projects via `credential_id` (with `ON DELETE SET NULL` safe detach, token rotation, and automatic provider username defaults like `x-access-token` / `oauth2`).
- **Credentials Management UI (`web/src/routes/Credentials.svelte`) & Projects Selector (`web/src/routes/Projects.svelte`):** Dedicated `/credentials` view with add, rotate, linked project counts, and inline delete confirmation, plus a `Saved Git Credential` dropdown in both `+ New Project` and `Project Detail → Git & Webhook`.
- **Agent Skill (`skills/rustops-ready/SKILL.md`):** Portable workflow and checklist for preparing any web/API/bot repository for clean, zero-friction deployment on RustOps.

## [1.1.0] - 2026-12-13 — Real Git-to-Deploy PaaS & Projects UI

### Added
- **Real Git Cloner (`crates/rustops-server/src/deploy/git.rs`):** Shallow argv-only `git clone` into `/var/lib/rustops/staging/<slug>/<release_id>`, real `commit_sha` capture, optional private repository auth via encrypted `GIT_TOKEN` passed strictly via `GIT_CONFIG_*` environment variables (never CLI args, URLs, or logs), URL/branch option-injection guards, and automatic staging cleanup.
- **Auto-Detect Runtime & Real Docker/Compose/Static Activation (`crates/rustops-agent/src/deploy/mod.rs`):** Auto-detects `docker-compose.yml`/`compose.yml`, `Dockerfile`, Node.js (`package.json`), Static (`index.html`), and Python (`pyproject.toml`/`requirements.txt`), generates security-validated loopback-only Compose manifests (`127.0.0.1:<port>`), runs real `docker compose -p rustops-<slug> up -d --build --remove-orphans`, and captures bounded build/runtime logs (`deployments.build_log`).
- **Project CRUD & Webhook Auto-Deploy (`migrations/0006_git_paas_projects.sql`):** `GET/PATCH/DELETE /api/v1/projects/{id}`, `POST /api/v1/projects/{id}/webhook-secret` (one-time secret generation), and live HMAC-SHA256 webhook auto-deploy when `auto_deploy = true` and branch matches.
- **Projects & Project Detail UI (`web/src/routes/Projects.svelte`):** `+ New Project` form (Git URL, branch, runtime, port, healthcheck path, private PAT, auto-deploy) and 4-tab Project Detail view (**Deployments & Build Logs**, **Environment / Secrets**, **Git & Webhook**, **Domains**).
- **Verified One-Line Installer (`install.sh`):** Downloads latest (or pinned `RUSTOPS_VERSION`) Linux `x86_64` GitHub Release, verifies `SHA256SUMS.txt`, and runs `packaging/install.sh` idempotently.

### Fixed
- Fixed `rustops-agent` RPC timeout clamping so `StageRelease` and `ActivateRelease` honor `[build] timeout_secs` instead of truncating at `30s`.
- Fixed `packaging/systemd/rustops-agent.service` `ReadWritePaths` to permit optional `-/etc/nginx` and `-/etc/systemd/system` writes under `ProtectSystem=strict`.
- Fixed `packaging/install.sh` binary search path for extracted release archives and `rustops-server init-admin` post-install hint.

## [1.0.0] - 2026-12-13 — Production Release

### Summary
Completed full v0.1 → v1.0 roadmap with compile-time privilege separation, real Linux/Docker/Systemd integration, verified restore drills, hardened PaaS primitives, and measured **16.51 MiB combined idle RSS** (`rustops-agent` 6.17 MiB + `rustops-server` 10.34 MiB) on `--release` binaries.

### Milestones Included
- **v0.1 Foundation (`4c61d25`, `af013ab`)**
  - 4-crate Cargo workspace (`rustops-protocol`, `rustops-agent`, `rustops-server`, `rustops-cli`) enforcing compile-time dependency separation.
  - Length-prefixed JSON RPC v1 (`1 MiB` hard cap) over `/run/rustops-agent/agent.sock` with `SO_PEERCRED` and root-owned `/etc/rustops/policy.toml`.
  - Unprivileged Axum 0.8 HTTP API (`{id}` routing, `X-Request-Id`, JSON 404 on `/api/*`), local `/run/rustops/cli.sock` (`SO_PEERCRED`), SQLite WAL split-pool (`writer=1`, `reader=4`), Argon2id `init-admin` (zero default creds), CSRF double-submit, `trusted_proxies`-aware rate limiting, durable job runner with crash reconciliation, shared SSE bus, and embedded Svelte 5 + Tailwind CSS v4 UI.
- **v0.2 Discovery (`6b9cf92`)**
  - Read-only adapters for Docker/Compose (`bollard`), Systemd (`zbus`), Supervisor XML-RPC, `/proc/net/tcp{,6}` listening ports, Nginx sites, and bounded non-symlink filesystem scanning.
  - Deterministic `external_id` correlator (`discovery_items`, `dependencies`, Nginx `proxies_to` edges) preserving existing ownership on re-scan, `rustops scan`, and Discovery UI.
- **v0.3 Management (`b47c4c5`)**
  - Policy-Bounded Adopt (`POST /api/v1/services/{id}/adopt`, `POST /api/v1/projects/{id}/adopt`), hard ownership gate blocking mutations on `Discovered` services, per-service mutex lock, bounded log fetching with secret redaction (`redact.rs`), service metrics, CLI `service`/`projects`/`logs`, and Services UI.
- **v0.4 Git & Deploy (`e6ffab7`)**
  - Encrypted project secrets at rest (`XChaCha20-Poly1305` with unique 24-byte nonces), staging secret scanner, schema-v1 `rustops.toml` manifest validator, SSRF-safe healthcheck validator blocking cloud metadata/public IPs, Docker Compose security validator (`no privileged`, `no host namespace`, `no docker.sock`), `systemd-run` constrained build slice (disabled by default via `enabled_on_host = false`), atomic `current` symlink swap, automatic rollback on failed healthcheck, CLI `deploy`/`rollback`, and Deployments UI.
- **v0.5 Backup & Cleanup (`67f648b`)**
  - WAL-safe online SQLite backups (`VACUUM INTO`), SHA-256 checksums, isolated restore verification drills (`PRAGMA integrity_check` + schema probe), dry-run cleanup planner with expiry/staleness rejection (`409 Conflict`) and hard volume/database deletion protection (`403 Forbidden`), CLI `backup`/`cleanup --dry-run`, and Backups UI.
- **v0.6 PaaS (`759a5db`)**
  - Scoped Nginx include generator with strict RFC hostname & loopback upstream validation, atomic `nginx -t` validation + rollback on error, Certbot renewal status audit, constant-time HMAC-SHA256 signed webhooks with persistent delivery replay protection (`409 Conflict`), and Domains UI.
- **v1.0 Production Gate**
  - Version bump to `1.0.0`, release binary build & real idle RSS benchmark (`16.51 MiB` total), full 8-view Playwright E2E verification on `--release` binaries, and updated operator documentation.
