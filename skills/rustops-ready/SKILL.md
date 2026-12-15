---
name: rustops-ready
description: Prepare, audit, and adapt any software project (Node.js, Vite/SPA, Next.js, Python/FastAPI/Bot, Go, Rust, Static, or Docker Compose / multi-part & multi-repo stacks) for clean, zero-friction Git deployment on RustOps (`v2.4+`), including generating a validated rustops.toml manifest covering PostgreSQL, SQLite, and Native Managed Redis/Valkey (`[services.redis]`, auto-detected repo Redis/Unix sockets with duplicate prevention), extended `[[components]]` resource/health/volume specs, Runtime Services & Centralized Logs, Volumes management, CI/GitHub Actions & image-digest triggers with Dry-Run and Telegram polling-bot single-instance guard, Self-Healing health policies, Historical Monitoring, Interactive Topology with sidecar network isolation, Multi-Channel Alerts, BuildKit-cached Dockerfiles, multi-repo App Stacks (`rustops-stack-<slug>`), `${{...}}` references, and private GHCR/Docker Hub/custom registry auth. Use when the user asks to make a repo ready for RustOps, fix a failed or slow RustOps deploy, configure Redis/Postgres/SQLite, wire App Stacks, pull private GHCR/Docker Hub images, configure GitHub Actions/digest deploys, or prepare a project for self-hosted Git-to-Deploy on a Linux VPS.
---

# RustOps-Ready Project Adaptation (`v2.4+`)

## Overview

Prepare any single repository—or set of interconnected repositories—so it passes every RustOps security gate, declares its exact runtime, port, subdomain, database mode (**Shared PostgreSQL**, **Dedicated PostgreSQL**, **Persistent SQLite**, **External DB**, or **None**), networking (`rustops-stack-<slug>` isolated App Stacks or global `rustops-shared`), single-repo `[[components]]` (or `compose.yml` with public or private GHCR/Docker Hub/custom registry images), post-deploy `migrate_command`, healthcheck, and required secrets in **`rustops.toml`**, builds fast with Docker BuildKit caching on constrained Linux VPS hosts (e.g. 2 vCPU / 3.7 GiB RAM), and persists state safely across immutable releases.

## How RustOps Deploys a Repository (`v2.4+`)

1. `rustops-server` shallow-clones the configured branch into `/var/lib/rustops/staging/<slug>/<release_id>` using the project's attached **Saved Credential** (GitHub/GitLab repos can be imported directly from **Projects → + New Project**).
2. `rustops-server` resolves the project's effective environment in memory (**Auto-injected Stack vars** `RUSTOPS_STACK` / `RUSTOPS_SERVICE_ALIAS` < **Stack Shared Env** < **Project Secrets**, excluding `GIT_TOKEN`/`WEBHOOK_SECRET`), expanding single-pass `${{shared.KEY}}` and same-stack `${{alias.INTERNAL_URL|HOST|PORT|HOSTPORT|PUBLIC_URL|<SECRET>}}` references and adding all resolved values to the log redactor.
3. `rustops-server` runs a **pre-deploy secret scan** on the cloned tree. Any leaked `.env`, private key, or API token **blocks the deploy**.
4. If **`rustops.toml`** exists at the repo root (non-symlink), `rustops-server` parses and validates it and merges it with any explicit UI overrides configured in **Project → Database & Services** (Database Wizard & Multi-Part Services Builder):
   - **Shared PostgreSQL** (`[services] postgres = true` or `mode = "shared"`): boots the single memory-tuned `rustops-postgres` container on `rustops-shared` (volume `rustops_shared_pgdata`, no host port conflict), creates an isolated database and role (`app_<slug>_<6hex>`) with `REVOKE ALL FROM PUBLIC`, encrypts & saves `DATABASE_URL` in project secrets, and injects it **before** `[env].required` validation.
   - **Dedicated PostgreSQL** (`[services.postgres] mode = "dedicated"`): boots an isolated per-project `rustops-pg-<slug>` container with its own named volume `rustops_pg_<slug>`, creates `app_<slug>_<6hex>`, and injects encrypted `DATABASE_URL`.
   - **Persistent SQLite** (`[services] sqlite = true` or `[services.sqlite]`): mounts named Docker volume `rustops_sqlite_<slug>` onto the parent directory (default `/data`) across single-`Dockerfile`, multi-part `[[components]]`, and custom `compose.yml` stacks, and injects the configured SQLite URL format (`format = "file"` → `file:<path>`, `"sqlite"` → `sqlite://<path>`, `"sqlalchemy"` → `sqlite:///<path>`, `"raw"` → `<path>`; defaults to `file:` for `*_URL` keys and `raw` otherwise) before `[env].required`.
   - **External DB override**: if the user manually sets an external `DATABASE_URL` (or selects **External** in the Database Wizard), managed provisioning is skipped and the external URL is preserved.
   - **Native Managed Redis / Valkey (`v2.4+`):** Declare `[services.redis]` (`mode = "dedicated" | "shared" | "unix" | "external" | "existing"`, `engine = "redis" | "valkey"`, private by default with zero host ports and no unrestricted command console) OR ship your own Redis/Valkey service in `docker-compose.yml` (under any name such as `cache`, `redis`, `queue`, or `session-store`). RustOps auto-detects repository Redis services (including Unix sockets with `--port 0`, `--maxmemory`, eviction, and persistence flags) and prevents duplicate provisioning automatically.
   - **Least-Privilege Dual Networking & Sidecar Isolation (App Stacks, `v2.4+`):** When a project belongs to an **isolated App Stack** (`network_mode = "isolated"`), RustOps creates & attaches an isolated Docker bridge **`rustops-stack-<stack_slug>`** with stack-scoped DNS alias (`http://<alias>:<port>`), so two stacks (`shop-prod` & `shop-staging`) can both use `alias = "api"` without colliding. Only the primary service (and explicitly selected consumers) attach to `rustops-stack-<slug>` or `rustops-shared`; sidecars such as private Redis (`cache`) stay isolated on the project's default network unless explicitly linked in **Topology**. If the member also uses Managed PostgreSQL, RustOps attaches an **aliasless DB-only leg** to `rustops-shared` without exposing the service globally.
   - Fails fast if any key in `[env].required` is still missing, or if `[network].alias` uses a reserved name (`shared`, `rustops-*`, `postgres`, `localhost`, etc.) or collides within its network scope (stack-scoped for isolated stacks; global for `rustops-shared`).
