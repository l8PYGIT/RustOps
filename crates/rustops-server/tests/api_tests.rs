use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderValue, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustops_protocol::{JobState, RpcError, RpcErrorCode};
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, hash_password};
use rustops_server::config::{ConfigError, ServerConfig};
use rustops_server::db::{AuditRepo, DbPools, HostRepo, UserRepo};
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use rustops_server::{AuthorizedUnixListener, serve_with_listeners};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::{TcpListener, UnixStream};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

async fn setup_app() -> (TempDir, Arc<AppState>, Arc<FakeAgentClient>) {
    let dir = TempDir::new().expect("create tempdir");
    let db_path = dir.path().join("api-test.db");
    let db = DbPools::connect(&db_path).await.expect("connect DbPools");
    let fake_agent = Arc::new(FakeAgentClient::new());
    let events = Arc::new(EventBus::new());
    let jobs = JobRunner::new(db.clone(), fake_agent.clone(), (*events).clone());
    let config = ServerConfig {
        db_path,
        agent_socket: dir.path().join("agent.sock"),
        cli_socket: dir.path().join("cli.sock"),
        ..ServerConfig::default()
    };

    let state = Arc::new(AppState {
        db,
        agent: fake_agent.clone(),
        events,
        jobs,
        cipher: rustops_server::crypto::SecretsCipher::ephemeral(),
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config,
    });

    (dir, state, fake_agent)
}

async fn read_json(resp: axum::response::Response) -> Value {
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect response body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("parse response JSON")
}

fn extract_cookie_pair(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    for val in headers.get_all(header::SET_COOKIE) {
        let s = val.to_str().ok()?;
        let first_part = s.split(';').next()?.trim();
        if let Some((k, v)) = first_part.split_once('=')
            && k == name
        {
            return Some(format!("{k}={v}"));
        }
    }
    None
}

#[test]
fn config_rejects_public_bind_without_explicit_flag() {
    let default_cfg = ServerConfig::default();
    assert!(default_cfg.validate().is_ok());

    let public_without_flag = ServerConfig::from_toml_str(
        r#"
bind_addr = "0.0.0.0:8440"
"#,
    )
    .expect("parse toml");
    assert!(matches!(
        public_without_flag.validate(),
        Err(ConfigError::NonLoopbackBindForbidden)
    ));

    let public_without_cookie_guard = ServerConfig::from_toml_str(
        r#"
bind_addr = "0.0.0.0:8440"
allow_non_loopback_bind = true
cookie_secure = false
allow_insecure_http_on_vpn = false
"#,
    )
    .expect("parse toml");
    assert!(matches!(
        public_without_cookie_guard.validate(),
        Err(ConfigError::InsecureCookieOnNonLoopback)
    ));

    let public_with_cookie_secure = ServerConfig::from_toml_str(
        r#"
bind_addr = "0.0.0.0:8440"
allow_non_loopback_bind = true
cookie_secure = true
"#,
    )
    .expect("parse toml");
    assert!(public_with_cookie_secure.validate().is_ok());

    let public_with_vpn_flag = ServerConfig::from_toml_str(
        r#"
bind_addr = "0.0.0.0:8440"
allow_non_loopback_bind = true
allow_insecure_http_on_vpn = true
"#,
    )
    .expect("parse toml");
    assert!(public_with_vpn_flag.validate().is_ok());

    let missing_explicit =
        ServerConfig::load_optional(Some(Path::new("/nonexistent/rustops.toml")));
    assert!(matches!(missing_explicit, Err(ConfigError::Io { .. })));
}

#[tokio::test]
async fn unknown_api_route_returns_json_404_never_html() {
    let (_dir, state, _agent) = setup_app().await;
    let app = build_router(state);

    for (method, path) in [
        (Method::GET, "/api/v1/nope"),
        (Method::GET, "/api"),
        (Method::GET, "/api/"),
        (Method::POST, "/api/v1/does-not-exist"),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "path={path}");

        let content_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        assert!(
            content_type.starts_with("application/json"),
            "expected JSON content-type for {path}, got {content_type}"
        );
        let req_id_hdr = resp
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .expect("X-Request-Id header present")
            .to_owned();
        assert!(!req_id_hdr.is_empty());

        let body = read_json(resp).await;
        assert_eq!(body["error"]["code"], "not_found");
        assert_eq!(body["error"]["request_id"], req_id_hdr);
    }
}

