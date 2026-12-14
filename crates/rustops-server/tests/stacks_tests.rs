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

async fn create_git_repo_with_files(dir: &Path, files: &[(&str, &str)]) -> String {
    fs::create_dir_all(dir).unwrap();
    for (rel, content) in files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }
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

#[tokio::test]
async fn isolated_stack_manifest_postgres_keeps_shared_network_aliasless_syncs_port_alias_and_preserves_http_healthcheck()
 {
    let tmp = TempDir::new().unwrap();
    let db = DbPools::connect(&tmp.path().join("rustops.db"))
        .await
        .unwrap();
    let cipher = SecretsCipher::ephemeral();
    let agent = Arc::new(FakeAgentClient::new());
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

    let drive_repo = create_git_repo_with_files(
        &tmp.path().join("drive-repo"),
        &[
            (
                "compose.yml",
                "services:\n  app:\n    image: nginx:alpine\n    ports:\n      - \"127.0.0.1:8052:8052\"\n",
            ),
            (
                "rustops.toml",
                r#"schema_version = 1

[project]
name = "loopy-drive"
runtime = "compose"

[network]
port = 8052
subdomain = "drive"
alias = "drive"

[compose]
file = "compose.yml"
service = "app"

[services.postgres]
enabled = true
mode = "shared"
env = "LOOPY_DRIVE_DATABASE_URL"

[env]
required = ["LOOPY_DRIVE_DATABASE_URL"]

[healthcheck]
type = "http"
path = "/healthz"
timeout_secs = 10
"#,
            ),
        ],
    )
    .await;

    let self_repo = create_git_repo_with_files(
        &tmp.path().join("self-repo"),
        &[
            (
                "docker-compose.yml",
                "services:\n  selfl8-server:\n    image: nginx:alpine\n    ports:\n      - \"127.0.0.1:8080:8080\"\n",
            ),
            (
                "rustops.toml",
                r#"schema_version = 1

[project]
name = "selfl8-server"
runtime = "compose"

[network]
port = 8080
subdomain = "self"
alias = "selfl8"

[compose]
file = "docker-compose.yml"
service = "selfl8-server"

[services.postgres]
enabled = true
mode = "shared"

[env]
required = ["DATABASE_URL", "DRIVE_URL"]

[healthcheck]
type = "http"
path = "/healthz"
timeout_secs = 25
"#,
            ),
        ],
    )
    .await;

    // Create both projects leaving port, network_alias, and healthcheck_path unset (relying on rustops.toml).
    let (st, drive_proj) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "loopy-drive",
            "name": "Loopy Drive",
            "repository_url": drive_repo,
            "branch": "main",
            "runtime": "auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "drive proj: {drive_proj}");
    let drive_id = drive_proj["project"]["id"].as_str().unwrap().to_owned();

    let (st, self_proj) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "selfl8-server",
            "name": "SelfL8 Server",
            "repository_url": self_repo,
            "branch": "main",
            "runtime": "auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "self proj: {self_proj}");
    let self_id = self_proj["project"]["id"].as_str().unwrap().to_owned();

    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks",
        Some(json!({
            "slug": "selfl8-stack",
            "name": "SelfL8 Stack",
            "network_mode": "isolated",
            "members": [
                { "project_id": drive_id, "deploy_order": 10 },
                { "project_id": self_id, "deploy_order": 20 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Downstream member references upstream alias & port declared ONLY in upstream rustops.toml!
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/selfl8-server/secrets/bulk",
        Some(json!({
            "dotenv": "DRIVE_URL=${{drive.INTERNAL_URL}}",
            "replace_all": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 1st stack deploy (smart): #10 loopy-drive syncs port=8052 & alias=drive, then #20 resolves ${{drive.INTERNAL_URL}}!
    let (st, trig) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks/selfl8-stack/deploy",
        Some(json!({ "mode": "smart" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let finished = wait_job_finished(&app, trig["job_id"].as_str().unwrap()).await;
    assert_eq!(
        finished["state"], "succeeded",
        "stack deploy should succeed with manifest-synced alias & port: {finished}"
    );

    let calls = agent.calls();
    let staged: Vec<_> = calls
        .iter()
        .filter_map(|c| match &c.operation {
            AgentOperation::StageRelease {
                project_slug,
                env_vars,
                shared_network,
                network_alias,
                shared_network_expose_alias,
                stack_network,
                stack_alias,
                ..
            } => Some((
                project_slug.clone(),
                env_vars.clone(),
                *shared_network,
                network_alias.clone(),
                *shared_network_expose_alias,
                stack_network.clone(),
                stack_alias.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(staged.len(), 2);

    // Bug 1: Both use [services.postgres] in rustops.toml WITHOUT shared_network=true -> DB-only aliasless leg!
    for (slug, _, shared_net, global_alias, expose_alias, stack_net, _) in &staged {
        assert!(
            *shared_net,
            "{slug} must attach to rustops-shared for managed Postgres"
        );
        assert!(
            !*expose_alias,
            "{slug} must NOT leak a global alias onto rustops-shared when network.shared_network is false"
        );
        assert_eq!(
            global_alias.as_deref(),
            None,
            "{slug} must pass network_alias = None for DB-only shared leg"
        );
        assert_eq!(stack_net.as_deref(), Some("rustops-stack-selfl8-stack"));
    }
    assert_eq!(staged[0].6.as_deref(), Some("drive"));
    assert_eq!(staged[1].6.as_deref(), Some("selfl8"));

    // Bug 2: Manifest port & alias synced back to projects DB & resolved for downstream peer!
    let self_env: std::collections::HashMap<_, _> = staged[1].1.iter().cloned().collect();
    assert_eq!(
        self_env.get("DRIVE_URL").map(String::as_str),
        Some("http://drive:8052")
    );
    assert_eq!(
        self_env.get("RUSTOPS_SERVICE_ALIAS").map(String::as_str),
        Some("selfl8")
    );

    let (st, drive_after) = cli_json(&app, Method::GET, "/api/v1/projects/loopy-drive", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(drive_after["project"]["port"], 8052);
    assert_eq!(drive_after["project"]["network_alias"], "drive");

    // Verify smart deploy #2 skips both members (no false env_fingerprint drift after alias sync!)
    let (st, trig_smart2) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks/selfl8-stack/deploy",
        Some(json!({ "mode": "smart" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let finished_smart2 = wait_job_finished(&app, trig_smart2["job_id"].as_str().unwrap()).await;
    assert_eq!(finished_smart2["state"], "succeeded");
    assert_eq!(
        finished_smart2["result_json"]["skipped"], 2,
        "synced alias must not cause false env_fingerprint drift: {finished_smart2}"
    );

    // Bug 3a: Force redeploy AFTER port=8052/8080 is in SQLite must STILL run HTTP /healthz from rustops.toml (NOT TCP)!
    agent.reset_calls();
    let (st, trig_force) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks/selfl8-stack/deploy",
        Some(json!({ "mode": "force" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let finished_force = wait_job_finished(&app, trig_force["job_id"].as_str().unwrap()).await;
    assert_eq!(finished_force["state"], "succeeded");

    let healthchecks: Vec<_> = agent
        .calls()
        .into_iter()
        .filter_map(|c| match c.operation {
            AgentOperation::RunHealthcheck {
                kind,
                target,
                timeout_secs,
            } => Some((kind, target, timeout_secs, c.timeout_secs)),
            _ => None,
        })
        .collect();
    assert_eq!(healthchecks.len(), 2);
    assert_eq!(
        healthchecks[0].0,
        rustops_protocol::HealthcheckKind::Http,
        "must preserve manifest HTTP healthcheck even after project.port is synced"
    );
    assert_eq!(healthchecks[0].1, "http://127.0.0.1:8052/healthz");
    assert_eq!(healthchecks[0].2, 10);
    assert!(
        healthchecks[0].3.unwrap_or(0) > 10,
        "RPC timeout must exceed healthcheck timeout"
    );

    assert_eq!(healthchecks[1].0, rustops_protocol::HealthcheckKind::Http);
    assert_eq!(healthchecks[1].1, "http://127.0.0.1:8080/healthz");
    assert_eq!(healthchecks[1].2, 25);
    assert!(
        healthchecks[1].3.unwrap_or(0) > 25,
        "RPC timeout must exceed 25s manifest healthcheck timeout (not capped at 20s)"
    );

    shutdown.cancel();
    let _ = handle.await;
}

struct FlakyStartupHealthcheckAgent {
    inner: FakeAgentClient,
    refused_count: usize,
    attempts: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl rustops_server::agent_client::AgentClient for FlakyStartupHealthcheckAgent {
    async fn call(
        &self,
        req: rustops_protocol::RpcRequestEnvelope,
    ) -> Result<rustops_protocol::AgentResponse, rustops_protocol::RpcError> {
        if let AgentOperation::RunHealthcheck { .. } = &req.operation {
            let attempt = self
                .attempts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = self.inner.call(req).await;
            if attempt < self.refused_count {
                return Ok(rustops_protocol::AgentResponse::HealthcheckResult {
                    healthy: false,
                    detail: "HTTP healthcheck error: Connection refused (os error 111)".to_owned(),
                });
            }
            return Ok(rustops_protocol::AgentResponse::HealthcheckResult {
                healthy: true,
                detail: "HTTP status 200 (HTTP/1.1 200 OK)".to_owned(),
            });
        }
        self.inner.call(req).await
    }
}

#[tokio::test]
async fn healthcheck_retries_transient_connection_refused_beyond_three_attempts_within_timeout() {
    let tmp = TempDir::new().unwrap();
    let db = DbPools::connect(&tmp.path().join("rustops.db"))
        .await
        .unwrap();
    let cipher = SecretsCipher::ephemeral();
    let inner = FakeAgentClient::new();
    let agent = Arc::new(FlakyStartupHealthcheckAgent {
        inner: inner.clone(),
        refused_count: 4,
        attempts: std::sync::atomic::AtomicUsize::new(0),
    });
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

    let repo = create_git_repo_with_files(
        &tmp.path().join("slow-boot-repo"),
        &[
            (
                "docker-compose.yml",
                "services:\n  app:\n    image: nginx:alpine\n    ports:\n      - \"127.0.0.1:8080:8080\"\n",
            ),
            (
                "rustops.toml",
                r#"schema_version = 1

[project]
name = "slow-boot"
runtime = "compose"

[network]
port = 8080

[healthcheck]
type = "http"
path = "/healthz"
timeout_secs = 10
"#,
            ),
        ],
    )
    .await;

    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "slow-boot",
            "name": "Slow Boot",
            "repository_url": repo,
            "branch": "main",
            "runtime": "auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, trig) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/slow-boot/deploy",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    let mut finished = json!({});
    for _ in 0..120 {
        let (st, body) = cli_json(
            &app,
            Method::GET,
            &format!("/api/v1/jobs/{}", trig["job_id"].as_str().unwrap()),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let s = body["job"]["state"].as_str().unwrap_or("");
        if matches!(s, "succeeded" | "failed" | "cancelled") {
            finished = body["job"].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        finished["state"], "succeeded",
        "transient Connection refused during startup should succeed on attempt 5 within 10s timeout: {finished}"
    );

    let hc_attempts = inner
        .calls()
        .iter()
        .filter(|c| matches!(c.operation, AgentOperation::RunHealthcheck { .. }))
        .count();
    assert_eq!(hc_attempts, 5);

    shutdown.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn changing_stack_network_mode_and_shared_network_marks_stale_and_triggers_smart_redeploy() {
    let tmp = TempDir::new().unwrap();
    let db = DbPools::connect(&tmp.path().join("rustops.db"))
        .await
        .unwrap();
    let cipher = SecretsCipher::ephemeral();
    let agent = Arc::new(FakeAgentClient::new());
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

    let drive_repo = create_git_repo_with_files(
        &tmp.path().join("drive-repo"),
        &[
            (
                "compose.yml",
                "services:\n  app:\n    image: nginx:alpine\n    ports:\n      - \"127.0.0.1:8052:8052\"\n",
            ),
            (
                "rustops.toml",
                r#"schema_version = 1

[project]
name = "loopy-drive"
runtime = "compose"

[network]
port = 8052
alias = "drive"

[compose]
file = "compose.yml"
service = "app"

[services.postgres]
enabled = true
mode = "shared"
"#,
            ),
        ],
    )
    .await;

    let self_repo = create_git_repo_with_files(
        &tmp.path().join("self-repo"),
        &[
            (
                "docker-compose.yml",
                "services:\n  selfl8-server:\n    image: nginx:alpine\n    ports:\n      - \"127.0.0.1:8051:8051\"\n",
            ),
            (
                "rustops.toml",
                r#"schema_version = 1

[project]
name = "selfl8-server"
runtime = "compose"

[network]
port = 8051
alias = "selfl8"

[compose]
file = "docker-compose.yml"
service = "selfl8-server"

[services.postgres]
enabled = true
mode = "shared"
"#,
            ),
        ],
    )
    .await;

    let (st, drive_proj) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "loopy-drive",
            "name": "Loopy Drive",
            "repository_url": drive_repo,
            "branch": "main",
            "runtime": "auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let drive_id = drive_proj["project"]["id"].as_str().unwrap().to_owned();

    let (st, self_proj) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "selfl8-server",
            "name": "SelfL8 Server",
            "repository_url": self_repo,
            "branch": "main",
            "runtime": "auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let self_id = self_proj["project"]["id"].as_str().unwrap().to_owned();

    // Start in "shared" network_mode and run initial smart deploy
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks",
        Some(json!({
            "slug": "selfl8-stack",
            "name": "SelfL8 Stack",
            "network_mode": "shared",
            "members": [
                { "project_id": drive_id, "deploy_order": 10 },
                { "project_id": self_id, "deploy_order": 20 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, trig1) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks/selfl8-stack/deploy",
        Some(json!({ "mode": "smart" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let fin1 = wait_job_finished(&app, trig1["job_id"].as_str().unwrap()).await;
    assert_eq!(fin1["state"], "succeeded");
    assert_eq!(fin1["result_json"]["deployed"], 2);

    // Switch stack network_mode from "shared" -> "isolated"
    let (st, upd) = cli_json(
        &app,
        Method::PATCH,
        "/api/v1/stacks/selfl8-stack",
        Some(json!({ "network_mode": "isolated" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "update stack: {upd}");
    assert_eq!(
        upd["stack"]["members"][0]["stale_env"], true,
        "switching network_mode must mark deployed members stale so UI & Smart Deploy redeploy them: {upd}"
    );
    assert_eq!(upd["stack"]["members"][1]["stale_env"], true);

    // Smart Stack Deploy MUST redeploy both members onto rustops-stack-selfl8-stack (NOT skip!)
    agent.reset_calls();
    let (st, trig2) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks/selfl8-stack/deploy",
        Some(json!({ "mode": "smart" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let fin2 = wait_job_finished(&app, trig2["job_id"].as_str().unwrap()).await;
    assert_eq!(fin2["state"], "succeeded");
    assert_eq!(
        fin2["result_json"]["deployed"], 2,
        "smart deploy must redeploy both members after network_mode switch: {fin2}"
    );
    assert_eq!(fin2["result_json"]["skipped"], 0);

    let staged: Vec<_> = agent
        .calls()
        .into_iter()
        .filter_map(|c| match c.operation {
            AgentOperation::StageRelease {
                project_slug,
                stack_network,
                stack_alias,
                shared_network_expose_alias,
                ..
            } => Some((
                project_slug,
                stack_network,
                stack_alias,
                shared_network_expose_alias,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(staged.len(), 2);
    assert_eq!(
        staged[0],
        (
            "loopy-drive".to_owned(),
            Some("rustops-stack-selfl8-stack".to_owned()),
            Some("drive".to_owned()),
            false,
        )
    );
    assert_eq!(
        staged[1],
        (
            "selfl8-server".to_owned(),
            Some("rustops-stack-selfl8-stack".to_owned()),
            Some("selfl8".to_owned()),
            false,
        )
    );

    // Toggling project.shared_network on a deployed member must also mark that member stale
    let (st, _) = cli_json(
        &app,
        Method::PATCH,
        "/api/v1/projects/loopy-drive",
        Some(json!({ "shared_network": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, detail) = cli_json(&app, Method::GET, "/api/v1/stacks/selfl8-stack", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["members"][0]["stale_env"], true);
    assert_eq!(detail["members"][1]["stale_env"], false);

    let (st, trig3) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks/selfl8-stack/deploy",
        Some(json!({ "mode": "smart" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let fin3 = wait_job_finished(&app, trig3["job_id"].as_str().unwrap()).await;
    assert_eq!(fin3["state"], "succeeded");
    assert_eq!(fin3["result_json"]["deployed"], 1);
    assert_eq!(fin3["result_json"]["skipped"], 1);

    shutdown.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn update_project_blocks_duplicate_stack_alias_and_blank_wizard_alias_keeps_manifest_alias() {
    let tmp = TempDir::new().unwrap();
    let db = DbPools::connect(&tmp.path().join("rustops.db"))
        .await
        .unwrap();
    let cipher = SecretsCipher::ephemeral();
    let agent = Arc::new(FakeAgentClient::new());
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

    let drive_repo = create_git_repo_with_files(
        &tmp.path().join("drive-repo"),
        &[
            (
                "compose.yml",
                "services:\n  app:\n    image: nginx:alpine\n",
            ),
            (
                "rustops.toml",
                r#"schema_version = 1

[project]
name = "loopy-drive"
runtime = "compose"

[network]
port = 8052
alias = "drive"

[compose]
file = "compose.yml"
service = "app"

[services.postgres]
enabled = true
mode = "shared"
"#,
            ),
        ],
    )
    .await;

    let (st, drive_proj) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "loopy-drive",
            "name": "Loopy Drive",
            "repository_url": drive_repo,
            "branch": "main",
            "runtime": "auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let drive_id = drive_proj["project"]["id"].as_str().unwrap().to_owned();

    let (st, self_proj) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "selfl8-server",
            "name": "SelfL8 Server",
            "working_dir": tmp.path().join("drive-repo").display().to_string(),
            "network_alias": "selfl8"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let self_id = self_proj["project"]["id"].as_str().unwrap().to_owned();

    let (st, stack_res) = cli_json(
        &app,
        Method::POST,
        "/api/v1/stacks",
        Some(json!({
            "slug": "core-stack",
            "name": "Core Stack",
            "network_mode": "isolated",
            "members": [
                { "project_id": drive_id, "deploy_order": 10 },
                { "project_id": self_id, "deploy_order": 20 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let stack_id = stack_res["stack"]["stack"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Database Wizard submitted with blank network_alias ("") must leave DB network_alias NULL so rustops.toml wins
    let (st, wiz) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/loopy-drive/database/apply",
        Some(json!({
            "db_mode": "shared_postgres",
            "shared_network": true,
            "network_alias": "",
            "provision_now": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "wizard: {wiz}");
    assert!(wiz["project"]["network_alias"].is_null());

    // Deploy loopy-drive -> must stage stack_alias = "drive" and sync "drive" into DB
    let (st, trig) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/loopy-drive/deploy",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let fin = wait_job_finished(&app, trig["job_id"].as_str().unwrap()).await;
    assert_eq!(fin["state"], "succeeded");
    let staged_alias = agent.calls().into_iter().find_map(|c| match c.operation {
        AgentOperation::StageRelease {
            project_slug,
            stack_alias,
            ..
        } if project_slug == "loopy-drive" => stack_alias,
        _ => None,
    });
    assert_eq!(staged_alias.as_deref(), Some("drive"));

    // PATCH /api/v1/projects/selfl8-server trying to steal sibling's alias "drive" must return 409
    let (st_dup, dup_body) = cli_json(
        &app,
        Method::PATCH,
        "/api/v1/projects/selfl8-server",
        Some(json!({ "network_alias": "drive" })),
    )
    .await;
    assert_eq!(
        st_dup,
        StatusCode::CONFLICT,
        "updating network_alias to a sibling's alias inside same stack must 409: {dup_body}"
    );

    // PATCH /api/v1/projects/<new> trying to join stack with colliding alias must also return 409
    let (st, third) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "drive-mirror",
            "name": "Drive Mirror",
            "working_dir": tmp.path().join("drive-repo").display().to_string(),
            "network_alias": "drive"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "third: {third}");
    let (st_join, join_body) = cli_json(
        &app,
        Method::PATCH,
        "/api/v1/projects/drive-mirror",
        Some(json!({ "stack_id": stack_id })),
    )
    .await;
    assert_eq!(
        st_join,
        StatusCode::CONFLICT,
        "joining stack with conflicting alias via PATCH project must 409: {join_body}"
    );

    shutdown.cancel();
    let _ = handle.await;
}
