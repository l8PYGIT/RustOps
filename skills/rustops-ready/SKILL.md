---
name: rustops-ready
description: Prepare, audit, and adapt any software project (Node.js, Vite/SPA, Next.js, Python/FastAPI/Bot, Go, Rust, Static, or Docker Compose) for clean, zero-friction Git deployment on RustOps. Use when the user asks to make a repo ready for RustOps, fix a failed RustOps deploy, add Dockerfile/compose/healthcheck/env setup for RustOps, or prepare a project for self-hosted Git-to-Deploy on a Linux VPS.
---

# RustOps-Ready Project Adaptation

## Overview

Prepare any repository so it passes every RustOps security gate, builds predictably on constrained Linux VPS hosts (e.g. 2 vCPU / 3.7 GiB RAM), persists state safely across immutable releases, and runs cleanly behind RustOps's loopback + Nginx proxy architecture.

## How RustOps Deploys a Repository

When a project is deployed from Git in RustOps (`v1.1+`):
1. `rustops-server` shallow-clones the configured branch into `/var/lib/rustops/staging/<slug>/<release_id>` using the project's attached **Saved Credential** (or `GIT_TOKEN`).
2. `rustops-server` runs a **pre-deploy secret scan** on the cloned tree. Any leaked `.env`, private key, or API token **blocks the deploy**.
3. `rustops-agent` copies files (skipping `.git`, `.venv`, `target`, `node_modules`, and symlinks) into an immutable release directory `/srv/rustops/stacks/<slug>/releases/<release_id>/`, writes project Environment secrets to `.env` (`0600`), validates Compose security policy, swaps the `current` symlink atomically, and runs `docker compose -p rustops-<slug> up -d --build --remove-orphans`.
4. Optional SSRF-safe HTTP healthcheck runs against `http://127.0.0.1:<port><healthcheck_path>`. On failure, RustOps automatically rolls back to the previous release.

### Auto-Detection Order (`runtime = "auto"`)
1. `docker-compose.yml` / `docker-compose.yaml` / `compose.yml` / `compose.yaml` → **`compose`**
2. `Dockerfile` → **`docker`** (RustOps generates `docker-compose.rustops.yml` mapping `127.0.0.1:<PORT>:<PORT>`)
3. `package.json` (no `Dockerfile`) → **`docker`** (auto-generated Node 22 Alpine image running `npm ci`/`install`, `npm run build` if present, `npm start` on `PORT`)
4. `index.html` (no `package.json`/`Dockerfile`) → **`static`** (auto-generated `nginx:alpine` mapping `127.0.0.1:<PORT>:80`)
5. `pyproject.toml` / `requirements.txt` → **`python`** (host builds disabled by default via `enabled_on_host = false`; **add a `Dockerfile` or `compose.yml` for zero-config Docker deploys!**)

---

## Step-by-Step Adaptation Procedure

### 1. Audit the Repository First
Inspect the project root to identify:
- Language/framework (Vite SPA, Next.js, Express/Fastify, FastAPI/Django, Telegram/Discord bot, Go, Rust, static HTML).
- Required environment variables, databases, or persistent file storage (uploads, SQLite DBs, sessions).
- Existing `Dockerfile`, `docker-compose.yml`, `.gitignore`, `.dockerignore`, and committed secrets.

### 2. Pass All Hard RustOps Security Gates (Non-Negotiable)

