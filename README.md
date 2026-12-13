# RustOps (v0.1 Foundation)

RustOps is a lightweight, privilege-separated Linux operations control plane written in Rust with an embedded Svelte 5 + Tailwind CSS v4 web UI.

> **Current Status:** v0.1 Foundation only. Discovery adapters, service adopt/control, Git deploy, backup/restore, and Nginx/SSL management are intentionally out of scope until v0.2+.

---

## Architecture & Security Boundary

RustOps enforces a strict four-crate workspace and compile-time privilege boundary:

| Crate | Role | Privilege | Boundary Invariant |
| :--- | :--- | :--- | :--- |
| `rustops-protocol` | Protocol v1 framing (4-byte BE, 1 MiB cap), domain enums, RPC envelopes, `PolicyConfig` | Shared library | Zero web/DB/runtime deps (`serde`, `toml`, `thiserror`, `tokio` `io-util` only) |
| `rustops-agent` | Host telemetry & policy-bounded agent daemon | `root:rustops` | **Never** depends on `sqlx`, `axum`, `rust-embed`, or `argon2`; enforces `SO_PEERCRED` on `/run/rustops-agent/agent.sock` (`0660`) and immutable protected service deny-list |
| `rustops-server` | Axum 0.8 HTTP API, SQLite WAL persistence, Argon2id/CSRF auth, durable job runner, embedded SPA | `rustops:rustops` (unprivileged) | **Never** depends on `bollard` or `zbus`; never opens Docker or D-Bus sockets; talks to host strictly via `AgentClient` |
| `rustops-cli` | `rustops` operator CLI (`status`, `doctor`, `jobs list`, `init-admin`) | Local operator (`SO_PEERCRED`) | Speaks HTTP/1.1 over `/run/rustops/cli.sock` (`rustops:rustops 0660`) |

Key security defaults:
- **Zero default credentials:** No built-in password exists; an administrator must be created via `init-admin` (minimum 12 characters, Argon2id `m=19456 KiB, t=2, p=1`).
- **Loopback-only by default:** `rustops-server` binds `127.0.0.1:8440` and refuses non-loopback binds unless `allow_non_loopback_bind = true` and cookie security flags are explicitly configured.
- **CSRF & proxy-spoof protection:** Mutating web requests require `X-RustOps-CSRF` (constant-time checked) and same-origin verification; `X-Forwarded-For` / `X-Forwarded-Proto` are ignored unless the peer IP is in `trusted_proxies`.
- **Immutable policy deny-list:** Even if `/etc/rustops/policy.toml` is misconfigured, `rustops-agent` blocks `ssh`/`sshd`, `systemd-*`, `dbus*`, `ufw`, `nftables`, `iptables*`, `docker`, `containerd`, `rustops`, `rustops-agent`, and networking units, and rejects symlinks escaping `allow_compose_roots`.

---

## Prerequisites

- **OS:** Linux (tested on Ubuntu 24.04 / Debian 12+ profile)
- **Build toolchain:**
  - Rust (`rustc 1.100+`, `cargo`, `rustfmt`, `clippy`)
  - Node.js (`v22+` / `v26+`) & `pnpm` (`10+`) for building the embedded `web/dist` bundle
  - SQLite 3 (bundled via `sqlx` / `libsqlite3`)

---

## Build, Test & Verification

```bash
# 1. Build the embedded Svelte 5 + Tailwind v4 frontend bundle
pnpm --dir web install
pnpm --dir web check
pnpm --dir web build

# 2. Build all Rust workspace binaries
cargo build --workspace

# 3. Run formatting, strict lints, and full workspace tests
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 4. Verify compile-time privilege boundary invariants (both must output nothing)
cargo tree -p rustops-agent | grep -E '(^| )(sqlx|axum|rust-embed|argon2) ' || true
cargo tree -p rustops-server | grep -E '(^| )(bollard|zbus) ' || true
```

---

## Installation & Quickstart (Systemd)

Build release binaries (after building `web/dist`):

```bash
pnpm --dir web build
cargo build --release --workspace
```

Run the idempotent installer as `root` (creates the `rustops` user/group, `/etc/rustops`, `/var/lib/rustops`, `/srv/rustops/{apps,releases,stacks,backups,archive}`, example configs if missing, `/etc/rustops/secrets.key`, and installs binaries + systemd units without modifying Nginx, firewall, or Docker):

```bash
sudo ./packaging/install.sh
```

Create the initial admin account **as the `rustops` user** so the SQLite WAL database files remain owned by `rustops:rustops`:

```bash
sudo -u rustops /usr/local/bin/rustops init-admin --username admin
```

Enable and start the services:

```bash
sudo systemctl enable --now rustops-agent.service rustops.service
```

### Accessing the Web UI Safely

`rustops-server` listens on `127.0.0.1:8440` by default. Open an SSH local tunnel from your workstation:

```bash
ssh -L 8440:127.0.0.1:8440 <user>@<server-host>
```

Then open `http://127.0.0.1:8440` in your browser and sign in with the admin account created via `init-admin`.

---

## Operator CLI (`rustops`)

Run as `root` or `sudo -u rustops` so `SO_PEERCRED` authorizes access to `/run/rustops/cli.sock`:

```bash
# Show server, agent, policy, and host summary
sudo -u rustops rustops status
sudo -u rustops rustops status --json

# Check socket, server health, agent connectivity, and policy mode
sudo -u rustops rustops doctor

# Trigger a live `system.check` job and wait for completion
sudo -u rustops rustops doctor --async

# List recent jobs
sudo -u rustops rustops jobs list --limit 20

# Create an admin user (delegates to rustops-server init-admin)
sudo -u rustops rustops init-admin --username admin
```

---

## v0.1 Foundation Scope & Limitations

Included in v0.1:
- Protocol v1 framing, `PolicyEngine` with immutable protected service deny-list & symlink-safe path validation, Linux host telemetry (`rustops-agent`)
- SQLite WAL split-pool, Argon2id auth + CSRF + rate limiting, durable job state machine with startup crash reconciliation, SSE event stream (`rustops-server`)
- Phase-gated embedded UI strictly exposing **Overview**, **Jobs**, and **Audit Log**
- `rustops` CLI (`status`, `doctor`, `jobs list`, `init-admin`), hardened systemd units, example configs, and idempotent `packaging/install.sh`

Not included in v0.1 (planned for v0.2–v0.6):
- Read-only discovery adapters (Docker, Compose, Systemd, Supervisor, Ports, Nginx)
- Service adopt / start / stop / restart & log tailing
- Git staging import, secret scanning, and `systemd-run` builds
- Backup/restore drills, cleanup planner, Nginx vhost / Certbot automation, and webhooks
