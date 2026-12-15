use rustops_protocol::{
    DependencyCondition, ImagePullPolicy, ProjectManifest, RedisConnectionKind, RedisEngine,
    RedisMode, parse_compose_file,
};

#[test]
fn parses_services_redis_and_extended_component_fields() {
    let toml = r#"
schema_version = 1

[project]
name = "selfl8-platform"
runtime = "auto"

[network]
port = 8051
alias = "selfl8"

[services.postgres]
enabled = true
mode = "shared"

[services.redis]
enabled = true
mode = "dedicated"
image = "redis:7.4-alpine"
connection = "unix"
maxmemory = "64mb"
eviction_policy = "allkeys-lru"
persistence = false
env_key = "REDIS_URL"
required = false

[deployment]
rollback_on_failure = true
graceful_shutdown_secs = 20
zero_downtime = false
polling_bot_guard = true
trigger = "github_actions"
ci_workflow = "Build and Publish"

[[components]]
name = "api"
image = "ghcr.io/l8pygit/selfl8py-userbot:latest"
port = 8051
container_port = 8051
primary = true
cpu_limit = "1.5"
memory_limit = "512m"
cpu_reservation = "0.25"
memory_reservation = "128m"
restart_policy = "unless-stopped"
env_allowlist = ["DATABASE_URL", "REDIS_URL"]
volumes = ["plugins_storage:/app/plugins_storage", "cache_socket:/run/selfl8-cache:ro"]
depends_on = ["worker"]
required = true
stop_grace_period_secs = 15
pull_policy = "always"
replicas = 1

[components.depends_on_conditions]
worker = "service_healthy"

[components.healthcheck]
test = ["CMD", "curl", "-f", "http://127.0.0.1:8051/healthz"]
interval_secs = 10
timeout_secs = 3
retries = 3
start_period_secs = 15

[[components]]
name = "worker"
image = "ghcr.io/l8pygit/selfl8py-userbot:latest"
command = ["worker"]
required = false
"#;

    let m = ProjectManifest::from_toml_str(toml).expect("valid v2.4 manifest");
    let redis = m.redis_spec().expect("redis enabled");
    assert_eq!(redis.mode(), RedisMode::Unix);
    assert_eq!(redis.engine(), RedisEngine::Redis);
    assert_eq!(redis.connection(), RedisConnectionKind::Unix);
    assert_eq!(redis.image(), "redis:7.4-alpine");
    assert_eq!(redis.maxmemory(), "64mb");
    assert_eq!(redis.eviction_policy(), "allkeys-lru");
    assert!(!redis.is_persistent());
    assert_eq!(redis.env_key(), "REDIS_URL");
    assert!(!redis.is_required());

    assert_eq!(m.deployment.graceful_shutdown_secs, Some(20));
    assert_eq!(m.deployment.polling_bot_guard, Some(true));
    assert_eq!(m.deployment.trigger.as_deref(), Some("github_actions"));
    assert_eq!(
        m.deployment.ci_workflow.as_deref(),
        Some("Build and Publish")
    );

    let api = &m.components[0];
    assert_eq!(api.cpu_limit.as_deref(), Some("1.5"));
    assert_eq!(api.memory_limit.as_deref(), Some("512m"));
    assert_eq!(api.pull_policy, Some(ImagePullPolicy::Always));
    assert_eq!(
        api.depends_on_conditions.get("worker"),
        Some(&DependencyCondition::ServiceHealthy)
    );
    assert!(api.required);
    assert!(!m.components[1].required);
}

