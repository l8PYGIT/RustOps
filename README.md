# RustOps v1.0 — Local-First Linux Server Manager & Lightweight PaaS

RustOps is a low-footprint, local-first Linux server manager and Git PaaS built in Rust with an embedded Svelte 5 + Tailwind CSS v4 web UI and a matching local operator CLI.

## Architecture & Security Model

```text
Web Browser (SSH tunnel / VPN / Nginx) ──▶ rustops-server (unprivileged `rustops`, HTTP-only 127.0.0.1:8440)
Local Operator (`rustops` CLI)         ──▶ /run/rustops/cli.sock (SO_PEERCRED: root or rustops)
rustops-server                         ──▶ SQLite WAL (/var/lib/rustops/rustops.db, writer=1 / reader=4)
rustops-server                         ──▶ /run/rustops-agent/agent.sock (SO_PEERCRED, 1 MiB JSON RPC v1)
rustops-agent (root, systemd-hardened) ──▶ /etc/rustops/policy.toml (root:root 0644) + Bollard / zbus / Nginx
```

### Hard Invariants
- **Compile-time privilege boundary (4 crates):**
  - `rustops-protocol`: shared domain types, RPC v1 framing, `policy.toml` & `rustops.toml` schemas.
  - `rustops-agent`: privileged daemon (`bollard`, `zbus`, Nginx, constrained builds); **never** depends on `sqlx`, `axum`, `rust-embed`, `argon2`, `chacha20poly1305`, or `hmac`.
  - `rustops-server`: unprivileged web/API/job daemon; **never** depends on `bollard` or `zbus`.
  - `rustops-cli`: thin local CLI over `/run/rustops/cli.sock` (`SO_PEERCRED`).
- **Policy-Bounded Adopt:** Root-owned `/etc/rustops/policy.toml` merged with a compiled immutable deny-list (`ssh*`, `systemd-*`, `dbus*`, `ufw`, `nftables`, `iptables*`, `docker*`, `containerd`, `rustops*`, `networking*`). Unadopted (`discovered`) services cannot be started/stopped/restarted.
- **Zero default credentials:** First admin must be created explicitly via `rustops init-admin --username <name>` (Argon2id, min 12 chars).
- **Encrypted secrets & log redaction:** Project env secrets are encrypted at rest with `XChaCha20-Poly1305` (unique 24-byte nonces), decrypted only in memory for staging, and Bearer/env/PEM tokens are redacted from log streams.
- **Safe defaults for constrained VPS hosts:** On-host builds default to `enabled_on_host = false` (and use `systemd-run` transient cgroup v2 slices when enabled), healthchecks enforce SSRF protection (loopback/private only), Nginx changes validate with `nginx -t` + atomic rollback, and cleanup refuses stale plans and active volumes/databases.

## Measured v1.0 Benchmarks (`--release`, Linux x86_64)

| Metric | Measured Value | Target |
| :--- | :--- | :--- |
| `rustops-agent` idle `VmRSS` | **6.17 MiB** (6,320 KiB) | — |
| `rustops-server` idle `VmRSS` | **10.34 MiB** (10,588 KiB) | — |
| **Combined idle `VmRSS`** | **16.51 MiB** | 30–80 MiB |
| Release binaries (`cli` / `agent` / `server`) | `2.8M` / `10M` / `13M` | Single self-contained binaries |
| Embedded SPA bundle (`web/dist`) | `36.58 kB` gzip JS + `5.00 kB` gzip CSS | Zero Node runtime at deploy |

## Build, Run & Test

```bash
# 1. Build embedded Svelte 5 + Tailwind v4 UI
pnpm --dir web install
pnpm --dir web check && pnpm --dir web build

# 2. Build Rust workspace (release)
cargo build --release --workspace

# 3. Full verification suite
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
bash -n packaging/install.sh
```

## Operator CLI Quick Reference

```bash
rustops init-admin --username admin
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

## Production VPS Installation & Migration Notes

1. **Back up the target server off-host first** and verify a restore drill before any service changes.
2. Run the idempotent installer on Ubuntu 24.04 / Debian 12+: `sudo ./packaging/install.sh` (creates `rustops` user, `/etc/rustops`, `/var/lib/rustops`, `/srv/rustops/{apps,releases,stacks,backups,archive}` owned `root:rustops 0750`; does **not** alter existing Nginx, Docker, or firewall configs).
3. Review `/etc/rustops/policy.toml` (explicitly configure `allow_systemd_patterns` / `allow_compose_roots` for services you want to adopt).
4. Create your admin user (`sudo -u rustops rustops-server init-admin --username admin`) and access the UI over an SSH tunnel:
   ```bash
   ssh -L 8440:127.0.0.1:8440 user@your-server
   ```
5. Run read-only `rustops scan` first, compare inventory against the live host, and only adopt/migrate services or retire legacy tools (e.g., Webmin/Usermin) after verifying backups and endpoints.

## Reference Docs
- [Architecture Contract & Supplementary Spec (v2.0)](docs/superpowers/specs/2026-12-13-rustops-architecture-design.md)
- [Original Master Plan (v1.0)](docs/master-plan-v1.md)
- [ADRs](docs/adr/) · [Changelog](CHANGELOG.md)
