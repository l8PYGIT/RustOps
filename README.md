<p align="center">
  <img src="docs/assets/rustops-banner.jpg" alt="RustOps — Local-First Linux Server Manager & Lightweight PaaS" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/l8PYGIT/RustOps/actions/workflows/ci.yml">
    <img src="https://github.com/l8PYGIT/RustOps/actions/workflows/ci.yml/badge.svg" alt="CI" />
  </a>
  <a href="https://github.com/l8PYGIT/RustOps/actions/workflows/release.yml">
    <img src="https://github.com/l8PYGIT/RustOps/actions/workflows/release.yml/badge.svg" alt="Release" />
  </a>
  <img src="https://img.shields.io/badge/rust-edition%202024-orange?logo=rust" alt="Rust Edition 2024" />
  <img src="https://img.shields.io/badge/ui-Svelte%205%20%2B%20Tailwind%20v4-3b82f6?logo=svelte" alt="Svelte 5 + Tailwind v4" />
  <img src="https://img.shields.io/badge/idle%20RAM-16.5%20MiB-22c55e" alt="16.5 MiB Idle RAM" />
  <a href="LICENSE-MIT">
    <img src="https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-blue" alt="MIT / Apache-2.0" />
  </a>
</p>

<p align="center">
  <strong>Local-first Linux server manager &amp; lightweight Git PaaS built in Rust.</strong><br />
  Replaces heavy root panels (Webmin, Nginx UI, Glances, Multivisor) with two tiny privilege-separated binaries, SQLite WAL, and a single embedded Svelte 5 UI — running at <strong>16.5 MiB combined idle RAM</strong>.
</p>

---

## Dashboard Preview

<p align="center">
  <img src="docs/assets/rustops-overview.png" alt="RustOps v1.0 System Overview Dashboard" width="95%" />
</p>

## Why RustOps?

- **Zero external runtime dependencies:** No Redis, Node.js runtime, PostgreSQL server, or Kubernetes required to run the panel. Everything compiles into self-contained binaries with `rust-embed` + SQLite WAL.
- **Real privilege separation (enforced at compile time):** The web/API process runs unprivileged (`rustops:rustops`) and **cannot** touch Docker sockets, D-Bus, or root files. All privileged host actions go through a tiny `rustops-agent` daemon over a `SO_PEERCRED`-verified Unix socket governed by a root-owned `/etc/rustops/policy.toml`.
- **Non-disruptive Discovery & Policy-Bounded Adopt:** Existing Docker, Compose, Systemd, Supervisor, Nginx, and Python services are discovered read-only with deterministic IDs and evidence before explicit operator adoption.
- **Built for constrained VPS hosts:** Designed around real 2 vCPU / 3.7 GiB RAM servers — pre-built deployments by default (`enabled_on_host = false`), optional `systemd-run` cgroup v2 build slices, SSRF-safe health checks, automatic rollback, WAL-safe online backups (`VACUUM INTO`), and isolated restore drills.

---

## Architecture

```mermaid
flowchart TD
  WEB["Embedded Svelte 5 + Tailwind v4 UI"] --> API["rustops-server (unprivileged: rustops)"]
  CLI["rustops CLI"] -->|"Unix socket /run/rustops/cli.sock (SO_PEERCRED)"| API
  API --> DB[("SQLite WAL Split-Pool\nwriter=1 · reader=4")]
  API --> JOBS["Durable Job Runner & Shared SSE Bus"]
  JOBS -->|"Unix socket /run/rustops-agent/agent.sock\n4-byte BE JSON RPC v1 + SO_PEERCRED"| AGENT["rustops-agent (root, systemd-hardened)"]
  AGENT --> POLICY["/etc/rustops/policy.toml (root:root 0644)"]
  AGENT --> RT["Adapters: Bollard (Docker/Compose) · zbus (Systemd) · Supervisor · Nginx"]
  AGENT --> BUILD["Optional Constrained Build Slice\nsystemd-run (cgroup v2, DynamicUser, MemoryMax)"]
```

### 4-Crate Compile-Time Privilege Boundary

