# ADR-0001: Four-Crate Workspace & Compile-Time Privilege Boundary

- **Status:** Accepted
- **Date:** 2026-12-13

## Context
The initial v1.0 plan sketched 13 Cargo crates while also noting that MVP only needs core/server/agent/runtime/db/cli. More importantly, `rustops-server` (unprivileged web server) and `rustops-agent` (privileged host daemon) sit across a hard security trust boundary.

## Decision
Organize the repository into **4 crates**:
1. `rustops-protocol`: shared wire envelopes, typed errors, domain enums, and policy schema (minimal dependencies).
2. `rustops-agent`: privileged Unix-socket daemon, policy engine, and host/runtime adapters.
3. `rustops-server`: unprivileged Axum 0.8 API, SQLx/SQLite WAL storage, auth/crypto, job runner, SSE, and embedded Svelte 5 UI.
4. `rustops-cli`: thin local Clap CLI speaking to `rustops-server` over `/run/rustops/cli.sock` (`SO_PEERCRED`).

## Consequences
- `rustops-agent` cannot import `sqlx`, `axum`, or `rust-embed` at compile time, keeping its attack surface and idle RAM (~5–10 MiB) minimal.
- `rustops-server` cannot import `bollard` or `zbus`, guaranteeing all host interactions pass through the policy-enforcing RPC boundary (and are cleanly mockable with `FakeAgent`).
- Internal domains (discovery, deploy, backup, cleanup) stay as modules inside `server`/`agent` until real extraction pressure appears.