5. `rustops-agent` copies files (skipping `.git`, `.venv`, `target`, `node_modules`, and symlinks, while preserving source file `mtime` so Docker layer caches stay warm across immutable releases) into `/srv/rustops/stacks/<slug>/releases/<release_id>/`, writes resolved runtime secrets to `.env` (`0600`), generates `docker-compose.rustops.yml` (for `[[components]]`, `Dockerfile`, Node, or Static) or `docker-compose.rustops-network.yml` (non-invasive override for custom `compose.yml` attaching `rustops-stack-<slug>`, `rustops-shared`, and/or `rustops_sqlite_<slug>`), validates Compose security policy, swaps the `current` symlink atomically, and runs `docker compose -p rustops-<slug> up -d --build --remove-orphans` with `DOCKER_BUILDKIT=1`, `COMPOSE_DOCKER_CLI_BUILD=1`, persistent BuildKit/CLI cache under `<base_root>/.docker-cache`, and an isolated writable Docker home under `/run/rustops-agent/docker-home`.
   - **Private Container Registry Auth (`v2.1+`):** When pulling private images from GHCR (`ghcr.io`), Docker Hub (`docker.io` → `https://index.docker.io/v1/`), or custom registries, `rustops-server` resolves encrypted credentials in precedence order (**Global Default registry credentials** < **Project's GitHub Git Credential reused for `ghcr.io`** < **Project's explicit `registry_credential_id`**) and passes them strictly over the authenticated `ActivateRelease` RPC (never in `.env` or repo files). `rustops-agent` writes an ephemeral per-activation `0600` `$DOCKER_CONFIG/config.json`, redacts raw & base64 tokens from logs, and zeroes + deletes the scoped auth directory immediately after `docker compose` exits.
   - **CI/CD Workflow & Image-Digest Deploys (`v2.4+`):** Under **Project → Git & Webhook**, set trigger mode to **Successful GitHub Actions workflow** (`workflow_run`) or **Container image publication** (`package`) so RustOps enters `waiting_for_ci` instead of pulling stale `:latest` images mid-build, persists resolved immutable `sha256:` image digests for digest-pinned rollback, and enforces **Single-Instance Polling Guard** on Telegram polling bots (preventing competing polling containers).
   - **Real Deploy Cancellation & Queue Control (`v2.3+`):** Active or queued deployments can be cancelled directly from **Deployments** or **Project → Deployments** (immediately killing in-flight `git clone` or `docker compose` builds in `rustops-agent` and syncing `jobs` + `deployments` to `cancelled`), and stale `queued`/`cancelled`/`failed` entries can be removed individually or bulk-cleared via **Clear Queued**.
