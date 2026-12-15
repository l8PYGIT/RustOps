use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustops_protocol::{
    Ownership, ProjectLogsResponse, ProjectRuntimeSnapshot, ProjectServiceActionKind,
    SanitizedServiceInspect,
};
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

async fn setup_test_app() -> (TempDir, Arc<AppState>, Arc<FakeAgentClient>, axum::Router) {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("rustops.db");
    let db = DbPools::connect(&db_path).await.expect("connect db");
    let fake_agent = Arc::new(FakeAgentClient::new());
    let agent: Arc<dyn rustops_server::agent_client::AgentClient> = fake_agent.clone();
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
    (dir, state, fake_agent, app)
}

async fn send_cli(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body_stream = if let Some(b) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(b.to_string())
    } else {
        Body::empty()
    };
    let mut req = builder.body(body_stream).unwrap();
    req.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, bytes.to_vec())
}

#[tokio::test]
async fn selfl8py_runtime_services_display_app_and_redis_and_restart_redis_independently() {
    let (dir, state, fake_agent, app) = setup_test_app().await;

    let repo_dir = dir.path().join("selfl8py-userbot");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::write(
        repo_dir.join("docker-compose.yml"),
        r#"services:
  selfl8-server:
    image: ghcr.io/l8pygit/selfl8py-userbot:latest
    ports:
      - "127.0.0.1:8051:8051"
  cache:
    image: redis:7.4-alpine
    command: ["redis-server", "--port", "0", "--unixsocket", "/data/redis.sock", "--save", "", "--appendonly", "no", "--maxmemory", "64mb", "--maxmemory-policy", "allkeys-lru"]
"#,
    )
    .unwrap();
    std::fs::write(
        repo_dir.join("rustops.toml"),
        r#"schema_version = 1
[project]
name = "selfl8-server"
runtime = "compose"
[compose]
file = "docker-compose.yml"
service = "selfl8-server"
[services.postgres]
enabled = true
mode = "shared"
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
            repository_url: None,
            branch: Some("main".to_owned()),
            runtime: "compose".to_owned(),
            port: Some(8051),
            auto_deploy: false,
            compose_file: Some("docker-compose.yml".to_owned()),
            healthcheck_path: Some("/healthz".to_owned()),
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
            stack_id: None,
            deploy_order: 10,
        },
    )
    .await
    .unwrap();

    SecretRepo::upsert(
        &state.db.writer,
        &state.cipher,
        &project.id,
        "PRIMARY_BOT_TOKEN",
        "bot-secret-xyz-999",
    )
    .await
    .unwrap();

    // 1. Inspect runtime services: must display selfl8-server, cache (Redis), and shared Postgres
    let (status, bytes) = send_cli(
        &app,
        Method::GET,
        &format!("/api/v1/projects/{}/runtime-services", project.slug),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let snap: ProjectRuntimeSnapshot = serde_json::from_slice(&bytes).unwrap();
    let names: Vec<&str> = snap
        .services
        .iter()
        .map(|s| s.service_name.as_str())
        .collect();
    assert!(names.contains(&"selfl8-server"), "got {names:?}");
    assert!(names.contains(&"cache"), "got {names:?}");
    assert!(names.contains(&"postgres (shared)"), "got {names:?}");
    let cache_svc = snap
        .services
        .iter()
        .find(|s| s.service_name == "cache")
        .unwrap();
    assert!(cache_svc.is_redis);

    // 2. Restart ONLY `cache` independently
    let (act_status, act_bytes) = send_cli(
        &app,
        Method::POST,
        &format!(
            "/api/v1/projects/{}/runtime-services/cache/action",
            project.slug
        ),
        Some(json!({ "action": "restart" })),
    )
    .await;
    assert_eq!(act_status, StatusCode::OK);
    let act_json: Value = serde_json::from_slice(&act_bytes).unwrap();
    assert_eq!(act_json["service_name"], "cache");
    assert_eq!(
        fake_agent.project_service_actions(),
        vec![(
            "selfl8-server".to_owned(),
            "cache".to_owned(),
            ProjectServiceActionKind::Restart
        )]
    );

    // 3. Sanitized inspect redacts sensitive env vars
    let (ins_status, ins_bytes) = send_cli(
        &app,
        Method::GET,
        &format!(
            "/api/v1/projects/{}/runtime-services/selfl8-server/inspect",
            project.slug
        ),
        None,
    )
    .await;
    assert_eq!(ins_status, StatusCode::OK);
    let inspect: SanitizedServiceInspect = serde_json::from_slice(&ins_bytes).unwrap();
    assert!(
        inspect
            .env_redacted
            .iter()
            .any(|(k, v)| k == "DATABASE_URL" && v == "[REDACTED]")
    );
    assert!(
        inspect
            .env_redacted
            .iter()
            .any(|(k, v)| k == "BIND_ADDR" && v == "0.0.0.0:8051")
    );

    // 4. Centralized logs support filtering, redaction, and sanitized download
    fake_agent.set_project_logs(
        "selfl8-server",
        "selfl8-server | INFO started with token bot-secret-xyz-999\ncache | ERROR maxmemory reached\n",
    );
    let (log_status, log_bytes) = send_cli(
        &app,
        Method::GET,
        &format!("/api/v1/projects/{}/logs?level=error", project.slug),
        None,
    )
    .await;
    assert_eq!(log_status, StatusCode::OK);
    let logs: ProjectLogsResponse = serde_json::from_slice(&log_bytes).unwrap();
    assert_eq!(logs.entries.len(), 1);
    assert_eq!(logs.entries[0].service, "cache");
    assert_eq!(logs.entries[0].level, "error");

    let (dl_status, dl_bytes) = send_cli(
        &app,
        Method::GET,
        &format!("/api/v1/projects/{}/logs?download=true", project.slug),
        None,
    )
    .await;
    assert_eq!(dl_status, StatusCode::OK);
    let dl_text = String::from_utf8(dl_bytes).unwrap();
    assert!(!dl_text.contains("bot-secret-xyz-999"));
    assert!(dl_text.contains("[REDACTED]"));
}