| Crate | Responsibility | Hard Dependency Invariant |
| :--- | :--- | :--- |
| `rustops-protocol` | Shared domain enums, 4-byte BE JSON RPC v1 framing (`1 MiB` cap), `policy.toml` & `rustops.toml` schemas | Minimal (`serde`, `toml`, `thiserror`, `tokio` `io-util`) |
| `rustops-agent` | Privileged host daemon: `SO_PEERCRED`, immutable deny-list + `policy.toml`, Bollard/zbus/Supervisor/Nginx adapters, atomic symlink swap | **NEVER** depends on `sqlx`, `axum`, `rust-embed`, `argon2`, `chacha20poly1305`, or `hmac` |
| `rustops-server` | Unprivileged Axum 0.8 API, SQLite WAL split-pool, Argon2id/CSRF auth, `XChaCha20-Poly1305` secrets, durable jobs, SSE, embedded UI | **NEVER** depends on `bollard` or `zbus` |
| `rustops-cli` | Local operator CLI over `/run/rustops/cli.sock` (`SO_PEERCRED`) | Zero plaintext admin passwords on disk |

---

## Features (v2.4)

- **Foundation & Security:** Zero default credentials (`init-admin` Argon2id), `HttpOnly`/`SameSite=Lax` sessions, constant-time `X-RustOps-CSRF` + `Origin` protection, `trusted_proxies`-aware login rate limiter, immutable protected unit deny-list (`ssh*`, `ufw`, `nftables`, `iptables*`, `systemd-*`, `docker*`, `rustops*`), symlink/TOCTOU traversal defenses, and full append-only audit logs.
- **Unified Runtime Services & Centralized Logs (`v2.4`):** Dedicated **Project → Runtime Services** tab reconciling repository Compose files, `rustops.toml` `[[components]]`, UI-managed components, managed PostgreSQL/Redis infrastructure, and live Docker containers (`running`, `stopped`, `missing`, `orphaned`, `drift`, `degraded`, `failed`). Independent per-service lifecycle actions (`--no-deps` so sibling services are never disrupted), sanitized inspect, live CPU/RAM/I/O stats, combined & per-service live SSE log streaming with search/level/timestamp/previous filters, secret redaction, and crash timelines.
- **Native Managed Redis / Valkey (`v2.4`):** First-class private Redis/Valkey support (`existing`, `dedicated`, `shared`, `external`, `unix`, `valkey`) with automatic repository detection (recognizing `cache`, `redis`, `queue`, `session-store`, Unix sockets, `--port 0`, memory/eviction/persistence flags) that prevents duplicate provisioning, a dedicated **Redis Wizard**, 13 live Redis metrics, password rotation, backup/restore, and safe mode migration.
- **Advanced `rustops.toml` Manifest (`v2.4`):** Backwards-compatible `[services.redis]` and extended `[[components]]` (CPU/RAM limits & reservations, restart policies, healthchecks, `depends_on_conditions`, `env_allowlist`, `:ro` named volumes, pull policies, graceful shutdown, replicas), sidecar network isolation (only primary + explicitly opted-in services attach to shared/stack bridges), and live manifest validation + effective configuration provenance preview.
- **CI/CD Triggers, Image Digests & Deployment Reliability (`v2.4`):** Git push, GitHub Actions (`workflow_run`), container registry (`package`/`registry_package`), manual, and scheduled triggers with `waiting_for_ci` gating, out-of-order/cancelled build handling, immutable image digest persistence & digest-pinned rollback, non-destructive deployment **Dry-Run** (image/env/config diff + resource estimates), deployment comparison, and a **Single-Instance Polling Guard** for Telegram polling bots.
- **Self-Healing Health Policies, Historical Metrics, Topology & Alerts (`v2.4`):** Per-service health probes (`http`, `tcp`, `docker_native`, `process`, `redis_ping`, `postgres_ready`, `unix_socket`), required vs optional (`Degraded`) dependencies, bounded exponential-backoff recovery with crash-loop/OOM detection and `intentionally_stopped` protection, bounded SQLite historical metrics (`5m`–`30d` rollups) with lightweight SVG dashboards (`/monitoring`), interactive dependency graph with selective private linking (`/topology`), dedicated Docker Volumes manager with safe backup/restore/migrate and protected-volume cleanup preview (`/volumes`), and multi-channel notifications (`/alerts`: Telegram, Discord, Webhook, Email) with dedup, cooldown, and recovery alerts.
- **App Stacks, Private Registries, Database Ops & Cron (`v2.1`–`v2.3`):** Multi-repo isolated App Stacks (`rustops-stack-<slug>`), `${{alias.*}}` secret references, ephemeral scoped GHCR/Docker Hub/custom registry auth, BuildKit-cached deploys with real cancellation, durable PostgreSQL migration, direct SQLite/Postgres upload, and built-in UTC Cron Jobs (`/cron`).
- **Read-Only Discovery, Backups & PaaS Primitives:** Non-disruptive Docker/Compose/Systemd/Supervisor/Nginx discovery, WAL-safe online SQLite backups (`VACUUM INTO`) with isolated restore drills, scoped Nginx include generation (`nginx -t` + atomic rollback), Certbot SSL audit, and HMAC-SHA256 webhooks.