6. **Post-Activate Migrations:** If `[deployment].migrate_command` (or the UI Wizard migration command) is set, RustOps runs it inside the primary container (`docker compose exec -T <primary> sh -lc "<cmd>"`) with redacted logs. You can also trigger it on-demand via **Project → Database & Services → Run Migration Now**.
7. **Healthcheck, Crash Logs, Manifest Sync, Fingerprint & Auto-Rollback:** Optional SSRF-safe HTTP/TCP/Process healthcheck runs, retrying transient startup errors (`Connection refused`, `Connection reset`, `HTTP status 0/502/503`, timeouts) across the full `[healthcheck].timeout_secs` window (up to 30s, preserved during Stack Deploys). On success, RustOps syncs unset `port` and `network.alias` defaults from `rustops.toml` into the project record (so `${{alias.INTERNAL_URL}}` resolves automatically) and records `active_env_fingerprint` (SHA-256) to detect **Env changed** drift later. On failure, `rustops-agent` captures the last 40 lines of `docker compose logs --no-color` (redacting project secrets), appends them to the deployment log, and then automatically rolls back to the previous release (without touching database schemas).
8. **Auto-Subdomain Nginx Provisioning:** If **Domains → Auto-Subdomain Defaults** is enabled (`base_domain`) and the project has a port, RustOps provisions `https://<subdomain-or-slug>.<base_domain>` with `nginx -t` validation and atomic rollback.
9. **Multi-Repo App Stack Orchestration (`Projects & Stacks`):** Related repositories grouped into an App Stack can be deployed & controlled **both independently** (per-project `Deploy / Start / Restart / Stop` and Git webhooks) **and together**:
   - **Deploy Changed (Smart):** Deploys members strictly sequentially in ascending `deploy_order` (protecting VPS RAM/CPU), checks `git ls-remote` + `env_fingerprint` to skip unchanged healthy members in <1s, and enforces **Fail-Fast** gating if an upstream member fails healthcheck.
   - **Force Rebuild All / Start All / Restart All / Stop All:** `Start` & `Restart` run in ascending `deploy_order`; `Stop` runs in **reverse descending order** (stopping consumers like bots/frontends before core APIs).

### Auto-Detection Order (`runtime = "auto"`)
1. `[[components]]` in `rustops.toml` (or UI **Multi-Part Stack Builder**) → generates multi-part `docker-compose.rustops.yml`
2. `rustops.toml` `[project].runtime` (if not `"auto"`)
3. `docker-compose.yml` / `docker-compose.yaml` / `compose.yml` / `compose.yaml` → **`compose`**
4. `Dockerfile` → **`docker`** (auto-generates `docker-compose.rustops.yml` mapping `127.0.0.1:<PORT>:<PORT>`)
5. `package.json` (no `Dockerfile`) → **`docker`** (Node 22 Alpine image)
6. `index.html` (no `package.json`/`Dockerfile`) → **`static`** (`nginx:alpine` mapping `127.0.0.1:<PORT>:80`)
7. `pyproject.toml` / `requirements.txt` → **`python`** (host builds disabled by default; **always ship a `Dockerfile` or `compose.yml`!**)

---

## Step-by-Step Adaptation Procedure

### 1. Audit the Repository First
Inspect the project root to identify:
- Language/framework (Vite/React/Svelte/Next.js, Express/Fastify/Hono, FastAPI/Django, Telegram/Discord bot, Go, Rust, static HTML).
- Whether it is **single-service** or **multi-part** (e.g. `api` + `worker` + `web` + `redis`).
- Which **database scenario** fits best (use the Decision Matrix below!).
- Whether it talks to **other RustOps projects** over internal API (`rustops-shared`).
- Whether it needs schema migrations (`prisma migrate deploy`, `alembic upgrade head`, `drizzle-kit migrate`, `manage.py migrate`), WebSockets, or large file uploads.
- Existing `rustops.toml`, `Dockerfile`, `compose.yml`, `.gitignore`, `.dockerignore`, and committed secrets.

### 2. Pass All Hard RustOps Security Gates (Non-Negotiable)

| Gate | What Fails in RustOps | Required Fix |
| :--- | :--- | :--- |
| **Secret Scanner** | Committed `.env`, `.env.*`, `*.pem`, `*.key`, `BEGIN PRIVATE KEY`, hardcoded `ghp_`/`github_pat_`/`sk-`/`AKIA`/`Bearer` tokens | Remove from repo, add to `.gitignore`, keep only `.env.example` with dummy placeholders (`CHANGE_ME`). |
| **Compose Policy** | `privileged: true`, `network_mode: host`, `pid: host`, `/var/run/docker.sock` or `/run/docker.sock` mounts | Remove all privileged/host-namespace directives and Docker socket mounts. |
| **Loopback Port Binding** | Publishing `"3000:3000"` publicly (`0.0.0.0`) or listening on `127.0.0.1` *inside* the container | Inside the container bind **`0.0.0.0:<container_port>`**; in `compose.yml` publish **`"127.0.0.1:<host_port>:<container_port>"`**. |
| **No Host Bind Volumes** | Using host bind paths like `./data:/data` or `/etc:/etc` in `[[components]].volumes` or `compose.yml` | Use **named Docker volumes** (`uploads:/data/uploads`) or `[services] sqlite = true` — every deploy creates a fresh release directory! |
| **No Symlink Escapes** | Symlinks pointing outside the repository root | Replace with real files or build-time copies (`copy_dir_no_symlinks` skips symlinks). |
| **Reserved Aliases** | Setting `[network].alias` to `shared`, `postgres`, `redis`, `localhost`, `rustops-*`, or colliding within the same network scope | Use a unique lowercase DNS label (e.g. `api`, `bot`, `web`, `drive`). Inside an isolated App Stack, aliases only need to be unique within that stack! |

