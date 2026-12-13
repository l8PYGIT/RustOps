use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, PeerInfo};
use rustops_server::config::ServerConfig;
use rustops_server::crypto::SecretsCipher;
use rustops_server::db::DbPools;
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

fn cli_json_req(method: Method, uri: &str, body: serde_json::Value) -> Request<Body> {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    req.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    req
}

#[tokio::test]
async fn deploy_succeeds_then_failed_healthcheck_triggers_automatic_rollback_and_blocks_ssrf() {
    let dir = TempDir::new().unwrap();
    let app_src = dir.path().join("clean-app");
    std::fs::create_dir_all(&app_src).unwrap();
    std::fs::write(app_src.join("main.py"), "print('hello')\n").unwrap();

    let db = DbPools::connect(&dir.path().join("deploy.db"))
        .await
        .unwrap();
    let cipher = SecretsCipher::ephemeral();
    let agent = Arc::new(FakeAgentClient::new());
    let events = Arc::new(EventBus::new());
    let jobs =
        JobRunner::new(db.clone(), agent.clone(), (*events).clone()).with_cipher(cipher.clone());
    let shutdown = CancellationToken::new();
    let handle = jobs.clone().spawn(shutdown.clone());

    let state = Arc::new(AppState {
        db: db.clone(),
        agent: agent.clone(),
        events,
        jobs,
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig::default(),
    });
    let app = build_router(state);

    // 1. Create project
    let resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/projects",
            json!({
                "slug": "ostavpn",
                "name": "OstaVPN",
                "working_dir": app_src.display().to_string(),
            }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    // 2. Store encrypted secret; verify plaintext is NOT returned by list endpoint
    let resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/projects/ostavpn/secrets",
            json!({ "key": "API_TOKEN", "value": "top_secret_val_42" }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let mut list_sec_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/projects/ostavpn/secrets")
        .body(Body::empty())
        .unwrap();
    list_sec_req
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    let list_sec_resp = app.clone().oneshot(list_sec_req).await.unwrap();
    let list_sec_text = String::from_utf8_lossy(
        &list_sec_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .into_owned();
    assert!(list_sec_text.contains("API_TOKEN"));
    assert!(!list_sec_text.contains("top_secret_val_42"));

    // 3. SSRF metadata healthcheck MUST be blocked with 400
    let ssrf_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/projects/ostavpn/deploy",
            json!({
                "healthcheck_kind": "http",
                "healthcheck_target": "http://169.254.169.254/latest/meta-data"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(ssrf_resp.status(), StatusCode::BAD_REQUEST);

    // 4. First deploy succeeds (healthy)
    agent.set_healthcheck_healthy(true);
    let d1_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/projects/ostavpn/deploy",
            json!({
                "commit_sha": "1111111",
                "healthcheck_kind": "http",
                "healthcheck_target": "http://127.0.0.1:8000/health"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(d1_resp.status(), StatusCode::ACCEPTED);
    let d1_json: serde_json::Value =
        serde_json::from_slice(&d1_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let d1_id = d1_json["deployment_id"].as_str().unwrap().to_owned();
    tokio::time::sleep(Duration::from_millis(300)).await;

    let mut get1 = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v1/deployments/{d1_id}"))
        .body(Body::empty())
        .unwrap();
    get1.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    let g1_json: serde_json::Value = serde_json::from_slice(
        &app.clone()
            .oneshot(get1)
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(g1_json["deployment"]["state"], "succeeded");
    let first_release_id = g1_json["deployment"]["release_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 5. Second deploy fails healthcheck -> MUST automatically roll back to first_release_id!
    agent.set_healthcheck_healthy(false);
    let d2_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/projects/ostavpn/deploy",
            json!({
                "commit_sha": "2222222",
                "healthcheck_kind": "http",
                "healthcheck_target": "http://127.0.0.1:8000/health",
                "rollback_on_failure": true
            }),
        ))
        .await
        .unwrap();
    assert_eq!(d2_resp.status(), StatusCode::ACCEPTED);
    let d2_json: serde_json::Value =
        serde_json::from_slice(&d2_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let d2_id = d2_json["deployment_id"].as_str().unwrap().to_owned();
    let mut g2_json = serde_json::Value::Null;
    for _ in 0..60 {
        let mut get2 = Request::builder()
            .method(Method::GET)
            .uri(format!("/api/v1/deployments/{d2_id}"))
            .body(Body::empty())
            .unwrap();
        get2.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
        g2_json = serde_json::from_slice(
            &app.clone()
                .oneshot(get2)
                .await
                .unwrap()
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes(),
        )
        .unwrap();
        let st = g2_json["deployment"]["state"].as_str().unwrap_or("");
        if matches!(st, "succeeded" | "failed" | "rolled_back") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(g2_json["deployment"]["state"], "rolled_back");
    let activated = agent.activated_releases();
    assert_eq!(
        activated.last().map(String::as_str),
        Some(first_release_id.as_str()),
        "agent must re-activate previous release on healthcheck failure"
    );

    shutdown.cancel();
    let _ = handle.await;
}
