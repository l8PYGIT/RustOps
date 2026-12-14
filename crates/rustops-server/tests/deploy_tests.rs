use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustops_protocol::AgentOperation;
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

    // 5. Second deploy fails healthcheck -> MUST capture redacted container crash logs BEFORE rollback!
    agent.set_healthcheck_healthy(false);
    agent.set_project_logs(
        "ostavpn",
        "app-1 | Error: DB init failed using token top_secret_val_42\napp-1 | thread 'main' panicked at src/main.rs:14",
    );
    agent.reset_calls();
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
    let build_log = g2_json["deployment"]["build_log"].as_str().unwrap_or("");
    assert!(
        build_log.contains("[container-logs] last 40 lines from rustops-ostavpn:"),
        "expected container crash logs header in build_log, got:\n{build_log}"
    );
    assert!(
        build_log.contains("thread 'main' panicked at src/main.rs:14"),
        "expected crash traceback in build_log, got:\n{build_log}"
    );
    assert!(
        !build_log.contains("top_secret_val_42"),
        "project secret value must be redacted from captured container logs:\n{build_log}"
    );
    assert!(
        build_log.contains("[REDACTED]"),
        "expected [REDACTED] marker for secret in container logs:\n{build_log}"
    );

    // Verify FetchProjectLogs occurred strictly BEFORE rollback ActivateRelease
    let calls = agent.calls();
    let fetch_idx = calls
        .iter()
        .position(|c| matches!(c.operation, AgentOperation::FetchProjectLogs { .. }))
        .expect("FetchProjectLogs must be called on failed healthcheck");
    let rollback_idx = calls
        .iter()
        .rposition(|c| {
            matches!(
                &c.operation,
                AgentOperation::ActivateRelease { release_id, .. } if release_id == &first_release_id
            )
        })
        .expect("rollback ActivateRelease must be called");
    assert!(
        fetch_idx < rollback_idx,
        "FetchProjectLogs ({fetch_idx}) must run BEFORE rollback ActivateRelease ({rollback_idx})"
    );

    let activated = agent.activated_releases();
    assert_eq!(
        activated.last().map(String::as_str),
        Some(first_release_id.as_str()),
        "agent must re-activate previous release on healthcheck failure"
    );

    shutdown.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn sqlite_url_formats_persist_and_inject_expected_env_values() {
    let dir = TempDir::new().unwrap();
    let db = DbPools::connect(&dir.path().join("sqlite-fmt.db"))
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

    // 1. Test all 4 explicit formats via Database Wizard API -> persisted on project & injected on deploy
    for (slug, fmt, expected_val) in [
        ("sq-file", "file", "file:/data/app.db"),
        ("sq-sqlx", "sqlite", "sqlite:///data/app.db"),
        ("sq-alch", "sqlalchemy", "sqlite:////data/app.db"),
        ("sq-raw", "raw", "/data/app.db"),
    ] {
        let src = dir.path().join(slug);
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("index.html"), "ok").unwrap();

        let create = app
            .clone()
            .oneshot(cli_json_req(
                Method::POST,
                "/api/v1/projects",
                json!({
                    "slug": slug,
                    "name": slug,
                    "working_dir": src.display().to_string(),
                }),
            ))
            .await
            .unwrap();
        assert_eq!(create.status(), StatusCode::CREATED);

        let wiz = app
            .clone()
            .oneshot(cli_json_req(
                Method::POST,
                &format!("/api/v1/projects/{slug}/database/apply"),
                json!({
                    "db_mode": "sqlite",
                    "db_env_key": "DATABASE_URL",
                    "sqlite_path": "/data/app.db",
                    "sqlite_format": fmt,
                }),
            ))
            .await
            .unwrap();
        assert_eq!(wiz.status(), StatusCode::OK);
        let wiz_json: serde_json::Value =
            serde_json::from_slice(&wiz.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(wiz_json["project"]["sqlite_format"], fmt);
        assert_eq!(wiz_json["provisioned"]["format"], fmt);
        assert_eq!(wiz_json["provisioned"]["value"], expected_val);

        agent.reset_calls();
        let dep = app
            .clone()
            .oneshot(cli_json_req(
                Method::POST,
                &format!("/api/v1/projects/{slug}/deploy"),
                json!({}),
            ))
            .await
            .unwrap();
        assert_eq!(dep.status(), StatusCode::ACCEPTED);
        let dep_json: serde_json::Value =
            serde_json::from_slice(&dep.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let dep_id = dep_json["deployment_id"].as_str().unwrap().to_owned();
        for _ in 0..60 {
            let mut g = Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/deployments/{dep_id}"))
                .body(Body::empty())
                .unwrap();
            g.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
            let gj: serde_json::Value = serde_json::from_slice(
                &app.clone()
                    .oneshot(g)
                    .await
                    .unwrap()
                    .into_body()
                    .collect()
                    .await
                    .unwrap()
                    .to_bytes(),
            )
            .unwrap();
            if matches!(
                gj["deployment"]["state"].as_str(),
                Some("succeeded" | "failed")
            ) {
                assert_eq!(gj["deployment"]["state"], "succeeded");
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }

        let staged_env = agent
            .calls()
            .into_iter()
            .find_map(|c| match c.operation {
                AgentOperation::StageRelease {
                    env_vars,
                    sqlite_volume,
                    ..
                } => Some((env_vars, sqlite_volume)),
                _ => None,
            })
            .expect("StageRelease must be called");
        assert!(
            staged_env
                .0
                .iter()
                .any(|(k, v)| k == "DATABASE_URL" && v == expected_val),
            "expected DATABASE_URL={expected_val} for format={fmt}, got {:?}",
            staged_env.0
        );
        assert_eq!(
            staged_env.1.as_ref().map(|(_, m)| m.as_str()),
            Some("/data"),
            "persistent SQLite volume must mount /data for format={fmt}"
        );
    }

    // 2. Test rustops.toml [services.sqlite].format = "sqlite" + backward-compatible default (no format)
    let toml_src = dir.path().join("rust-sqlx-app");
    std::fs::create_dir_all(&toml_src).unwrap();
    std::fs::write(
        toml_src.join("rustops.toml"),
        r#"
schema_version = 1
[project]
name = "rust-sqlx-app"
[services.sqlite]
enabled = true
env = "DATABASE_URL"
path = "/data/app.db"
"#,
    )
    .unwrap();
    let create = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/projects",
            json!({
                "slug": "rust-sqlx-app",
                "name": "Rust SQLx App",
                "working_dir": toml_src.display().to_string(),
            }),
        ))
        .await
        .unwrap();
    assert_eq!(create.status(), StatusCode::CREATED);

    // First deploy (no format -> backward-compatible file:/data/app.db)
    agent.reset_calls();
    let d1 = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/projects/rust-sqlx-app/deploy",
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(d1.status(), StatusCode::ACCEPTED);
    let d1_json: serde_json::Value =
        serde_json::from_slice(&d1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let d1_id = d1_json["deployment_id"].as_str().unwrap().to_owned();
    for _ in 0..60 {
        let mut g = Request::builder()
            .method(Method::GET)
            .uri(format!("/api/v1/deployments/{d1_id}"))
            .body(Body::empty())
            .unwrap();
        g.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
        let gj: serde_json::Value = serde_json::from_slice(
            &app.clone()
                .oneshot(g)
                .await
                .unwrap()
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes(),
        )
        .unwrap();
        if matches!(
            gj["deployment"]["state"].as_str(),
            Some("succeeded" | "failed")
        ) {
            assert_eq!(gj["deployment"]["state"], "succeeded");
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let env1 = agent
        .calls()
        .into_iter()
        .find_map(|c| match c.operation {
            AgentOperation::StageRelease { env_vars, .. } => Some(env_vars),
            _ => None,
        })
        .unwrap();
    assert!(
        env1.iter()
            .any(|(k, v)| k == "DATABASE_URL" && v == "file:/data/app.db"),
        "omitting format with *_URL must default to file:/data/app.db, got {env1:?}"
    );

    // Second deploy: add format = "sqlite" to rustops.toml -> must re-format existing file:/data/app.db to sqlite:///data/app.db!
    std::fs::write(
        toml_src.join("rustops.toml"),
        r#"
schema_version = 1
[project]
name = "rust-sqlx-app"
[services.sqlite]
enabled = true
env = "DATABASE_URL"
path = "/data/app.db"
format = "sqlite"
"#,
    )
    .unwrap();
    agent.reset_calls();
    let d2 = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/projects/rust-sqlx-app/deploy",
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(d2.status(), StatusCode::ACCEPTED);
    let d2_json: serde_json::Value =
        serde_json::from_slice(&d2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let d2_id = d2_json["deployment_id"].as_str().unwrap().to_owned();
    for _ in 0..60 {
        let mut g = Request::builder()
            .method(Method::GET)
            .uri(format!("/api/v1/deployments/{d2_id}"))
            .body(Body::empty())
            .unwrap();
        g.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
        let gj: serde_json::Value = serde_json::from_slice(
            &app.clone()
                .oneshot(g)
                .await
                .unwrap()
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes(),
        )
        .unwrap();
        if matches!(
            gj["deployment"]["state"].as_str(),
            Some("succeeded" | "failed")
        ) {
            assert_eq!(gj["deployment"]["state"], "succeeded");
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let env2 = agent
        .calls()
        .into_iter()
        .find_map(|c| match c.operation {
            AgentOperation::StageRelease { env_vars, .. } => Some(env_vars),
            _ => None,
        })
        .unwrap();
    assert!(
        env2.iter()
            .any(|(k, v)| k == "DATABASE_URL" && v == "sqlite:///data/app.db"),
        "adding format = \"sqlite\" to rustops.toml must inject sqlite:///data/app.db, got {env2:?}"
    );

    shutdown.cancel();
    let _ = handle.await;
}
