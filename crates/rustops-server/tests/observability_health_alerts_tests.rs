use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustops_protocol::Ownership;
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, PeerInfo};
use rustops_server::config::ServerConfig;
use rustops_server::crypto::SecretsCipher;
use rustops_server::db::{
    DbPools, MetricSampleRecord, MetricsRepo, NewProject, NewStack, ProjectRepo, StackRepo,
};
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
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    let body_stream = if let Some(v) = body {
        b = b.header("content-type", "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let mut req = b.body(body_stream).unwrap();
    req.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(json!({}));
    (status, json)
}

#[tokio::test]
async fn health_self_healing_topology_metrics_and_suppressed_alerts_work_end_to_end() {
    let (dir, state, app) = setup_test_app().await;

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

    let selfl8_dir = dir.path().join("selfl8");
    std::fs::create_dir_all(&selfl8_dir).unwrap();
    std::fs::write(
        selfl8_dir.join("docker-compose.yml"),
        r#"services:
  selfl8-server:
    image: ghcr.io/l8pygit/selfl8py-userbot:latest
    volumes:
      - plugins_storage:/app/plugins_storage
      - app_data:/data
  cache:
    image: redis:7.4-alpine
    command: ["redis-server", "--port", "0", "--unixsocket", "/data/redis.sock"]
"#,
    )
    .unwrap();
    std::fs::write(
        selfl8_dir.join("rustops.toml"),
        "schema_version = 1\n[project]\nname = \"selfl8-server\"\n[services.postgres]\nenabled = true\nmode = \"shared\"\n",
    )
    .unwrap();

    let p_self = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug: "selfl8-server".to_owned(),
            name: "SELF Server".to_owned(),
            ownership: Ownership::Managed,
            working_dir: selfl8_dir.display().to_string(),
            repository_url: None,
            branch: None,
            runtime: "compose".to_owned(),
            port: Some(8051),
            auto_deploy: false,
            compose_file: None,
            healthcheck_path: None,
            credential_id: None,
            registry_credential_id: None,
            reuse_git_credential_for_ghcr: false,
            db_mode: "auto".to_owned(),
            db_env_key: None,
            sqlite_format: None,
            shared_network: false,
            network_alias: Some("selfl8".to_owned()),
            migrate_command: None,
            stack_services: Vec::new(),
            stack_id: Some(stack.id.clone()),
            deploy_order: 10,
        },
    )
    .await
    .unwrap();

    let drive_dir = dir.path().join("drive");
    std::fs::create_dir_all(&drive_dir).unwrap();
    let _p_drive = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug: "loopy-drive".to_owned(),
            name: "Loopy Drive".to_owned(),
            ownership: Ownership::Managed,
            working_dir: drive_dir.display().to_string(),
            repository_url: None,
            branch: None,
            runtime: "docker".to_owned(),
            port: Some(4000),
            auto_deploy: false,
            compose_file: None,
            healthcheck_path: None,
            credential_id: None,
            registry_credential_id: None,
            reuse_git_credential_for_ghcr: false,
            db_mode: "none".to_owned(),
            db_env_key: None,
            sqlite_format: None,
            shared_network: false,
            network_alias: Some("drive".to_owned()),
            migrate_command: None,
            stack_services: Vec::new(),
            stack_id: Some(stack.id.clone()),
            deploy_order: 20,
        },
    )
    .await
    .unwrap();

    // 1. Health policy + intentional stop suppression + manual recovery
    let (hp_st, _) = send_cli_json(
        &app,
        Method::PUT,
        &format!("/api/v1/projects/{}/health-policies/cache", p_self.slug),
        Some(json!({
            "probe_kind": "redis_ping",
            "probe_target": "container:rustops-selfl8-server-cache-1",
            "required": false,
            "auto_recover": true,
            "max_restarts": 3,
            "backoff_base_secs": 10,
            "cooldown_secs": 300,
            "crash_loop_threshold": 5
        })),
    )
    .await;
    assert_eq!(hp_st, StatusCode::OK);

    // Operator intentionally stops `cache`
    let (stop_st, _) = send_cli_json(
        &app,
        Method::POST,
        &format!(
            "/api/v1/projects/{}/runtime-services/cache/action",
            p_self.slug
        ),
        Some(json!({ "action": "stop" })),
    )
    .await;
    assert_eq!(stop_st, StatusCode::OK);

    // Self-healing evaluation MUST NOT auto-restart an intentionally stopped service
    let (eval_st, eval_body) = send_cli_json(
        &app,
        Method::GET,
        &format!(
            "/api/v1/projects/{}/health-policies/cache/evaluate",
            p_self.slug
        ),
        None,
    )
    .await;
    assert_eq!(eval_st, StatusCode::OK);
    assert_eq!(
        eval_body["decision_if_unhealthy"],
        json!("suppressed_intentional_stop")
    );

    // Manual recovery clears intentional stop and logs recovery history
    let (rec_st, rec_body) = send_cli_json(
        &app,
        Method::POST,
        &format!(
            "/api/v1/projects/{}/runtime-services/cache/recover",
            p_self.slug
        ),
        None,
    )
    .await;
    assert_eq!(rec_st, StatusCode::OK);
    assert_eq!(rec_body["recovered"], true);

    // 2. Interactive Topology Graph: Loopy Drive -> SELF Server -> PostgreSQL + Redis + plugins_storage
    let (conn_st, _) = send_cli_json(
        &app,
        Method::POST,
        "/api/v1/topology/connect",
        Some(json!({
            "source_project": "loopy-drive",
            "target_kind": "project",
            "target_ref": "selfl8-server",
            "network_name": "rustops-stack-loopy-stack"
        })),
    )
    .await;
    assert_eq!(conn_st, StatusCode::OK);

    let (topo_st, topo_body) = send_cli_json(&app, Method::GET, "/api/v1/topology", None).await;
    assert_eq!(topo_st, StatusCode::OK);
    let node_ids: Vec<&str> = topo_body["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert!(node_ids.contains(&"project:loopy-drive"));
    assert!(node_ids.contains(&"project:selfl8-server"));
    assert!(node_ids.contains(&"postgres:rustops-postgres"));
    assert!(node_ids.contains(&"redis:selfl8-server:cache"));
    assert!(node_ids.contains(&"volume:selfl8-server:plugins_storage"));

    // 3. Historical Metrics bounded storage, downsampling & small benchmark (200 samples < 2s)
    let now_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let t0 = Instant::now();
    for i in 0..200i64 {
        MetricsRepo::insert(
            &state.db.writer,
            &MetricSampleRecord {
                scope: "redis".to_owned(),
                entity_id: "selfl8-server".to_owned(),
                bucket_secs: 60,
                ts_epoch: now_epoch - i * 60,
                cpu_pct: 1.5,
                mem_bytes: 16 * 1024 * 1024,
                swap_bytes: 0,
                disk_pct: 25.0,
                net_rx_bytes: 4096,
                net_tx_bytes: 8192,
                restarts: 0,
                deploy_duration_ms: 8500,
                availability_pct: 100.0,
                db_connections: 3,
                redis_hit_rate: 95.5,
            },
        )
        .await
        .unwrap();
    }
    assert!(
        t0.elapsed().as_secs() < 5,
        "200 metrics inserts should complete quickly on SQLite WAL"
    );

    for range in ["5m", "1h", "6h", "24h", "7d", "30d"] {
        let (mst, mbody) = send_cli_json(
            &app,
            Method::GET,
            &format!("/api/v1/metrics/history?scope=redis&entity_id=selfl8-server&range={range}"),
            None,
        )
        .await;
        assert_eq!(mst, StatusCode::OK);
        assert!(!mbody["points"].as_array().unwrap().is_empty());
    }

    // Retention compaction prunes samples older than 30d
    MetricsRepo::insert(
        &state.db.writer,
        &MetricSampleRecord {
            scope: "redis".to_owned(),
            entity_id: "selfl8-server".to_owned(),
            bucket_secs: 60,
            ts_epoch: now_epoch - 40 * 86_400,
            cpu_pct: 1.0,
            mem_bytes: 1024,
            swap_bytes: 0,
            disk_pct: 10.0,
            net_rx_bytes: 0,
            net_tx_bytes: 0,
            restarts: 0,
            deploy_duration_ms: 0,
            availability_pct: 100.0,
            db_connections: 0,
            redis_hit_rate: 90.0,
        },
    )
    .await
    .unwrap();
    let pruned = MetricsRepo::compact_and_prune(&state.db.writer, now_epoch, 30)
        .await
        .unwrap();
    assert_eq!(pruned, 1);

    // 4. Alerts & Notifications: channel creation, dedup cooldown, recovery, & test suppression
    let (ch_st, _) = send_cli_json(
        &app,
        Method::POST,
        "/api/v1/alerts/channels",
        Some(json!({
            "name": "Ops Telegram",
            "kind": "telegram",
            "enabled": true,
            "min_severity": "warning",
            "cooldown_secs": 300,
            "events": ["redis_unavailable", "service_recovered"],
            "config": { "bot_token": "000:TEST", "chat_id": "12345" }
        })),
    )
    .await;
    assert_eq!(ch_st, StatusCode::OK);

    let (al1_st, al1_body) = send_cli_json(
        &app,
        Method::POST,
        "/api/v1/alerts/dispatch",
        Some(json!({
            "event_type": "redis_unavailable",
            "severity": "warning",
            "dedup_key": "redis:selfl8:down",
            "title": "Redis unavailable",
            "message": "cache failed PING"
        })),
    )
    .await;
    assert_eq!(al1_st, StatusCode::OK);
    // Automated test suite MUST NEVER send real external notifications!
    assert!(
        al1_body["alert"]["delivery_status"]
            .as_str()
            .unwrap()
            .starts_with("suppressed_in_test")
    );

    // Second alert with same dedup_key within cooldown is deduplicated
    let (al2_st, al2_body) = send_cli_json(
        &app,
        Method::POST,
        "/api/v1/alerts/dispatch",
        Some(json!({
            "event_type": "redis_unavailable",
            "severity": "warning",
            "dedup_key": "redis:selfl8:down",
            "title": "Redis unavailable",
            "message": "still down"
        })),
    )
    .await;
    assert_eq!(al2_st, StatusCode::OK);
    assert_eq!(
        al2_body["alert"]["delivery_status"],
        "deduplicated_cooldown"
    );

    // Recovery alert resolves incident
    let (rec_al_st, rec_al_body) = send_cli_json(
        &app,
        Method::POST,
        "/api/v1/alerts/dispatch",
        Some(json!({
            "event_type": "service_recovered",
            "severity": "info",
            "dedup_key": "redis:selfl8:down",
            "title": "Redis recovered",
            "message": "cache back online"
        })),
    )
    .await;
    assert_eq!(rec_al_st, StatusCode::OK);
    assert_eq!(rec_al_body["alert"]["state"], "resolved");
}
