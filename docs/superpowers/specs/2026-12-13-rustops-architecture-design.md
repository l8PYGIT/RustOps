# RustOps — Architecture Contract & Supplementary Specification (v2.0)

**Status:** Approved Defaults — Ready for Builder Check & v0.1 Planning  
**Date:** 2026-12-13  
**Supersedes / Supplements:** [docs/master-plan-v1.md](../../master-plan-v1.md)  
**Target Environment:** Single Linux host (Ubuntu 24.04 / Debian 12+), initial real-world profile: 2 vCPU, 3.7 GiB RAM, 49 GB disk.

---

## 1. Intent, Goals, Non-Goals & Anti-Goals

### 1.1 Intent & Why
RustOps replaces fragmented, heavy, root-privileged server admin panels (Webmin/Usermin, Nginx UI, Glances, Multivisor) with a single low-memory, local-first Linux server manager and lightweight Git PaaS. Existing production workloads (Docker Compose stacks, Systemd services, Python/Supervisor bots & APIs, VPN/network daemons, PostgreSQL) must be discovered read-only without disruption and adopted incrementally under explicit security boundaries.

### 1.2 Goals
- **Low idle footprint:** Target benchmark 30–80 MiB total RSS (`rustops-server` + `rustops-agent`), < 1% of 1 vCPU at idle (benchmark target, not SLA).
- **Zero external runtime dependencies for the panel:** Single embedded Svelte SPA inside `rustops-server`, embedded SQLite WAL database, no Redis/Node/PostgreSQL/Kubernetes required.
- **Real privilege separation:** Unprivileged web server cannot touch Docker socket, root files, or arbitrary Systemd units; all host mutations pass through a tiny policy-enforcing `rustops-agent` over a `SO_PEERCRED`-verified Unix socket.
- **Unified API surface:** Embedded Web UI and `rustops` CLI consume the exact same versioned HTTP API (`/api/v1/...`).
- **Durable, crash-recoverable operations:** Long-running operations (discovery, deploy, backup, cleanup) run as persisted SQLite jobs with leases, heartbeats, idempotency keys, and startup reconciliation.

### 1.3 Explicit Non-Goals (MVP through v1.0)
- Multi-host clustering, Kubernetes orchestration, or service mesh.
- Custom reverse proxy or process supervisor written from scratch (always integrates with host Nginx, Systemd, Docker/Compose).
- Built-in Prometheus/Grafana replacement or long-term high-cardinality TSDB.
- Unrestricted root web terminal (PTY deferred post-v1.0).
- Full multi-tenant RBAC (MVP is single-admin; schema preserves `users` table for future expansion).
- Automatic database schema rollback or destructive volume pruning.

### 1.4 Anti-Goals (Failure Conditions Even If Code Compiles)
- **Security theater:** Letting a compromised `rustops-server` widen `rustops-agent`'s allowlist over RPC.
- **Production OOM:** Running unconstrained builds on the 3.7 GiB production host and crashing PostgreSQL/VPN services.
- **Disruptive discovery:** Modifying files, restarting services, or hanging on symlinks/external mounts during scan.
- **Dead UI chrome:** Shipping 11 sidebar routes in v0.1 with stubbed or disabled buttons.

---

## 2. Approaches Considered (Trust Boundary & `Adopt` Model)

The v1.0 plan had an unresolved contradiction between an agent allowlist independent of the web-writable DB and UI-driven `Adopt` (`POST /api/v1/projects/:id/adopt`). Three approaches were evaluated:

| Approach | Mechanism | Trade-offs | Decision |
| :--- | :--- | :--- | :--- |
| **A: Policy-Bounded Adopt** | Root-owned `/etc/rustops/policy.toml` defines allowed boundaries (Systemd unit glob patterns, Compose root directories, hard deny-list for SSH/firewall/RustOps). Web UI can adopt & control targets **only inside** those boundaries; anything outside requires `sudo rustops-agent policy allow ...` locally. | Requires one-time policy setup (or CLI allow for out-of-policy units), keeps UI adoption smooth while preserving a real security boundary if `rustops-server` is compromised. | **Chosen** |
| **B: Strict Out-of-Band Allowlist** | UI can only request adoption; every single service requires manual `sudo` CLI whitelisting on the server. | Maximum strictness, but high operational friction for routine workflows. | Rejected |
| **C: Web-Authoritative + Hard Deny-list** | Agent trusts any adopt request from web server unless on a hardcoded deny-list. | Easiest to build, but breaks the independent allowlist security guarantee. | Rejected |