---

### 3. Pick the Right Scenario & Generate `rustops.toml`

#### Scenario Decision Matrix

| Scenario | When to Use | RAM Impact | `rustops.toml` Setting |
| :--- | :--- | :--- | :--- |
| **1. Shared PostgreSQL** | Default for multi-project VPS (`self` + `drive`, APIs, SaaS apps) | ~15 MiB / app | `[services] postgres = true` (isolated DB + role on `rustops-postgres`) |
| **2. Dedicated PostgreSQL** | Heavy workload, strict lifecycle isolation, or separate Postgres tuning | ~64–80 MiB | `[services.postgres]` with `enabled = true, mode = "dedicated"` (`rustops-pg-<slug>`) |
| **3. Persistent SQLite** | Lightweight apps, Telegram bots, internal tools, zero DB server RAM | 0 MiB extra | `[services] sqlite = true` or `[services.sqlite] path = "/data/app.db"` |
| **4. External Database** | Supabase, Neon, AWS RDS, or host-installed Postgres/MySQL | 0 MiB local | Omit `[services]`, list `[env] required = ["DATABASE_URL"]` (or pick **External** in Wizard) |
| **5. Multi-Repo App Stack** | 2+ separate Git repos talking privately (`api` + `bot` + `web`), ordered deploy, shared env & `${{alias.*}}` refs | 0 MiB | Group in **Projects & Stacks → + New Stack** (`isolated`); set `[network] alias = "api"` (leave `shared_network = false` for isolation) |
| **6. Cross-Project Global API** | Standalone projects outside a stack calling each other on `rustops-shared` | 0 MiB | `[network] shared_network = true, alias = "drive"` on both standalone projects |
| **7. Single-Repo Multi-Part** | Monorepo or single repo needing `api` + `worker` + `web` + `redis` | Per part | `[[components]]` in `rustops.toml` (or custom `compose.yml`, or **Project → Database & Services**) |
| **8. Stateless / SPA** | Static Vite/React/Svelte site or stateless proxy | ~10 MiB | Omit `[services]` and `[env]`, set `[network] port = 8080` |
| **9. Worker / Bot (No HTTP)** | Polling Telegram/Discord bot or queue consumer | Minimal | Omit `[network]` & `[healthcheck]`, use `[services] sqlite = true`, `postgres = true`, or `${{api.DATABASE_URL}}` |

---

#### Complete `rustops.toml` Templates by Scenario

##### Scenario A — Shared PostgreSQL + Inter-Project API + Migrations (e.g. `self` calling `drive`)
```toml
schema_version = 1

[project]
name = "self"
runtime = "docker"

[network]
port = 3000
subdomain = "self"
websocket = true
max_body_size = "25m"
shared_network = true
alias = "self"           # sibling projects call http://self:3000

[services]
postgres = true          # isolated DB on shared rustops-postgres; auto-injects DATABASE_URL

[env]
required = ["DATABASE_URL", "JWT_SECRET"]

[healthcheck]
type = "http"
path = "/health"
timeout_secs = 5

[deployment]
rollback_on_failure = true
migrate_command = "npx prisma migrate deploy"
```
> Sibling project (`drive`) sets `alias = "drive"` and `port = 4000`; `self` calls `http://drive:4000` over `rustops-shared` directly with zero Nginx/internet overhead.

##### Scenario B — Dedicated PostgreSQL (Isolated Container per Project)
Use when a project should **not** share `rustops-postgres` with other projects:
```toml
schema_version = 1

[project]
name = "drive"
runtime = "docker"

[network]
port = 4000
subdomain = "drive"
max_body_size = "200m"
shared_network = true
alias = "drive"

[services.postgres]
enabled = true
mode = "dedicated"       # boots isolated rustops-pg-drive + volume rustops_pg_drive
env = "DATABASE_URL"     # optional custom key (default: DATABASE_URL)

[env]
required = ["DATABASE_URL"]

[healthcheck]
type = "http"
path = "/health"
timeout_secs = 8

[deployment]
rollback_on_failure = true
migrate_command = "alembic upgrade head"
```