| Gate | What Fails in RustOps | Required Fix |
| :--- | :--- | :--- |
| **Secret Scanner** | Committed `.env`, `.env.*`, `*.pem`, `*.key`, `BEGIN PRIVATE KEY`, hardcoded `ghp_`/`github_pat_`/`sk-`/`AKIA`/`Bearer` tokens | Remove from repo, add to `.gitignore`, keep only `.env.example` with dummy placeholders (`CHANGE_ME`). |
| **Compose Policy** | `privileged: true`, `network_mode: host`, `pid: host`, `/var/run/docker.sock` or `/run/docker.sock` mounts | Remove all privileged/host-namespace directives and Docker socket mounts. |
| **Loopback Port Binding** | Publishing `"3000:3000"` publicly (`0.0.0.0`) or listening on `127.0.0.1` *inside* the container | Inside the container bind **`0.0.0.0:<container_port>`**; in `compose.yml` publish **`"127.0.0.1:<host_port>:<container_port>"`** so Nginx proxies it safely. |
| **No Symlink Escapes** | Symlinks pointing outside the repository root | Replace with real files or build-time copies (`copy_dir_no_symlinks` skips symlinks). |
| **Immutable Releases** | Writing SQLite DBs, uploads, or caches into `./data` inside the repo directory | Mount a **named Docker volume** (e.g. `app_data:/data`) in `compose.yml` — every deploy creates a fresh release directory! |

### 3. Choose & Add the Right Deployment Files

#### A. Frontend SPA (Vite / React / Svelte / Vue)
Do **not** rely on `npm start` (dev servers waste RAM and fail in production). Add a minimal multi-stage `Dockerfile` + `nginx.conf` (or `compose.yml`):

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
Pair with `compose.yml` so container port `80` maps cleanly to `127.0.0.1:${PORT:-8080}:80`:
```yaml
services:
  app:
    build: .
    restart: unless-stopped
    ports:
      - "127.0.0.1:${PORT:-8080}:80"
```

#### B. Node.js Backend / Full-Stack (Express, Fastify, Hono, Next.js standalone)
- Ensure the server reads `process.env.PORT || 3000` and binds `0.0.0.0`.
- Add a lightweight `GET /health` returning `200 OK` (`{ "status": "ok" }`).
- Add a multi-stage `Dockerfile` running as `USER node` with `EXPOSE 3000` and `NODE_ENV=production`.
- Note: If using `runtime = "docker"` without a `compose.yml`, RustOps maps `127.0.0.1:<Port>:<Port>` and sets `PORT=<Port>` automatically.

#### C. Python Web API or Bot (FastAPI, Flask, aiogram, python-telegram-bot)
Because host builds are off by default on RustOps (`enabled_on_host = false`), ship a lightweight `Dockerfile` + `compose.yml`:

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
- For **stateful bots / SQLite apps**: add `compose.yml` with a named volume (`bot_data:/data`) and `env_file: [".env"]`, and set `DATABASE_PATH=/data/app.db`. For bots without an HTTP server, omit `ports` and leave RustOps **Healthcheck Path** blank.

#### D. Always Add `.dockerignore` and `.env.example`
Create or update `.dockerignore` to exclude `.git`, `.env*`, `node_modules`, `.venv`, `__pycache__`, `target`, `dist`, `*.db`, `*.log` (keeps Docker context small and fast on 2 vCPU VPS hosts).

Create or update `.env.example` documenting every env var needed in RustOps **Project → Environment** (zero real secrets!).

### 4. Local Pre-Flight Verification (Before Handing Off)
Run before declaring the project RustOps-ready:
1. Verify no tracked secrets: check `git status` / `git ls-files` for `.env`, `*.pem`, `*.key`, or hardcoded tokens.
2. Verify Compose policy: confirm no `privileged`, `network_mode: host`, `pid: host`, or `docker.sock` in any compose file.
3. Verify container build & health locally (if Docker is available): `docker compose config` and `docker build .` (or stack build/typecheck).

### 5. RustOps Setup Handoff Block
At the end of your work, always give the user the exact values to enter in RustOps (**Projects → + New Project**):
- **Saved Git Credential:** (select their saved GitHub/GitLab credential if private, or `None` if public)
- **Repository URL & Branch:** exact URL and branch
- **Runtime Mode:** `Auto-detect` (or explicit `compose` / `docker` / `static`)
- **Loopback Port:** exact host port (e.g. `3000` or `8080`)
- **Healthcheck Path:** `/health` or `/` (or empty for worker/bot)
- **Environment Secrets to add in RustOps:** exact `UPPER_SNAKE_CASE` keys from `.env.example`
- **Domain:** optional domain to attach in **Project → Domains** (`http://127.0.0.1:<port>`)