---

## Measured Benchmarks (`--release`, Linux `x86_64`)

| Metric | Measured Value | Target |
| :--- | :--- | :--- |
| `rustops-agent` idle `VmRSS` | **6.17 MiB** (`6,320 KiB`) | — |
| `rustops-server` idle `VmRSS` | **10.34 MiB** (`10,588 KiB`) | — |
| **Combined total idle `VmRSS`** | **16.51 MiB** | 30–80 MiB |
| Release binaries (`rustops` / `rustops-agent` / `rustops-server`) | `2.8 MiB` / `10 MiB` / `13 MiB` | Single self-contained binaries |
| Embedded Svelte 5 SPA (`web/dist`) | `36.58 KiB` gzip JS + `5.00 KiB` gzip CSS | Zero Node runtime in production |

---

## Quick Start

### One-Line Install (Linux `x86_64`)

Downloads the latest GitHub Release archive, verifies its `SHA256SUMS.txt` digest, creates the unprivileged `rustops` user and directories, installs binaries + systemd units, and never touches existing Nginx, Docker, or firewall configs:

```bash
curl -fsSL https://raw.githubusercontent.com/l8PYGIT/RustOps/main/install.sh | sudo bash
```

Pin a specific release version:

```bash
curl -fsSL https://raw.githubusercontent.com/l8PYGIT/RustOps/main/install.sh | sudo RUSTOPS_VERSION=v1.0.0 bash
```

Prefer inspecting before running?

```bash
curl -fsSL https://raw.githubusercontent.com/l8PYGIT/RustOps/main/install.sh -o install-rustops.sh
less install-rustops.sh
sudo bash install-rustops.sh
```

Then complete initial setup:

```bash
# 1. Review & configure allowed adoption boundaries
sudo nano /etc/rustops/policy.toml

# 2. Create initial admin user (no default password exists)
sudo -u rustops /usr/local/bin/rustops-server init-admin --username admin

# 3. Enable and start services
sudo systemctl enable --now rustops-agent.service rustops.service

# 4. Access the Web UI safely over an SSH tunnel (bound to 127.0.0.1:8440 by default)
ssh -L 8440:127.0.0.1:8440 user@your-server
# Open http://127.0.0.1:8440
```

### Build from Source

Requires Rust (`edition = "2024"`), Node 22+, and `pnpm` 10+:

```bash
# 1. Build embedded Svelte 5 + Tailwind CSS v4 frontend
pnpm --dir web install --frozen-lockfile
pnpm --dir web check && pnpm --dir web build

# 2. Build optimized release binaries
cargo build --release --workspace

# 3. Run local idempotent installer
sudo ./packaging/install.sh
```

### Operator CLI

```bash
rustops status [--json]
rustops doctor [--async]
rustops scan [--json]
rustops projects list
rustops service list
rustops service adopt systemd:wiremanager.service
rustops service restart systemd:wiremanager.service
rustops logs systemd:wiremanager.service --limit 100
rustops deploy ostavpn
rustops rollback <deployment_id>
rustops backup create --label nightly
rustops backup verify <backup_id>
rustops cleanup --dry-run
rustops jobs list
```

---

## Development & Verification

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
pnpm --dir web check && pnpm --dir web build
bash -n install.sh packaging/install.sh
```

## Documentation

- [`rustops.toml` Manifest Reference (v2.4)](docs/rustops-toml.md)
- [REST API Reference (v2.4)](docs/api.md)
- [Upgrading to v2.4](docs/upgrading-v2.4.md)
- [Architecture Contract & Supplementary Spec (v2.0)](docs/superpowers/specs/2026-12-13-rustops-architecture-design.md)
- [Architecture Decision Records (ADRs)](docs/adr/)
- [RustOps-Ready Agent Skill (`rustops-ready`)](skills/rustops-ready/SKILL.md)
- [Changelog](CHANGELOG.md)

## License

Dual-licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at your option.
