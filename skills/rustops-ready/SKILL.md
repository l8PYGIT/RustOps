---
name: rustops-ready
description: Prepare, audit, and adapt any software project (Node.js, Vite/SPA, Next.js, Python/FastAPI/Bot, Go, Rust, Static, or Docker Compose) for clean, zero-friction Git deployment on RustOps, including generating a validated rustops.toml manifest with port, default subdomain, proxy limits, shared internal Docker networking, auto-provisioned shared PostgreSQL, healthcheck, and required secrets. Use when the user asks to make a repo ready for RustOps, fix a failed RustOps deploy, add rustops.toml/Dockerfile/compose/healthcheck/env setup for RustOps, wire projects together on rustops-shared, or prepare a project for self-hosted Git-to-Deploy on a Linux VPS.
---

# RustOps-Ready Project Adaptation

## Overview

Prepare any repository so it passes every RustOps security gate, declares its port, default subdomain, proxy options, shared internal networking, managed PostgreSQL service (shared or dedicated), multi-part `[[components]]` stacks, post-deploy `migrate_command`, healthcheck, runtime, and required secrets in **`rustops.toml`**, builds predictably on constrained Linux VPS hosts (e.g. 2 vCPU / 3.7 GiB RAM), persists state safely across immutable releases, and automatically provisions HTTPS subdomains behind RustOps's loopback + Nginx Manager architecture (`v1.9+`).

## How RustOps Deploys a Repository (`v1.9+`)