#[tokio::test]
async fn compose_project_without_readable_working_dir_never_emits_phantom_app_and_promotes_primary()
{
    let (dir, state, _fake_agent, app) = setup_test_app().await;

    // Case 1: Compose project whose working_dir is empty/unreadable by unprivileged rustops-server
    // (real production layout when releases live under root-owned /srv/rustops/releases/<slug>/current).
    let missing_dir = dir.path().join("unreadable-release-root");
    let compose_proj = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug: "selfl8py-userbot".to_owned(),
            name: "SELF Userbot".to_owned(),
            ownership: Ownership::Managed,
            working_dir: missing_dir.display().to_string(),
            repository_url: Some("https://github.com/l8PYGIT/selfl8py-userbot.git".to_owned()),
            branch: Some("main".to_owned()),
            runtime: "compose".to_owned(),
            port: Some(8051),
            auto_deploy: true,
            compose_file: Some("docker-compose.yml".to_owned()),
            healthcheck_path: Some("/healthz".to_owned()),
            credential_id: None,
            registry_credential_id: None,
            reuse_git_credential_for_ghcr: true,
            db_mode: "none".to_owned(),
            db_env_key: None,
            sqlite_format: None,
            shared_network: false,
            network_alias: Some("selfl8".to_owned()),
            migrate_command: None,
            stack_services: Vec::new(),
            stack_id: None,
            deploy_order: 10,
        },
    )
    .await
    .unwrap();

    let (status, bytes) = send_cli(
        &app,
        Method::GET,
        &format!("/api/v1/projects/{}/runtime-services", compose_proj.slug),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let snap: ProjectRuntimeSnapshot = serde_json::from_slice(&bytes).unwrap();
    assert!(
        !snap.services.iter().any(|s| s.service_name == "app"
            || s.container_name.as_deref() == Some("rustops-app-selfl8py-userbot")),
        "compose project must NEVER synthesize phantom app/rustops-app-<slug>: {:?}",
        snap.services
    );

    // Case 2: Project whose working_dir has active release under `current/` (standard RustOps layout)
    // and DB still has runtime="auto" (before manifest sync) -> must discover compose services & mark primary!
    let stack_root = dir.path().join("auto-compose-root");
    let current_dir = stack_root.join("current");
    std::fs::create_dir_all(&current_dir).unwrap();
    std::fs::write(
        current_dir.join("docker-compose.yml"),
        r#"services:
  cache:
    image: redis:7.4-alpine
    command: ["redis-server", "--port", "0", "--unixsocket", "/data/redis.sock"]
  selfl8-server:
    image: ghcr.io/l8pygit/selfl8py-userbot:latest
    ports:
      - "127.0.0.1:8051:8051"
"#,
    )
    .unwrap();
    std::fs::write(
        current_dir.join("rustops.toml"),
        r#"schema_version = 1
[project]
name = "selfl8-server"
runtime = "compose"
[compose]
file = "docker-compose.yml"
service = "selfl8-server"
"#,
    )
    .unwrap();

    let auto_proj = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug: "selfl8-auto".to_owned(),
            name: "SELF Auto".to_owned(),
            ownership: Ownership::Managed,
            working_dir: stack_root.display().to_string(),
            repository_url: None,
            branch: Some("main".to_owned()),
            runtime: "auto".to_owned(),
            port: Some(8051),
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
            network_alias: None,
            migrate_command: None,
            stack_services: Vec::new(),
            stack_id: None,
            deploy_order: 20,
        },
    )
    .await
    .unwrap();

    let (status2, bytes2) = send_cli(
        &app,
        Method::GET,
        &format!("/api/v1/projects/{}/runtime-services", auto_proj.slug),
        None,
    )
    .await;
    assert_eq!(status2, StatusCode::OK);
    let snap2: ProjectRuntimeSnapshot = serde_json::from_slice(&bytes2).unwrap();
    assert_eq!(snap2.services.len(), 2, "got {:?}", snap2.services);
    let primary = snap2
        .services
        .iter()
        .find(|s| s.service_name == "selfl8-server")
        .expect("selfl8-server present");
    assert!(primary.is_primary, "selfl8-server must be marked Primary");
    let cache = snap2
        .services
        .iter()
        .find(|s| s.service_name == "cache")
        .expect("cache present");
    assert!(!cache.is_primary);
    assert!(cache.is_redis);
    assert!(!snap2.services.iter().any(|s| s.service_name == "app"));

    // Case 3: Single-Dockerfile (runtime="docker") project MUST keep single `app` Primary container
    let docker_proj = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug: "simple-api".to_owned(),
            name: "Simple API".to_owned(),
            ownership: Ownership::Managed,
            working_dir: dir.path().join("simple-api-empty").display().to_string(),
            repository_url: None,
            branch: Some("main".to_owned()),
            runtime: "docker".to_owned(),
            port: Some(3000),
            auto_deploy: false,
            compose_file: None,
            healthcheck_path: Some("/health".to_owned()),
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
            deploy_order: 30,
        },
    )
    .await
    .unwrap();

    let (status3, bytes3) = send_cli(
        &app,
        Method::GET,
        &format!("/api/v1/projects/{}/runtime-services", docker_proj.slug),
        None,
    )
    .await;
    assert_eq!(status3, StatusCode::OK);
    let snap3: ProjectRuntimeSnapshot = serde_json::from_slice(&bytes3).unwrap();
    assert_eq!(snap3.services.len(), 1);
    assert_eq!(snap3.services[0].service_name, "app");
    assert!(snap3.services[0].is_primary);
    assert_eq!(
        snap3.services[0].container_name.as_deref(),
        Some("rustops-app-simple-api")
    );

    // Case 4: [[components]] project with primary=true marks that component Primary with rustops-app-<slug>-<name>
    let comp_dir = dir.path().join("multi-comp");
    std::fs::create_dir_all(&comp_dir).unwrap();
    std::fs::write(
        comp_dir.join("rustops.toml"),
        r#"schema_version = 1
[project]
name = "multi-comp"
runtime = "auto"

[[components]]
name = "worker"
image = "python:3.12-alpine"
command = ["python3", "worker.py"]

[[components]]
name = "api"
build = "."
port = 8080
primary = true
"#,
    )
    .unwrap();

    let comp_proj = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug: "multi-comp".to_owned(),
            name: "Multi Comp".to_owned(),
            ownership: Ownership::Managed,
            working_dir: comp_dir.display().to_string(),
            repository_url: None,
            branch: Some("main".to_owned()),
            runtime: "auto".to_owned(),
            port: Some(8080),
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
            network_alias: None,
            migrate_command: None,
            stack_services: Vec::new(),
            stack_id: None,
            deploy_order: 40,
        },
    )
    .await
    .unwrap();

    let (status4, bytes4) = send_cli(
        &app,
        Method::GET,
        &format!("/api/v1/projects/{}/runtime-services", comp_proj.slug),
        None,
    )
    .await;
    assert_eq!(status4, StatusCode::OK);
    let snap4: ProjectRuntimeSnapshot = serde_json::from_slice(&bytes4).unwrap();
    assert_eq!(snap4.services.len(), 2, "got {:?}", snap4.services);
    assert!(!snap4.services.iter().any(|s| s.service_name == "app"));
    let api_svc = snap4
        .services
        .iter()
        .find(|s| s.service_name == "api")
        .expect("api component present");
    assert!(api_svc.is_primary);
    assert_eq!(
        api_svc.container_name.as_deref(),
        Some("rustops-app-multi-comp-api")
    );
    let worker_svc = snap4
        .services
        .iter()
        .find(|s| s.service_name == "worker")
        .expect("worker component present");
    assert!(!worker_svc.is_primary);
    assert_eq!(
        worker_svc.container_name.as_deref(),
        Some("rustops-app-multi-comp-worker")
    );
}