##### Scenario C — SQLite with Persistent Named Volume
Never write SQLite to `./app.db` inside the release dir! Use `[services.sqlite]` so RustOps automatically mounts `rustops_sqlite_<slug>` onto `/data` across every deploy and rollback:
```toml
schema_version = 1

[project]
name = "notes-app"
runtime = "docker"

[network]
port = 3000
subdomain = "notes"

[services.sqlite]
enabled = true
path = "/data/app.db"    # parent dir /data is mounted to named volume rustops_sqlite_notes_app
env = "DATABASE_URL"
format = "file"          # optional: "file" (file:/data/app.db), "sqlite" (sqlite:///data/app.db), "sqlalchemy" (sqlite:////data/app.db), or "raw" (/data/app.db)

[env]
required = ["DATABASE_URL"]

[healthcheck]
type = "http"
path = "/health"
timeout_secs = 5
```
> Format presets (`[services.sqlite].format` or **Project → Database & Services → Database Wizard → URL Format**):
> - `file` → `file:/data/app.db` (Prisma / Drizzle; default when `env` ends with `_URL`)
> - `sqlite` → `sqlite:///data/app.db` (Rust SQLx / Go)
> - `sqlalchemy` → `sqlite:////data/app.db` (Python SQLAlchemy)
> - `raw` → `/data/app.db` (raw path consumers; default when `env` does not end with `_URL`)

##### Scenario D — External Database (Supabase / Neon / RDS / Host Postgres)
```toml
schema_version = 1

[project]
name = "analytics"
runtime = "docker"

[network]
port = 3000
subdomain = "analytics"

[env]
required = ["DATABASE_URL"]

[healthcheck]
type = "http"
path = "/health"
```
> Set `DATABASE_URL` manually in **Project → Environment** (or select **External Database URL** in the Database Wizard). Even if `[services] postgres = true` exists in `rustops.toml`, RustOps detects non-managed URLs and preserves them without overwriting.

##### Scenario E — Multi-Part / Multi-Service Project (`[[components]]` Compose-like Services inside One Repo)
Use for monorepos or single-repo apps with `api` + `worker` + `web` + `redis` without hand-writing a boilerplate `compose.yml` (or visually build the same services in **Project → Database & Services → Multi-Part Stack Builder**):
```toml
schema_version = 1

[project]
name = "drive"
runtime = "auto"

[network]
subdomain = "drive"
shared_network = true
alias = "drive"

[services.postgres]
enabled = true
mode = "dedicated"

[deployment]
rollback_on_failure = true
migrate_command = "npx prisma migrate deploy"

[[components]]
name = "api"
context = "./api"
dockerfile = "Dockerfile"
port = 4000
container_port = 4000
volumes = ["uploads:/data/uploads"]   # named volumes ONLY (no host bind paths!)
depends_on = ["redis"]
primary = true                        # gets rustops-shared DNS alias + migrations + auto-subdomain

[[components]]
name = "worker"
context = "./api"
dockerfile = "Dockerfile"
command = ["node", "dist/worker.js"]
depends_on = ["redis"]

[[components]]
name = "redis"
image = "redis:7-alpine"
volumes = ["redis_data:/data"]
```
> If the repo already has its own custom `compose.yml`, omit `[[components]]`, set `runtime = "compose"`, and optionally set `[compose] file = "compose.yml"` and `service = "api"` (which service gets the `rustops-shared` DNS alias and persistent SQLite volume).

##### Scenario F — Worker / Telegram Bot (No HTTP Port)
```toml
schema_version = 1

[project]
name = "alert-bot"
runtime = "docker"

[services.sqlite]
enabled = true
path = "/data/bot.db"
env = "DATABASE_PATH"

[env]
required = ["BOT_TOKEN", "DATABASE_PATH"]
```
> Omit `[network]` and `[healthcheck]` for polling bots without an HTTP server, and keep **Single-Instance Polling Guard** enabled under **Project → Git & Webhook** so rolling deployments never start two competing polling loops. If the bot has a webhook/admin HTTP endpoint, add `[network] port = 8000, subdomain = "bot"` and `[healthcheck] type = "http", path = "/health"`.