1. `rustops-server` shallow-clones the configured branch into `/var/lib/rustops/staging/<slug>/<release_id>` using the project's attached **Saved Credential** (GitHub/GitLab repos can be imported directly from the **Projects → + New Project** repo picker).
2. `rustops-server` runs a **pre-deploy secret scan** on the cloned tree. Any leaked `.env`, private key, or API token **blocks the deploy**.
3. If **`rustops.toml`** exists at the repo root (non-symlink), `rustops-server` parses and validates it:
   - If `[services] postgres = true` (or `[services.postgres]`) is enabled and the project does not already have a custom external `DATABASE_URL`, `rustops-agent` ensures the single shared PostgreSQL container (`rustops-postgres` on `rustops-shared`) is running, creates an isolated database and role for this project (`app_<slug>_<hash>`), encrypts & stores `DATABASE_URL` in project secrets, and injects it automatically before checking `[env].required`.
   - Fails fast if any key in `[env].required` is missing from the project's encrypted **Environment** secrets.
   - Auto-applies `project.runtime`, `network.port`, `network.subdomain`, `network.websocket`, `network.max_body_size`, `network.shared_network`, `network.alias`, `compose.file`, `compose.service`, `services.postgres`, `healthcheck` (`type`, `path` or `target`, `timeout_secs`), and `deployment.rollback_on_failure` (while never allowing untrusted manifests to weaken host policy, hijack other projects' domains/aliases/databases, or bypass SSRF checks).
4. `rustops-agent` copies files (skipping `.git`, `.venv`, `target`, `node_modules`, and symlinks) into an immutable release directory `/srv/rustops/stacks/<slug>/releases/<release_id>/`, writes project Environment secrets to `.env` (`0600`), validates Compose security policy, generates `docker-compose.rustops-network.yml` when `shared_network = true` (or `services.postgres` is enabled) so both single-`Dockerfile` and custom `compose.yml` stacks join `rustops-shared` cleanly, swaps the `current` symlink atomically, and runs `docker compose -p rustops-<slug> up -d --build --remove-orphans` (with an isolated writable Docker home under `/run/rustops-agent/docker-home`).
5. Optional SSRF-safe HTTP/TCP/Process healthcheck runs (from UI or `rustops.toml`). On failure, RustOps automatically rolls back to the previous release.
6. **Auto-Subdomain Nginx Provisioning (`v1.5+`):** If the server has **Domains → Auto-Subdomain Defaults** enabled (e.g., `base_domain = "l8py.com"` with a Wildcard/Origin TLS cert or Certbot HTTP-01) and the project has a port (`[network].port` or project port), RustOps automatically writes `/etc/nginx/conf.d/rustops-<subdomain>.<base_domain>.conf`, runs `nginx -t` (with atomic rollback on error), reloads Nginx, and links the HTTPS domain to the project!
   - The subdomain label uses **`rustops.toml` `[network].subdomain`** if set, otherwise falls back to `<project-slug>`.
   - Existing domains belonging to another project or standalone migrated sites are never overwritten.

### Auto-Detection Order (`runtime = "auto"`)
1. `rustops.toml` `[project].runtime` (if not `"auto"`)
2. `docker-compose.yml` / `docker-compose.yaml` / `compose.yml` / `compose.yaml` → **`compose`**
3. `Dockerfile` → **`docker`** (RustOps generates `docker-compose.rustops.yml` mapping `127.0.0.1:<PORT>:<PORT>`)
4. `package.json` (no `Dockerfile`) → **`docker`** (auto-generated Node 22 Alpine image running `npm ci`/`install`, `npm run build` if present, `npm start` on `PORT`)
5. `index.html` (no `package.json`/`Dockerfile`) → **`static`** (auto-generated `nginx:alpine` mapping `127.0.0.1:<PORT>:80`)
6. `pyproject.toml` / `requirements.txt` → **`python`** (host builds disabled by default via `enabled_on_host = false`; **add a `Dockerfile` or `compose.yml` for zero-config Docker deploys!**)

---

## Step-by-Step Adaptation Procedure

### 1. Audit the Repository First
Inspect the project root to identify:
- Language/framework (Vite SPA, Next.js, Express/Fastify, FastAPI/Django, Telegram/Discord bot, Go, Rust, static HTML).
- Required environment variables, databases, or persistent file storage (uploads, SQLite DBs, sessions).
- Whether the app needs WebSockets, streaming/SSE, or large file uploads (sets `[network].websocket` and `[network].max_body_size`).
- Existing `rustops.toml`, `Dockerfile`, `docker-compose.yml`, `.gitignore`, `.dockerignore`, and committed secrets.

### 2. Pass All Hard RustOps Security Gates (Non-Negotiable)

| Gate | What Fails in RustOps | Required Fix |
| :--- | :--- | :--- |
| **Secret Scanner** | Committed `.env`, `.env.*`, `*.pem`, `*.key`, `BEGIN PRIVATE KEY`, hardcoded `ghp_`/`github_pat_`/`sk-`/`AKIA`/`Bearer` tokens | Remove from repo, add to `.gitignore`, keep only `.env.example` with dummy placeholders (`CHANGE_ME`). |
| **Compose Policy** | `privileged: true`, `network_mode: host`, `pid: host`, `/var/run/docker.sock` or `/run/docker.sock` mounts | Remove all privileged/host-namespace directives and Docker socket mounts. |
| **Loopback Port Binding** | Publishing `"3000:3000"` publicly (`0.0.0.0`) or listening on `127.0.0.1` *inside* the container | Inside the container bind **`0.0.0.0:<container_port>`**; in `compose.yml` publish **`"127.0.0.1:<host_port>:<container_port>"`** so Nginx proxies it safely. |
| **No Symlink Escapes** | Symlinks pointing outside the repository root | Replace with real files or build-time copies (`copy_dir_no_symlinks` skips symlinks). |
| **Immutable Releases** | Writing SQLite DBs, uploads, or caches into `./data` inside the repo directory | Mount a **named Docker volume** (e.g. `app_data:/data`) in `compose.yml` — every deploy creates a fresh release directory! |

### 3. Always Generate a Valid `rustops.toml` at the Repo Root

Every RustOps-ready repository SHOULD include a `rustops.toml` (`schema_version = 1`) so importing the repo requires zero guesswork in the UI:

```toml
schema_version = 1

[project]
name = "my-app"          # alphanumeric, '-' or '_' only
runtime = "compose"      # auto | compose | docker | static | python | files

[network]
port = 3000              # loopback port on host (127.0.0.1:<port>)
subdomain = "my-app"     # optional single DNS label (a-z, 0-9, '-') -> my-app.<base_domain>
websocket = true         # optional (defaults to server Nginx Settings)
max_body_size = "20m"    # optional upload limit, e.g. "20m", "100m" (defaults to server Nginx Settings)
shared_network = true    # optional: attach to internal `rustops-shared` Docker network (auto-enabled when postgres = true)
alias = "my-app"         # optional internal DNS name on `rustops-shared` (defaults to project slug)

[compose]
file = "compose.yml"     # optional relative path (no '..' or leading '/')
service = "app"          # optional primary service name in compose.yml that receives `network.alias`

[services]
postgres = true          # optional: auto-provision isolated DB + user on shared `rustops-postgres` and inject DATABASE_URL
# Or choose dedicated per-project Postgres container (`rustops-pg-<slug>`) or custom env key:
# [services.postgres]
# enabled = true
# mode = "shared"        # "shared" (default) | "dedicated"
# env = "PRIMARY_DB_URL"

[env]
# UPPER_SNAKE_CASE keys required at deploy time (fail fast if missing in RustOps Environment)
required = ["DATABASE_URL", "JWT_SECRET"]

[healthcheck]
type = "http"            # http | tcp | process
path = "/health"         # resolves to http://127.0.0.1:<network.port>/health (SSRF-safe)
timeout_secs = 5         # 1..30s

[deployment]
rollback_on_failure = true
migrate_command = "npx prisma migrate deploy" # optional: runs inside primary container after activate

# Optional multi-part Compose-like stack (generates docker-compose.rustops.yml automatically):
# [[components]]
# name = "api"
# context = "./api"
# dockerfile = "Dockerfile"
# port = 4000
# container_port = 4000
# volumes = ["uploads:/data/uploads"]
# depends_on = ["redis"]
# primary = true
#
# [[components]]
# name = "worker"
# context = "./api"
# command = ["node", "dist/worker.js"]
# depends_on = ["redis"]
#
# [[components]]
# name = "redis"
# image = "redis:7-alpine"
```

- **Subdomain rule:** `[network].subdomain` MUST be a single lowercase DNS label (`a-z`, `0-9`, `-`, no dots like `evil.other.com`). RustOps automatically combines it with the server's configured `base_domain` (e.g. `subdomain = "pay"` + `base_domain = "l8py.com"` → `https://pay.l8py.com`). If omitted, RustOps uses the project's slug.
- **Inter-project communication & shared PostgreSQL:** Set `[network] shared_network = true` (and optional `alias = "drive"`) so projects reach each other directly via internal Docker DNS (`http://drive:<container_port>`). Set `[services] postgres = true` to auto-provision an isolated database & role on the shared `rustops-postgres` container without spinning up a separate Postgres per project (`DATABASE_URL` is auto-generated, encrypted, and injected; manually setting an external `DATABASE_URL` in project Environment overrides managed provisioning).
- **For worker / Telegram bots without an HTTP server:** omit `[network]` and `[healthcheck]`, keep `[env].required = ["BOT_TOKEN"]`, and set `runtime = "compose"` with a persistent named volume for SQLite/state.
- **For bots with an HTTP admin panel / webhook server:** set `[network].port`, `[network].subdomain`, and `[healthcheck] type = "http", path = "/health"`.
- **For static SPAs:** set `runtime = "compose"` (with `Dockerfile` + `compose.yml`), `[network] port = 8080, subdomain = "..."`, `[healthcheck] type = "http", path = "/"`, and omit `[env]` if none are needed.
- **Never** put real secret values inside `rustops.toml` — only list key names under `[env].required`!

### 4. Choose & Add the Right Runtime Files

#### A. Frontend SPA (Vite / React / Svelte / Vue)
Do **not** rely on `npm start` (dev servers waste RAM and fail in production). Add a multi-stage `Dockerfile` + `compose.yml` + `rustops.toml`:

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
- Add a lightweight `GET /health` returning `200 OK` (`{ "status": "ok" }`).
- Add a multi-stage `Dockerfile` running as `USER node` with `EXPOSE 3000` and `NODE_ENV=production`, plus `rustops.toml` declaring `[network] port = 3000, subdomain = "..."`, `[healthcheck] type = "http", path = "/health"`, and `[env].required`.

#### C. Python Web API or Bot (FastAPI, Flask, aiogram, python-telegram-bot)
Because host builds are off by default on RustOps (`enabled_on_host = false`), ship a lightweight `Dockerfile` + `compose.yml` + `rustops.toml`:

```dockerfile
FROM python:3.12-slim
WORKDIR /app
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1
COPY requirements.txt ./
RUN pip install --no-cache-dir -r requirements.txt
COPY . .
RUN useradd --system --no-create-home appuser && chown -R appuser:appuser /app
USER appuser
EXPOSE 8000
CMD ["uvicorn", "main:app", "--host", "0.0.0.0", "--port", "8000"]
```
- For **stateful bots / SQLite apps**: add `compose.yml` with a named volume (`bot_data:/data`) and `env_file: [".env"]`, and set `DATABASE_PATH=/data/app.db`.

#### D. PostgreSQL, Migrations & Multi-Part Stacks (`v1.9+`)
- **Shared vs Dedicated PostgreSQL:** On constrained VPS hosts, default to `[services] postgres = true` (`mode = "shared"` — single memory-tuned `rustops-postgres` on `rustops-shared`, isolated DB/role `app_<slug>_<6hex>` with `REVOKE ALL FROM PUBLIC`). When a project needs its own isolated Postgres container and volume, use `[services.postgres] mode = "dedicated"` (boots `rustops-pg-<slug>` with `rustops_pg_<slug>` volume) or pick **Dedicated PostgreSQL** in the project's **Database & Stack → Database Wizard**.
  - To customize the injected variable name, set `env = "PRIMARY_DB_URL"`.
  - To override with an external database (Supabase/Neon/RDS), set `DATABASE_URL` in **Project → Environment** (or select **External** in the Database Wizard).
  - Manage all managed databases, run `pg_dump` backups/downloads/restores, and inspect `rustops-shared` DNS members from **Infrastructure → Databases** (`/databases`).
- **Migrations:** Set `[deployment] migrate_command = "..."` (or configure it in **Database & Stack → Database Wizard**) so schema migrations run automatically inside the primary app container right after activation, and can be triggered on-demand via **Run Migration Now**.
- **Multi-part projects (Compose-like):** Either ship a `compose.yml`, declare `[[components]]` in `rustops.toml` (build context/dockerfile or prebuilt `image`, loopback `port`/`container_port`, `command`, named `volumes` only, `depends_on`, `primary = true`), or configure them visually in **Project → Database & Stack → Multi-Part Stack Builder**.
- **Inter-project communication (`self` ↔ `drive`):**
  - Set `[network] shared_network = true` and optional `alias = "drive"` (single lowercase DNS label; reserved names like `postgres`/`localhost`/`rustops-*` and sibling slug collisions are blocked).
  - Sibling projects call each other directly over private Docker DNS using the **container port**, e.g. `http://drive:4000` — zero Nginx/internet round-trip.

#### E. Always Add `.dockerignore` and `.env.example`
- `.dockerignore`: exclude `.git`, `.env*`, `node_modules`, `.venv`, `__pycache__`, `target`, `dist`, `*.db`, `*.log`.
- `.env.example`: document every key listed in `rustops.toml` `[env].required` (placeholder values only!).

### 5. Local Pre-Flight Verification (Before Handing Off)
Run before declaring the project RustOps-ready:
1. Verify no tracked secrets (`git ls-files` has no `.env`, `*.pem`, `*.key`, or hardcoded tokens).
2. Verify `rustops.toml` has `schema_version = 1`, valid alphanumeric `project.name`, single-label `network.subdomain` / `network.alias` (if set; no reserved names like `postgres`, `localhost`, `rustops-*`), valid `network.max_body_size` (if set), safe relative `compose.file`, valid `compose.service` matching a service in `compose.yml` (if set), `UPPER_SNAKE_CASE` keys in `[env].required` and `[services.postgres].env`, and loopback/path-based `[healthcheck]`.
3. Verify Compose policy: zero `privileged`, `network_mode: host`, `pid: host`, or `docker.sock` — and no redundant local `postgres` service when `[services] postgres = true` is used.
4. Verify container build & config locally if Docker is available (`docker compose config`, `docker build .`).

### 6. RustOps Setup Handoff Block
At the end of your work, always give the user the exact steps in RustOps:
- **Projects → + New Project:** select their **Saved Git Credential** → click **Import** on the repository (or paste URL).
- Leave Port/Healthcheck blank (auto-loaded from `rustops.toml`) or confirm the port shown.
- Paste the remaining `.env` variables in **Project → Environment → Bulk .env Editor** (or click **Load Current .env** to edit existing values) matching `[env].required` — note that when `[services] postgres = true` is set, `DATABASE_URL` is auto-provisioned on first deploy (only set it manually if using an external database).
- Click **Deploy Now**: if **Domains → Auto-Subdomain Defaults** is enabled, RustOps will automatically provision `https://<subdomain-or-slug>.<base_domain>` with TLS!
- Optional: enable **Git & Webhook** auto-deploy so every `git push` deploys automatically.