---

## 3. System Architecture & 4-Crate Workspace Boundary

```mermaid
flowchart TD
  WEB["Embedded Svelte 5 UI (rust-embed)"] --> API["rustops-server (unprivileged user: rustops)"]
  CLI["rustops CLI"] -->|"Unix socket /run/rustops/cli.sock (SO_PEERCRED)"| API
  API --> DB[("SQLite WAL\n/var/lib/rustops/rustops.db")]
  API --> JOBS["Durable Job Runner & SSE Bus"]
  JOBS -->|"Unix socket /run/rustops-agent/agent.sock\nLength-prefixed JSON v1 + SO_PEERCRED"| AGENT["rustops-agent (root, systemd-hardened)"]
  AGENT --> POLICY["/etc/rustops/policy.toml (root:root 0644)"]
  AGENT --> RT["Runtime & Host Adapters\nDocker (Bollard) / Compose / Systemd (zbus) / Supervisor / Nginx"]
  AGENT --> BUILD["Constrained Build Slice\nsystemd-run (cgroup v2, non-root, MemoryMax)"]
```

### 3.1 Compile-Time Privilege Boundary (Cargo Workspace)
Instead of the 13 crates sketched in v1.0, the workspace uses **exactly 4 crates** so the dependency graph itself enforces security isolation and keeps build times and memory minimal:

```text
rustops/
  Cargo.toml                      # Workspace root (edition = "2024", resolver = "2")
  crates/
    rustops-protocol/             # Shared wire types, domain enums, error codes, policy schema (NO axum, NO sqlx, NO bollard)
    rustops-agent/                # Privileged daemon: Unix socket server, SO_PEERCRED, policy engine, runtime/host adapters
    rustops-server/               # Unprivileged web server: Axum 0.8 API, SQLx/SQLite, auth/crypto, job runner, SSE, rust-embed UI
    rustops-cli/                  # Thin Clap client (local HTTP over /run/rustops/cli.sock) + doctor + init-admin wrapper
  web/                            # Vite + Svelte 5 + TypeScript + Tailwind CSS v4 SPA (built to web/dist, embedded in rustops-server)
  migrations/                     # Versioned SQLx SQLite migrations (embedded in rustops-server)
  packaging/
    systemd/                      # rustops.service, rustops-agent.service
    policy.example.toml
    install.sh
  docs/
    master-plan-v1.md
    adr/
    superpowers/{specs,plans}/
```

**Hard Dependency Invariants:**
1. `rustops-agent` MUST NEVER depend on `sqlx`, `axum`, `rust-embed`, or `argon2`. It cannot read or mutate the web database or session secrets.
2. `rustops-server` MUST NEVER depend on `bollard` or `zbus`, and MUST NEVER open `/var/run/docker.sock` or `/run/dbus/system_bus_socket`. All runtime interactions go through `AgentClient` over `/run/rustops-agent/agent.sock` (or `FakeAgent` in tests).
3. `rustops-protocol` keeps minimal dependencies (`serde`, `serde_json`, `thiserror`, `chrono` or `time`, `toml`).

---

## 4. Filesystem, Process & Permission Contract

