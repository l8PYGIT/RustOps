use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::Extension;
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{TimeDelta, Utc};
use http_body_util::BodyExt;
use rustops_protocol::{
    AgentOperation, AgentResponse, MAX_FRAME_BYTES, OperationState, OperationStatusView,
    PROTOCOL_VERSION, RpcError, RpcErrorCode, RpcRequestEnvelope, RpcResponseEnvelope, Runtime,
    read_frame, write_frame,
};
use rustops_server::agent_client::{AgentClient, FakeAgentClient, UnixAgentClient};
use rustops_server::auth::{
    Actor, AuthConfig, AuthError, AuthState, LoginRateLimiter, PeerInfo, extract_client_ip,
    generate_random_token, hash_password, hash_password_async, hash_session_token,
    verify_csrf_and_origin, verify_password, verify_password_async,
};
use rustops_server::db::{DbPools, NewSession, UserRepo};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::UnixListener;
use tower::ServiceExt;

async fn setup_db() -> (TempDir, DbPools) {
    let dir = TempDir::new().expect("create tempdir");
    let db_path = dir.path().join("auth-test.db");
    let pools = DbPools::connect(&db_path).await.expect("connect DbPools");
    (dir, pools)
}

#[tokio::test]
async fn rejects_short_password_and_verifies_argon2id() {
    assert!(matches!(
        hash_password("shortpass11"),
        Err(AuthError::PasswordTooShort)
    ));
    assert!(matches!(
        hash_password_async("too-short".to_owned()).await,
        Err(AuthError::PasswordTooShort)
    ));

    let password = "correct-horse-battery-staple";
    let hash = hash_password(password).expect("hash valid password");
    assert!(
        hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "unexpected PHC string: {hash}"
    );
    assert!(verify_password(password, &hash));
    assert!(!verify_password("wrong-horse-battery-staple", &hash));
    assert!(!verify_password(password, "not-a-valid-phc-hash"));

    let async_hash = hash_password_async(password.to_owned())
        .await
        .expect("async hash");
    assert!(async_hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
    assert_ne!(hash, async_hash, "salts must be random");
    assert!(verify_password_async(password.to_owned(), async_hash.clone()).await);
    assert!(!verify_password_async("wrong-password-123".to_owned(), async_hash).await);

    // Token generation and SHA-256 hashing.
    let raw1 = generate_random_token();
    let raw2 = generate_random_token();
    assert_ne!(raw1, raw2);
    assert_eq!(raw1.len(), 43); // 32 bytes base64url-no-pad
    let digest = hash_session_token(&raw1);
    assert_eq!(digest.len(), 64);
    assert_ne!(digest, raw1);
    assert_eq!(digest, hash_session_token(&raw1));
}

#[test]
fn rate_limiter_blocks_sixth_attempt_and_ignores_spoofed_xff_from_untrusted_peer() {
    let untrusted_peer = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));
    let trusted_proxy = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));

    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4"));

    // Untrusted peer: X-Forwarded-For MUST be ignored.
    assert_eq!(
        extract_client_ip(untrusted_peer, &headers, &[trusted_proxy]),
        untrusted_peer
    );

    // Trusted proxy: X-Forwarded-For MUST be honored.
    assert_eq!(
        extract_client_ip(trusted_proxy, &headers, &[trusted_proxy]),
        IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4))
    );

    // Multi-hop XFF with client-prepended spoofed IP: rightmost non-trusted IP wins.
    let mut multi_headers = HeaderMap::new();
    multi_headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("9.9.9.9, 1.2.3.4, 10.0.0.1"),
    );
    assert_eq!(
        extract_client_ip(trusted_proxy, &multi_headers, &[trusted_proxy]),
        IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4))
    );

    // 5 failures allowed within 5 minutes, 6th returns Err(retry_after).
    let limiter = LoginRateLimiter::new();
    let t0 = Instant::now();
    let client_ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10));

    for i in 0..5 {
        assert!(
            limiter
                .check_and_record(client_ip, "admin", t0 + Duration::from_secs(i))
                .is_ok(),
            "attempt {i} should be allowed"
        );
    }

    let blocked = limiter.check_and_record(client_ip, "admin", t0 + Duration::from_secs(10));
    let retry_after = blocked.expect_err("6th attempt must be blocked");
    assert!(retry_after > Duration::from_secs(280));
    assert!(retry_after <= Duration::from_secs(300));

    // Different username from same IP is also blocked because IP hit 5 attempts.
    assert!(
        limiter
            .check_and_record(client_ip, "other-user", t0 + Duration::from_secs(11))
            .is_err()
    );

    // Same username from a different IP is also blocked because username hit 5 attempts.
    let other_ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 11));
    assert!(
        limiter
            .check_and_record(other_ip, "admin", t0 + Duration::from_secs(12))
            .is_err()
    );

    // After 5-minute window expires, attempts are allowed again.
    let after_window = t0 + Duration::from_secs(301);
    assert!(
        limiter
            .check_and_record(client_ip, "admin", after_window)
            .is_ok()
    );
}

