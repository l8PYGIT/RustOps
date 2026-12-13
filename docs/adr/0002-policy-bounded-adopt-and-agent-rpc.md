# ADR-0002: Policy-Bounded Adopt & Versioned Unix Socket RPC

- **Status:** Accepted
- **Date:** 2026-12-13

## Context
The v1.0 plan required an agent target allowlist independent of the web-writable SQLite database, yet also allowed Web UI `Adopt` actions to enable `start/stop/restart` on discovered services. Without a boundary, a compromised web server could adopt and disrupt arbitrary host services.

## Decision
1. Enforce **Policy-Bounded Adopt**: `/etc/rustops/policy.toml` is owned by `root:root` (`0644`) and never writable by the `rustops` user. It declares allowed Systemd unit patterns, Compose root directories, and scan roots, merged with a hardcoded immutable deny-list (SSH, firewall, Docker daemon, RustOps itself).
2. Web UI / `rustops-server` may adopt and control services **only within** those boundaries. Extending boundaries requires a local root action (`sudo rustops-agent policy allow ...` or editing `policy.toml` + `SIGHUP`).
3. Agent RPC runs over `/run/rustops-agent/agent.sock` (`RuntimeDirectory=rustops-agent`, `root:rustops 0660`, isolated from `rustops-server`'s `/run/rustops/cli.sock`) with `SO_PEERCRED` verification, 4-byte big-endian length-prefixed UTF-8 JSON framing, protocol version `1`, hard 1 MiB frame cap, per-request deadlines, and `OperationStatus`/`CancelOperation` handles for long-running ops.
4. Runtime directories `/srv/rustops/{apps,releases,stacks,backups,archive}` are owned by `root:rustops 0750` (writable only by `rustops-agent`), preventing TOCTOU or trojanized Compose attacks from a compromised web server.

## Consequences
- Compromise of `rustops-server` cannot escalate to arbitrary host control or disable SSH/firewall/panel services.
- Operators retain smooth UI adoption for approved namespaces/directories without SSHing for every single service.
- CLI access to `rustops-server` uses a separate `/run/rustops/cli.sock` (`SO_PEERCRED`), eliminating plaintext admin credentials on disk.