| Path | Owner:Group | Mode | Purpose |
| :--- | :--- | :--- | :--- |
| `/usr/local/bin/rustops-server` | `root:root` | `0755` | Unprivileged API + embedded UI binary |
| `/usr/local/bin/rustops-agent` | `root:root` | `0755` | Privileged host/runtime agent binary |
| `/usr/local/bin/rustops` | `root:root` | `0755` | Admin CLI binary |
| `/etc/rustops/config.toml` | `root:rustops` | `0640` | Server bind address, paths, limits |
| `/etc/rustops/policy.toml` | `root:root` | `0644` | Agent trust policy (**never writable by `rustops`**) |
| `/etc/rustops/secrets.key` | `rustops:rustops` | `0600` | 32-byte XChaCha20-Poly1305 master key (key versioned) |
| `/var/lib/rustops/` | `rustops:rustops` | `0750` | `rustops.db`, `logs/`, `discovery/`, `staging/` (untrusted git checkout/scan) |
| `/run/rustops-agent/` | `root:rustops` | `0750` | Agent runtime dir (`RuntimeDirectory=rustops-agent`); `rustops` cannot unlink `agent.sock` |
| `/run/rustops-agent/agent.sock` | `root:rustops` | `0660` | Agent RPC socket; only `rustops` UID or `root` passes `SO_PEERCRED` |
| `/run/rustops/` | `rustops:rustops` | `0750` | Server runtime dir (`RuntimeDirectory=rustops`); isolated from agent dir |
| `/run/rustops/cli.sock` | `rustops:rustops` | `0660` | Local CLI HTTP-over-Unix API socket (`SO_PEERCRED`: `root` or `rustops`) |
| `/srv/rustops/` | `root:rustops` | `0750` | Root-owned runtime tree (`apps/`, `releases/`, `stacks/`, `backups/`, `archive/` writable **only** by `rustops-agent`, readable by `rustops-server`) |

**Ownership & Staging Invariant (Anti-TOCTOU):**
`rustops-server` MUST NOT have write permission on `/srv/rustops/{apps,releases,stacks,backups,archive}`. During v0.4 deployments, `rustops-server` clones/scans repositories in `/var/lib/rustops/staging/` and passes validated release specs + in-memory decrypted runtime secrets over `agent.sock` to `rustops-agent::StageRelease`; `rustops-agent` writes immutable release directories, enforces Compose/Docker security policy (`no privileged`, `no host namespace`, `no sensitive mounts` unless explicitly exempted in `policy.toml`), writes `0600` runtime env files owned by the target service user, and swaps the `current` symlink atomically.

**HTTP & Bind Policy (HTTP-Only Server):**
- `rustops-server` is **HTTP-only** (no embedded TLS stack in MVP); remote access is via SSH tunnel, VPN, or an existing host Nginx reverse proxy.
- Default bind is `127.0.0.1:8440`. Binding a non-loopback address requires explicit `allow_non_loopback_bind = true` in `config.toml`; if bound non-loopback without TLS proxy, `cookie_secure = false` is rejected unless `allow_insecure_http_on_vpn = true` is explicitly set.
- `trusted_proxies` in `config.toml` defaults to `[]` (empty). `X-Forwarded-For` and `X-Forwarded-Proto` are honored **only** when the direct peer IP is in `trusted_proxies`.

---

## 5. Policy Engine Schema (`/etc/rustops/policy.toml`)

`rustops-agent` loads `/etc/rustops/policy.toml` at startup (and on `SIGHUP` reload after validating schema). If the file is missing or invalid, the agent runs in **deny-all mutation mode** (only `Ping`, `HostInfo`, `PolicySummary`, and read-only `Discover*` within safe defaults are allowed).

```toml
schema_version = 1

[rpc]
allowed_peer_user = "rustops"
max_frame_bytes = 1048576       # 1 MiB hard cap
default_timeout_secs = 30

[protected]
# Hard-merged with built-in immutable deny list (cannot be disabled by config)
extra_deny_systemd = ["postgresql*", "pgbouncer*", "nats*", "wg-quick@*"]
extra_deny_docker_prefixes = ["rustops-"]

[adopt_boundaries]
# Web UI may adopt and run start/stop/restart ONLY on targets matching these rules
# AND NOT matching built-in or extra deny lists.
allow_systemd_patterns = []          # e.g. ["ostavpn.service", "wiremanager.service"]
allow_compose_roots = ["/srv/rustops/stacks"]
allow_docker_names = []
allow_supervisor_programs = []

[discovery]
allow_scan_roots = ["/srv", "/opt", "/etc/nginx/sites-enabled", "/etc/systemd/system"]
max_depth = 4
max_entries = 5000
follow_symlinks = false              # Hard-enforced; cannot be enabled
scan_timeout_secs = 20

[build]
enabled_on_host = false              # Off by default on constrained production hosts
memory_max = "1024M"
cpu_quota = "100%"
tasks_max = 128
timeout_secs = 600
```

