# RustOps App Stacks 2.0 — Architecture & Design Specification

**Date:** 2026-12-14  
**Status:** Approved for Implementation (Core v2.0; `Clone Stack` deferred to v2.1)  
**Scope:** Multi-repo Project Stacks with dual independent/coordinated lifecycle, per-stack isolated Docker networking, Railway/Render-style `${{alias.PROP}}` reference variables, config-drift detection, and VPS-safe sequential smart deployment.

---

## 1. Problem & Intent

Operators frequently deploy 2+ separate Git repositories that work together as one application (for example `shop-api` + `shop-bot` + `shop-web`, or `api` + `worker` sharing a database). Today RustOps supports:
- Single-repo multi-service projects via `[[components]]`, and
- Global opt-in container networking via `rustops-shared`.

What is missing:
1. No logical **Stack** grouping across multiple independent Git projects.
2. No project-level Docker Compose lifecycle (`start` / `stop` / `restart`) without going through discovered `services`.
3. No per-stack network isolation — unrelated projects on `rustops-shared` can see each other and even collide on `network_alias` (existing `deploy.rs` only checks collisions against `other.slug`, not `other.network_alias`).
4. No shared stack environment variables or dynamic cross-project variable references (`${{api.INTERNAL_URL}}`, `${{api.DATABASE_URL}}`).
5. No ordered, healthcheck-gated, low-RAM-safe "Deploy Stack" workflow.

---

## 2. Approaches Considered

| Approach | Summary | Trade-offs | Decision |
| :--- | :--- | :--- | :--- |
| **A. Lightweight Tag over `rustops-shared`** | Grouping table + sequential deploy on global `rustops-shared`. | Fast to build, but zero isolation between stacks and global DNS alias collisions. | Rejected |
| **B. Unified Umbrella Compose File** | Merge multiple repos into one generated `docker-compose.yml`. | Destroys independent per-repo releases, webhooks, and single-project rollbacks. | Rejected |
| **C. App Stacks 2.0 (Selected)** | `project_stacks` + isolated `rustops-stack-<slug>` bridge (with silent DB-only `rustops-shared` leg when using managed Postgres) + project & stack `start/stop/restart` + encrypted Stack Shared Env & `${{alias.PROP}}` references + sequential smart `Deploy Stack` + unified `/projects` Grouped UI. | Touches all 4 crates cleanly while preserving compile-time privilege boundaries, standalone 1-click projects, and 3.7 GiB VPS RAM constraints. | **Selected** |

### Explicit Non-Goals (`ponytail` Boundary)
- **Deferred to v2.1:** 1-Click `Clone Stack` (`prod → staging`) and Blueprint TOML export/import.
- **Out of scope:** Drag-and-drop DAG graph editor (simple numeric `deploy_order` with up/down controls is deterministic and fast), concurrent parallel Docker builds (OOM risk on 2 vCPU / 3.7 GiB RAM VPS), separate `/stacks` sidebar page (kept unified inside `/projects` via `Grouped / All` toggle), cross-host overlay networking.

---

## 3. Data Model (`migrations/0011_project_stacks.sql`)

```sql
CREATE TABLE IF NOT EXISTS project_stacks (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    description TEXT,
    network_mode TEXT NOT NULL DEFAULT 'isolated',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS stack_secrets (
    id TEXT PRIMARY KEY,
    stack_id TEXT NOT NULL REFERENCES project_stacks(id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    ciphertext BLOB NOT NULL,
    nonce BLOB NOT NULL,
    key_version INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(stack_id, key)
);

ALTER TABLE projects ADD COLUMN stack_id TEXT REFERENCES project_stacks(id) ON DELETE SET NULL;
ALTER TABLE projects ADD COLUMN deploy_order INTEGER NOT NULL DEFAULT 100;
ALTER TABLE projects ADD COLUMN active_env_fingerprint TEXT;

CREATE INDEX IF NOT EXISTS idx_projects_stack_order ON projects(stack_id, deploy_order, slug);
CREATE INDEX IF NOT EXISTS idx_stack_secrets_stack_id ON stack_secrets(stack_id, key);
```

Safety invariants:
- `ON DELETE SET NULL` on `projects.stack_id`: deleting a stack **never** deletes member projects; they cleanly return to Standalone.
- `slug` validated strictly (`^[a-z0-9][a-z0-9-]{0,39}$`, reserved names blocked) so Docker bridge `rustops-stack-<slug>` is always safe.
- `network_mode`: `'isolated'` (default, per-stack bridge `rustops-stack-<slug>`) or `'shared'` (global `rustops-shared`).

---

## 4. Networking & Privilege Boundary

### 4.1 Least-Privilege Dual Network
When a project belongs to an `'isolated'` stack (`slug = shop`):
- Primary network: `rustops-stack-shop` (external Docker bridge created idempotently by `rustops-agent`), with service alias `effective_alias` (unique **within the stack**, allowing `shop-prod` and `shop-staging` to both use `http://api:8080`).
- Managed PostgreSQL leg: if the project uses RustOps managed Postgres (`shared` or `dedicated`), `rustops-agent` ALSO attaches it to `rustops-shared` **without** registering a global DNS alias (`shared_network_expose_alias = false`), unless the project explicitly opts in to `project.shared_network = true`.
- Standalone projects keep existing `rustops-shared` behavior, plus a bugfix blocking duplicate `network_alias` values across globally-exposed projects.

### 4.2 Protocol Additions (`crates/rustops-protocol`)
- `StageRelease` gains `#[serde(default)]` fields:
  - `stack_network: Option<String>`
  - `stack_alias: Option<String>`
  - `shared_network_expose_alias: bool` (defaults to `true` for wire compatibility)
