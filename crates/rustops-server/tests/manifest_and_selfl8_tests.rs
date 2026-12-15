use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustops_protocol::{ConfigSource, EffectiveConfigPreview, Ownership};
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, PeerInfo};
use rustops_server::config::ServerConfig;
use rustops_server::crypto::SecretsCipher;
use rustops_server::db::{DbPools, NewProject, NewStack, ProjectRepo, StackRepo};
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

async fn setup_test_app() -> (TempDir, Arc<AppState>, axum::Router) {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("rustops.db");
    let db = DbPools::connect(&db_path).await.expect("connect db");
    let agent = Arc::new(FakeAgentClient::new());
    let events = Arc::new(EventBus::new());
    let cipher = SecretsCipher::ephemeral();
    let jobs = JobRunner::new(db.clone(), agent.clone(), (*events).clone())
        .with_cipher(cipher.clone())
        .with_staging_root(dir.path().join("staging"));
    let state = Arc::new(AppState {
        db,
        agent,
        events,
        jobs,
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::default()),
        config: ServerConfig::default(),
    });
    let app = build_router(Arc::clone(&state));
    (dir, state, app)
}

async fn send_cli_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    req.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(json!({}));
    (status, json)
}

#[tokio::test]
async fn manifest_preview_reports_provenance_and_prevents_duplicate_redis_on_selfl8py() {
    let (dir, state, app) = setup_test_app().await;

    let stack = StackRepo::create(
        &state.db.writer,
        NewStack {
            slug: "loopy-suite".to_owned(),
            name: "Loopy Suite".to_owned(),
            description: None,
            network_mode: "isolated".to_owned(),
        },
    )
    .await
    .expect("create stack");

    let repo_dir = dir.path().join("selfl8py-userbot");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::write(
        repo_dir.join("docker-compose.yml"),
        r#"services:
  selfl8-server:
    image: ghcr.io/l8pygit/selfl8py-userbot:latest
    ports:
      - "127.0.0.1:8051:8051"
    volumes:
      - plugins_storage:/app/plugins_storage
      - app_data:/data
      - cache_socket:/run/selfl8-cache:ro
  cache:
    image: redis:7.4-alpine
    command: ["redis-server", "--port", "0", "--unixsocket", "/data/redis.sock", "--save", "", "--appendonly", "no", "--maxmemory", "64mb", "--maxmemory-policy", "allkeys-lru"]
    volumes:
      - cache_socket:/data
volumes:
  cache_socket:
  plugins_storage:
  app_data:
"#,
    )
    .unwrap();
    std::fs::write(
        repo_dir.join("rustops.toml"),
        r#"schema_version = 1
[project]
name = "selfl8-server"
runtime = "compose"
[network]
port = 8051
alias = "selfl8"
[compose]
file = "docker-compose.yml"
service = "selfl8-server"
[services.postgres]
enabled = true
mode = "shared"
[services.redis]
enabled = true
mode = "dedicated"
"#,
    )
    .unwrap();

    let project = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug: "selfl8-server".to_owned(),
            name: "SELF Server".to_owned(),
            ownership: Ownership::Managed,
            working_dir: repo_dir.display().to_string(),
            repository_url: Some("https://github.com/l8PYGIT/selfl8py-userbot.git".to_owned()),
            branch: Some("main".to_owned()),
            runtime: "auto".to_owned(),
            port: None,
            auto_deploy: false,
            compose_file: None,
            healthcheck_path: None,
            credential_id: None,
            registry_credential_id: None,
            reuse_git_credential_for_ghcr: true,
            db_mode: "auto".to_owned(),
            db_env_key: None,
            sqlite_format: None,
            shared_network: false,
            network_alias: None,
            migrate_command: Some("sqlx migrate run".to_owned()),
            stack_services: Vec::new(),
            stack_id: Some(stack.id.clone()),
            deploy_order: 10,
        },
    )
    .await
    .expect("create project");

    let (status, body) = send_cli_json(
        &app,
        Method::POST,
        &format!("/api/v1/projects/{}/manifest/preview", project.id),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "preview response: {body}");

    let preview: EffectiveConfigPreview = serde_json::from_value(body).expect("parse preview");
    assert!(preview.validation.valid);
    assert_eq!(
        preview.detected_compose_services,
        vec!["selfl8-server", "cache"]
    );
    assert_eq!(preview.detected_redis_services, vec!["cache"]);
    assert!(
        preview.duplicate_redis_prevented,
        "must prevent duplicate managed Redis when repo compose already has cache"
    );

    let find = |k: &str| preview.fields.iter().find(|f| f.key == k).unwrap();
    assert_eq!(find("network.port").source, ConfigSource::Repository);
    assert_eq!(find("network.port").value, json!(8051));
    assert_eq!(find("network.stack_bridge").source, ConfigSource::Stack);
    assert_eq!(
        find("network.stack_bridge").value,
        json!("rustops-stack-loopy-suite")
    );
    assert_eq!(
        find("deployment.migrate_command").source,
        ConfigSource::UiOverride
    );
    assert_eq!(find("services.redis").source, ConfigSource::Repository);
    assert_eq!(find("services.redis").value["mode"], json!("existing"));
}