#[tokio::test]
async fn full_auth_csrf_system_check_and_audit_flow() {
    let (_dir, state, _agent) = setup_app().await;
    let shutdown = CancellationToken::new();
    let runner_handle = state.jobs.clone().spawn(shutdown.clone());
    let app = build_router(state.clone());

    // 0. Health check works without auth and propagates X-Request-Id.
    let health_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/health")
                .header("x-request-id", "req-health-123")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health_resp.status(), StatusCode::OK);
    assert_eq!(
        health_resp
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok()),
        Some("req-health-123")
    );
    assert_eq!(read_json(health_resp).await["status"], "ok");

    // 1. Empty DB login fails with clear init-admin guidance (zero default creds).
    let empty_login_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "username": "admin", "password": "anything-at-all" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(empty_login_resp.status(), StatusCode::UNAUTHORIZED);
    let empty_login_json = read_json(empty_login_resp).await;
    assert!(
        empty_login_json["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("init-admin")
    );

    // 2. Seed admin user, verify wrong password -> 401, then valid login sets cookies.
    let pw_hash = hash_password("correct-horse-battery-staple").unwrap();
    UserRepo::create_user(&state.db.writer, "admin", &pw_hash, "admin")
        .await
        .unwrap();

    let bad_login_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "username": "admin", "password": "wrong-password-123" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_login_resp.status(), StatusCode::UNAUTHORIZED);

    let login_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "username": "admin", "password": "correct-horse-battery-staple" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login_resp.status(), StatusCode::OK);
    assert!(login_resp.headers().get("x-request-id").is_some());

    let session_cookie = extract_cookie_pair(login_resp.headers(), "rustops_session")
        .expect("rustops_session cookie set");
    let csrf_cookie =
        extract_cookie_pair(login_resp.headers(), "rustops_csrf").expect("rustops_csrf cookie set");
    let set_cookie_headers: Vec<String> = login_resp
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_owned))
        .collect();
    assert!(
        set_cookie_headers
            .iter()
            .any(|c| c.starts_with("rustops_session=") && c.contains("HttpOnly"))
    );
    assert!(
        set_cookie_headers
            .iter()
            .any(|c| c.starts_with("rustops_csrf=") && !c.contains("HttpOnly"))
    );

    let login_json = read_json(login_resp).await;
    assert_eq!(login_json["user"]["username"], "admin");
    assert_eq!(login_json["user"]["role"], "admin");
    let csrf_token = login_json["csrf_token"].as_str().unwrap().to_owned();
    assert_eq!(csrf_cookie, format!("rustops_csrf={csrf_token}"));

    // 3. GET /api/v1/auth/me returns user and csrf_token.
    let me_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/auth/me")
                .header(header::COOKIE, &session_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me_resp.status(), StatusCode::OK);
    let me_json = read_json(me_resp).await;
    assert_eq!(me_json["user"]["username"], "admin");
    assert_eq!(me_json["csrf_token"], csrf_token);

    // 4. POST /api/v1/system/check WITHOUT X-RustOps-CSRF -> 403.
    let no_csrf_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/system/check")
                .header(header::COOKIE, &session_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(no_csrf_resp.status(), StatusCode::FORBIDDEN);
    let no_csrf_json = read_json(no_csrf_resp).await;
    assert_eq!(no_csrf_json["error"]["code"], "csrf_failed");

    // 5. POST /api/v1/system/check WITH cookie + CSRF + empty body -> 202 + job_id.
    let check_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/system/check")
                .header(header::COOKIE, &session_cookie)
                .header("x-rustops-csrf", &csrf_token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(check_resp.status(), StatusCode::ACCEPTED);
    assert!(check_resp.headers().get("x-request-id").is_some());
    let check_json = read_json(check_resp).await;
    let job_id = check_json["job_id"].as_str().unwrap().to_owned();

    // 6. Poll GET /api/v1/jobs/{id} until succeeded.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let job_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("/api/v1/jobs/{job_id}"))
                    .header(header::COOKIE, &session_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(job_resp.status(), StatusCode::OK);
        let job_json = read_json(job_resp).await;
        if job_json["job"]["state"] == "succeeded" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for job {job_id}: {job_json}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 7. GET /api/v1/jobs and GET /api/v1/system/info.
    let list_jobs_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/jobs?limit=10&offset=0")
                .header(header::COOKIE, &session_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_jobs_resp.status(), StatusCode::OK);
    let list_jobs_json = read_json(list_jobs_resp).await;
    assert_eq!(list_jobs_json["total"], 1);
    assert_eq!(list_jobs_json["jobs"][0]["id"], job_id);

    let sys_info_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/system/info")
                .header(header::COOKIE, &session_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sys_info_resp.status(), StatusCode::OK);
    let sys_info_json = read_json(sys_info_resp).await;
    assert_eq!(sys_info_json["agent"]["connected"], true);
    assert_eq!(sys_info_json["host"]["hostname"], "rustops-test");
    assert_eq!(sys_info_json["policy"]["strict_deny_mode"], true);

    // 8. GET /api/v1/audit contains auth.login, system.check.enqueued, and system.check.
    let audit_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/audit?limit=50&offset=0")
                .header(header::COOKIE, &session_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(audit_resp.status(), StatusCode::OK);
    let audit_json = read_json(audit_resp).await;
    let actions: Vec<&str> = audit_json["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert!(actions.contains(&"auth.login"), "actions={actions:?}");
    assert!(
        actions.contains(&"system.check.enqueued"),
        "actions={actions:?}"
    );
    assert!(actions.contains(&"system.check"), "actions={actions:?}");

    // 9. Embedded SPA `/` and client route `/jobs` return 200 HTML, and embedded JS/CSS assets have proper MIME types.
    let mut root_html = String::new();
    for spa_path in ["/", "/jobs"] {
        let spa_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(spa_path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(spa_resp.status(), StatusCode::OK);
        assert!(spa_resp.headers().get("x-request-id").is_some());
        let ct = spa_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        assert!(ct.starts_with("text/html"), "ct={ct}");
        if spa_path == "/" {
            let bytes = spa_resp.into_body().collect().await.unwrap().to_bytes();
            root_html = String::from_utf8(bytes.to_vec()).unwrap();
        }
    }

    for marker in ["src=\"/assets/", "href=\"/assets/"] {
        if let Some(start) = root_html.find(marker) {
            let rest = &root_html[start + marker.len() - "/assets/".len()..];
            if let Some(end) = rest.find('"') {
                let asset_path = &rest[..end];
                let asset_resp = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(Method::GET)
                            .uri(asset_path)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(asset_resp.status(), StatusCode::OK);
                let ct = asset_resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default();
                if asset_path.ends_with(".js") {
                    assert!(ct.starts_with("application/javascript"), "js ct={ct}");
                } else if asset_path.ends_with(".css") {
                    assert!(ct.starts_with("text/css"), "css ct={ct}");
                }
            }
        }
    }

    // 10. Logout revokes session.
    let logout_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/logout")
                .header(header::COOKIE, &session_cookie)
                .header("x-rustops-csrf", &csrf_token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout_resp.status(), StatusCode::OK);

    let post_logout_me = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/auth/me")
                .header(header::COOKIE, &session_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(post_logout_me.status(), StatusCode::UNAUTHORIZED);

    shutdown.cancel();
    runner_handle.await.unwrap();
}

#[tokio::test]
async fn login_rate_limits_after_five_failures() {
    let (_dir, state, _agent) = setup_app().await;
    let pw_hash = hash_password("correct-horse-battery-staple").unwrap();
    UserRepo::create_user(&state.db.writer, "admin", &pw_hash, "admin")
        .await
        .unwrap();
    let app = build_router(state);

    for _ in 0..5 {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/auth/login")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "username": "admin", "password": "wrong-password-123" })
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    let limited = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "username": "admin", "password": "correct-horse-battery-staple" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(limited.headers().get("retry-after").is_some());
    let json_body = read_json(limited).await;
    assert_eq!(json_body["error"]["code"], "rate_limited");
}

#[tokio::test]
async fn cli_unix_socket_authenticates_local_peer_without_cookie() {
    let (dir, state, fake_agent) = setup_app().await;
    let shutdown = CancellationToken::new();
    let runner_handle = state.jobs.clone().spawn(shutdown.clone());

    let tcp_listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
        .await
        .expect("bind ephemeral tcp");
    let euid = unsafe { libc::geteuid() };
    let cli_sock_path = dir.path().join("cli.sock");
    let unix_listener =
        AuthorizedUnixListener::bind(&cli_sock_path, vec![euid]).expect("bind cli.sock");

    let serve_state = state.clone();
    let serve_shutdown = shutdown.clone();
    let server_task = tokio::spawn(async move {
        serve_with_listeners(serve_state, tcp_listener, unix_listener, serve_shutdown)
            .await
            .expect("serve_with_listeners");
    });

    // Connect over UDS using hyper HTTP/1 client.
    let stream = UnixStream::connect(&cli_sock_path)
        .await
        .expect("connect cli.sock");
    let (mut sender, conn) = http1::handshake(TokioIo::new(stream))
        .await
        .expect("http1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    // 1. GET /api/v1/auth/me returns synthetic LocalCli identity.
    let me_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/auth/me")
        .header(header::HOST, "localhost")
        .body(Body::empty())
        .unwrap();
    let me_resp = sender.send_request(me_req).await.expect("send me");
    assert_eq!(me_resp.status(), StatusCode::OK);
    let me_bytes = me_resp.into_body().collect().await.unwrap().to_bytes();
    let me_json: Value = serde_json::from_slice(&me_bytes).unwrap();
    let expected_cli_actor = format!("cli:uid:{euid}");
    assert_eq!(me_json["user"]["username"], expected_cli_actor);
    assert_eq!(me_json["user"]["role"], "cli");

    // 2. GET /api/v1/system/info succeeds without cookie.
    let info_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/system/info")
        .header(header::HOST, "localhost")
        .body(Body::empty())
        .unwrap();
    let info_resp = sender
        .send_request(info_req)
        .await
        .expect("send system info");
    assert_eq!(info_resp.status(), StatusCode::OK);
    let info_bytes = info_resp.into_body().collect().await.unwrap().to_bytes();
    let info_json: Value = serde_json::from_slice(&info_bytes).unwrap();
    assert_eq!(info_json["agent"]["connected"], true);

    // 3. POST /api/v1/system/check succeeds without cookie or CSRF.
    let check_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/system/check")
        .header(header::HOST, "localhost")
        .body(Body::empty())
        .unwrap();
    let check_resp = sender
        .send_request(check_req)
        .await
        .expect("send system check");
    assert_eq!(check_resp.status(), StatusCode::ACCEPTED);
    let check_bytes = check_resp.into_body().collect().await.unwrap().to_bytes();
    let check_json: Value = serde_json::from_slice(&check_bytes).unwrap();
    let job_id = check_json["job_id"].as_str().unwrap().to_owned();

    // Wait for job completion and verify HostRepo cached snapshot + cli audit log.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let j = rustops_server::db::JobRepo::get_by_id(&state.db.reader, &job_id)
            .await
            .unwrap()
            .unwrap();
        if j.state == JobState::Succeeded {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let (audits, _) = AuditRepo::list(&state.db.reader, 20, 0).await.unwrap();
    assert!(
        audits
            .iter()
            .any(|a| a.actor == expected_cli_actor && a.actor_type == "cli")
    );

    // 4. When agent is offline, GET /api/v1/system/info falls back to cached HostRepo snapshot.
    assert!(
        HostRepo::get_primary_host(&state.db.reader)
            .await
            .unwrap()
            .is_some()
    );
    fake_agent.push_scripted_result(Err(RpcError {
        code: RpcErrorCode::RuntimeError,
        message: "agent offline".to_owned(),
    }));
    let offline_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/system/info")
        .header(header::HOST, "localhost")
        .body(Body::empty())
        .unwrap();
    let offline_resp = sender
        .send_request(offline_req)
        .await
        .expect("send offline");
    assert_eq!(offline_resp.status(), StatusCode::OK);
    let offline_bytes = offline_resp.into_body().collect().await.unwrap().to_bytes();
    let offline_json: Value = serde_json::from_slice(&offline_bytes).unwrap();
    assert_eq!(offline_json["agent"]["connected"], false);
    assert_eq!(offline_json["host"]["hostname"], "rustops-test");
    assert!(offline_json["policy"].is_null());

    drop(sender);
    shutdown.cancel();
    server_task.await.unwrap();
    runner_handle.await.unwrap();
    assert!(
        !cli_sock_path.exists(),
        "cli.sock should be removed on graceful shutdown"
    );
}

#[tokio::test]
async fn sse_events_stream_delivers_job_updated() {
    let (_dir, state, _agent) = setup_app().await;
    let shutdown = CancellationToken::new();
    let runner_handle = state.jobs.clone().spawn(shutdown.clone());

    let pw_hash = hash_password("correct-horse-battery-staple").unwrap();
    UserRepo::create_user(&state.db.writer, "admin", &pw_hash, "admin")
        .await
        .unwrap();

    let app = build_router(state.clone());

    let login_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "username": "admin", "password": "correct-horse-battery-staple" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login_resp.status(), StatusCode::OK);
    let session_cookie = extract_cookie_pair(login_resp.headers(), "rustops_session").unwrap();
    let csrf_token = read_json(login_resp).await["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Open SSE stream over router.
    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/events")
                .header(header::COOKIE, &session_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let content_type = sse_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| HeaderValue::to_str(v).ok())
        .unwrap_or_default()
        .to_owned();
    assert!(
        content_type.starts_with("text/event-stream"),
        "unexpected SSE content-type: {content_type}"
    );

    let mut body = sse_resp.into_body();

    // Trigger system.check so job.updated SSE events are emitted.
    let check_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/system/check")
                .header(header::COOKIE, &session_cookie)
                .header("x-rustops-csrf", &csrf_token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(check_resp.status(), StatusCode::ACCEPTED);

    // Read SSE chunks until we observe `event: job.updated`.
    let mut collected = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for SSE event; got:\n{collected}"
        );
        let frame = tokio::time::timeout(remaining, body.frame())
            .await
            .expect("frame timeout")
            .expect("stream ended")
            .expect("frame ok");
        if let Some(data) = frame.data_ref() {
            collected.push_str(&String::from_utf8_lossy(data));
            if collected.contains("event: job.updated") && collected.contains("retry: 3000") {
                break;
            }
        }
    }

    assert!(collected.contains("event: job.updated"));
    assert!(collected.contains("id: "));

    // Closing the EventBus on SIGTERM must terminate active SSE streams immediately (no 90s hang).
    state.events.close();
    let eof = tokio::time::timeout(Duration::from_millis(500), body.frame())
        .await
        .expect("SSE stream must close promptly on EventBus::close()");
    assert!(eof.is_none(), "expected EOF after EventBus::close()");

    shutdown.cancel();
    runner_handle.await.unwrap();
}

#[tokio::test]
async fn cancel_job_endpoint_cancels_queued_job_and_returns_404_for_missing() {
    let (_dir, state, _agent) = setup_app().await;
    let pw_hash = hash_password("correct-horse-battery-staple").unwrap();
    UserRepo::create_user(&state.db.writer, "admin", &pw_hash, "admin")
        .await
        .unwrap();
    let app = build_router(state.clone());

    let login_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "username": "admin", "password": "correct-horse-battery-staple" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let session_cookie = extract_cookie_pair(login_resp.headers(), "rustops_session").unwrap();
    let csrf_token = read_json(login_resp).await["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Missing job -> 404 JSON.
    let missing_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/jobs/does-not-exist/cancel")
                .header(header::COOKIE, &session_cookie)
                .header("x-rustops-csrf", &csrf_token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(read_json(missing_resp).await["error"]["code"], "not_found");

    // Enqueue a job without spawning JobRunner so it stays queued.
    let check_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/system/check")
                .header(header::COOKIE, &session_cookie)
                .header("x-rustops-csrf", &csrf_token)
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(check_resp.status(), StatusCode::ACCEPTED);
    let job_id = read_json(check_resp).await["job_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let cancel_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/v1/jobs/{job_id}/cancel"))
                .header(header::COOKIE, &session_cookie)
                .header("x-rustops-csrf", &csrf_token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cancel_resp.status(), StatusCode::OK);
    let cancel_json = read_json(cancel_resp).await;
    assert_eq!(cancel_json["job"]["id"], job_id);
    assert_eq!(cancel_json["job"]["state"], "cancelled");

    let (audits, _) = AuditRepo::list(&state.db.reader, 10, 0).await.unwrap();
    assert!(
        audits
            .iter()
            .any(|a| a.action == "job.cancel" && a.target_id.as_deref() == Some(&job_id))
    );
}

#[tokio::test]
async fn cli_unix_socket_rejects_unauthorized_uid() {
    let (dir, state, _agent) = setup_app().await;
    let shutdown = CancellationToken::new();

    let tcp_listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
        .await
        .unwrap();
    let cli_sock_path = dir.path().join("restricted-cli.sock");
    let unix_listener =
        AuthorizedUnixListener::bind(&cli_sock_path, vec![u32::MAX - 1]).expect("bind cli.sock");

    let serve_shutdown = shutdown.clone();
    let server_task = tokio::spawn(async move {
        serve_with_listeners(state, tcp_listener, unix_listener, serve_shutdown)
            .await
            .unwrap();
    });

    let stream = UnixStream::connect(&cli_sock_path)
        .await
        .expect("connect cli.sock");
    let res = http1::handshake(TokioIo::new(stream)).await;
    if let Ok((mut sender, conn)) = res {
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let req = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/health")
            .header(header::HOST, "localhost")
            .body(Body::empty())
            .unwrap();
        assert!(
            sender.send_request(req).await.is_err(),
            "unauthorized peer must be disconnected"
        );
    }

    shutdown.cancel();
    server_task.await.unwrap();
}

#[tokio::test]
async fn init_admin_cli_creates_admin_and_rejects_short_or_duplicate() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("cli-init.db");
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, format!("db_path = \"{}\"\n", db_path.display())).unwrap();

    let bin = env!("CARGO_BIN_EXE_rustops-server");

    // 1. Short password fails.
    let mut short_child = Command::new(bin)
        .args([
            "init-admin",
            "--username",
            "admin",
            "--password-stdin",
            "--config",
        ])
        .arg(&cfg_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    short_child
        .stdin
        .take()
        .unwrap()
        .write_all(b"short\n")
        .unwrap();
    let short_out = short_child.wait_with_output().unwrap();
    assert!(!short_out.status.success());

    // 2. Valid 12+ char password succeeds.
    let mut ok_child = Command::new(bin)
        .args([
            "init-admin",
            "--username",
            "admin",
            "--password-stdin",
            "--config",
        ])
        .arg(&cfg_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    ok_child
        .stdin
        .take()
        .unwrap()
        .write_all(b"super-secret-passphrase\n")
        .unwrap();
    let ok_out = ok_child.wait_with_output().unwrap();
    assert!(
        ok_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&ok_out.stderr)
    );

    // 3. Duplicate username fails.
    let mut dup_child = Command::new(bin)
        .args([
            "init-admin",
            "--username",
            "admin",
            "--password-stdin",
            "--config",
        ])
        .arg(&cfg_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    dup_child
        .stdin
        .take()
        .unwrap()
        .write_all(b"super-secret-passphrase\n")
        .unwrap();
    let dup_out = dup_child.wait_with_output().unwrap();
    assert!(!dup_out.status.success());

    // Verify user & admin.init audit exist in DB.
    let db = DbPools::connect(&db_path).await.unwrap();
    assert!(
        UserRepo::find_by_username(&db.reader, "admin")
            .await
            .unwrap()
            .is_some()
    );
    let (audits, _) = AuditRepo::list(&db.reader, 10, 0).await.unwrap();
    assert!(audits.iter().any(|a| a.action == "admin.init"));
}

#[tokio::test]
async fn system_optimize_validates_bounds_and_records_audit() {
    use rustops_server::auth::PeerInfo;

    let (_dir, state, _agent) = setup_app().await;
    let app = build_router(state.clone());

    // Invalid swap size (< 512 MiB and != 0) rejected 400
    let mut bad_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/system/optimize")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "target_swap_mb": 64 }).to_string()))
        .unwrap();
    bad_req
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 0 });
    assert_eq!(
        app.clone().oneshot(bad_req).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );

    // Valid optimize + 2 GiB swap resize + swappiness 10 succeeds & audits
    let mut ok_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/system/optimize")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "drop_caches": true,
                "clear_swap": true,
                "vacuum_journal": true,
                "target_swap_mb": 2048,
                "swappiness": 10
            })
            .to_string(),
        ))
        .unwrap();
    ok_req.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    let resp = app.oneshot(ok_req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = read_json(resp).await;
    assert_eq!(
        body["report"]["after"]["swap_total_bytes"],
        2048u64 * 1024 * 1024
    );
    assert_eq!(body["report"]["swappiness"], 10);

    let (audits, _) = AuditRepo::list(&state.db.reader, 10, 0).await.unwrap();
    assert!(audits.iter().any(|a| a.action == "system.optimize"));
}