**Built-in Immutable Protected Set (compiled into `rustops-agent`):**
- Systemd: `ssh.service`, `sshd.service`, `systemd-*`, `dbus*`, `ufw.service`, `nftables.service`, `iptables*`, `docker.service`, `docker.socket`, `containerd.service`, `rustops.service`, `rustops-agent.service`, `networking.service`, `NetworkManager.service`.
- Operations against protected targets return `RpcErrorCode::ProtectedService` even if an operator mistakenly adds them to `allow_systemd_patterns`.

**Canonical Path & TOCTOU Defense:**
Every filesystem target passed to the agent is canonicalized via `std::fs::canonicalize`, verified against `allow_scan_roots` / `allow_compose_roots` prefix after canonicalization, checked to ensure `symlink_metadata` is not a symlink crossing root boundaries, and written atomically (write temp file in same directory + `fsync` + `rename`).

---

## 6. Agent Wire Protocol (`rustops-protocol` v1)

### 6.1 Transport & Framing
- Transport: Unix Domain Stream Socket (`/run/rustops-agent/agent.sock`).
- Peer Auth: Immediately after `accept()`, agent reads `stream.peer_cred()` (`SO_PEERCRED`). Allowed only if `cred.uid() == 0` or `cred.uid() == resolved_uid(allowed_peer_user)`. Unauthorized peers are dropped immediately and logged.
- Framing: `[u32 big-endian payload_len][UTF-8 JSON bytes]`.
- Limits: If `payload_len == 0` or `payload_len > max_frame_bytes` (1 MiB), agent returns `RpcErrorCode::FrameTooLarge` (or closes connection) before allocating the full buffer.
- Lifecycle & Long-Running Ops:
  - Fast operations (`Ping`, `HostInfo`, `PolicySummary`, `CheckTargetPolicy`, `Discover*`, `ServiceAction`, `ServiceLogs`) run as bounded request-response calls (per-request `timeout_secs` clamped by policy `default_timeout_secs`).
  - Long-running operations (v0.4+ `RunConstrainedBuild`, `CreateBackupArtifact`, `ExecuteCleanupPlan`) return `AgentResponse::OperationAccepted { op_id }` immediately and execute under an in-memory agent task registry keyed by `op_id` (derived from `request_id`). `rustops-server` tracks progress via `OperationStatus { op_id }` and aborts cooperatively via `CancelOperation { op_id }` — surviving `rustops-server` restarts without protocol v2 breakage.

### 6.2 Envelope & Error Codes
```rust
pub const PROTOCOL_VERSION: u16 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcRequestEnvelope {
    pub version: u16,
    pub request_id: String,          // ULID/UUID propagated from HTTP X-Request-Id
    pub actor: String,               // Admin username or "system" for audit correlation
    pub timeout_secs: Option<u32>,   // Optional client deadline; clamped by agent policy max
    pub operation: AgentOperation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponseEnvelope {
    pub version: u16,
    pub request_id: String,
    pub result: Result<AgentResponse, RpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: RpcErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RpcErrorCode {
    UnsupportedVersion,
    UnauthorizedPeer,
    FrameTooLarge,
    InvalidRequest,
    PolicyDenied,
    ProtectedService,
    NotFound,
    UnsupportedRuntime,
    Timeout,
    Cancelled,
    RuntimeError,
}
```

### 6.3 Operation Catalog by Milestone
- **v0.1 (Foundation):**
  - `Ping` -> `Pong { agent_version, protocol_version, uptime_secs }`
  - `HostInfo` -> `HostInfo { hostname, os_pretty, kernel, arch, cpu_count, mem_total_bytes, mem_available_bytes, swap_total_bytes, swap_used_bytes, disk_root_total_bytes, disk_root_used_bytes }`
  - `PolicySummary` -> `PolicySummary { schema_version, loaded_from, strict_deny_mode, allow_systemd_count, allow_compose_roots, build_enabled_on_host }`
  - `CheckTargetPolicy { runtime, target }` -> `PolicyDecision { allowed, reason }` (validates deny-by-default & policy rules in v0.1)
  - `OperationStatus { op_id }` -> `OperationStatus { op_id, state, progress_message, finished_result }` (returns `NotFound` for unknown `op_id`; wired into v0.1 protocol for v0.4 forward compatibility)
  - `CancelOperation { op_id }` -> `CancelAck { op_id, cancelled }`
