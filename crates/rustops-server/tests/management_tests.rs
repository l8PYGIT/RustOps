use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustops_protocol::{Confidence, LogEntry, RpcError, RpcErrorCode, Runtime, ServiceStatus};
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, PeerInfo};
use rustops_server::config::ServerConfig;
use rustops_server::db::{DbPools, DiscoveryRepo, UpsertDiscoveryItem};
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;

fn cli_req(method: Method, uri: &str) -> Request<Body> {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    req
}

#[tokio::test]
async fn discovered_service_cannot_be_controlled_and_policy_gates_adopt_and_logs_redact() {
    let dir = TempDir::new().unwrap();
    let db = DbPools::connect(&dir.path().join("mgmt.db")).await.unwrap();
    let agent = Arc::new(FakeAgentClient::new());

    // Seed two discovered services: one allowed by policy, one protected (`sshd.service`).
    DiscoveryRepo::persist_scan(
        &db.writer,
        &[
            UpsertDiscoveryItem {
                external_id: "systemd:ostavpn.service".into(),
                runtime: Runtime::Systemd,
                name: "ostavpn.service".into(),
                status: ServiceStatus::Running,
                working_dir: Some("/srv/ostavpn".into()),
                ports: vec![8000],
                evidence: vec!["systemd unit".into()],
                confidence: Confidence::High,
                metadata_json: json!({}),
            },
            UpsertDiscoveryItem {
                external_id: "systemd:sshd.service".into(),
                runtime: Runtime::Systemd,
                name: "sshd.service".into(),
                status: ServiceStatus::Running,
                working_dir: None,
                ports: vec![22],
                evidence: vec!["systemd unit".into()],
                confidence: Confidence::High,
                metadata_json: json!({}),
            },
        ],
        &[],
    )
    .await
    .unwrap();

    agent.set_target_policy(
        Runtime::Systemd,
        "ostavpn.service",
        Ok((true, "allowed by policy".into())),
    );
    agent.set_target_policy(
        Runtime::Systemd,
        "sshd.service",
        Err(RpcError {
            code: RpcErrorCode::ProtectedService,
            message: "sshd.service is protected".into(),
        }),
    );
    agent.set_service_logs(
        Runtime::Systemd,
        "ostavpn.service",
        vec![LogEntry {
            timestamp: None,
            stream: "journald".into(),
            line: "Authorization: Bearer super_secret_token_999 BOT_TOKEN=123:abc".into(),
        }],
    );

    let events = Arc::new(EventBus::new());
    let jobs = JobRunner::new(db.clone(), agent.clone(), (*events).clone());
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

    // 1. Restarting a Discovered service MUST fail with 403 ownership_denied.
    let resp = app
        .clone()
        .oneshot(cli_req(
            Method::POST,
            "/api/v1/services/systemd:ostavpn.service/restart",
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 2. Adopting a Protected service (`sshd.service`) MUST fail with 403.
    let resp = app
        .clone()
        .oneshot(cli_req(
            Method::POST,
            "/api/v1/services/systemd:sshd.service/adopt",
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 3. Adopting an in-policy service (`ostavpn.service`) succeeds -> ownership becomes Adopted.
    let resp = app
        .clone()
        .oneshot(cli_req(
            Method::POST,
            "/api/v1/services/systemd:ostavpn.service/adopt",
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 4. Now Stop & Restart succeed and update status.
    let resp = app
        .clone()
        .oneshot(cli_req(
            Method::POST,
            "/api/v1/services/systemd:ostavpn.service/stop",
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let val: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(val["service"]["status"], "stopped");

    // 5. Logs endpoint MUST redact secrets!
    let resp = app
        .oneshot(cli_req(
            Method::GET,
            "/api/v1/services/systemd:ostavpn.service/logs?limit=50",
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&body);
    assert!(!text.contains("super_secret_token_999"));
    assert!(!text.contains("123:abc"));
    assert!(text.contains("[REDACTED]"));
}