#[test]
fn rate_limiter_enforces_capacity_bound() {
    let limiter = LoginRateLimiter::with_limits(Duration::from_secs(300), 5, 4);
    let t0 = Instant::now();

    for i in 1..=10u8 {
        let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, i));
        let user = format!("user-{i}");
        let _ = limiter.check_and_record(ip, &user, t0 + Duration::from_millis(u64::from(i)));
    }

    let (ip_count, user_count) = limiter.tracked_counts();
    assert!(ip_count <= 4, "ip_count={ip_count} exceeded bound 4");
    assert!(user_count <= 4, "user_count={user_count} exceeded bound 4");
}

#[test]
fn csrf_validation_rejects_missing_header_or_cross_origin() {
    let token = "csrf-token-value-123456";

    // Missing header -> Err(MissingCsrf)
    let headers = HeaderMap::new();
    assert!(matches!(
        verify_csrf_and_origin(token, &headers, false),
        Err(AuthError::MissingCsrf)
    ));

    // Mismatched header -> Err(InvalidCsrf)
    let mut bad_csrf = HeaderMap::new();
    bad_csrf.insert("x-rustops-csrf", HeaderValue::from_static("wrong-token"));
    assert!(matches!(
        verify_csrf_and_origin(token, &bad_csrf, false),
        Err(AuthError::InvalidCsrf)
    ));

    // Cross-origin Origin -> Err(OriginMismatch)
    let mut cross_origin = HeaderMap::new();
    cross_origin.insert("x-rustops-csrf", HeaderValue::from_static(token));
    cross_origin.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8440"));
    cross_origin.insert(
        header::ORIGIN,
        HeaderValue::from_static("https://evil.example"),
    );
    assert!(matches!(
        verify_csrf_and_origin(token, &cross_origin, false),
        Err(AuthError::OriginMismatch)
    ));

    // Cross-origin Referer when Origin absent -> Err(OriginMismatch)
    let mut cross_referer = HeaderMap::new();
    cross_referer.insert("x-rustops-csrf", HeaderValue::from_static(token));
    cross_referer.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8440"));
    cross_referer.insert(
        header::REFERER,
        HeaderValue::from_static("http://127.0.0.1:9999/login"),
    );
    assert!(matches!(
        verify_csrf_and_origin(token, &cross_referer, false),
        Err(AuthError::OriginMismatch)
    ));

    // Matching CSRF + same Origin -> Ok
    let mut same_origin = HeaderMap::new();
    same_origin.insert("x-rustops-csrf", HeaderValue::from_static(token));
    same_origin.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8440"));
    same_origin.insert(
        header::ORIGIN,
        HeaderValue::from_static("http://127.0.0.1:8440"),
    );
    assert!(verify_csrf_and_origin(token, &same_origin, false).is_ok());

    // X-Forwarded-Host ignored when peer_is_trusted_proxy is false, honored when true.
    let mut proxied = HeaderMap::new();
    proxied.insert("x-rustops-csrf", HeaderValue::from_static(token));
    proxied.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8440"));
    proxied.insert(
        "x-forwarded-host",
        HeaderValue::from_static("ops.example.com"),
    );
    proxied.insert(
        header::ORIGIN,
        HeaderValue::from_static("https://ops.example.com"),
    );
    assert!(matches!(
        verify_csrf_and_origin(token, &proxied, false),
        Err(AuthError::OriginMismatch)
    ));
    assert!(verify_csrf_and_origin(token, &proxied, true).is_ok());
}