- **v0.2 (Discovery — Read-Only):** `DiscoverSystemd`, `DiscoverDocker`, `DiscoverSupervisor`, `DiscoverListeningPorts`, `DiscoverNginx`, `InspectProjectDir`.
- **v0.3 (Management):** `ServiceStatus`, `ServiceAction { runtime, target, action: Start | Stop | Restart }`, `ServiceLogs { runtime, target, limit, cursor }`, `ServiceMetrics`.
- **v0.4–v0.6 (Deploy / Backup / Nginx):** `StageRelease`, `RunConstrainedBuild`, `ActivateReleaseSymlink`, `RunHealthcheck`, `ApplyNginxSite`, `CreateBackupArtifact`, `ExecuteCleanupPlan`.

### 6.4 Bounded Log Streaming Design
Rather than holding long-lived bidirectional streams on the privileged agent socket, the agent serves bounded `ServiceLogs { cursor, limit <= 500 }` chunks (from `journalctl` / Docker logs). `rustops-server` polls or tails on demand, redacts secrets (matching regexes for bearer tokens, `KEY=`, PEM blocks, and known DB secret values), HTML-escapes on UI render, and fans out over bounded SSE channels.

---

## 7. Authentication, Sessions, CSRF & CLI Access

### 7.1 Zero Default Credentials & Admin Bootstrap
- On a fresh database (`users` table empty), `rustops-server` refuses all logins and logs a clear instruction: run `rustops-server init-admin --username <name>` (reads password from TTY or `--password-stdin`, minimum 12 chars).
- Password hashing: `Argon2id` (`m_cost = 19456` KiB, `t_cost = 2`, `p_cost = 1`, random 16-byte salt via `OsRng`).

### 7.2 Web Sessions & CSRF
- Login endpoint: `POST /api/v1/auth/login` with per-IP + per-username in-memory sliding-window rate limiter (e.g., 5 attempts / 5 min, 429 on exceed).
- Session token: 32 random bytes base64url-encoded sent in cookie `rustops_session` (`HttpOnly`, `SameSite=Lax`, `Path=/`, `Secure` enabled automatically when `cookie_secure = true` or request scheme is HTTPS; `false` allowed only on `127.0.0.1` SSH tunnel).
- Storage: Only `SHA-256(token)` is stored in `sessions.token_hash` with `expires_at` (default 24h idle / 7d absolute) and `revoked_at`.
- CSRF: Login also generates a random `csrf_token` stored on the session record and returned in `/api/v1/auth/me` (and non-HttpOnly `rustops_csrf` cookie). Every `POST`/`PUT`/`PATCH`/`DELETE` authenticated by cookie MUST supply a matching `X-RustOps-CSRF` header AND pass `Origin`/`Host` same-origin validation.
- Sensitive operations (`cleanup execute`, `rollback`, `delete`, `secret reveal`) require explicit `confirm_token` / password re-verification within last 10 minutes.

### 7.3 CLI Authentication (Local-Only in MVP via `/run/rustops/cli.sock`)
- `rustops-server` listens on **two** listeners:
  1. TCP `127.0.0.1:8440` (Web UI + Browser API; requires session cookie + CSRF).
  2. Unix socket `/run/rustops/cli.sock` (`rustops:rustops 0660`; verified via `SO_PEERCRED` to accept only `root` or `rustops` UID/GID).
- Requests arriving over `/run/rustops/cli.sock` are tagged with `Actor::LocalCli { uid }` and bypass browser cookies/CSRF while still writing full `audit_logs`.
- **MVP Scope:** `rustops-cli` is strictly local-only over `/run/rustops/cli.sock` (operators SSH to the host to run CLI commands). Remote HTTPS + Bearer API tokens (`api_tokens` table) are explicitly deferred post-v1.0.