##### Scenario H — Native Managed Redis / Valkey (`[services.redis]`) & Extended `[[components]]` (`v2.4+`)
Use `[services.redis]` for private managed Redis/Valkey (no public ports; if `docker-compose.yml` already defines a Redis/Valkey service like `cache`, RustOps auto-detects it as `existing` and skips duplicate provisioning):
```toml
schema_version = 1

[project]
name = "media-api"
runtime = "auto"

[network]
port = 8080
alias = "media"

[services.postgres]
enabled = true
mode = "shared"

[services.redis]
enabled = true
mode = "unix"                    # existing | dedicated | shared | external | unix | valkey
engine = "redis"                 # redis | valkey
image = "redis:7.4-alpine"       # or "valkey/valkey:8-alpine"
connection = "unix"              # tcp | unix
maxmemory = "64mb"
eviction_policy = "allkeys-lru"
persistence = false              # false = cache-only; true = RDB/AOF on named volume
env_key = "REDIS_URL"
required = false                 # false => Degraded (not Failed) if Redis is unavailable

[[components]]
name = "api"
build = "."
port = 8080
primary = true
required = true
cpu_limit = "1.0"
memory_limit = "512m"
cpu_reservation = "0.25"
memory_reservation = "128m"
restart_policy = "unless-stopped"
stop_grace_period_secs = 20
pull_policy = "missing"
volumes = ["app_data:/data", "config_vol:/etc/app:ro"]
env_allowlist = ["DATABASE_URL", "REDIS_URL", "LOG_LEVEL"]

[components.depends_on_conditions]
worker = "service_started"

[components.healthcheck]
type = "http"                    # http | tcp | process | docker_native | redis_ping | postgres_ready | unix_socket
target = "http://127.0.0.1:8080/healthz"
interval_secs = 15
timeout_secs = 5
retries = 3

[[components]]
name = "worker"
build = "."
command = ["python3", "-m", "app.worker"]
required = false
memory_limit = "256m"
```
> See `docs/rustops-toml.md` for the complete schema reference, and validate before deploying via `POST /api/v1/projects/{id}/manifest/preview` (or **Runtime Services → Effective Config & Drift**).

##### Scenario G — Multi-Repo App Stack (`api` + `bot` / `web` in Separate Repositories)
When 2+ separate repos belong to one application (e.g. `shop-api` + `shop-bot` + `shop-web`), keep each repo clean and independent—do **not** set `shared_network = true` unless external standalone projects must reach it! Instead, group them in **Projects & Stacks → + New Stack** (`Isolated per-stack bridge`):

- **Repo #1 (`shop-api`, `deploy_order = 10`):** Owns the managed PostgreSQL database & migrations, declares `alias = "api"`:
```toml
schema_version = 1

[project]
name = "shop-api"
runtime = "docker"

[network]
port = 8080
subdomain = "api"
alias = "api"            # reachable by stack peers via http://api:8080 (isolated on rustops-stack-<slug>)

[services]
postgres = true          # RustOps adds an aliasless DB-only leg to rustops-shared automatically

[env]
required = ["DATABASE_URL", "JWT_SECRET"]

[healthcheck]
type = "http"
path = "/health"
timeout_secs = 5

[deployment]
rollback_on_failure = true
migrate_command = "npx prisma migrate deploy"
```
- **Repo #2 (`shop-bot`, `deploy_order = 20`):** Calls `shop-api` privately and (optionally) shares its database or Stack Shared Env—zero hardcoded URLs or copied passwords:
```toml
schema_version = 1

[project]
name = "shop-bot"
runtime = "docker"

[network]
port = 3000
alias = "bot"

[env]
required = ["BOT_TOKEN", "API_URL", "JWT_SECRET"]
```
- **Wiring inside RustOps UI:**
  1. In **Stack → Env**, set shared secrets once (e.g. `JWT_SECRET=...`) — inherited automatically by all stack members (project secrets override on collision).
  2. In **`shop-bot` → Environment**, click the 1-click Reference Chips to wire peers dynamically:
     - `API_URL=${{api.INTERNAL_URL}}` → resolves to `http://api:8080`
     - `PUBLIC_API_URL=${{api.PUBLIC_URL}}` → resolves to `shop-api`'s attached Nginx domain (`https://api.example.com`)
     - `DATABASE_URL=${{api.DATABASE_URL}}` → securely shares `shop-api`'s auto-provisioned Postgres URL (same-stack only, single-pass, redacted from logs)
     - Other built-ins: `${{api.HOST}}`, `${{api.PORT}}`, `${{api.HOSTPORT}}`, `${{shared.KEY}}`, plus auto-injected `RUSTOPS_STACK` & `RUSTOPS_SERVICE_ALIAS`.
  3. Use **Deploy Changed** on the Stack Card for sequential VPS-safe deploys (`#10 api` healthy → `#20 bot`), or deploy/start/restart/stop each repo independently anytime!

---

### 4. Choose & Add the Right Runtime Files

#### A. Frontend SPA (Vite / React / Svelte / Vue)
Do **not** rely on `npm start` (dev servers waste RAM). Add a multi-stage `Dockerfile` + `compose.yml` + `rustops.toml`:

```dockerfile
FROM node:22-alpine AS build
WORKDIR /app
COPY package*.json pnpm-lock.yaml* ./
RUN corepack enable && if [ -f pnpm-lock.yaml ]; then pnpm install --frozen-lockfile; elif [ -f package-lock.json ]; then npm ci; else npm install; fi
COPY . .
RUN if [ -f pnpm-lock.yaml ]; then pnpm build; else npm run build; fi

FROM nginx:alpine
COPY --from=build /app/dist /usr/share/nginx/html
RUN printf 'server {\n  listen 80;\n  root /usr/share/nginx/html;\n  index index.html;\n  location / { try_files $uri $uri/ /index.html; }\n}\n' > /etc/nginx/conf.d/default.conf
EXPOSE 80
```
Pair with `compose.yml`:
```yaml
services:
  app:
    build: .
    restart: unless-stopped
    ports:
      - "127.0.0.1:${PORT:-8080}:80"
```

