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

async fn fetch_json(app: &axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, val)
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

#[tokio::test]
async fn registry_credentials_crud_masking_github_reuse_and_activate_rpc() {
    let dir = TempDir::new().unwrap();
    let db = DbPools::connect(&dir.path().join("rustops.db"))
        .await
        .unwrap();
    let agent = Arc::new(FakeAgentClient::new());
    let events = Arc::new(EventBus::new());
    let cipher = SecretsCipher::ephemeral();
    let runner = JobRunner::new(db.clone(), agent.clone(), (*events).clone())
        .with_cipher(cipher.clone())
        .with_staging_root(dir.path().join("staging"));

    let shutdown = CancellationToken::new();
    let handle = runner.clone().spawn(shutdown.clone());

    let state = Arc::new(AppState {
        db: db.clone(),
        agent: agent.clone(),
        jobs: runner.clone(),
        events: events.clone(),
        config: ServerConfig::default(),
        cipher: cipher.clone(),
        rate_limiter: Arc::new(LoginRateLimiter::new()),
    });
    let app = build_router(state);

    // 1. Create Global Default Docker Hub credential + Explicit GHCR credential + Custom registry
    let hub_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/registry-credentials",
            json!({
                "name": "Docker Hub Global",
                "registry": "https://index.docker.io/v1/",
                "username": "hubuser",
                "password_or_token": "dckr_pat_global_secret_111",
                "is_default": true
            }),
        ))
        .await
        .unwrap();
    assert_eq!(hub_resp.status(), StatusCode::CREATED);
    let hub_body = String::from_utf8(
        hub_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        !hub_body.contains("dckr_pat_global_secret_111"),
        "create response must never expose plaintext registry token"
    );
    let hub_json: serde_json::Value = serde_json::from_str(&hub_body).unwrap();
    assert_eq!(hub_json["registry_credential"]["registry"], "docker.io");
    assert_eq!(hub_json["registry_credential"]["is_default"], true);

    let ghcr_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/registry-credentials",
            json!({
                "name": "GHCR Org",
                "registry": "GHCR.IO",
                "username": "l8pygit",
                "password_or_token": "ghp_registry_secret_222",
                "is_default": false
            }),
        ))
        .await
        .unwrap();
    assert_eq!(ghcr_resp.status(), StatusCode::CREATED);
    let ghcr_json: serde_json::Value =
        serde_json::from_slice(&ghcr_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let ghcr_id = ghcr_json["registry_credential"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(ghcr_json["registry_credential"]["registry"], "ghcr.io");

    // Duplicate name rejected with 409; invalid registry rejected with 400
    let dup_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/registry-credentials",
            json!({
                "name": "GHCR Org",
                "registry": "ghcr.io",
                "username": "u",
                "password_or_token": "tok"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(dup_resp.status(), StatusCode::CONFLICT);

    let bad_reg_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/registry-credentials",
            json!({
                "name": "Bad Reg",
                "registry": "bad host!!",
                "username": "u",
                "password_or_token": "tok"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(bad_reg_resp.status(), StatusCode::BAD_REQUEST);

    // Rotate GHCR token via PATCH -> still never exposed in response or GET list
    let rot_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::PATCH,
            &format!("/api/v1/registry-credentials/{ghcr_id}"),
            json!({
                "password_or_token": "ghp_registry_rotated_333"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(rot_resp.status(), StatusCode::OK);
    let rot_body = String::from_utf8(
        rot_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(!rot_body.contains("ghp_registry_rotated_333"));

    // 2. Create project linked to GHCR Org registry credential
    let src_dir = dir.path().join("priv-app");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::write(
        src_dir.join("docker-compose.yml"),
        "services:\n  app:\n    image: ghcr.io/l8pygit/private-app:latest\n    ports:\n      - \"127.0.0.1:8080:8080\"\n",
    )
    .unwrap();

    let proj_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/projects",
            json!({
                "slug": "priv-app",
                "name": "Private App",
                "working_dir": src_dir.display().to_string(),
                "runtime": "compose",
                "port": 8080,
                "registry_credential_id": ghcr_id
            }),
        ))
        .await
        .unwrap();
    assert_eq!(proj_resp.status(), StatusCode::CREATED);

    // Trigger deploy -> ActivateRelease must receive rotated GHCR + global Docker Hub; StageRelease env_vars must NOT!
    agent.reset_calls();
    let d1 = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/projects/priv-app/deploy",
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(d1.status(), StatusCode::ACCEPTED);
    let d1_json: serde_json::Value =
        serde_json::from_slice(&d1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let d1_id = d1_json["deployment_id"].as_str().unwrap().to_owned();

    let mut d1_final = serde_json::Value::Null;
    for _ in 0..60 {
        let mut g = Request::builder()
            .method(Method::GET)
            .uri(format!("/api/v1/deployments/{d1_id}"))
            .body(Body::empty())
            .unwrap();
        g.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
        d1_final = serde_json::from_slice(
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
            d1_final["deployment"]["state"].as_str(),
            Some("succeeded" | "failed")
        ) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(d1_final["deployment"]["state"], "succeeded");
    let d1_log = d1_final["deployment"]["build_log"].as_str().unwrap_or("");
    assert!(!d1_log.contains("ghp_registry_rotated_333"));
    assert!(!d1_log.contains("dckr_pat_global_secret_111"));

    let staged_env = agent
        .calls()
        .into_iter()
        .find_map(|c| match c.operation {
            AgentOperation::StageRelease { env_vars, .. } => Some(env_vars),
            _ => None,
        })
        .unwrap();
    assert!(
        !staged_env
            .iter()
            .any(|(_, v)| v.contains("ghp_registry_rotated_333")
                || v.contains("dckr_pat_global_secret_111")),
        "registry tokens must NEVER be written into project .env"
    );

    let activated_auths = agent
        .calls()
        .into_iter()
        .find_map(|c| match c.operation {
            AgentOperation::ActivateRelease { registry_auths, .. } => Some(registry_auths),
            _ => None,
        })
        .unwrap();
    assert_eq!(activated_auths.len(), 2);
    assert!(activated_auths.iter().any(|a| {
        a.registry == "ghcr.io"
            && a.username == "l8pygit"
            && a.password_or_token == "ghp_registry_rotated_333"
    }));
    assert!(activated_auths.iter().any(|a| {
        a.registry == "docker.io"
            && a.username == "hubuser"
            && a.password_or_token == "dckr_pat_global_secret_111"
    }));

    // 3. Switch project to "Reuse project's GitHub Git Credential for ghcr.io" and clear explicit registry_credential_id
    let git_cred_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/credentials",
            json!({
                "name": "My GitHub PAT",
                "provider": "github",
                "username": "ghuser",
                "secret": "github_pat_reused_ghcr_444"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(git_cred_resp.status(), StatusCode::CREATED);
    let git_cred_json: serde_json::Value = serde_json::from_slice(
        &git_cred_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let git_cred_id = git_cred_json["credential"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let patch_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::PATCH,
            "/api/v1/projects/priv-app",
            json!({
                "credential_id": git_cred_id,
                "clear_registry_credential": true,
                "reuse_git_credential_for_ghcr": true
            }),
        ))
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);

    agent.reset_calls();
    let d2 = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/projects/priv-app/deploy",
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

    let auths_reused = agent
        .calls()
        .into_iter()
        .find_map(|c| match c.operation {
            AgentOperation::ActivateRelease { registry_auths, .. } => Some(registry_auths),
            _ => None,
        })
        .unwrap();
    assert!(auths_reused.iter().any(|a| {
        a.registry == "ghcr.io"
            && a.username == "ghuser"
            && a.password_or_token == "github_pat_reused_ghcr_444"
    }));

    // 4. Delete registry credential cleanly
    let del_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::DELETE,
            &format!("/api/v1/registry-credentials/{ghcr_id}"),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);

    shutdown.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn cancel_delete_and_clear_queued_deployments_stay_in_sync_with_jobs() {
    let dir = TempDir::new().unwrap();
    let app_src = dir.path().join("cancel-app");
    std::fs::create_dir_all(&app_src).unwrap();
    std::fs::write(app_src.join("index.html"), "<h1>hello</h1>\n").unwrap();

    let db = DbPools::connect(&dir.path().join("cancel-deploy.db"))
        .await
        .unwrap();
    let cipher = SecretsCipher::ephemeral();
    let agent = Arc::new(FakeAgentClient::new());
    let events = Arc::new(EventBus::new());
    // Intentionally do NOT spawn JobRunner yet so enqueued deploys remain in `queued` state.
    let jobs =
        JobRunner::new(db.clone(), agent.clone(), (*events).clone()).with_cipher(cipher.clone());

    let state = Arc::new(AppState {
        db: db.clone(),
        agent: agent.clone(),
        events,
        jobs: jobs.clone(),
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig::default(),
    });
    let app = build_router(state);

    for (slug, name) in [("alpha", "Alpha"), ("beta", "Beta")] {
        let resp = app
            .clone()
            .oneshot(cli_json_req(
                Method::POST,
                "/api/v1/projects",
                json!({
                    "slug": slug,
                    "name": name,
                    "working_dir": app_src.display().to_string(),
                }),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    async fn enqueue_dep(app: &axum::Router, slug: &str) -> (String, String) {
        let resp = app
            .clone()
            .oneshot(cli_json_req(
                Method::POST,
                &format!("/api/v1/projects/{slug}/deploy"),
                json!({}),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let body: serde_json::Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        (
            body["deployment_id"].as_str().unwrap().to_owned(),
            body["job_id"].as_str().unwrap().to_owned(),
        )
    }

    // 1. Cancel a queued deployment via /api/v1/deployments/{id}/cancel -> both deployment & job become cancelled.
    let (dep1, job1) = enqueue_dep(&app, "alpha").await;
    let cancel_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            &format!("/api/v1/deployments/{dep1}/cancel"),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(cancel_resp.status(), StatusCode::OK);
    let cancel_body: serde_json::Value =
        serde_json::from_slice(&cancel_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(cancel_body["deployment"]["state"], "cancelled");
    assert_eq!(cancel_body["cancelled_job_id"], job1);

    let (_, job1_view) = fetch_json(&app, &format!("/api/v1/jobs/{job1}")).await;
    assert_eq!(job1_view["job"]["state"], "cancelled");

    // Second cancel on terminal deployment returns 409 Conflict.
    let repeat_cancel = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            &format!("/api/v1/deployments/{dep1}/cancel"),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(repeat_cancel.status(), StatusCode::CONFLICT);

    // Deleting a cancelled deployment succeeds cleanly.
    let del_cancelled = app
        .clone()
        .oneshot(cli_json_req(
            Method::DELETE,
            &format!("/api/v1/deployments/{dep1}"),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(del_cancelled.status(), StatusCode::OK);
    let (status_after_del, _) = fetch_json(&app, &format!("/api/v1/deployments/{dep1}")).await;
    assert_eq!(status_after_del, StatusCode::NOT_FOUND);

    // 2. Cancelling from /api/v1/jobs/{id}/cancel ALSO syncs the linked deployment row to `cancelled`.
    let (dep2, job2) = enqueue_dep(&app, "alpha").await;
    let job_cancel_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            &format!("/api/v1/jobs/{job2}/cancel"),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(job_cancel_resp.status(), StatusCode::OK);
    let (_, dep2_view) = fetch_json(&app, &format!("/api/v1/deployments/{dep2}")).await;
    assert_eq!(dep2_view["deployment"]["state"], "cancelled");

    // 3. Deleting a queued deployment directly cancels its job AND removes the deployment row.
    let (dep3, job3) = enqueue_dep(&app, "alpha").await;
    let del_queued = app
        .clone()
        .oneshot(cli_json_req(
            Method::DELETE,
            &format!("/api/v1/deployments/{dep3}"),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(del_queued.status(), StatusCode::OK);
    let (_, job3_view) = fetch_json(&app, &format!("/api/v1/jobs/{job3}")).await;
    assert_eq!(job3_view["job"]["state"], "cancelled");

    // 4. Bulk clear-queued scoped to project `alpha` removes alpha's queued deploys without touching beta's.
    let (alpha_q1, alpha_j1) = enqueue_dep(&app, "alpha").await;
    let (alpha_q2, alpha_j2) = enqueue_dep(&app, "alpha").await;
    let (beta_q1, beta_j1) = enqueue_dep(&app, "beta").await;

    let clear_alpha = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/deployments/clear-queued",
            json!({ "project_id": "alpha" }),
        ))
        .await
        .unwrap();
    assert_eq!(clear_alpha.status(), StatusCode::OK);
    let clear_body: serde_json::Value =
        serde_json::from_slice(&clear_alpha.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(clear_body["cleared"], 2);

    let (st_aq1, _) = fetch_json(&app, &format!("/api/v1/deployments/{alpha_q1}")).await;
    let (st_aq2, _) = fetch_json(&app, &format!("/api/v1/deployments/{alpha_q2}")).await;
    assert_eq!(st_aq1, StatusCode::NOT_FOUND);
    assert_eq!(st_aq2, StatusCode::NOT_FOUND);
    let (_, aj1) = fetch_json(&app, &format!("/api/v1/jobs/{alpha_j1}")).await;
    let (_, aj2) = fetch_json(&app, &format!("/api/v1/jobs/{alpha_j2}")).await;
    assert_eq!(aj1["job"]["state"], "cancelled");
    assert_eq!(aj2["job"]["state"], "cancelled");

    // Beta's queued deploy is untouched and runs to succeeded once JobRunner starts.
    let (st_bq1, bq1_view) = fetch_json(&app, &format!("/api/v1/deployments/{beta_q1}")).await;
    assert_eq!(st_bq1, StatusCode::OK);
    assert_eq!(bq1_view["deployment"]["state"], "queued");

    let shutdown = CancellationToken::new();
    let handle = jobs.spawn(shutdown.clone());

    for _ in 0..60 {
        let (_, bj1) = fetch_json(&app, &format!("/api/v1/jobs/{beta_j1}")).await;
        if bj1["job"]["state"] == "succeeded" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let (_, bq1_done) = fetch_json(&app, &format!("/api/v1/deployments/{beta_q1}")).await;
    assert_eq!(bq1_done["deployment"]["state"], "succeeded");

    // Succeeded deployment cannot be deleted (preserves rollback history -> 409 Conflict).
    let del_succeeded = app
        .clone()
        .oneshot(cli_json_req(
            Method::DELETE,
            &format!("/api/v1/deployments/{beta_q1}"),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(del_succeeded.status(), StatusCode::CONFLICT);

    // None of the cancelled/deleted alpha deployments were activated on the agent.
    assert_eq!(agent.activated_releases().len(), 1);

    shutdown.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn credential_and_registry_reveal_requires_auth_disables_cache_and_audits_metadata_only() {
    let dir = TempDir::new().unwrap();
    let db = DbPools::connect(&dir.path().join("rustops.db"))
        .await
        .unwrap();
    let agent = Arc::new(FakeAgentClient::new());
    let events = Arc::new(EventBus::new());
    let cipher = SecretsCipher::ephemeral();
    let runner = JobRunner::new(db.clone(), agent.clone(), (*events).clone())
        .with_cipher(cipher.clone())
        .with_staging_root(dir.path().join("staging"));

    let state = Arc::new(AppState {
        db: db.clone(),
        agent,
        jobs: runner,
        events,
        config: ServerConfig::default(),
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::new()),
    });
    let app = build_router(state);

    let git_secret_v1 = "ghp_reveal_test_initial_111";
    let git_secret_v2 = "ghp_reveal_test_rotated_222";
    let reg_secret_v1 = "dckr_pat_reveal_initial_333";
    let reg_secret_v2 = "dckr_pat_reveal_rotated_444";

    // Create Git credential & Registry credential (responses stay masked)
    let cred_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/credentials",
            json!({
                "name": "Reveal GitHub",
                "provider": "github",
                "secret": git_secret_v1
            }),
        ))
        .await
        .unwrap();
    assert_eq!(cred_resp.status(), StatusCode::CREATED);
    let cred_body = String::from_utf8(
        cred_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(!cred_body.contains(git_secret_v1));
    let cred_json: serde_json::Value = serde_json::from_str(&cred_body).unwrap();
    let cred_id = cred_json["credential"]["id"].as_str().unwrap().to_owned();

    let reg_resp = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            "/api/v1/registry-credentials",
            json!({
                "name": "Reveal Docker Hub",
                "registry": "docker.io",
                "username": "revealuser",
                "password_or_token": reg_secret_v1
            }),
        ))
        .await
        .unwrap();
    assert_eq!(reg_resp.status(), StatusCode::CREATED);
    let reg_body = String::from_utf8(
        reg_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(!reg_body.contains(reg_secret_v1));
    let reg_json: serde_json::Value = serde_json::from_str(&reg_body).unwrap();
    let reg_id = reg_json["registry_credential"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Unauthenticated reveal requests -> 401
    for path in [
        format!("/api/v1/credentials/{cred_id}/reveal"),
        format!("/api/v1/registry-credentials/{reg_id}/reveal"),
    ] {
        let req = Request::builder()
            .method(Method::POST)
            .uri(&path)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "path={path}");
    }

    // Unknown IDs -> 404
    for path in [
        "/api/v1/credentials/nonexistent-id/reveal",
        "/api/v1/registry-credentials/nonexistent-id/reveal",
    ] {
        let resp = app
            .clone()
            .oneshot(cli_json_req(Method::POST, path, json!({})))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "path={path}");
    }

    // Authenticated reveal returns no-store + exact initial secrets
    let git_rev1 = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            &format!("/api/v1/credentials/{cred_id}/reveal"),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(git_rev1.status(), StatusCode::OK);
    assert_eq!(
        git_rev1
            .headers()
            .get(axum::http::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let git_rev1_json: serde_json::Value =
        serde_json::from_slice(&git_rev1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(git_rev1_json["id"], cred_id);
    assert_eq!(git_rev1_json["secret"], git_secret_v1);

    let reg_rev1 = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            &format!("/api/v1/registry-credentials/{reg_id}/reveal"),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(reg_rev1.status(), StatusCode::OK);
    assert_eq!(
        reg_rev1
            .headers()
            .get(axum::http::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let reg_rev1_json: serde_json::Value =
        serde_json::from_slice(&reg_rev1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(reg_rev1_json["id"], reg_id);
    assert_eq!(reg_rev1_json["password_or_token"], reg_secret_v1);

    // Rotate both -> reveal returns rotated secrets; GET lists remain masked
    let rot_git = app
        .clone()
        .oneshot(cli_json_req(
            Method::PATCH,
            &format!("/api/v1/credentials/{cred_id}"),
            json!({ "secret": git_secret_v2 }),
        ))
        .await
        .unwrap();
    assert_eq!(rot_git.status(), StatusCode::OK);

    let rot_reg = app
        .clone()
        .oneshot(cli_json_req(
            Method::PATCH,
            &format!("/api/v1/registry-credentials/{reg_id}"),
            json!({ "password_or_token": reg_secret_v2 }),
        ))
        .await
        .unwrap();
    assert_eq!(rot_reg.status(), StatusCode::OK);

    let (st_list_g, list_g) = fetch_json(&app, "/api/v1/credentials").await;
    assert_eq!(st_list_g, StatusCode::OK);
    assert!(!list_g.to_string().contains(git_secret_v2));

    let (st_list_r, list_r) = fetch_json(&app, "/api/v1/registry-credentials").await;
    assert_eq!(st_list_r, StatusCode::OK);
    assert!(!list_r.to_string().contains(reg_secret_v2));

    let git_rev2 = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            &format!("/api/v1/credentials/{cred_id}/reveal"),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(git_rev2.status(), StatusCode::OK);
    let git_rev2_json: serde_json::Value =
        serde_json::from_slice(&git_rev2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(git_rev2_json["secret"], git_secret_v2);

    let reg_rev2 = app
        .clone()
        .oneshot(cli_json_req(
            Method::POST,
            &format!("/api/v1/registry-credentials/{reg_id}/reveal"),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(reg_rev2.status(), StatusCode::OK);
    let reg_rev2_json: serde_json::Value =
        serde_json::from_slice(&reg_rev2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(reg_rev2_json["password_or_token"], reg_secret_v2);

    // Audit records exist for both reveal actions and contain NO plaintext secrets
    let (st_audit, audit_json) = fetch_json(&app, "/api/v1/audit").await;
    assert_eq!(st_audit, StatusCode::OK);
    let audit_str = audit_json.to_string();
    for secret in [git_secret_v1, git_secret_v2, reg_secret_v1, reg_secret_v2] {
        assert!(
            !audit_str.contains(secret),
            "plaintext secret leaked into audit log"
        );
    }
    let actions: Vec<&str> = audit_json["entries"]
        .as_array()
        .expect("audit entries array")
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert!(
        actions.contains(&"credential.reveal"),
        "missing credential.reveal in {actions:?}"
    );
    assert!(
        actions.contains(&"registry_credential.reveal"),
        "missing registry_credential.reveal in {actions:?}"
    );
}