---

## 8. SQLite Storage & Durable Job State Machine

### 8.1 SQLite Configuration (`sqlx` 0.8)
- `SqliteConnectOptions`: `create_if_missing(true)`, `journal_mode(SqliteJournalMode::Wal)`, `synchronous(SqliteSynchronous::Normal)`, `foreign_keys(true)`, `busy_timeout(Duration::from_secs(5))`.
- Pool split to prevent `SQLITE_BUSY`:
  - `writer_pool`: `SqlitePoolOptions::new().max_connections(1)` (serialized writes, zero lock contention).
  - `reader_pool`: `SqlitePoolOptions::new().max_connections(4)` (concurrent WAL reads for UI/SSE/metrics).
- IDs: Lexicographically sortable `UUIDv7` (or `ULID`) strings (`TEXT PRIMARY KEY`). Timestamps: RFC 3339 UTC strings (`TEXT`).
- Online backups: Always use SQLite `VACUUM INTO ?` or online backup API, never raw file copy while in WAL mode.

### 8.2 Core Schema (v0.1 Foundation Migrations + Planned Tables)
**Created in v0.1 (`migrations/0001_init.sql`):**
- `users(id, username UNIQUE, password_hash, role, created_at, updated_at)`
- `sessions(id, user_id FK, token_hash UNIQUE, csrf_token, expires_at, revoked_at, ip_address, user_agent, created_at, last_seen_at)`
- `hosts(id, hostname UNIQUE, os_pretty, kernel, arch, capabilities_json, last_seen_at, created_at)`
- `projects(id, slug UNIQUE, name, ownership, working_dir, repository_url, branch, created_at, updated_at)`
- `services(id, project_id FK NULL, runtime, external_id UNIQUE, name, ownership, status, metadata_json, last_seen_at, created_at, updated_at)`
- `jobs(id, kind, target_type, target_id, state, idempotency_key UNIQUE NULL, payload_json, result_json, error_message, lease_owner, lease_expires_at, heartbeat_at, attempts, max_attempts, created_by, created_at, started_at, finished_at)`
- `audit_logs(id, actor, actor_type, action, target_type, target_id, result, request_id, details_json, created_at)`

**Added in v0.2–v0.5 migrations:** `discovery_items`, `dependencies`, `repositories`, `deployments`, `releases`, `domains`, `secrets` (XChaCha20-Poly1305 ciphertext + 24-byte nonce + `key_version`), `backups`, `metrics`.

### 8.3 Durable Job State Machine & Crash Recovery
```mermaid
stateDiagram-v2
  [*] --> queued
  queued --> leased: claim_next (atomic UPDATE)
  leased --> running: start execution + heartbeat
  running --> running: heartbeat (+30s lease)
  running --> succeeded: complete
  running --> failed: terminal error
  queued --> cancelled: user cancel
  running --> cancelled: cooperative cancel token
  leased --> reconciling: server crash / lease expired
  running --> reconciling: server crash / lease expired
  reconciling --> failed: unrecoverable or max_attempts reached
  reconciling --> queued: safe idempotent retry (read-only ops)
  reconciling --> succeeded: actual runtime state already converged
```
- **Lease TTL:** 30s; heartbeat updates every 10s.
- **Concurrency Locks:**
  - Read-only jobs (e.g. `discovery.scan`): max 1 concurrent scan.
  - Project mutation jobs (`service.*`, `deploy`): mutex per `project_id` / `service_id`.
  - Build jobs: global concurrency = 1.
- **Startup Crash Reconciliation:** On `rustops-server` boot, any job in `leased` or `running` with expired lease (or dead `lease_owner` boot ID) transitions to `reconciling`. Read-only jobs may re-queue; mutating jobs inspect live runtime state via the agent before deciding `succeeded` vs `failed` — never blindly re-executing a half-applied deploy.

---

## 9. Discovery Identity Stability & Correlation (v0.2+)

To avoid duplicating inventory items on every re-scan when PIDs or container IDs change, each runtime uses a **deterministic `external_id`**:

