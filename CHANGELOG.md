# Changelog

All notable changes to RustOps are documented in this file.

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
