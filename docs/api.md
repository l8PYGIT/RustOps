# RustOps v2.4 REST API Reference

All endpoints under `/api/v1/*` require either an authenticated session cookie (plus `X-RustOps-CSRF` for mutating methods) or a `SO_PEERCRED`-verified local CLI connection over `/run/rustops/cli.sock`. The sole unauthenticated endpoint is `/api/v1/webhooks/git/{project}` (verified via constant-time HMAC-SHA256 `X-Hub-Signature-256`).

---

## 1. Manifest Validation & Effective Preview

| Method | Endpoint | Description |
| :--- | :--- | :--- |
| `POST` | `/api/v1/projects/{id}/manifest/validate` | Validate `rustops.toml` (from repo or request body) against v2.4 schema and security gates. |
| `POST` | `/api/v1/projects/{id}/manifest/preview` | Return effective merged configuration with per-field provenance (`repository`, `ui_override`, `stack`, `project`, `default`) and detected Compose/Redis services. |

## 2. Unified Runtime Services & Centralized Logs

| Method | Endpoint | Description |
| :--- | :--- | :--- |
| `GET` | `/api/v1/projects/{id}/runtime-services` | Reconcile repository Compose, `rustops.toml` components, UI components, managed infra, and live Docker containers (distinguishing `running`, `stopped`, `missing`, `orphaned`, `drift`, `degraded`, `failed`). |
| `POST` | `/api/v1/projects/{id}/runtime-services/{service}/action` | Isolated per-service lifecycle control (`start`, `stop`, `restart`, `recreate`, `pull`, `rebuild`) using `--no-deps` so sibling services are never disrupted. Stopping marks `intentionally_stopped = true`. |
| `GET` | `/api/v1/projects/{id}/runtime-services/{service}/inspect` | Return sanitized runtime inspection (command, mounts, networks, ports, redacted env, labels). |
| `GET` | `/api/v1/projects/{id}/runtime-services/{service}/metrics` | Live CPU, memory, network I/O, block I/O, and PID stats for a single service. |
| `GET` | `/api/v1/projects/{id}/logs` | Query combined or per-service redacted logs (`?service=&level=&q=&since=&until=&previous=true&limit=200`) plus crash timeline and deployment correlation. |
| `GET` | `/api/v1/projects/{id}/logs/stream` | Server-Sent Events (`text/event-stream`) live streaming logs with service, level, and query filtering. |

## 3. Native Managed Redis / Valkey

| Method | Endpoint | Description |
| :--- | :--- | :--- |
| `GET` | `/api/v1/projects/{id}/redis` | Current project Redis configuration + auto-detected repository Redis services. |
| `POST` | `/api/v1/projects/{id}/redis/apply` | Provision or update managed Redis/Valkey (`existing`, `dedicated`, `shared`, `external`, `unix`, `valkey`). Returns `409 duplicate_redis_prevented` if the repo already provides Redis unless explicitly forced. |
| `GET` | `/api/v1/projects/{id}/redis/metrics` | Live 13-point Redis metrics (`used_memory_bytes`, `peak_memory_bytes`, `maxmemory_bytes`, `connected_clients`, `ops_per_sec`, `keyspace_hits`, `keyspace_misses`, `hit_ratio`, `evicted_keys`, `expired_keys`, `fragmentation_ratio`, `uptime_secs`, `persistence_status`, `ping_latency_ms`). |
| `POST` | `/api/v1/projects/{id}/redis/test` | Verify private TCP or Unix socket connectivity and return round-trip latency. |
| `POST` | `/api/v1/projects/{id}/redis/rotate-password` | Rotate managed Redis password and update encrypted `REDIS_URL`. |
| `POST` | `/api/v1/projects/{id}/redis/backup` | Create a persistent Redis RDB/AOF backup archive. |
| `POST` | `/api/v1/projects/{id}/redis/restore` | Restore a Redis backup archive (requires explicit confirmation). |
| `POST` | `/api/v1/projects/{id}/redis/migrate` | Safely migrate Redis configuration between supported modes. |
| `GET` | `/api/v1/infra/redis/overview` | Host-wide managed Redis/Valkey instances and backups. |
| `DELETE` | `/api/v1/infra/redis/backups/{filename}` | Delete a stored Redis backup archive. |

## 4. Volume & Storage Management

