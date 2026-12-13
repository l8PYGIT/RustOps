use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustops_protocol::{
    DiscoveredService, DiscoverySnapshot, NginxSite, ProjectDirSummary, Runtime, ServiceStatus,
};
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, PeerInfo};
use rustops_server::config::ServerConfig;
use rustops_server::db::{DbPools, DiscoveryRepo};
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

fn sample_snapshot() -> DiscoverySnapshot {
    DiscoverySnapshot {
        docker: vec![DiscoveredService {
            external_id: "compose:/srv/pasarguard:pasarguard:panel".into(),
            runtime: Runtime::Compose,
            name: "pasarguard/panel".into(),
            status: ServiceStatus::Running,
            pid: None,
            working_dir: Some("/srv/pasarguard".into()),
            ports: vec![8000],
            project_hint: Some("pasarguard".into()),
            compose_file: Some("/srv/pasarguard/docker-compose.yml".into()),
            image: Some("pasarguard/panel:latest".into()),
            evidence: vec!["docker compose label project=pasarguard service=panel".into()],
            metadata: json!({"container_name": "pasarguard-panel-1"}),
        }],
        systemd: vec![DiscoveredService {
            external_id: "systemd:wiremanager.service".into(),
            runtime: Runtime::Systemd,
            name: "wiremanager.service".into(),
            status: ServiceStatus::Running,
            pid: Some(900),
            working_dir: Some("/opt/wiremanager".into()),
            ports: vec![],
            project_hint: Some("wiremanager".into()),
            compose_file: None,
            image: None,
            evidence: vec!["systemd D-Bus unit wiremanager.service (active/running)".into()],
            metadata: json!({"unit": "wiremanager.service"}),
        }],
        supervisor: vec![DiscoveredService {
            external_id: "supervisor:ostavpn:bot".into(),
            runtime: Runtime::Supervisor,
            name: "ostavpn:bot".into(),
            status: ServiceStatus::Running,
            pid: Some(1200),
            working_dir: None,
            ports: vec![],
            project_hint: Some("ostavpn".into()),
            compose_file: None,
            image: None,
            evidence: vec!["supervisor XML-RPC process ostavpn:bot (RUNNING)".into()],
            metadata: json!({"group": "ostavpn", "program": "bot"}),
        }],
        nginx: vec![NginxSite {
            server_names: vec!["panel.example.com".into()],
            listen_ports: vec![443],
            upstreams: vec!["http://127.0.0.1:8000".into()],
            config_path: "/etc/nginx/sites-enabled/panel.conf".into(),
            ssl: true,
        }],
        directories: vec![ProjectDirSummary {
            path: "/srv/pasarguard".into(),
            has_git: true,
            git_branch: Some("main".into()),
            git_commit: Some("abc1234".into()),
            has_pyproject: false,
            has_requirements: false,
            has_venv: false,
            compose_files: vec!["docker-compose.yml".into()],
        }],
        ports: vec![],
        warnings: vec![],
    }
}

#[tokio::test]
async fn discovery_scan_persists_deterministic_inventory_and_rescan_has_zero_duplicates() {
    let dir = TempDir::new().unwrap();
    let db = DbPools::connect(&dir.path().join("test.db")).await.unwrap();
    let agent = Arc::new(FakeAgentClient::new());
    agent.set_discovery_snapshot(sample_snapshot());

    let events = Arc::new(EventBus::new());
    let jobs = JobRunner::new(db.clone(), agent.clone(), (*events).clone());
    let shutdown = CancellationToken::new();
    let handle = jobs.clone().spawn(shutdown.clone());

    let state = Arc::new(AppState {
        db: db.clone(),
        agent,
        events,
        jobs,
        cipher: rustops_server::crypto::SecretsCipher::ephemeral(),
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig::default(),
    });
    let app = build_router(state);

    // Trigger first scan via LocalCli actor
    let mut req1 = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/discovery/scan")
        .body(Body::empty())
        .unwrap();
    req1.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    let resp1 = app.clone().oneshot(req1).await.unwrap();
    assert_eq!(resp1.status(), StatusCode::ACCEPTED);

    // Wait for scan completion
    tokio::time::sleep(Duration::from_millis(250)).await;

    let items1 = DiscoveryRepo::list_items(&db.reader, None).await.unwrap();
    assert_eq!(items1.len(), 3);
    let deps1 = DiscoveryRepo::list_dependencies(&db.reader).await.unwrap();
    assert_eq!(deps1.len(), 1);
    assert_eq!(deps1[0].relation, "proxies_to");

    // Mark one service as Adopted, then run a SECOND scan -> zero duplicates & ownership preserved!
    sqlx::query("UPDATE services SET ownership = 'adopted' WHERE external_id = 'systemd:wiremanager.service'")
        .execute(&db.writer)
        .await
        .unwrap();

    let mut req2 = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/discovery/scan")
        .body(Body::empty())
        .unwrap();
    req2.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    let resp2 = app.clone().oneshot(req2).await.unwrap();
    assert_eq!(resp2.status(), StatusCode::ACCEPTED);
    tokio::time::sleep(Duration::from_millis(250)).await;

    let mut get_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/discovery/results")
        .body(Body::empty())
        .unwrap();
    get_req
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    let get_resp = app.oneshot(get_req).await.unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);

    let body = get_resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "re-scan must not duplicate items");
    let wire = items
        .iter()
        .find(|i| i["external_id"] == "systemd:wiremanager.service")
        .unwrap();
    assert_eq!(
        wire["ownership"], "adopted",
        "re-scan must preserve ownership"
    );

    shutdown.cancel();
    let _ = handle.await;
}
