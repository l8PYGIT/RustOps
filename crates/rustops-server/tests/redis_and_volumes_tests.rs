use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustops_protocol::{Ownership, RedisMetricsSnapshot};
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, PeerInfo};
use rustops_server::config::ServerConfig;
use rustops_server::crypto::SecretsCipher;
use rustops_server::db::{DbPools, NewProject, ProjectRepo, SecretRepo};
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
async fn redis_wizard_prevents_duplicates_supports_valkey_unix_shared_metrics_and_rotation() {
    let (dir, state, app) = setup_test_app().await;

    // 1. Project with existing Compose Redis named `cache`
    let selfl8_dir = dir.path().join("selfl8");
    std::fs::create_dir_all(&selfl8_dir).unwrap();
    std::fs::write(
        selfl8_dir.join("docker-compose.yml"),
        "services:\n  selfl8-server:\n    image: app:1\n  cache:\n    image: redis:7.4-alpine\n    command: [\"redis-server\", \"--port\", \"0\", \"--unixsocket\", \"/data/redis.sock\"]\n",
    )
    .unwrap();

    let p_selfl8 = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug: "selfl8".to_owned(),
            name: "SELF".to_owned(),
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
            network_alias: None,
            migrate_command: None,
            stack_services: Vec::new(),
            stack_id: None,
            deploy_order: 10,
        },
    )
    .await
    .unwrap();

    // Trying to provision dedicated Redis on selfl8 MUST fail with 409 duplicate_redis_prevented
    let (dup_status, dup_body) = send_cli_json(
        &app,
        Method::POST,
        &format!("/api/v1/projects/{}/redis/apply", p_selfl8.slug),
        Some(json!({
            "enabled": true,
            "mode": "dedicated",
            "maxmemory": "64mb",
            "eviction_policy": "allkeys-lru"
        })),
    )
    .await;
    assert_eq!(dup_status, StatusCode::CONFLICT, "body={dup_body}");
    assert_eq!(dup_body["error"]["code"], "duplicate_redis_prevented");

    // Adopting existing repository Redis succeeds cleanly
    let (adopt_status, adopt_body) = send_cli_json(
        &app,
        Method::POST,
        &format!("/api/v1/projects/{}/redis/apply", p_selfl8.slug),
        Some(json!({
            "enabled": true,
            "mode": "existing"
        })),
    )
    .await;
    assert_eq!(adopt_status, StatusCode::OK, "body={adopt_body}");
    assert_eq!(adopt_body["config"]["detected_service_name"], "cache");

    // 2. Clean project provisioning Dedicated Valkey + metrics + test + rotate + backup
    let shop_dir = dir.path().join("shop");
    std::fs::create_dir_all(&shop_dir).unwrap();
    let p_shop = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug: "shop-api".to_owned(),
            name: "Shop API".to_owned(),
            ownership: Ownership::Managed,
            working_dir: shop_dir.display().to_string(),
            repository_url: None,
            branch: None,
            runtime: "docker".to_owned(),
            port: Some(3000),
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
            network_alias: None,
            migrate_command: None,
            stack_services: Vec::new(),
            stack_id: None,
            deploy_order: 20,
        },
    )
    .await
    .unwrap();

    let (prov_status, prov_body) = send_cli_json(
        &app,
        Method::POST,
        &format!("/api/v1/projects/{}/redis/apply", p_shop.slug),
        Some(json!({
            "enabled": true,
            "mode": "dedicated",
            "engine": "valkey",
            "maxmemory": "128mb",
            "eviction_policy": "allkeys-lru",
            "persistence": true,
            "appendonly": true,
            "env_key": "REDIS_URL"
        })),
    )
    .await;
    assert_eq!(prov_status, StatusCode::OK, "body={prov_body}");
    assert_eq!(prov_body["injected_env"], true);
    assert_eq!(prov_body["config"]["engine"], "valkey");

    // Verify encrypted REDIS_URL stored in project_secrets
    let secrets = SecretRepo::decrypt_all_for_project(&state.db.reader, &state.cipher, &p_shop.id)
        .await
        .unwrap();
    let redis_url = secrets
        .iter()
        .find(|(k, _)| k == "REDIS_URL")
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert!(redis_url.starts_with("redis://:"));
    assert!(redis_url.contains("rustops-redis-shop-api:6379"));

    // Metrics & connection test & rotation & backup
    let (m_status, m_body) = send_cli_json(
        &app,
        Method::GET,
        &format!("/api/v1/projects/{}/redis/metrics", p_shop.slug),
        None,
    )
    .await;
    assert_eq!(m_status, StatusCode::OK);
    let metrics: RedisMetricsSnapshot = serde_json::from_value(m_body).unwrap();
    assert_eq!(metrics.hit_ratio, 94.0);
    assert!(metrics.ping_latency_ms > 0.0);

    let (t_status, t_body) = send_cli_json(
        &app,
        Method::POST,
        &format!("/api/v1/projects/{}/redis/test", p_shop.slug),
        None,
    )
    .await;
    assert_eq!(t_status, StatusCode::OK);
    assert_eq!(t_body["reachable"], true);

    let (rot_status, _) = send_cli_json(
        &app,
        Method::POST,
        &format!("/api/v1/projects/{}/redis/rotate-password", p_shop.slug),
        None,
    )
    .await;
    assert_eq!(rot_status, StatusCode::OK);

    let (bk_status, bk_body) = send_cli_json(
        &app,
        Method::POST,
        &format!("/api/v1/projects/{}/redis/backup", p_shop.slug),
        None,
    )
    .await;
    assert_eq!(bk_status, StatusCode::OK);
    assert!(bk_body["filename"].as_str().unwrap().ends_with(".tar.gz"));
}

#[tokio::test]
async fn volumes_management_protects_persistent_volumes_and_requires_confirmation() {
    let (_dir, _state, app) = setup_test_app().await;

    let (list_st, list_body) = send_cli_json(&app, Method::GET, "/api/v1/volumes", None).await;
    assert_eq!(list_st, StatusCode::OK);
    assert_eq!(list_body["volumes"].as_array().unwrap().len(), 2);

    let (prev_st, prev_body) =
        send_cli_json(&app, Method::GET, "/api/v1/volumes/cleanup-preview", None).await;
    assert_eq!(prev_st, StatusCode::OK);
    assert_eq!(prev_body["orphaned_volumes"].as_array().unwrap().len(), 1);
    assert_eq!(
        prev_body["orphaned_volumes"][0]["name"],
        "unused_temp_cache_vol"
    );

    // Must reject prune without confirm: true
    let (bad_prune, _) = send_cli_json(
        &app,
        Method::POST,
        "/api/v1/volumes/prune",
        Some(json!({
            "volume_names": ["unused_temp_cache_vol"],
            "confirm": false
        })),
    )
    .await;
    assert_eq!(bad_prune, StatusCode::BAD_REQUEST);

    // Pruning with confirm: true removes orphaned volume and skips protected persistent volume
    let (ok_prune, prune_body) = send_cli_json(
        &app,
        Method::POST,
        "/api/v1/volumes/prune",
        Some(json!({
            "volume_names": ["unused_temp_cache_vol", "rustops_shared_pgdata"],
            "confirm": true
        })),
    )
    .await;
    assert_eq!(ok_prune, StatusCode::OK);
    assert_eq!(prune_body["removed"], json!(["unused_temp_cache_vol"]));
    assert_eq!(
        prune_body["skipped_protected"],
        json!(["rustops_shared_pgdata"])
    );
}