| Method | Endpoint | Description |
| :--- | :--- | :--- |
| `GET` | `/api/v1/volumes` | List Docker volumes with project ownership, attached containers, mount paths, size, creation timestamp, backup status, and orphaned status. |
| `GET` | `/api/v1/volumes/cleanup-preview` | Dry-run list of orphaned volumes, estimated reclaimable bytes, and count of protected persistent DB/app volumes skipped. |
| `POST` | `/api/v1/volumes/prune` | Remove selected orphaned non-protected volumes (`confirm: true` mandatory; persistent database/app volumes are refused). |
| `POST` | `/api/v1/volumes/{name}/backup` | Archive a named Docker volume into a `.tar.gz` backup. |
| `POST` | `/api/v1/volumes/{name}/restore` | Restore a backup archive into a named Docker volume (`confirm: true` mandatory). |
| `POST` | `/api/v1/volumes/{name}/migrate` | Copy data safely from one named volume into a target volume. |

## 5. CI/CD Triggers, Image Digests & Deployment Reliability

| Method | Endpoint | Description |
| :--- | :--- | :--- |
| `GET` / `PUT` | `/api/v1/projects/{id}/deploy-policy` | Configure trigger mode (`git_push`, `github_workflow`, `container_registry`, `manual`, `scheduled`), target GitHub workflow/branch, `single_instance_polling` guard (prevents concurrent Telegram polling bots), `zero_downtime`, `graceful_shutdown_secs`, and `preserve_db_on_rollback`. |
| `POST` | `/api/v1/projects/{id}/deploy/dry-run` | Run a non-destructive deployment preview returning config diff, image digest diff, masked env diff, dependency readiness, estimated CPU/RAM requirements, and polling-bot safety warnings. |
| `GET` | `/api/v1/projects/{id}/deployments/compare` | Compare two deployment IDs (`?from=&to=`) across commits, resolved image digests, env fingerprints, and duration. |
| `GET` | `/api/v1/projects/{id}/ci-runs` | Inspect recent GitHub Actions `workflow_run` and `package`/`registry_package` webhook correlation records. |
| `POST` | `/api/v1/deployments/{id}/rollback-digest` | Roll back a project using the exact persisted immutable image digests (`sha256:...`) from the target deployment while preserving database schema compatibility. |
| `POST` | `/api/v1/webhooks/git/{project}` | Accepts `push`, `workflow_run`, `package`, and `registry_package` webhooks with replay protection, out-of-order rejection, `waiting_for_ci` gating, and concurrent push coalescing. |

## 6. Service Health, Self-Healing, Metrics, Topology & Alerts

| Method | Endpoint | Description |
| :--- | :--- | :--- |
| `GET` | `/api/v1/projects/{id}/health-policies` | List per-service health & self-healing policies plus recent recovery history. |
| `PUT` | `/api/v1/projects/{id}/health-policies/{service}` | Configure probe kind (`http`, `tcp`, `docker_native`, `process`, `redis_ping`, `postgres_ready`, `unix_socket`), `required` vs optional (`Degraded`), `auto_recover`, `max_restarts`, `backoff_base_secs`, `cooldown_secs`, `crash_loop_threshold`, and `maintenance_mode`. |
| `GET` | `/api/v1/projects/{id}/health-policies/{service}/evaluate` | Evaluate self-healing decision (`restart`, `cooldown`, `crash_loop`, `oom`, `maintenance`, `intentionally_stopped`) without mutating state. |
| `POST` | `/api/v1/projects/{id}/runtime-services/{service}/recover` | Manually trigger a bounded recovery restart for a service. |
| `GET` | `/api/v1/metrics/history` | Query bounded historical metrics (`?scope=host|project|stack|container|database|redis&entity_id=&range=5m|1h|6h|24h|7d|30d`) with automatic SQLite bucket rollups. |
| `GET` | `/api/v1/topology` | Return live interactive dependency graph (`nodes`, `edges`, `issues`) covering projects, Compose services, PostgreSQL, Redis, volumes, networks, external dependencies, and drift/missing-dependency diagnostics. |
| `POST` | `/api/v1/topology/connect` | Create an explicit selective private network link between a consumer service and a target infrastructure/project service (never bulk-attaches sidecars). |
| `GET` / `POST` | `/api/v1/alerts/channels` | List or create notification channels (`telegram`, `discord`, `webhook`, `email`) with encrypted config, global or per-project scope, event filter, minimum severity, and cooldown. |
| `DELETE` | `/api/v1/alerts/channels/{id}` | Remove a notification channel. |
| `POST` | `/api/v1/alerts/dispatch` | Dispatch/test an alert event with deduplication, cooldown, and recovery resolution tracking (external network delivery is automatically suppressed during automated tests). |