- New `AgentOperation::ProjectLifecycle { project_slug: String, action: ServiceActionKind, compose_file: Option<String> }` → returns `AgentResponse::ServiceActionResult`.
- New `AgentOperation::RemoveStackNetwork { network_name: String }` → validates `rustops-stack-*` prefix strictly, best-effort removes idle bridge, returns `AgentResponse::SystemMessage` / `ServiceActionResult`.

---

## 5. Reference Variable Engine & Drift Detection (`crates/rustops-server/src/deploy/env_resolver.rs`)

Runs 100% inside unprivileged `rustops-server` before calling `StageRelease`:

1. **Precedence (lowest → highest):**
   - Auto-injected stack metadata: `RUSTOPS_STACK=<stack_slug>`, `RUSTOPS_SERVICE_ALIAS=<alias>`
   - Stack Shared Secrets (`stack_secrets`, encrypted with `SecretsCipher`)
   - Project Secrets (`secrets`, excluding `GIT_TOKEN` and `WEBHOOK_SECRET`)
2. **Single-Pass Reference Expansion `${{<ns>.<PROP>}}`:**
   - `${{shared.<KEY>}}`: reads from Stack Shared Secrets.
   - `${{<peer_alias>.INTERNAL_URL}}`: `http://<peer_alias>:<peer_port>`
   - `${{<peer_alias>.HOST}}`: `<peer_alias>`
   - `${{<peer_alias>.PORT}}`: `<peer_port>`
   - `${{<peer_alias>.HOSTPORT}}`: `<peer_alias>:<peer_port>`
   - `${{<peer_alias>.PUBLIC_URL}}`: `https://<domain>` or `http://<domain>` from peer's attached Nginx domain.
   - `${{<peer_alias>.<SECRET_KEY>}}`: reads peer's raw decrypted secret (e.g., `${{api.DATABASE_URL}}`).
3. **Security & Failure Rules:**
   - Peers MUST belong to the **same `stack_id`** (cross-stack references rejected).
   - `GIT_TOKEN` and `WEBHOOK_SECRET` are **never** referenceable.
   - Single-pass resolution only (no nested `${{...}}` expansion inside referenced values → zero cycle/bomb risk).
   - Unknown namespace, missing key, or missing peer port fails deploy fast with an actionable error message.
   - All resolved values are appended to `redact.rs` secret inputs before logging.
4. **Config Drift (`stale_env`):**
   - `env_fingerprint = sha256(canonical sorted key=value pairs)`.
   - Stored on `projects.active_env_fingerprint` after every successful deploy.
   - `stale_env = active_env_fingerprint.is_some() && active_env_fingerprint != current_fingerprint`.
5. **Auto-Detected Topology Edges:**
   - Static scan of raw project secret templates extracts `(from_project -> to_peer_alias, props[])` for the Stack Card's read-only Topology Strip.

---

## 6. Dual-Mode Lifecycle & VPS-Safe Smart Deploy

- **Independent (Per-Project):**
  - `POST /api/v1/projects/{id}/{start|stop|restart}` runs `docker compose -p rustops-<slug> start|stop|restart` in `rustops-agent`.
  - Webhook / manual `POST /api/v1/projects/{id}/deploy` deploys only that project (automatically applying its stack network & resolved references).
- **Coordinated (Stack-Level):**
  - `POST /api/v1/stacks/{id}/deploy` (`{ mode: "smart" | "force" }`) enqueues a durable `stack_deploy` job executed strictly sequentially by `(deploy_order ASC, slug ASC)`:
    - In `smart` mode: if member's latest deployment succeeded, `!stale_env`, and `git ls-remote` HEAD short SHA matches latest `commit_sha`, mark step `skipped` (<1s) and move to next member.
    - Otherwise execute the full single-project deploy pipeline (clone, resolve env, stage, activate, migrate, healthcheck, auto-rollback on failure).
    - **Fail-Fast Gate:** if a member fails, mark all remaining members `aborted` and fail the stack job.
    - Every step transition persists `jobs.result_json` and emits `EVENT_JOB_UPDATED` over SSE for live UI progress.
  - `POST /api/v1/stacks/{id}/start` & `/restart`: ascending `(deploy_order ASC, slug ASC)`.
  - `POST /api/v1/stacks/{id}/stop`: **descending** `(deploy_order DESC, slug DESC)` so consumers stop before core backends.

---

## 7. Frontend UX & Visual Craft (`emil-design-eng`)

- Unified inside `/projects` with a **Grouped / All** view toggle and `+ New Stack` button (no extra sidebar clutter).
- Rename project detail tab `Database & Stack` → `Database & Services` to eliminate ambiguity with top-level Stacks.
- Extracted components (`StackCard.svelte`, `StackModals.svelte`) keep `Projects.svelte` maintainable:
  - Stack card header: health pill (`2/2 Healthy`, `tabular-nums`), isolated network pill, actions (`Deploy Changed`, `Force All`, `Restart`, `Stop`, `Shared Env`, `Members & Order`, `Delete`).
  - Auto-rendered **Topology Strip** + live SSE **Deploy Progress Rail**.
  - Member rows ordered by `#deploy_order` with 1-click alias copy, status dot, `Env changed` drift badge, and individual `Deploy / Start / Stop / Restart / Open` actions.
  - Project Detail → `Environment`: displays inherited stack keys, 1-click `${{...}}` reference insertion chips, and drift notice.
  - Native `<dialog>` confirmations for destructive actions (`Stop Stack`, `Delete Stack`); composite-only press feedback (`scale(0.97)` 160ms ease-out), `min-width: 0` / `flex-shrink: 0` defensive wrapping verified via worst-case stress checks.
