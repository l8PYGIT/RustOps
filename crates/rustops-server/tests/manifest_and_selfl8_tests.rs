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
