---
name: rustops-ready
description: Prepare, audit, and adapt any software project (Node.js, Vite/SPA, Next.js, Python/FastAPI/Bot, Go, Rust, Static, or Docker Compose) for clean, zero-friction Git deployment on RustOps, including generating a validated rustops.toml manifest. Use when the user asks to make a repo ready for RustOps, fix a failed RustOps deploy, add rustops.toml/Dockerfile/compose/healthcheck/env setup for RustOps, or prepare a project for self-hosted Git-to-Deploy on a Linux VPS.
---

# RustOps-Ready Project Adaptation

## Overview

Prepare any repository so it passes every RustOps security gate, declares its port, healthcheck, runtime, and required secrets in **`rustops.toml`**, builds predictably on constrained Linux VPS hosts (e.g. 2 vCPU / 3.7 GiB RAM), persists state safely across immutable releases, and runs cleanly behind RustOps's loopback + Nginx proxy architecture.

## How RustOps Deploys a Repository (`v1.3+`)

1. `rustops-server` shallow-clones the configured branch into `/var/lib/rustops/staging/<slug>/<release_id>` using the project's attached **Saved Credential** (GitHub/GitLab repos can be imported directly from the **Projects → + New Project** repo picker).
2. `rustops-server` runs a **pre-deploy secret scan** on the cloned tree. Any leaked `.env`, private key, or API token **blocks the deploy**.
3. If **`rustops.toml`** exists at the repo root (non-symlink), `rustops-server` parses and validates it:
   - Fails fast if any key in `[env].required` is missing from the project's encrypted **Environment** secrets.
   - Auto-applies `project.runtime`, `network.port`, `compose.file`, `healthcheck` (`type`, `path` or `target`, `timeout_secs`), and `deployment.rollback_on_failure` (while never allowing untrusted manifests to weaken host policy or SSRF checks).
4. `rustops-agent` copies files (skipping `.git`, `.venv`, `target`, `node_modules`, and symlinks) into an immutable release directory `/srv/rustops/stacks/<slug>/releases/<release_id>/`, writes project Environment secrets to `.env` (`0600`), validates Compose security policy, swaps the `current` symlink atomically, and runs `docker compose -p rustops-<slug> up -d --build --remove-orphans`.
5. Optional SSRF-safe HTTP/TCP/Process healthcheck runs (from UI or `rustops.toml`). On failure, RustOps automatically rolls back to the previous release.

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

[compose]
file = "compose.yml"     # optional relative path (no '..' or leading '/')

[env]
# UPPER_SNAKE_CASE keys required at deploy time (fail fast if missing in RustOps Environment)
required = ["DATABASE_URL", "JWT_SECRET"]

[healthcheck]
type = "http"            # http | tcp | process
path = "/health"         # resolves to http://127.0.0.1:<network.port>/health (SSRF-safe)
timeout_secs = 5         # 1..30s

[deployment]
rollback_on_failure = true
```

- **For worker / Telegram bots without an HTTP server:** omit `[network]` and `[healthcheck]`, keep `[env].required = ["BOT_TOKEN"]`, and set `runtime = "compose"` with a persistent named volume for SQLite/state.
- **For static SPAs:** set `runtime = "compose"` (with `Dockerfile` + `compose.yml`), `[network] port = 8080`, `[healthcheck] type = "http", path = "/"`, and omit `[env]` if none are needed.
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
- Add a multi-stage `Dockerfile` running as `USER node` with `EXPOSE 3000` and `NODE_ENV=production`, plus `rustops.toml` declaring `[network] port = 3000`, `[healthcheck] type = "http", path = "/health"`, and `[env].required`.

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

#### D. Always Add `.dockerignore` and `.env.example`
- `.dockerignore`: exclude `.git`, `.env*`, `node_modules`, `.venv`, `__pycache__`, `target`, `dist`, `*.db`, `*.log`.
- `.env.example`: document every key listed in `rustops.toml` `[env].required` (placeholder values only!).

### 5. Local Pre-Flight Verification (Before Handing Off)
Run before declaring the project RustOps-ready:
1. Verify no tracked secrets (`git ls-files` has no `.env`, `*.pem`, `*.key`, or hardcoded tokens).
2. Verify `rustops.toml` has `schema_version = 1`, valid alphanumeric `project.name`, safe relative `compose.file`, `UPPER_SNAKE_CASE` keys in `[env].required`, and loopback/path-based `[healthcheck]`.
3. Verify Compose policy: zero `privileged`, `network_mode: host`, `pid: host`, or `docker.sock`.
4. Verify container build & config locally if Docker is available (`docker compose config`, `docker build .`).

### 6. RustOps Setup Handoff Block
At the end of your work, always give the user the exact steps in RustOps:
- **Projects → + New Project:** select their **Saved Git Credential** → click **Import** on the repository (or paste URL).
- Leave Port/Healthcheck blank (auto-loaded from `rustops.toml`) or confirm the port shown.
- Add the exact `[env].required` keys in **Project → Environment** before clicking **Deploy Now**.
- Optionally attach a domain in **Project → Domains** (`http://127.0.0.1:<port>`) and enable **Git & Webhook** auto-deploy.
