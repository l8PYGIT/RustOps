# `rustops.toml` Manifest Reference (v2.4)

`rustops.toml` is a repository-root, schema-versioned (`schema_version = 1`) manifest that declares how RustOps builds, connects, validates, health-checks, and deploys a project. All v2.4 sections are **optional and 100% backwards-compatible** with existing v1.x–v2.3 repositories.

> RustOps **never** silently overwrites your repository's `docker-compose.yml`. Managed integrations are layered via explicit override files (`docker-compose.rustops-network.yml`, `docker-compose.rustops-digests.yml`) and validated with full provenance (`Repository`, `UiOverride`, `Stack`, `Project`, `Default`).

---

## Minimal Example

```toml
schema_version = 1

[project]
name = "my-api"
runtime = "auto" # auto | docker | compose | static | python

[network]
port = 8080
alias = "api"
```

---

## Full Schema Reference

### `[project]`
| Field | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `name` | string | slug | Human-readable project name |
| `runtime` | string | `"auto"` | `"auto"`, `"docker"`, `"compose"`, `"static"`, `"python"` |

### `[network]`
| Field | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `port` | integer | — | Primary service HTTP/TCP port (bound to `127.0.0.1:<port>` on host) |
| `subdomain` | string | slug | Auto-subdomain prefix when base domain is enabled |
| `websocket` | bool | `false` | Enables Nginx `Upgrade`/`Connection` headers |
| `max_body_size` | string | `"10m"` | Nginx `client_max_body_size` (e.g. `"50m"`) |
| `shared_network` | bool | `false` | Attach primary service to global `rustops-shared` bridge |
| `alias` | string | — | DNS alias inside stack bridge (`rustops-stack-<slug>`) or `rustops-shared` |

> **Sidecar Network Isolation (v2.4):** RustOps attaches only the primary service (plus any explicitly opted-in service) to `rustops-shared` or `rustops-stack-<slug>`. Sidecars such as private Redis (`cache`) stay isolated on the project's default network unless explicitly linked via **Topology → Private Connectivity**.

### `[compose]`
| Field | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `file` | string | auto-detected | Compose file (`docker-compose.yml`, `docker-compose.yaml`, `compose.yml`, `compose.yaml`) |
| `service` | string | first service | Primary Compose service name (e.g. `"selfl8-server"`) |

### `[services]` & Managed Databases
```toml
[services.postgres]
enabled = true
mode = "shared"      # shared | dedicated
env_key = "DATABASE_URL"

[services.sqlite]
enabled = false
path = "/data/app.db"
format = "file"      # file | sqlite | sqlalchemy | raw
env_key = "DATABASE_URL"
```

### `[services.redis]` (New in v2.4)
First-class private Redis / Valkey configuration. If your repository's `docker-compose.yml` already defines a Redis or Valkey service (regardless of whether it is named `redis`, `cache`, `queue`, or `session-store`), RustOps automatically detects it, prevents duplicate provisioning, and surfaces its effective mode as `"existing"`.

```toml
[services.redis]
enabled = true
mode = "dedicated"             # existing | dedicated | shared | external | unix | valkey
engine = "redis"               # redis | valkey
image = "redis:7.4-alpine"     # or "valkey/valkey:8-alpine"
connection = "unix"            # tcp | unix
unix_socket_path = "/run/rustops-redis/redis.sock"
maxmemory = "64mb"
eviction_policy = "allkeys-lru"
persistence = false            # false = cache-only (--save "" --appendonly no)
aof = false
rdb = false
env_key = "REDIS_URL"
required = false               # false => project reports Degraded instead of Failed if Redis is down
expose_public = false          # private by default; never publicly exposed unless explicitly enabled
```

### `[[components]]` (Extended in v2.4)
Declare single-repo multi-service stacks without maintaining a hand-written Compose file:

```toml
[[components]]
name = "api"
build = "."
image = "ghcr.io/org/api:latest"
port = 8080
command = ["uvicorn", "app:main", "--host", "0.0.0.0", "--port", "8080"]
primary = true
required = true
replicas = 1
cpu_limit = "1.0"
memory_limit = "512m"
cpu_reservation = "0.25"
memory_reservation = "128m"
restart_policy = "unless-stopped" # no | always | on-failure | unless-stopped
stop_grace_period_secs = 20
pull_policy = "missing"           # always | missing | never | build
networks = ["internal"]
volumes = ["app_data:/data", "config_vol:/etc/app:ro"]
env_allowlist = ["DATABASE_URL", "REDIS_URL", "LOG_LEVEL"]
depends_on = ["worker"]

[components.depends_on_conditions]
cache = "service_healthy"         # service_started | service_healthy | service_completed_successfully

[components.healthcheck]
type = "http"                     # http | tcp | process | docker_native | redis_ping | postgres_ready | unix_socket
target = "http://127.0.0.1:8080/healthz"
interval_secs = 15
timeout_secs = 5
retries = 3
```

> **Security Policy Enforcement:** Host bind paths (`./data:/data`, `/var/run/docker.sock`), `privileged: true`, `network_mode: host`, `pid: host`, and invalid `env_allowlist` keys are rejected during manifest validation and deployment. Only named volumes (optional `:ro`) are permitted.

### `[healthcheck]` (Extended in v2.4)
```toml
[healthcheck]
type = "http"            # http | tcp | process | docker_native | redis_ping | postgres_ready | unix_socket
path = "/healthz"
target = ""              # optional explicit host:port, socket path, or container target
timeout_secs = 10
```

### `[env]` & `[deployment]`
```toml
[env]
required = ["DATABASE_URL", "JWT_SECRET"]

[deployment]
rollback_on_failure = true
migrate_command = "alembic upgrade head"
```

---

## Validation & Effective Configuration Preview

Inspect validation diagnostics and exact value provenance (`repository`, `ui_override`, `stack`, `project`, `default`) before deploying:

```bash
POST /api/v1/projects/{id}/manifest/validate
POST /api/v1/projects/{id}/manifest/preview
```