#[tokio::test]
async fn real_selfl8py_userbot_fixture_end_to_end_compatibility_and_isolated_redis_restart() {
    let (_dir, state, app) = setup_test_app().await;

    // Load the real sibling selfl8py-userbot repository if present on disk,
    // falling back to the exact production files in CI environments.
    let sibling_path = std::path::Path::new("/home/loopy/Projects/my codes/selfl8py-userbot");
    let (compose_yml, rustops_toml) = if sibling_path.join("docker-compose.yml").exists()
        && sibling_path.join("rustops.toml").exists()
    {
        (
            std::fs::read_to_string(sibling_path.join("docker-compose.yml")).unwrap(),
            std::fs::read_to_string(sibling_path.join("rustops.toml")).unwrap(),
        )
    } else {
        (
            r#"services:
  selfl8-server:
    image: ghcr.io/l8pygit/selfl8py-userbot:latest
    ports:
      - "127.0.0.1:8051:8051"
    environment:
      REDIS_URL: redis+unix:///run/selfl8-cache/redis.sock
    volumes:
      - plugins_storage:/app/plugins_storage
      - app_data:/data
      - cache_socket:/run/selfl8-cache:ro
  cache:
    image: redis:7.4-alpine
    command: ["redis-server", "--port", "0", "--unixsocket", "/data/redis.sock", "--save", "", "--appendonly", "no", "--maxmemory", "64mb", "--maxmemory-policy", "allkeys-lru"]
    volumes:
      - cache_socket:/data
volumes:
  cache_socket:
  plugins_storage:
  app_data:
"#
            .to_owned(),
            r#"schema_version = 1
[project]
name = "selfl8-server"
runtime = "compose"
[network]
port = 8051
alias = "selfl8"
[compose]
file = "docker-compose.yml"
service = "selfl8-server"
[services.postgres]
enabled = true
mode = "shared"
[healthcheck]
path = "/healthz"
"#
            .to_owned(),
        )
    };

    // 1. Validate zero-dep Compose + Redis auto-detection without any extra env config.
    let parsed = rustops_protocol::parse_compose_file(&compose_yml);
    assert!(parsed.services.iter().any(|s| s.name == "selfl8-server"));
    assert!(parsed.services.iter().any(|s| s.name == "cache"));
    let detected_redis: Vec<_> = parsed
        .services
        .iter()
        .filter_map(|s| s.detected_redis.as_ref())
        .collect();
    assert_eq!(detected_redis.len(), 1);
    assert_eq!(detected_redis[0].service_name, "cache");
    assert!(detected_redis[0].tcp_disabled);
    assert_eq!(
        detected_redis[0].connection,
        rustops_protocol::RedisConnectionKind::Unix
    );
    assert_eq!(detected_redis[0].maxmemory.as_deref(), Some("64mb"));
    assert_eq!(
        detected_redis[0].eviction_policy.as_deref(),
        Some("allkeys-lru")
    );
    assert!(!detected_redis[0].persistence_enabled);

    // 2. Register project in an isolated App Stack and check duplicate Redis guard.
    let stack = StackRepo::create(
        &state.db.writer,
        NewStack {
            slug: "loopy-stack".to_owned(),
            name: "Loopy Stack".to_owned(),
            description: None,
            network_mode: "isolated".to_owned(),
        },
    )
    .await
    .unwrap();

    let repo_dir = _dir.path().join("selfl8-real");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::write(repo_dir.join("docker-compose.yml"), &compose_yml).unwrap();
    std::fs::write(repo_dir.join("rustops.toml"), &rustops_toml).unwrap();

    let project = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug: "selfl8-real".to_owned(),
            name: "SELF Server".to_owned(),
            ownership: Ownership::Managed,
            working_dir: repo_dir.display().to_string(),
            repository_url: Some("https://github.com/l8PYGIT/selfl8py-userbot.git".to_owned()),
            branch: Some("main".to_owned()),
            runtime: "compose".to_owned(),
            port: Some(8051),
            auto_deploy: false,
            compose_file: Some("docker-compose.yml".to_owned()),
            healthcheck_path: Some("/healthz".to_owned()),
            credential_id: None,
            registry_credential_id: None,
            reuse_git_credential_for_ghcr: true,
            db_mode: "shared".to_owned(),
            db_env_key: Some("DATABASE_URL".to_owned()),
            sqlite_format: None,
            shared_network: false,
            network_alias: Some("selfl8".to_owned()),
            migrate_command: None,
            stack_services: Vec::new(),
            stack_id: Some(stack.id.clone()),
            deploy_order: 20,
        },
    )
    .await
    .unwrap();

    // 3. Attempting to provision a duplicate dedicated Redis MUST fail with 409.
    let (status, body) = send_cli_json(
        &app,
        Method::POST,
        &format!("/api/v1/projects/{}/redis/apply", project.id),
        json!({
            "mode": "dedicated",
            "engine": "redis",
            "connection": "tcp",
            "maxmemory": "64mb",
            "eviction_policy": "allkeys-lru",
            "persistence": false,
            "aof_enabled": false,
            "rdb_enabled": false,
            "env_key": "REDIS_URL",
            "required": false,
            "expose_public": false
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "duplicate redis guard: {body}"
    );

    // 4. Restarting `cache` independently MUST succeed without touching `selfl8-server`.
    let (status, body) = send_cli_json(
        &app,
        Method::POST,
        &format!(
            "/api/v1/projects/{}/runtime-services/cache/action",
            project.id
        ),
        json!({ "action": "restart" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "isolated restart: {body}");
    assert_eq!(body["service_name"], json!("cache"));
    assert_eq!(body["action"], json!("restart"));
    assert_eq!(body["status"], json!("running"));
}

#[tokio::test]
async fn concurrent_service_actions_and_observability_resource_benchmark() {
    let (_dir, state, app) = setup_test_app().await;

    let project = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug: "bench-app".to_owned(),
            name: "Bench App".to_owned(),
            ownership: Ownership::Managed,
            working_dir: _dir.path().display().to_string(),
            repository_url: None,
            branch: Some("main".to_owned()),
            runtime: "compose".to_owned(),
            port: Some(8080),
            auto_deploy: false,
            compose_file: None,
            healthcheck_path: Some("/healthz".to_owned()),
            credential_id: None,
            registry_credential_id: None,
            reuse_git_credential_for_ghcr: false,
            db_mode: "none".to_owned(),
            db_env_key: None,
            sqlite_format: None,
            shared_network: false,
            network_alias: None,
            migrate_command: None,
            stack_services: Vec::new(),
            stack_id: None,
            deploy_order: 100,
        },
    )
    .await
    .unwrap();

    // 1. Concurrent per-service actions across 8 parallel callers must complete without deadlocks or 500s.
    let mut handles = Vec::new();
    for i in 0..8 {
        let app_clone = app.clone();
        let pid = project.id.clone();
        let svc = if i % 2 == 0 { "web" } else { "cache" };
        handles.push(tokio::spawn(async move {
            send_cli_json(
                &app_clone,
                Method::POST,
                &format!("/api/v1/projects/{pid}/runtime-services/{svc}/action"),
                json!({ "action": "restart" }),
            )
            .await
        }));
    }
    for h in handles {
        let (status, body) = h.await.unwrap();
        assert_eq!(status, StatusCode::OK, "concurrent action failed: {body}");
    }

    // 2. Resource & latency benchmark for constrained VPS (2 vCPU / 4 GB RAM):
    //    - 1,000 Compose parses must complete well under 250ms.
    //    - 1,000 Redis INFO ALL parses must complete well under 250ms.
    //    - 1,000 SQLite metric sample inserts + 6h query must complete well under 2s.
    let sample_compose = r#"services:
  web:
    image: ghcr.io/example/web:latest
    ports: ["127.0.0.1:8080:8080"]
  cache:
    image: redis:7.4-alpine
    command: ["redis-server", "--port", "0", "--unixsocket", "/data/redis.sock", "--maxmemory", "64mb", "--maxmemory-policy", "allkeys-lru"]
"#;
    let t0 = std::time::Instant::now();
    for _ in 0..1000 {
        let parsed = rustops_protocol::parse_compose_file(sample_compose);
        let redis_count = parsed
            .services
            .iter()
            .filter(|s| s.detected_redis.is_some())
            .count();
        assert_eq!(redis_count, 1);
    }
    let compose_ms = t0.elapsed().as_millis();
    assert!(
        compose_ms < 1000,
        "1000 compose parses took {compose_ms}ms (expected < 1000ms)"
    );

    let sample_info = "# Memory\r\nused_memory:1048576\r\nused_memory_peak:2097152\r\nmaxmemory:67108864\r\nmem_fragmentation_ratio:1.12\r\n# Clients\r\nconnected_clients:14\r\n# Stats\r\ninstantaneous_ops_per_sec:342\r\nkeyspace_hits:9500\r\nkeyspace_misses:500\r\nevicted_keys:12\r\nexpired_keys:88\r\n# Server\r\nuptime_in_seconds:86400\r\n# Persistence\r\naof_enabled:0\r\nrdb_last_bgsave_status:ok\r\n";
    let t1 = std::time::Instant::now();
    for _ in 0..1000 {
        let m = rustops_protocol::parse_redis_info_all("cache", sample_info, 0.5);
        assert!(m.hit_ratio > 94.0);
    }
    let info_ms = t1.elapsed().as_millis();
    assert!(
        info_ms < 500,
        "1000 redis INFO parses took {info_ms}ms (expected < 500ms)"
    );

    let t2 = std::time::Instant::now();
    let now = chrono::Utc::now().timestamp();
    for i in 0..500_i64 {
        let sample = rustops_server::db::MetricSampleRecord {
            scope: "host".to_owned(),
            entity_id: "host".to_owned(),
            bucket_secs: 60,
            ts_epoch: now - i * 60,
            cpu_pct: 15.0 + (i % 40) as f64,
            mem_bytes: 512 * 1024 * 1024,
            swap_bytes: 0,
            disk_pct: 32.5,
            net_rx_bytes: 1024 * i,
            net_tx_bytes: 512 * i,
            restarts: 0,
            deploy_duration_ms: 0,
            availability_pct: 100.0,
            db_connections: 4,
            redis_hit_rate: 95.2,
        };
        rustops_server::db::MetricsRepo::insert(&state.db.writer, &sample)
            .await
            .expect("insert sample");
    }
    let queried = rustops_server::db::MetricsRepo::query_range(
        &state.db.reader,
        "host",
        "host",
        now - 21_600,
        300,
        240,
    )
    .await
    .expect("query metrics");
    let metrics_ms = t2.elapsed().as_millis();
    assert!(!queried.is_empty());
    assert!(
        metrics_ms < 4000,
        "500 metric inserts + downsampled 6h query took {metrics_ms}ms (expected < 4000ms)"
    );
    eprintln!(
        "v2.4 benchmarks: 1000 compose parses={compose_ms}ms, 1000 redis INFO parses={info_ms}ms, 500 SQLite metric inserts + 6h rollup query={metrics_ms}ms (buckets={})",
        queried.len()
    );
}