| Runtime | Stable `external_id` | Evidence Sources |
| :--- | :--- | :--- |
| Systemd | `systemd:<unit_name>` (e.g. `systemd:wiremanager.service`) | D-Bus unit properties, `ExecStart`, `WorkingDirectory`, `MainPID`, cgroup |
| Compose | `compose:<canonical_project_dir>:<project>:<service>` | Docker labels `com.docker.compose.project`, `com.docker.compose.project.config_files`, `com.docker.compose.service` |
| Standalone Docker | `docker:<container_name>` | Container inspect, image digest, mounts, networks |
| Supervisor | `supervisor:<group>:<program>` | XML-RPC `supervisor.getAllProcessInfo` |
| Nginx | `nginx:<server_name>:<listen_port>` | Parsed `server_name` + `proxy_pass` upstream |

**Correlation Confidence:**
- `high`: Direct PID/cgroup match, Compose label match, or exact `proxy_pass` to bound loopback port.
- `medium`: Shared canonical `WorkingDirectory` or Git root.
- `low`: Heuristic name similarity (never auto-merged without human review).

---

## 10. Deployment Engine & Constrained Build Strategy (v0.4)

Given the 2 vCPU / 3.7 GiB RAM production server:
1. **Primary Deploy Path (Pre-built / Pull):** Pull pinned container image digest (`docker compose pull` + verified manifest) or pre-built artifact/wheelhouse from CI. Low CPU/RAM peak on production.
2. **Secondary Optional Path (On-Host Constrained Build):** Disabled by default (`[build] enabled_on_host = false`). When enabled:
   - Executed by `rustops-agent` via `systemd-run --wait --pipe --collect` transient unit with `DynamicUser=yes` (or dedicated `rustops-build` user), `MemoryMax=1024M`, `CPUQuota=100%`, `TasksMax=128`, no Docker socket, no runtime/admin secrets.
   - Python releases live under `/srv/rustops/releases/<project>/<release_id>/` with isolated `.venv` created via `uv sync --locked` (if `uv.lock` present); activation is an atomic symlink swap (`current.new` -> `rename` -> `current`) followed by controlled `systemctl restart`.
3. **SSRF-Safe Healthchecks:** HTTP/TCP healthchecks only permit `127.0.0.1`, `::1`, or the specific service's private container IP — never arbitrary external URLs or cloud metadata IPs (`169.254.169.254`).
4. **Rollback:** Re-points `current` symlink (or previous Compose image digest) and restarts. Never automatically rolls back database migrations.

---

## 11. API v1 Contract (Axum 0.8) & Phase-Gated UI

### 11.1 Axum 0.8 Conventions
- Route captures strictly use Axum 0.8 `{id}` syntax (NOT `:id`).
- Every response includes `X-Request-Id` header.
- Error JSON envelope:
  ```json
  {
    "error": {
      "code": "policy_denied",
      "message": "Target systemd:sshd.service is protected by host policy",
      "request_id": "01J..."
    }
  }
  ```
- Long-running actions return `202 Accepted` with `{ "job_id": "..." }`.
- SSE endpoint `GET /api/v1/events` emits typed events (`job.updated`, `host.metrics`, `audit.created`) with `Event::id(...)`, `Event::retry(Duration::from_secs(3))`, keep-alive every 15s, and bounded `tokio::sync::broadcast` buffer (`256`).

### 11.2 v0.1 Foundation Routes
- `GET /api/v1/health` (public minimal liveness: `{ "status": "ok" }`)
- `POST /api/v1/auth/login`, `POST /api/v1/auth/logout`, `GET /api/v1/auth/me`
- `GET /api/v1/system/info` (live host metrics + agent connection & policy summary)
- `POST /api/v1/system/check` (enqueues a real `system.check` diagnostic job -> returns `202 Accepted { "job_id": "..." }`; exercises durable job runner, agent RPC `Ping`+`HostInfo`+`PolicySummary`, `hosts` upsert, `audit_logs`, and SSE `job.updated` end-to-end in v0.1!)
- `GET /api/v1/jobs`, `GET /api/v1/jobs/{id}`, `POST /api/v1/jobs/{id}/cancel`
- `GET /api/v1/audit` (paginated audit log)
- `GET /api/v1/events` (authenticated SSE stream)
- `GET /` & fallback: embedded Svelte 5 SPA from `rust-embed` (API 404s under `/api/*` MUST return JSON 404, never `index.html`).

