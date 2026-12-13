use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use hmac::{Hmac, Mac};
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, PeerInfo};
use rustops_server::config::ServerConfig;
use rustops_server::crypto::SecretsCipher;
use rustops_server::db::DbPools;
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use serde_json::json;
use sha2::Sha256;
use tempfile::TempDir;
use tower::ServiceExt;

type HmacSha256 = Hmac<Sha256>;

fn sign(secret: &str, payload: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(payload);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

#[tokio::test]
async fn nginx_injection_rejected_and_hmac_webhook_enforces_signature_and_replay_protection() {
    let dir = TempDir::new().unwrap();
    let db = DbPools::connect(&dir.path().join("paas.db")).await.unwrap();
    let cipher = SecretsCipher::ephemeral();
    let agent = Arc::new(FakeAgentClient::new());
    let events = Arc::new(EventBus::new());
    let jobs =
        JobRunner::new(db.clone(), agent.clone(), (*events).clone()).with_cipher(cipher.clone());

    let state = Arc::new(AppState {
        db: db.clone(),
        agent,
        events,
        jobs,
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig::default(),
    });
    let app = build_router(state);

    // 1. Invalid Nginx domain with directive injection MUST be rejected (400)
    let mut bad_dom = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/domains")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "domain": "evil.com; return 200;",
                "upstream": "http://127.0.0.1:8000"
            })
            .to_string(),
        ))
        .unwrap();
    bad_dom
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    assert_eq!(
        app.clone().oneshot(bad_dom).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );

    // 2. Valid domain applies cleanly (201)
    let mut good_dom = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/domains")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "domain": "app.example.com",
                "upstream": "http://127.0.0.1:8000",
                "ssl_enabled": true
            })
            .to_string(),
        ))
        .unwrap();
    good_dom
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    assert_eq!(
        app.clone().oneshot(good_dom).await.unwrap().status(),
        StatusCode::CREATED
    );

    // 3. Create project + configure WEBHOOK_SECRET
    let mut mk_proj = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/projects")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "slug": "botapp",
                "name": "BotApp",
                "working_dir": dir.path().display().to_string(),
                "branch": "main"
            })
            .to_string(),
        ))
        .unwrap();
    mk_proj
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    assert_eq!(
        app.clone().oneshot(mk_proj).await.unwrap().status(),
        StatusCode::CREATED
    );

    let mut set_sec = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/projects/botapp/secrets")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "key": "WEBHOOK_SECRET", "value": "whsec_test_key_999" }).to_string(),
        ))
        .unwrap();
    set_sec
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    assert_eq!(
        app.clone().oneshot(set_sec).await.unwrap().status(),
        StatusCode::OK
    );

    let payload = br#"{"ref":"refs/heads/main","after":"abc1234"}"#;

    // 4. Forged HMAC signature MUST return 401
    let forged = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/webhooks/git/botapp")
        .header("x-hub-signature-256", "sha256=deadbeef")
        .header("x-github-delivery", "deliv-001")
        .body(Body::from(payload.as_slice()))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(forged).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // 5. Valid HMAC signature succeeds (200)
    let valid_sig = sign("whsec_test_key_999", payload);
    let ok_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/webhooks/git/botapp")
        .header("x-hub-signature-256", &valid_sig)
        .header("x-github-delivery", "deliv-001")
        .body(Body::from(payload.as_slice()))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(ok_req).await.unwrap().status(),
        StatusCode::OK
    );

    // 6. Replaying the exact same delivery ID MUST be rejected with 409 Conflict!
    let replay = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/webhooks/git/botapp")
        .header("x-hub-signature-256", &valid_sig)
        .header("x-github-delivery", "deliv-001")
        .body(Body::from(payload.as_slice()))
        .unwrap();
    assert_eq!(
        app.oneshot(replay).await.unwrap().status(),
        StatusCode::CONFLICT
    );
}
