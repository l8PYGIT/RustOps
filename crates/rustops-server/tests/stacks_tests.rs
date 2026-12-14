use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustops_protocol::{AgentOperation, ServiceActionKind};
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, PeerInfo};
use rustops_server::config::ServerConfig;
use rustops_server::crypto::SecretsCipher;
use rustops_server::db::DbPools;
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

async fn create_git_repo(dir: &Path, html: &str) -> String {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("index.html"), html).unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.name", "RustOps Test"],
        vec!["config", "user.email", "test@rustops.local"],
        vec!["add", "."],
        vec!["commit", "-m", "initial commit"],
    ] {
        let out = Command::new("git")
            .args(&args)
            .current_dir(dir)
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    format!("file://{}", dir.display())
}

async fn cli_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let payload = if let Some(v) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let mut req = builder.body(payload).unwrap();
    req.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, val)
}

async fn wait_job_finished(app: &axum::Router, job_id: &str) -> Value {
    for _ in 0..80 {
        let (st, body) = cli_json(app, Method::GET, &format!("/api/v1/jobs/{job_id}"), None).await;
        assert_eq!(st, StatusCode::OK);
        let state = body["job"]["state"].as_str().unwrap_or("");
        if matches!(state, "succeeded" | "failed" | "cancelled") {
            return body["job"].clone();
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    panic!("job {job_id} did not finish in time");
}

#[tokio::test]
async fn app_stacks_full_lifecycle_dual_network_refs_smart_skip_drift_and_reverse_stop() {
    let tmp = TempDir::new().unwrap();
    let db = DbPools::connect(&tmp.path().join("rustops.db"))
        .await
        .unwrap();
    let cipher = SecretsCipher::ephemeral();
    let agent = Arc::new(FakeAgentClient::new());
    let events = Arc::new(EventBus::new());
    let staging_root = tmp.path().join("staging");
    let jobs = JobRunner::new(db.clone(), agent.clone(), (*events).clone())
        .with_cipher(cipher.clone())
        .with_staging_root(staging_root.clone());

    let shutdown = CancellationToken::new();
    let handle = jobs.clone().spawn(shutdown.clone());

    let state = Arc::new(AppState {
        db: db.clone(),
        agent: agent.clone(),
        jobs: jobs.clone(),
        events: events.clone(),
        config: ServerConfig::default(),
        cipher: cipher.clone(),
        rate_limiter: Arc::new(LoginRateLimiter::new()),
    });
    let app = build_router(state);

    let api_repo = create_git_repo(&tmp.path().join("api-repo"), "<h1>API</h1>").await;
    let bot_repo = create_git_repo(&tmp.path().join("bot-repo"), "<h1>Bot</h1>").await;

    // 1. Create two separate Git projects: shop-api (managed shared PG) & shop-bot (no PG)
    let (st, api_proj) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "shop-api",
            "name": "Shop API",
            "repository_url": api_repo,
            "branch": "main",
            "runtime": "static",
            "port": 8080,
            "db_mode": "shared_postgres",
            "shared_network": false,
            "network_alias": "api"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "api proj: {api_proj}");
    let api_id = api_proj["project"]["id"].as_str().unwrap().to_owned();

    // Manually store a DATABASE_URL on shop-api simulating provisioned Postgres (or let deploy provision it)
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/shop-api/secrets",
        Some(json!({
            "key": "DATABASE_URL",
            "value": "postgresql://shop_user:secret_pg_pw@rustops-postgres:5432/shop_db"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, bot_proj) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "shop-bot",
            "name": "Shop Bot",
            "repository_url": bot_repo,
            "branch": "main",
            "runtime": "static",
            "port": 3000,
            "db_mode": "none",
            "shared_network": false,
            "network_alias": "bot"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "bot proj: {bot_proj}");
    let bot_id = bot_proj["project"]["id"].as_str().unwrap().to_owned();

    // 2. Create isolated Stack `shop-prod` with ordered members (#1 shop-api, #2 shop-bot)
    let (st, stack_res) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks",
        Some(json!({
            "slug": "shop-prod",
            "name": "Shop Production",
            "description": "Core API + Telegram Bot",
            "network_mode": "isolated",
            "members": [
                { "project_id": api_id, "deploy_order": 1 },
                { "project_id": bot_id, "deploy_order": 2 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "stack create: {stack_res}");
    assert_eq!(
        stack_res["stack"]["network_name"],
        "rustops-stack-shop-prod"
    );

    // 3. Configure Stack Shared Env + Cross-Project Reference Vars on shop-bot
    let (st, sec_res) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks/shop-prod/secrets/bulk",
        Some(json!({
            "dotenv": "JWT_SECRET=stack-jwt-123\nLOG_LEVEL=info",
            "replace_all": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "stack secrets: {sec_res}");
    assert_eq!(sec_res["imported"], 2);

    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/shop-bot/secrets/bulk",
        Some(json!({
            "dotenv": "API_URL=${{api.INTERNAL_URL}}\nDATABASE_URL=${{api.DATABASE_URL}}\nLOG_LEVEL=debug",
            "replace_all": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 4. Verify env-references endpoint detects chips, inherited keys, override, and topology edge
    let (st, refs) = cli_json(
        &app,
        Method::GET,
        "/api/v1/projects/shop-bot/env-references",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "env refs: {refs}");
    assert_eq!(refs["stack_slug"], "shop-prod");
    assert_eq!(refs["inherited_keys"], json!(["JWT_SECRET"]));
    assert_eq!(refs["overridden_keys"], json!(["LOG_LEVEL"]));
    assert_eq!(refs["edges"].as_array().unwrap().len(), 1);
    assert_eq!(refs["edges"][0]["to_alias"], "api");
    assert!(
        refs["chips"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["expression"] == "${{api.INTERNAL_URL}}")
    );

    // 5. Trigger Smart Stack Deploy (first run deploys both #1 api -> #2 bot)
    let (st, dep_trig) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks/shop-prod/deploy",
        Some(json!({ "mode": "smart" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "trigger stack deploy: {dep_trig}");
    let job_id = dep_trig["job_id"].as_str().unwrap();
    let finished = wait_job_finished(&app, job_id).await;
    assert_eq!(
        finished["state"], "succeeded",
        "stack deploy job: {finished}"
    );
    assert_eq!(finished["result_json"]["deployed"], 2);
    assert_eq!(finished["result_json"]["skipped"], 0);

    // Inspect recorded StageRelease calls: verify order, dual network isolation, and resolved refs!
    let calls = agent.calls();
    let staged: Vec<_> = calls
        .iter()
        .filter_map(|c| match &c.operation {
            AgentOperation::StageRelease {
                project_slug,
                env_vars,
                shared_network,
                shared_network_expose_alias,
                stack_network,
                stack_alias,
                ..
            } => Some((
                project_slug.clone(),
                env_vars.clone(),
                *shared_network,
                *shared_network_expose_alias,
                stack_network.clone(),
                stack_alias.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(staged.len(), 2);
    assert_eq!(staged[0].0, "shop-api");
    assert!(staged[0].2); // DB leg on rustops-shared
    assert!(!staged[0].3); // Least-privilege: NO global alias leaked on rustops-shared!
    assert_eq!(staged[0].4.as_deref(), Some("rustops-stack-shop-prod"));
    assert_eq!(staged[0].5.as_deref(), Some("api"));

    assert_eq!(staged[1].0, "shop-bot");
    assert!(!staged[1].2); // Bot has no DB, never touches rustops-shared!
    assert_eq!(staged[1].4.as_deref(), Some("rustops-stack-shop-prod"));
    assert_eq!(staged[1].5.as_deref(), Some("bot"));
    let api_env: std::collections::HashMap<_, _> = staged[0].1.iter().cloned().collect();
    let bot_env: std::collections::HashMap<_, _> = staged[1].1.iter().cloned().collect();
    assert_eq!(
        bot_env.get("API_URL").map(String::as_str),
        Some("http://api:8080")
    );
    let api_db_url = api_env
        .get("DATABASE_URL")
        .expect("shop-api must receive auto-provisioned managed DATABASE_URL");
    assert!(
        api_db_url.starts_with("postgres://app_shop_api_"),
        "unexpected provisioned DATABASE_URL: {api_db_url}"
    );
    assert_eq!(
        bot_env.get("DATABASE_URL"),
        Some(api_db_url),
        "shop-bot must inherit the exact DATABASE_URL auto-provisioned for #1 shop-api in the same Stack Deploy"
    );
    assert_eq!(
        bot_env.get("JWT_SECRET").map(String::as_str),
        Some("stack-jwt-123")
    );
    assert_eq!(bot_env.get("LOG_LEVEL").map(String::as_str), Some("debug"));

    // 6. Trigger Smart Stack Deploy a SECOND time with no changes -> BOTH skipped!
    let (st, dep_trig_2) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks/shop-prod/deploy",
        Some(json!({ "mode": "smart" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let finished_2 = wait_job_finished(&app, dep_trig_2["job_id"].as_str().unwrap()).await;
    assert_eq!(finished_2["state"], "succeeded");
    assert_eq!(finished_2["result_json"]["deployed"], 0);
    assert_eq!(finished_2["result_json"]["skipped"], 2);

    // 7. Edit Stack Shared Secret -> verify stale_env drift detection flips to true on both members
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks/shop-prod/secrets/bulk",
        Some(json!({
            "dotenv": "JWT_SECRET=rotated-jwt-456\nLOG_LEVEL=info",
            "replace_all": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, stack_detail) = cli_json(&app, Method::GET, "/api/v1/stacks/shop-prod", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stack_detail["members"][0]["stale_env"], true);
    assert_eq!(stack_detail["members"][1]["stale_env"], true);

    // 8. Stop Stack -> verify REVERSE order (#2 shop-bot stopped BEFORE #1 shop-api!)
    let before_stop = agent.calls().len();
    let (st, stop_res) = cli_json(&app, Method::POST, "/api/v1/stacks/shop-prod/stop", None).await;
    assert_eq!(st, StatusCode::OK, "stop stack: {stop_res}");
    assert_eq!(stop_res["succeeded"], 2);
    let stop_calls: Vec<_> = agent.calls()[before_stop..]
        .iter()
        .filter_map(|c| match &c.operation {
            AgentOperation::ProjectLifecycle {
                project_slug,
                action,
                ..
            } => Some((project_slug.clone(), *action)),
            _ => None,
        })
        .collect();
    assert_eq!(
        stop_calls,
        vec![
            ("shop-bot".to_owned(), ServiceActionKind::Stop),
            ("shop-api".to_owned(), ServiceActionKind::Stop),
        ]
    );

    // 9. Independent single-project restart works cleanly
    let (st, restart_res) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/shop-api/restart",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "restart single project: {restart_res}");
    assert_eq!(restart_res["status"], "running");

    // 10. Delete Stack -> detaches projects (NOT deleted) and cleans up isolated stack network
    let (st, del_res) = cli_json(&app, Method::DELETE, "/api/v1/stacks/shop-prod", None).await;
    assert_eq!(st, StatusCode::OK, "delete stack: {del_res}");
    let (st, api_after) = cli_json(&app, Method::GET, "/api/v1/projects/shop-api", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(api_after["project"]["stack_id"].is_null());

    shutdown.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn stack_deploy_fails_fast_and_aborts_downstream_when_upstream_fails() {
    let tmp = TempDir::new().unwrap();
    let db = DbPools::connect(&tmp.path().join("rustops.db"))
        .await
        .unwrap();
    let cipher = SecretsCipher::ephemeral();
    let agent = Arc::new(FakeAgentClient::new());
    agent.set_healthcheck_healthy(false); // Force #1 api healthcheck failure
    let events = Arc::new(EventBus::new());
    let jobs = JobRunner::new(db.clone(), agent.clone(), (*events).clone())
        .with_cipher(cipher.clone())
        .with_staging_root(tmp.path().join("staging"));

    let shutdown = CancellationToken::new();
    let handle = jobs.clone().spawn(shutdown.clone());

    let state = Arc::new(AppState {
        db: db.clone(),
        agent: agent.clone(),
        jobs: jobs.clone(),
        events: events.clone(),
        config: ServerConfig::default(),
        cipher: cipher.clone(),
        rate_limiter: Arc::new(LoginRateLimiter::new()),
    });
    let app = build_router(state);

    let api_repo = create_git_repo(&tmp.path().join("api-repo"), "<h1>API</h1>").await;
    let bot_repo = create_git_repo(&tmp.path().join("bot-repo"), "<h1>Bot</h1>").await;

    let (_, p1) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "core-api",
            "name": "Core API",
            "repository_url": api_repo,
            "branch": "main",
            "runtime": "static",
            "port": 8081,
            "network_alias": "api"
        })),
    )
    .await;
    let (_, p2) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "edge-bot",
            "name": "Edge Bot",
            "repository_url": bot_repo,
            "branch": "main",
            "runtime": "static",
            "port": 3001,
            "network_alias": "bot"
        })),
    )
    .await;

    // Duplicate alias check inside same stack (should 409)
    let (st_dup_proj, p_dup) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "dup-api",
            "name": "Dup API",
            "working_dir": tmp.path().join("api-repo").display().to_string(),
            "network_alias": "api"
        })),
    )
    .await;
    assert_eq!(st_dup_proj, StatusCode::CREATED, "dup proj: {p_dup}");
    let (st_dup, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks",
        Some(json!({
            "slug": "bad-stack",
            "name": "Bad Stack",
            "members": [
                { "project_id": p1["project"]["id"], "deploy_order": 1 },
                { "project_id": p_dup["project"]["id"], "deploy_order": 2 }
            ]
        })),
    )
    .await;
    assert_eq!(st_dup, StatusCode::CONFLICT);

    // Valid stack
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks",
        Some(json!({
            "slug": "failfast-stack",
            "name": "Failfast Stack",
            "members": [
                { "project_id": p1["project"]["id"], "deploy_order": 1 },
                { "project_id": p2["project"]["id"], "deploy_order": 2 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, trig) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks/failfast-stack/deploy",
        Some(json!({ "mode": "force" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let finished = wait_job_finished(&app, trig["job_id"].as_str().unwrap()).await;
    assert_eq!(finished["state"], "failed");
    assert_eq!(finished["result_json"]["steps"][0]["status"], "failed");
    assert_eq!(finished["result_json"]["steps"][1]["status"], "aborted");

    // Verify edge-bot was NEVER staged!
    let bot_staged = agent.calls().iter().any(|c| {
        matches!(
            &c.operation,
            AgentOperation::StageRelease { project_slug, .. } if project_slug == "edge-bot"
        )
    });
    assert!(
        !bot_staged,
        "downstream member must not deploy after upstream fails"
    );

    shutdown.cancel();
    let _ = handle.await;
}