fn test_router(state: AuthState) -> Router {
    async fn handler(actor: Actor) -> Json<Value> {
        Json(json!({
            "actor": actor.audit_actor(),
            "actor_type": actor.actor_type(),
        }))
    }

    Router::new()
        .route("/protected", get(handler))
        .route("/mutate", post(handler))
        .with_state(state)
}

async fn read_json_body(resp: axum::response::Response) -> Value {
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("parse JSON body")
}

#[tokio::test]
async fn dual_auth_extractor_enforces_unix_cli_bypass_and_web_cookie_csrf() {
    let (_dir, pools) = setup_db().await;
    let password_hash = hash_password("super-secret-passphrase").unwrap();
    let user = UserRepo::create_user(&pools.writer, "admin", &password_hash, "admin")
        .await
        .unwrap();

    let raw_token = generate_random_token();
    let token_hash = hash_session_token(&raw_token);
    let csrf_token = generate_random_token();
    let session = UserRepo::create_session(
        &pools.writer,
        NewSession {
            user_id: user.id.clone(),
            token_hash: token_hash.clone(),
            csrf_token: csrf_token.clone(),
            expires_at: Utc::now() + TimeDelta::hours(24),
            ip_address: Some("127.0.0.1".to_owned()),
            user_agent: None,
        },
    )
    .await
    .unwrap();

    let trusted_proxy = IpAddr::V4(Ipv4Addr::new(10, 10, 0, 1));
    let state = AuthState {
        db: pools.clone(),
        config: AuthConfig {
            trusted_proxies: vec![trusted_proxy],
            session_idle_hours: 24,
            session_max_days: 7,
        },
    };
    let app = test_router(state);

    // 1. Unauthenticated TCP request -> 401 JSON error.
    let req_unauth = Request::builder()
        .method(Method::GET)
        .uri("/protected")
        .body(Body::empty())
        .unwrap();
    let resp_unauth = app.clone().oneshot(req_unauth).await.unwrap();
    assert_eq!(resp_unauth.status(), StatusCode::UNAUTHORIZED);
    let err_json = read_json_body(resp_unauth).await;
    assert_eq!(err_json["error"]["code"], "unauthorized");

    // 2. UnixCli peer bypasses cookie & CSRF even on POST.
    let mut req_cli = Request::builder()
        .method(Method::POST)
        .uri("/mutate")
        .body(Body::empty())
        .unwrap();
    req_cli
        .extensions_mut()
        .insert(PeerInfo::UnixCli { uid: 1000 });
    let resp_cli = app.clone().oneshot(req_cli).await.unwrap();
    assert_eq!(resp_cli.status(), StatusCode::OK);
    let cli_json = read_json_body(resp_cli).await;
    assert_eq!(cli_json["actor"], "cli:uid:1000");
    assert_eq!(cli_json["actor_type"], "cli");

    // 3. Valid cookie on GET -> 200 WebAdmin.
    let cookie_val = format!("rustops_session={raw_token}");
    let req_get = Request::builder()
        .method(Method::GET)
        .uri("/protected")
        .header(header::COOKIE, &cookie_val)
        .body(Body::empty())
        .unwrap();
    let resp_get = app.clone().oneshot(req_get).await.unwrap();
    assert_eq!(resp_get.status(), StatusCode::OK);
    let get_json = read_json_body(resp_get).await;
    assert_eq!(get_json["actor"], "admin");
    assert_eq!(get_json["actor_type"], "web");

    // 4. Valid cookie on POST without CSRF header -> 403.
    let req_no_csrf = Request::builder()
        .method(Method::POST)
        .uri("/mutate")
        .header(header::COOKIE, &cookie_val)
        .body(Body::empty())
        .unwrap();
    let resp_no_csrf = app.clone().oneshot(req_no_csrf).await.unwrap();
    assert_eq!(resp_no_csrf.status(), StatusCode::FORBIDDEN);
    let csrf_err_json = read_json_body(resp_no_csrf).await;
    assert_eq!(csrf_err_json["error"]["code"], "csrf_failed");

    // 5. Valid cookie + valid CSRF + cross-origin Origin -> 403.
    let req_bad_origin = Request::builder()
        .method(Method::POST)
        .uri("/mutate")
        .header(header::COOKIE, &cookie_val)
        .header("x-rustops-csrf", &csrf_token)
        .header(header::HOST, "127.0.0.1:8440")
        .header(header::ORIGIN, "https://attacker.invalid")
        .body(Body::empty())
        .unwrap();
    let resp_bad_origin = app.clone().oneshot(req_bad_origin).await.unwrap();
    assert_eq!(resp_bad_origin.status(), StatusCode::FORBIDDEN);

    // 6. Valid cookie + valid CSRF + same-origin Origin -> 200.
    let req_valid_post = Request::builder()
        .method(Method::POST)
        .uri("/mutate")
        .header(header::COOKIE, &cookie_val)
        .header("x-rustops-csrf", &csrf_token)
        .header(header::HOST, "127.0.0.1:8440")
        .header(header::ORIGIN, "http://127.0.0.1:8440")
        .body(Body::empty())
        .unwrap();
    let resp_valid_post = app.clone().oneshot(req_valid_post).await.unwrap();
    assert_eq!(resp_valid_post.status(), StatusCode::OK);

    // 7. Trusted proxy PeerInfo::Tcp allows X-Forwarded-Host match; untrusted rejects it.
    let mut req_trusted_proxy = Request::builder()
        .method(Method::POST)
        .uri("/mutate")
        .header(header::COOKIE, &cookie_val)
        .header("x-rustops-csrf", &csrf_token)
        .header(header::HOST, "127.0.0.1:8440")
        .header("x-forwarded-host", "ops.internal.local")
        .header(header::ORIGIN, "https://ops.internal.local")
        .body(Body::empty())
        .unwrap();
    req_trusted_proxy
        .extensions_mut()
        .insert(PeerInfo::Tcp(SocketAddr::new(trusted_proxy, 54321)));
    let resp_trusted = app.clone().oneshot(req_trusted_proxy).await.unwrap();
    assert_eq!(resp_trusted.status(), StatusCode::OK);

    // 8. Revoked session -> 401.
    assert!(
        UserRepo::revoke_session(&pools.writer, &session.id, Utc::now())
            .await
            .unwrap()
    );
    let req_revoked = Request::builder()
        .method(Method::GET)
        .uri("/protected")
        .header(header::COOKIE, &cookie_val)
        .body(Body::empty())
        .unwrap();
    let resp_revoked = app
        .layer(Extension(PeerInfo::Tcp(SocketAddr::from((
            [127, 0, 0, 1],
            40000,
        )))))
        .oneshot(req_revoked)
        .await
        .unwrap();
    assert_eq!(resp_revoked.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn fake_and_unix_agent_client_roundtrip() {
    // 1. FakeAgentClient deterministic responses + call tracking + scripted error.
    let fake = FakeAgentClient::new();
    fake.set_target_policy(
        Runtime::Systemd,
        "myapp.service",
        Ok((true, "allowed by test policy".to_owned())),
    );
    fake.set_operation(OperationStatusView {
        op_id: "op-1".to_owned(),
        state: OperationState::Running,
        progress_message: Some("working".to_owned()),
        finished_result: None,
    });

    let ping_req = RpcRequestEnvelope {
        version: PROTOCOL_VERSION,
        request_id: "req-1".to_owned(),
        actor: "admin".to_owned(),
        timeout_secs: Some(5),
        operation: AgentOperation::Ping,
    };
    let pong = fake.call(ping_req).await.expect("fake ping");
    assert!(matches!(
        pong,
        AgentResponse::Pong {
            protocol_version: PROTOCOL_VERSION,
            ..
        }
    ));

    let policy_resp = fake
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: "req-2".to_owned(),
            actor: "admin".to_owned(),
            timeout_secs: None,
            operation: AgentOperation::CheckTargetPolicy {
                runtime: Runtime::Systemd,
                target: "myapp.service".to_owned(),
            },
        })
        .await
        .expect("fake check policy");
    assert_eq!(
        policy_resp,
        AgentResponse::PolicyDecision {
            allowed: true,
            reason: "allowed by test policy".to_owned(),
        }
    );

    let cancel_resp = fake
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: "req-3".to_owned(),
            actor: "admin".to_owned(),
            timeout_secs: None,
            operation: AgentOperation::CancelOperation {
                op_id: "op-1".to_owned(),
            },
        })
        .await
        .expect("fake cancel");
    assert_eq!(
        cancel_resp,
        AgentResponse::CancelAck {
            op_id: "op-1".to_owned(),
            cancelled: true,
        }
    );

    fake.push_scripted_result(Err(RpcError {
        code: RpcErrorCode::ProtectedService,
        message: "ssh.service is immutable".to_owned(),
    }));
    let scripted_err = fake
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: "req-4".to_owned(),
            actor: "admin".to_owned(),
            timeout_secs: None,
            operation: AgentOperation::Ping,
        })
        .await
        .expect_err("scripted error");
    assert_eq!(scripted_err.code, RpcErrorCode::ProtectedService);
    assert_eq!(fake.call_count(), 4);

    // 2. UnixAgentClient roundtrip over a temp Unix socket.
    let dir = TempDir::new().expect("create tempdir");
    let sock_path = dir.path().join("agent.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind temp unix socket");

    let server_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let req: RpcRequestEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES)
            .await
            .expect("read request");
        assert_eq!(req.request_id, "unix-req-1");
        let resp = RpcResponseEnvelope {
            version: PROTOCOL_VERSION,
            request_id: req.request_id,
            result: Ok(AgentResponse::Pong {
                agent_version: "0.1.0".to_owned(),
                protocol_version: PROTOCOL_VERSION,
                uptime_secs: 7,
            }),
        };
        write_frame(&mut stream, &resp, MAX_FRAME_BYTES)
            .await
            .expect("write response");
    });

    let client = UnixAgentClient::new(&sock_path).with_timeout(Duration::from_secs(2));
    let unix_resp = client
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: "unix-req-1".to_owned(),
            actor: "cli:uid:1000".to_owned(),
            timeout_secs: Some(2),
            operation: AgentOperation::Ping,
        })
        .await
        .expect("unix ping");
    assert_eq!(
        unix_resp,
        AgentResponse::Pong {
            agent_version: "0.1.0".to_owned(),
            protocol_version: PROTOCOL_VERSION,
            uptime_secs: 7,
        }
    );
    server_task.await.expect("server task");

    // Missing socket returns RuntimeError cleanly.
    let missing_client = UnixAgentClient::new(dir.path().join("missing.sock"));
    let err = missing_client
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: "unix-req-2".to_owned(),
            actor: "admin".to_owned(),
            timeout_secs: None,
            operation: AgentOperation::Ping,
        })
        .await
        .expect_err("missing socket error");
    assert_eq!(err.code, RpcErrorCode::RuntimeError);

    // Timeout test when peer accepts and never responds.
    let slow_sock = dir.path().join("slow-agent.sock");
    let slow_listener = UnixListener::bind(&slow_sock).expect("bind slow unix socket");
    let slow_server = tokio::spawn(async move {
        let (_stream, _) = slow_listener.accept().await.expect("accept slow");
        tokio::time::sleep(Duration::from_secs(3)).await;
    });
    let slow_client = UnixAgentClient::new(&slow_sock).with_timeout(Duration::from_secs(1));
    let timeout_err = slow_client
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: "unix-req-timeout".to_owned(),
            actor: "admin".to_owned(),
            timeout_secs: Some(1),
            operation: AgentOperation::Ping,
        })
        .await
        .expect_err("expected timeout");
    assert_eq!(timeout_err.code, RpcErrorCode::Timeout);
    slow_server.abort();
}