### 11.3 Phase-Gated Embedded UI (`web/`)
- Stack: **Svelte 5 + Vite + TypeScript + Tailwind CSS v4 (`@tailwindcss/vite`)**.
- **Phase gating:** Only navigation items with live backend endpoints exist in the sidebar:
  - **v0.1:** Login, Overview (Host CPU/RAM/Swap/Disk + Agent & Policy Health), Jobs, Audit Log.
  - **v0.2:** + Discovery (Inventory, Evidence, Confidence).
  - **v0.3:** + Projects, Services, Log Viewer.
  - **v0.4–v0.6:** + Deployments, Backups, Cleanup, Domains.
- **Visual Craft Baseline:** Linear/Vercel-inspired dark-first palette (with light toggle), `tabular-nums` for all metrics/timestamps, accessible contrast & `:focus-visible` rings, distinct `loading`, `empty`, `error`, and `synced` UI states on every view.

---

## 12. Milestone Acceptance Gates

| Version | Deliverable | Hard Pass/Fail Acceptance Gate |
| :--- | :--- | :--- |
| **v0.1 Foundation** | 4-crate workspace, `rustops-protocol` v1, `rustops-agent` (`SO_PEERCRED` + `policy.toml` + `Ping`/`HostInfo`/`PolicySummary`/`CheckTargetPolicy`), `rustops-server` (Axum 0.8 + SQLite WAL + Argon2id/Session/CSRF + Job State Machine + SSE + embedded Svelte 5 UI), `rustops-cli` (`status`, `doctor`, `init-admin`), systemd units | `cargo clippy -- -D warnings` & `cargo test --workspace` green; unauthorized peer & protected target rejected by agent; CSRF missing rejected; fresh start + restart preserves users/jobs/audit; UI renders live agent/host status with zero console errors. |
| **v0.2 Discovery** | Read-only adapters (Docker/Compose/Systemd/Supervisor/Ports/Nginx) + correlator + Discovery UI | Detects sanitized fixtures with deterministic `external_id`; zero mutations on host; re-scan produces zero duplicates; symlink escape rejected. |
| **v0.3 Management** | Policy-Bounded Adopt, start/stop/restart, bounded redacted logs, resource metrics | `Discovered` targets cannot be mutated; out-of-policy `Adopt` denied by agent; protected units always rejected; every action audited. |
| **v0.4 Git & Deploy** | Staging import + Gitleaks scan, pre-built & constrained-slice Python/Compose deploy, SSRF-safe healthcheck, rollback | Successful deploy + forced healthcheck failure triggers automatic rollback; crash mid-deploy reconciles cleanly; zero secret leakage in logs. |
| **v0.5 Backup & Cleanup** | Online SQLite/PG backups, checksum/encryption, dry-run cleanup plans with staleness check | Verified restore drill on isolated target; stale cleanup plan rejected; active volumes protected. |
| **v0.6 PaaS** | Scoped Nginx include generation (`nginx -t` + atomic rollback), Certbot renewal check, signed webhooks | Invalid Nginx config rejected without reload; bad HMAC / replayed webhook rejected. |
| **v1.0 Production** | Hardening audit, idle RAM/CPU benchmark, upgrade/uninstall idempotency, real-server migration pilot | Idle RSS/CPU benchmarked and documented; full restore drill passed; Webmin/Usermin safely retired after verification. |

---

## 13. Explicitly Left to the Builder
- Exact internal file/module splits beyond the 4-crate boundary (pinned per-milestone in `docs/superpowers/plans/`).
- Choice of `uuid` (v7) vs `ulid` crate for sortable IDs.
- Exact Svelte component folder layout and icon set (`lucide-svelte` or inline SVGs).
- Specific Linux `sysinfo` vs direct `/proc` parsing inside `rustops-agent` for `HostInfo` (prefer minimal memory footprint).
