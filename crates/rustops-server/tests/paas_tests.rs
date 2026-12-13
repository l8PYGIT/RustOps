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

#[tokio::test]
async fn nginx_settings_auto_subdomain_on_deploy_and_legacy_migration() {
    use http_body_util::BodyExt;
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    let dir = TempDir::new().unwrap();
    let app_src = dir.path().join("balepay-src");
    std::fs::create_dir_all(&app_src).unwrap();
    std::fs::write(app_src.join("main.py"), "print('ok')\n").unwrap();
    std::fs::write(
        app_src.join("rustops.toml"),
        r#"
schema_version = 1
[project]
name = "balepay"
runtime = "auto"
[network]
port = 8065
subdomain = "pay"
max_body_size = "50m"
"#,
    )
    .unwrap();

    let db = DbPools::connect(&dir.path().join("nginx_mgr.db"))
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
        agent,
        events,
        jobs: jobs.clone(),
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig::default(),
    });
    let app = build_router(state);

    // 1. Custom SSL mode without cert/key paths must fail 400
    let mut bad_settings = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/nginx/settings")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "base_domain": "l8py.com",
                "auto_subdomain_enabled": true,
                "default_ssl_mode": "custom"
            })
            .to_string(),
        ))
        .unwrap();
    bad_settings
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    assert_eq!(
        app.clone().oneshot(bad_settings).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );

    // 2. Save valid wildcard auto-subdomain defaults
    let mut ok_settings = Request::builder()
        .method(Method::PUT)
        .uri("/api/v1/nginx/settings")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "base_domain": "*.l8py.com",
                "auto_subdomain_enabled": true,
                "default_ssl_mode": "custom",
                "default_ssl_cert_path": "/etc/ssl/certs/l8py.crt",
                "default_ssl_key_path": "/etc/ssl/private/l8py.key",
                "default_force_https": true,
                "default_websocket": true,
                "default_proxy_buffering": false,
                "default_client_max_body_size": "20m",
                "default_proxy_read_timeout_secs": 120
            })
            .to_string(),
        ))
        .unwrap();
    ok_settings
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    let resp = app.clone().oneshot(ok_settings).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["settings"]["base_domain"], "l8py.com");
    assert_eq!(body["settings"]["auto_subdomain_enabled"], true);

    // 3. Create project with port 8065 and deploy -> auto-provisions balepay.l8py.com!
    let mut mk_proj = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/projects")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "slug": "balepay",
                "name": "BalePay",
                "working_dir": app_src.display().to_string(),
                "port": 8065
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

    let mut deploy_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/projects/balepay/deploy")
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    deploy_req
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    let deploy_resp = app.clone().oneshot(deploy_req).await.unwrap();
    assert_eq!(deploy_resp.status(), StatusCode::ACCEPTED);
    tokio::time::sleep(Duration::from_millis(350)).await;

    // Verify auto-subdomain exists in DB with wildcard SSL
    let mut list_doms = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/domains")
        .body(Body::empty())
        .unwrap();
    list_doms
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    let dom_resp = app.clone().oneshot(list_doms).await.unwrap();
    assert_eq!(dom_resp.status(), StatusCode::OK);
    let dom_body: serde_json::Value =
        serde_json::from_slice(&dom_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let domains = dom_body["domains"].as_array().unwrap();
    assert_eq!(domains.len(), 1);
    assert_eq!(domains[0]["domain"], "pay.l8py.com");
    assert_eq!(domains[0]["upstream"], "http://127.0.0.1:8065");
    assert_eq!(domains[0]["ssl_mode"], "custom");
    assert_eq!(domains[0]["client_max_body_size"], "50m");
    assert_eq!(domains[0]["auto_managed"], true);
    let dom_id = domains[0]["id"].as_str().unwrap().to_owned();

    // 4. Issue Certbot SSL on existing domain & Delete domain
    let mut issue_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/domains/{dom_id}/issue-ssl"))
        .body(Body::empty())
        .unwrap();
    issue_req
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    let issue_resp = app.clone().oneshot(issue_req).await.unwrap();
    assert_eq!(issue_resp.status(), StatusCode::OK);

    let mut del_req = Request::builder()
        .method(Method::DELETE)
        .uri(format!("/api/v1/domains/{dom_id}"))
        .body(Body::empty())
        .unwrap();
    del_req
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    assert_eq!(
        app.clone().oneshot(del_req).await.unwrap().status(),
        StatusCode::OK
    );

    // 5. Legacy scan & migrate
    let mut scan_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/nginx/legacy")
        .body(Body::empty())
        .unwrap();
    scan_req
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    assert_eq!(
        app.clone().oneshot(scan_req).await.unwrap().status(),
        StatusCode::OK
    );

    let mut mig_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/nginx/migrate")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "source_path": "/etc/nginx/sites-enabled/ostapanel.btli.ir",
                "disable_source": true,
                "sites": [
                    {
                        "domain": "balepay.l8py.com",
                        "upstream": "http://127.0.0.1:8065",
                        "ssl_mode": "custom",
                        "ssl_cert_path": "/etc/ssl/certs/l8py.crt",
                        "ssl_key_path": "/etc/ssl/private/l8py.key",
                        "force_https": true,
                        "websocket": true,
                        "proxy_buffering": false,
                        "client_max_body_size": "20m",
                        "proxy_read_timeout_secs": 120
                    }
                ]
            })
            .to_string(),
        ))
        .unwrap();
    mig_req
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    let mig_resp = app.oneshot(mig_req).await.unwrap();
    assert_eq!(mig_resp.status(), StatusCode::OK);
    let mig_body: serde_json::Value =
        serde_json::from_slice(&mig_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(mig_body["migrated"].as_array().unwrap().len(), 1);
    assert!(mig_body["migrated"][0]["project_id"].as_str().is_some());

    shutdown.cancel();
    let _ = handle.await;
}