#### B. Node.js Backend / Full-Stack (Express, Fastify, Hono, Next.js standalone)
- Read `process.env.PORT || 3000` and bind `0.0.0.0`.
- Add `GET /health` returning `200 OK` (`{ "status": "ok" }`).
- Ship a multi-stage `Dockerfile` running as `USER node` with `EXPOSE 3000` and `NODE_ENV=production`.
- Do **not** add a duplicate `postgres` service in `compose.yml` — declare `[services] postgres = true` (or `mode = "dedicated"`) in `rustops.toml` instead!

#### C. Python Web API or Bot (FastAPI, Flask, aiogram, python-telegram-bot)
Because host builds are off by default on RustOps (`enabled_on_host = false`), ship a lightweight `Dockerfile` + `rustops.toml`:

```dockerfile
FROM python:3.12-slim
WORKDIR /app
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1
COPY requirements.txt ./
RUN pip install --no-cache-dir -r requirements.txt
COPY . .
RUN useradd --system --no-create-home appuser && mkdir -p /data && chown -R appuser:appuser /app /data
USER appuser
EXPOSE 8000
CMD ["uvicorn", "main:app", "--host", "0.0.0.0", "--port", "8000"]
```
> Notice `mkdir -p /data && chown -R appuser:appuser /data` so non-root `appuser` can write to the mounted SQLite volume!

#### D. Rust & Go Builds (BuildKit Cache Mounts + VPS Memory Caps)
RustOps `v2.3+` always enables `DOCKER_BUILDKIT=1` and `COMPOSE_DOCKER_CLI_BUILD=1` and preserves file `mtime` across release staging. To avoid multi-minute recompiles or OOM kills on small VPS hosts:
- **Prefer prebuilt GHCR images** (`image: ghcr.io/<owner>/<app>:latest` + RustOps `v2.1+` private registry auth) for heavy Rust workspaces whenever CI builds are available.
- **When building on-host in Docker**, use BuildKit `--mount=type=cache` for package/build caches (e.g., `/usr/local/cargo/registry`, `/usr/local/cargo/git`, `/app/target` for Rust; `/go/pkg/mod`, `/root/.cache/go-build` for Go; `/root/.npm` or `/root/.local/share/pnpm/store` for Node), copy manifest/lockfiles before source code, and cap `ENV CARGO_BUILD_JOBS=2` on 2 vCPU / 4 GiB VPS hosts.

#### E. Always Add `.dockerignore` and `.env.example`
- `.dockerignore`: exclude `.git`, `.env*`, `node_modules`, `.venv`, `__pycache__`, `target`, `dist`, `*.db`, `*.sqlite*`, `*.log`.
- `.env.example`: document every key listed in `rustops.toml` `[env].required` (placeholder values only — never real secrets!).

---

### 5. Local Pre-Flight Verification (Before Handing Off)
Run before declaring the project RustOps-ready:
1. Verify no tracked secrets (`git ls-files` has no `.env`, `*.pem`, `*.key`, or hardcoded tokens).
2. Verify `rustops.toml` has `schema_version = 1`, valid alphanumeric `project.name`, valid single-label `network.subdomain` and `network.alias` (no reserved names like `shared`, `postgres`, `redis`, `localhost`, `rustops-*`), valid `network.max_body_size`, safe relative `compose.file`, valid `compose.service` matching a service in `compose.yml` (if set), valid `[services.postgres]` / `[services.sqlite]` / `[services.redis]` fields (private by default, subdirectory SQLite path like `/data/app.db`, never `/etc` or root `/`), valid `[[components]]` (named volumes with optional `:ro` only, valid `depends_on`/`depends_on_conditions`, valid `env_allowlist` keys, realistic VPS resource caps), single-line `[deployment].migrate_command`, `UPPER_SNAKE_CASE` keys in `[env].required`, and loopback/supported `[healthcheck]` (`http`, `tcp`, `process`, `docker_native`, `redis_ping`, `postgres_ready`, `unix_socket`).
3. Verify Compose policy: zero `privileged`, `network_mode: host`, `pid: host`, or `docker.sock` — no redundant local `postgres` container when using RustOps managed Postgres, and no duplicate managed Redis when the repo's `docker-compose.yml` already provides a private Redis/Valkey sidecar (which stays isolated off `rustops-shared`/`rustops-stack-*` automatically).
4. Verify container build & config locally if Docker is available (`docker compose config`, `docker build .`).

---

