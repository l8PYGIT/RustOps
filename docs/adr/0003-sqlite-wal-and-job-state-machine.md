# ADR-0003: SQLite WAL Split-Pool, Durable Jobs & Constrained Build Strategy

- **Status:** Accepted
- **Date:** 2026-12-13

## Context
RustOps targets a single constrained Linux VPS (2 vCPU, 3.7 GiB RAM, heavy swap pressure) with no Redis or external DB for the panel itself, while supporting concurrent UI polling, SSE streams, and long-running deployment/discovery jobs.

## Decision
1. **SQLite WAL Split-Pool:** Configure `journal_mode=WAL`, `synchronous=NORMAL`, `foreign_keys=ON`, `busy_timeout=5000ms` with a dedicated `max_connections(1)` writer pool and a `max_connections(4)` reader pool to eliminate `SQLITE_BUSY` write contention.
2. **Durable Job State Machine:** Persist jobs in SQLite with `queued -> leased -> running -> succeeded|failed|cancelled|reconciling`, 30s leases, 10s heartbeats, idempotency keys, and startup crash reconciliation that inspects actual runtime state before retrying mutations.
3. **Pre-Built First Deployments (v0.4):** Default to deploying pre-built images/artifacts (`[build] enabled_on_host = false`). Optional on-host builds execute inside `systemd-run` transient cgroup v2 slices (`MemoryMax=1024M`, `CPUQuota=100%`, `TasksMax=128`, max 1 concurrent build) to prevent OOM-killing production services.

## Consequences
- Zero external broker/DB overhead while remaining crash-safe and contention-free.
- Protects co-located PostgreSQL/VPN workloads on 3.7 GiB RAM hosts from build spikes.