#[test]
fn rejects_invalid_redis_and_component_constraints() {
    let bad_policy = r#"
schema_version = 1
[project]
name = "app"
[services.redis]
enabled = true
eviction_policy = "drop-everything"
"#;
    assert!(ProjectManifest::from_toml_str(bad_policy).is_err());

    let bad_mem = r#"
schema_version = 1
[project]
name = "app"
[services.redis]
enabled = true
maxmemory = "0mb"
"#;
    assert!(ProjectManifest::from_toml_str(bad_mem).is_err());

    let bad_cpu = r#"
schema_version = 1
[project]
name = "app"
[[components]]
name = "api"
cpu_limit = "999"
"#;
    assert!(ProjectManifest::from_toml_str(bad_cpu).is_err());

    let bad_vol_mode = r#"
schema_version = 1
[project]
name = "app"
[[components]]
name = "api"
volumes = ["data:/data:invalidmode"]
"#;
    assert!(ProjectManifest::from_toml_str(bad_vol_mode).is_err());
}

#[test]
fn selfl8py_userbot_fixture_parses_cleanly_and_detects_private_unix_redis() {
    let compose_yaml = r#"services:
  selfl8-server:
    image: ${SELFL8_IMAGE:-ghcr.io/l8pygit/selfl8py-userbot:latest}
    pull_policy: always
    restart: unless-stopped
    env_file:
      - .env
    environment:
      REDIS_URL: redis+unix:///run/selfl8-cache/redis.sock
      BIND_ADDR: 0.0.0.0:8051
      PANEL_UI_DIST_DIR: /app/panel-ui/dist
      PLUGINS_STORAGE_DIR: /app/plugins_storage
      FFMPEG_ENABLED: ${FFMPEG_ENABLED:-true}
    volumes:
      - plugins_storage:/app/plugins_storage
      - app_data:/data
      - cache_socket:/run/selfl8-cache:ro
    ports:
      - "127.0.0.1:${PORT:-8051}:8051"

  cache:
    image: redis:7.4-alpine
    restart: unless-stopped
    command: ["redis-server", "--port", "0", "--unixsocket", "/data/redis.sock",
              "--unixsocketperm", "777", "--save", "", "--appendonly", "no",
              "--maxmemory", "64mb", "--maxmemory-policy", "allkeys-lru"]
    volumes:
      - cache_socket:/data
    healthcheck:
      test: ["CMD", "redis-cli", "-s", "/data/redis.sock", "ping"]
      interval: 10s
      timeout: 2s
      retries: 3

volumes:
  cache_socket:
  plugins_storage:
  app_data:
"#;

    let manifest_toml = r#"
schema_version = 1

[project]
name = "selfl8-server"
runtime = "compose"

[network]
port = 8051
subdomain = "self"
websocket = true
max_body_size = "100m"
alias = "selfl8"

[compose]
file = "docker-compose.yml"
service = "selfl8-server"

[services.postgres]
enabled = true
mode = "shared"

[env]
required = [
  "DATABASE_URL",
  "MASTER_ENCRYPTION_KEY",
  "WEB_SESSION_SECRET",
  "PRIMARY_BOT_TOKEN",
]

[healthcheck]
type = "http"
path = "/healthz"
timeout_secs = 25

[deployment]
rollback_on_failure = true
"#;

    let manifest = ProjectManifest::from_toml_str(manifest_toml).expect("valid selfl8py manifest");
    assert_eq!(manifest.compose.service.as_deref(), Some("selfl8-server"));
    assert_eq!(manifest.network.port, Some(8051));
    assert!(manifest.redis_spec().is_none());

    let parsed = parse_compose_file(compose_yaml);
    assert_eq!(parsed.service_names(), vec!["selfl8-server", "cache"]);
    let detected = parsed.detected_redis_services();
    assert_eq!(detected.len(), 1);
    assert_eq!(detected[0].service_name, "cache");
    assert_eq!(detected[0].connection, RedisConnectionKind::Unix);
    assert!(detected[0].tcp_disabled);
    assert_eq!(detected[0].maxmemory.as_deref(), Some("64mb"));
    assert_eq!(detected[0].eviction_policy.as_deref(), Some("allkeys-lru"));
    assert!(!detected[0].persistence_enabled);
}