### 6. RustOps Setup Handoff Block
At the end of your work, always give the user the exact steps in RustOps:
- **Projects & Stacks → + New Project:** select their **Saved Git Credential** → click **Import** on the repository (or paste URL), leaving **Loopback Port** blank so `rustops.toml` applies automatically, and optionally assigning it straight to an existing **App Stack** with its **Deploy Order** (`1..=9999`, e.g. `10` for core API/drive, `20` for consumer).
- **For Private Docker Images (GHCR, Docker Hub, Custom Registries — `v2.1+`):**
  - Save credentials once under **Credentials & Registries → + Add Container Registry** (optionally marking a registry credential as **Global Default**), OR select a specific **Container Registry Credential** under **Project → Git & Webhook (Settings)**.
  - For private **GHCR (`ghcr.io`)** images on a GitHub repo, you can also simply check **"Reuse project's GitHub Git Credential for `ghcr.io`"** under **Project → Git & Webhook (Settings)** (requires `read:packages` on the GitHub PAT) — no manual `docker login` on the VPS needed!
- **For 2+ interconnected repositories (Multi-Repo App Stack):**
  - Click **+ New Stack**, pick **Isolated per-stack bridge** (`rustops-stack-<slug>`), and assign member projects with `deploy_order` (e.g. `#10 api` before `#20 bot`/`web`).
  - Click **Env** on the Stack Card to store shared encrypted secrets (`JWT_SECRET`, `INTERNAL_API_KEY`) inherited by every member.
  - Inside each dependent project's **Environment** tab, use the **1-click `${{...}}` Reference Chips** (`${{api.INTERNAL_URL}}`, `${{api.PUBLIC_URL}}`, `${{api.DATABASE_URL}}`, `${{shared.KEY}}`) instead of hardcoding URLs or copying passwords.
  - Click **Deploy Changed** on the Stack Card for sequential, fail-fast smart deploys (or use per-project `Deploy` / `Manage` / `⋯` `Start / Restart / Stop` independently).
- Optional UI override (**Project → Database & Services**):
  - Click **Database Wizard** to switch between **Shared PostgreSQL**, **Dedicated PostgreSQL**, **SQLite (Persistent Volume)**, **External DB**, or **None**, configure DNS alias & `migrate_command`, and provision immediately.
  - Use **Multi-Part Stack Builder** to visually add/edit services (`api`, `worker`, `web`, `redis`) inside a single repository if not defined in `rustops.toml`.
  - Click **Run Migration Now** anytime to execute schema migrations on demand.
- Paste any remaining `.env` secrets in **Project → Environment → Bulk .env Editor** (note: `DATABASE_URL` is auto-provisioned & encrypted for Shared/Dedicated Postgres and SQLite; watch for the **Env changed** badge after editing Stack or sibling variables).
- Click **Deploy Now** (or **Deploy Changed** on the Stack): if **Domains → Auto-Subdomain Defaults** is enabled, RustOps automatically provisions `https://<subdomain-or-slug>.<base_domain>` with TLS. If a build is stuck or multiple deploys pile up, use **Cancel**, **Remove**, or **Clear Queued** directly in **Deployments** or **Project → Deployments**.
- Manage databases, Redis, volumes, monitoring, alerts & scheduled tasks anytime (`v2.4+`):
  - **Project → Runtime Services & Logs:** View every repository Compose service, `[[components]]` service, and managed DB/Redis container (even if stopped or missing), restart or recreate any single service independently (`--no-deps`), inspect sanitized runtime details, and stream combined or per-service redacted logs.
  - **Native Managed Redis / Valkey (`Project → Database & Services → Redis Wizard` or `[services.redis]`):** Configure Dedicated, Shared, External, Unix-socket, or Valkey instances privately by default (with memory limits, eviction policy, cache-only or AOF/RDB persistence, 13 live metrics, password rotation, and backup/restore). If the repo's `docker-compose.yml` already defines a Redis/Valkey service (e.g. `cache`), RustOps auto-detects it and blocks duplicate provisioning automatically. Sidecars stay isolated off `rustops-shared`/`rustops-stack-*` unless explicitly linked in **Topology**.
  - **CI/CD Policy & Dry-Run (`Project → Git & Webhook`):** Switch trigger mode to **GitHub Actions workflow** (`workflow_run`) or **Container Registry** (`package`) so RustOps waits for CI images instead of pulling stale `:latest`, enable **Single-Instance Polling Guard** for Telegram polling bots, run **Dry-Run Deploy Preview** before deploying, and roll back to exact persisted image digests.
  - **Infrastructure → Databases** (`/databases`), **Volumes** (`/volumes`), **Topology** (`/topology`), **Monitoring** (`/monitoring`), **Alerts** (`/alerts`), and **Cron Jobs** (`/cron`): manage backups/restores/migrations, safe orphan volume cleanup (persistent DB/app volumes protected), interactive dependency graphs with selective private links, bounded `5m`–`30d` historical dashboards, Telegram/Discord/Webhook/Email alerts, and recurring UTC cron tasks.
