use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use hmac::{Hmac, Mac};
use http_body_util::BodyExt;
use rustops_protocol::{AgentOperation, PostgresMode};
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, PeerInfo};
use rustops_server::config::ServerConfig;
use rustops_server::crypto::SecretsCipher;
use rustops_server::db::{DbPools, ProjectRepo, SecretRepo};
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use serde_json::{Value, json};
use sha2::Sha256;
use tempfile::TempDir;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

type HmacSha256 = Hmac<Sha256>;

async fn create_real_git_repo(dir: &Path) -> String {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("index.html"),
        "<!doctype html><html><body><h1>RustOps Deployed</h1></body></html>\n",
    )
    .unwrap();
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

#[tokio::test]
async fn real_git_project_lifecycle_deploy_and_webhook_auto_deploy() {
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
        events,
        jobs,
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig::default(),
    });
    let app = build_router(state);

    let repo_url = create_real_git_repo(&tmp.path().join("sample-repo")).await;

    // 0. Create a reusable GitHub credential once (encrypted at rest, never returned in plaintext)
    let (status, cred_res) = cli_json(
        &app,
        Method::POST,
        "/api/v1/credentials",
        Some(json!({
            "name": "My GitHub",
            "provider": "github",
            "secret": "ghp_reusable_account_token_987654"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "cred_res: {cred_res}");
    assert!(
        !cred_res
            .to_string()
            .contains("ghp_reusable_account_token_987654")
    );
    let cred_id = cred_res["credential"]["id"].as_str().unwrap().to_owned();

    // 1. Create Git-backed project attached to reusable credential (no per-project token needed!)
    let (status, created) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "my-site",
            "name": "My Static Site",
            "repository_url": repo_url,
            "branch": "main",
            "runtime": "auto",
            "port": 8099,
            "auto_deploy": true,
            "credential_id": cred_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "resp: {created}");
    assert_eq!(created["project"]["ownership"], "managed");
    assert_eq!(created["project"]["port"], 8099);
    assert_eq!(created["project"]["auto_deploy"], true);
    assert_eq!(created["project"]["credential_id"], cred_id);

    // 2. Fetch project detail — verify reusable credential metadata is returned & secret never exposed
    let (status, detail) = cli_json(&app, Method::GET, "/api/v1/projects/my-site", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["credential"]["name"], "My GitHub");
    assert_eq!(detail["credential"]["projects_count"], 1);
    assert_eq!(detail["has_webhook_secret"], false);
    assert!(
        !detail
            .to_string()
            .contains("ghp_reusable_account_token_987654")
    );

    // 3. Trigger real deployment (actually clones the Git repo, reads commit SHA, scans, stages, activates!)
    let (status, dep_res) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/my-site/deploy",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let dep_id = dep_res["deployment_id"].as_str().unwrap().to_owned();

    // Poll until terminal state
    let mut final_dep = Value::Null;
    for _ in 0..40 {
        let (_, d) = cli_json(
            &app,
            Method::GET,
            &format!("/api/v1/deployments/{dep_id}"),
            None,
        )
        .await;
        let st = d["deployment"]["state"].as_str().unwrap_or("");
        if matches!(st, "succeeded" | "failed" | "rolled_back") {
            final_dep = d["deployment"].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(final_dep["state"], "succeeded", "dep: {final_dep}");
    let sha = final_dep["commit_sha"].as_str().unwrap_or("");
    assert!(sha.len() >= 7, "expected real git commit SHA, got '{sha}'");
    let log = final_dep["build_log"].as_str().unwrap_or("");
    assert!(
        log.contains("[git] cloned"),
        "expected git clone log: {log}"
    );
    assert!(
        !log.contains("ghp_reusable_account_token_987654"),
        "credential secret must never leak into build_log"
    );

    // 4. Generate webhook secret & verify signed GitHub push webhook triggers real auto-deploy!
    let (status, wh) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/my-site/webhook-secret",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let secret = wh["webhook_secret"].as_str().unwrap().to_owned();
    assert_eq!(secret.len(), 64);

    let push_body = br#"{"ref":"refs/heads/main","after":"deadbeef1234"}"#;
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(push_body);
    let sig = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));

    let wh_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/webhooks/git/my-site")
        .header("content-type", "application/json")
        .header("x-hub-signature-256", sig)
        .header("x-github-delivery", "gh-delivery-auto-1")
        .body(Body::from(push_body.to_vec()))
        .unwrap();
    let wh_resp = app.clone().oneshot(wh_req).await.unwrap();
    assert_eq!(wh_resp.status(), StatusCode::OK);
    let wh_bytes = wh_resp.into_body().collect().await.unwrap().to_bytes();
    let wh_json: Value = serde_json::from_slice(&wh_bytes).unwrap();
    assert_eq!(wh_json["auto_deploy"], true);
    assert!(wh_json["deployment_id"].as_str().is_some());
    assert!(wh_json["job_id"].as_str().is_some());

    // 5. Rotate & delete credential -> verify ON DELETE SET NULL safely detaches project
    let (status, rot) = cli_json(
        &app,
        Method::PATCH,
        &format!("/api/v1/credentials/{cred_id}"),
        Some(json!({ "name": "My GitHub Rotated", "secret": "ghp_rotated_999" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rot["credential"]["name"], "My GitHub Rotated");
    assert!(!rot.to_string().contains("ghp_rotated_999"));

    let (status, del_cred) = cli_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/credentials/{cred_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(del_cred["deleted"], true);

    let (status, after_del_cred) =
        cli_json(&app, Method::GET, "/api/v1/projects/my-site", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(after_del_cred["project"]["credential_id"].is_null());

    // 6. Update & Delete project
    let (status, upd) = cli_json(
        &app,
        Method::PATCH,
        "/api/v1/projects/my-site",
        Some(json!({ "auto_deploy": false, "port": 8100 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(upd["project"]["auto_deploy"], false);
    assert_eq!(upd["project"]["port"], 8100);

    let (status, del) = cli_json(&app, Method::DELETE, "/api/v1/projects/my-site", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(del["deleted"], true);

    shutdown.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn rustops_toml_manifest_enforces_required_env_and_applies_port_and_healthcheck() {
    let tmp = TempDir::new().unwrap();
    let db = DbPools::connect(&tmp.path().join("manifest.db"))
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
        agent,
        events,
        jobs,
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig::default(),
    });
    let app = build_router(state);

    let repo_dir = tmp.path().join("manifest-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    fs::write(repo_dir.join("index.html"), "<h1>Manifest App</h1>\n").unwrap();
    fs::write(
        repo_dir.join("rustops.toml"),
        r#"
schema_version = 1

[project]
name = "manifest-app"
runtime = "static"

[network]
port = 4567

[env]
required = ["DATABASE_URL"]

[healthcheck]
type = "http"
path = "/health"
timeout_secs = 5
"#,
    )
    .unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.name", "RustOps Test"],
        vec!["config", "user.email", "test@rustops.local"],
        vec!["add", "."],
        vec!["commit", "-m", "add rustops.toml"],
    ] {
        let out = Command::new("git")
            .args(&args)
            .current_dir(&repo_dir)
            .output()
            .await
            .unwrap();
        assert!(out.status.success());
    }

    // Create project WITHOUT port or healthcheck_path — rustops.toml supplies both!
    let (status, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "manifest-app",
            "name": "Manifest App",
            "repository_url": format!("file://{}", repo_dir.display()),
            "branch": "main",
            "runtime": "auto"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // 1. Deploy without DATABASE_URL -> MUST fail fast with missing env error
    let (status, dep1) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/manifest-app/deploy",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let dep1_id = dep1["deployment_id"].as_str().unwrap().to_owned();
    let mut final1 = Value::Null;
    for _ in 0..40 {
        let (_, d) = cli_json(
            &app,
            Method::GET,
            &format!("/api/v1/deployments/{dep1_id}"),
            None,
        )
        .await;
        if matches!(
            d["deployment"]["state"].as_str().unwrap_or(""),
            "succeeded" | "failed"
        ) {
            final1 = d["deployment"].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(final1["state"], "failed");
    assert!(
        final1["error_message"]
            .as_str()
            .unwrap_or("")
            .contains("DATABASE_URL")
    );

    // 2. Add DATABASE_URL secret -> re-deploy MUST succeed and run manifest healthcheck!
    let (status, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/manifest-app/secrets",
        Some(json!({ "key": "DATABASE_URL", "value": "postgres://localhost/app" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, dep2) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/manifest-app/deploy",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let dep2_id = dep2["deployment_id"].as_str().unwrap().to_owned();
    let mut final2 = Value::Null;
    for _ in 0..40 {
        let (_, d) = cli_json(
            &app,
            Method::GET,
            &format!("/api/v1/deployments/{dep2_id}"),
            None,
        )
        .await;
        if matches!(
            d["deployment"]["state"].as_str().unwrap_or(""),
            "succeeded" | "failed"
        ) {
            final2 = d["deployment"].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(final2["state"], "succeeded", "dep2: {final2}");
    assert!(
        final2["health_result"]
            .as_str()
            .unwrap_or("")
            .contains("http://127.0.0.1:4567/health"),
        "expected manifest healthcheck target in health_result: {final2}"
    );
    assert!(
        final2["build_log"]
            .as_str()
            .unwrap_or("")
            .contains("[manifest] loaded rustops.toml")
    );

    shutdown.cancel();
    let _ = handle.await;
}

async fn create_git_repo_with_manifest(dir: &Path, manifest_toml: &str) -> String {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("index.html"), "<h1>Service</h1>\n").unwrap();
    fs::write(dir.join("rustops.toml"), manifest_toml).unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.name", "RustOps Test"],
        vec!["config", "user.email", "test@rustops.local"],
        vec!["add", "."],
        vec!["commit", "-m", "init with rustops.toml"],
    ] {
        let out = Command::new("git")
            .args(&args)
            .current_dir(dir)
            .output()
            .await
            .unwrap();
        assert!(out.status.success());
    }
    format!("file://{}", dir.display())
}

async fn wait_for_deployment(app: &axum::Router, dep_id: &str) -> Value {
    for _ in 0..60 {
        let (_, d) = cli_json(
            app,
            Method::GET,
            &format!("/api/v1/deployments/{dep_id}"),
            None,
        )
        .await;
        if matches!(
            d["deployment"]["state"].as_str().unwrap_or(""),
            "succeeded" | "failed" | "rolled_back"
        ) {
            return d["deployment"].clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("deployment {dep_id} did not finish in time");
}

#[tokio::test]
async fn shared_network_and_managed_postgres_isolate_projects_and_block_hijacking() {
    let tmp = TempDir::new().unwrap();
    let db = DbPools::connect(&tmp.path().join("shared_pg.db"))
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
        events,
        jobs,
        cipher: cipher.clone(),
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig::default(),
    });
    let app = build_router(state);

    // 1. Two projects ("self" and "drive") sharing one Postgres server and internal network
    let self_repo = create_git_repo_with_manifest(
        &tmp.path().join("self-repo"),
        r#"
schema_version = 1
[project]
name = "self"
runtime = "static"
[network]
port = 4100
shared_network = true
alias = "self"
[services]
postgres = true
[env]
required = ["DATABASE_URL"]
"#,
    )
    .await;

    let drive_repo = create_git_repo_with_manifest(
        &tmp.path().join("drive-repo"),
        r#"
schema_version = 1
[project]
name = "drive"
runtime = "static"
[network]
port = 4200
[services]
postgres = true
[env]
required = ["DATABASE_URL"]
"#,
    )
    .await;

    for (slug, name, repo) in [
        ("self", "Self App", &self_repo),
        ("drive", "Drive App", &drive_repo),
    ] {
        let (st, _) = cli_json(
            &app,
            Method::POST,
            "/api/v1/projects",
            Some(json!({
                "slug": slug,
                "name": name,
                "repository_url": repo,
                "branch": "main",
                "runtime": "auto"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Deploy BOTH without pre-setting DATABASE_URL -> auto-provisioned and satisfies env.required!
    let (st, dep_self_resp) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/self/deploy",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let dep_self =
        wait_for_deployment(&app, dep_self_resp["deployment_id"].as_str().unwrap()).await;
    assert_eq!(dep_self["state"], "succeeded", "self deploy: {dep_self}");

    let (st, dep_drive_resp) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/drive/deploy",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let dep_drive =
        wait_for_deployment(&app, dep_drive_resp["deployment_id"].as_str().unwrap()).await;
    assert_eq!(dep_drive["state"], "succeeded", "drive deploy: {dep_drive}");

    // Verify distinct isolated DB/user names were provisioned on the shared Postgres server
    let provisioned = agent.provisioned_postgres();
    assert_eq!(provisioned.len(), 2);
    assert_eq!(provisioned[0].0, "self");
    assert_eq!(provisioned[1].0, "drive");
    assert!(provisioned[0].1.starts_with("app_self_"));
    assert!(provisioned[1].1.starts_with("app_drive_"));
    assert_ne!(provisioned[0].1, provisioned[1].1);

    // Verify encrypted DATABASE_URL was saved for both and NEVER leaked into build logs
    let self_proj = ProjectRepo::get_by_id_or_slug(&db.reader, "self")
        .await
        .unwrap()
        .unwrap();
    let drive_proj = ProjectRepo::get_by_id_or_slug(&db.reader, "drive")
        .await
        .unwrap()
        .unwrap();
    let self_secrets = SecretRepo::decrypt_all_for_project(&db.reader, &cipher, &self_proj.id)
        .await
        .unwrap();
    let drive_secrets = SecretRepo::decrypt_all_for_project(&db.reader, &cipher, &drive_proj.id)
        .await
        .unwrap();
    let self_db_url = self_secrets
        .iter()
        .find(|(k, _)| k == "DATABASE_URL")
        .map(|(_, v)| v.clone())
        .expect("self DATABASE_URL saved");
    let drive_db_url = drive_secrets
        .iter()
        .find(|(k, _)| k == "DATABASE_URL")
        .map(|(_, v)| v.clone())
        .expect("drive DATABASE_URL saved");
    assert!(self_db_url.contains("@rustops-postgres:5432/app_self_"));
    assert!(drive_db_url.contains("@rustops-postgres:5432/app_drive_"));
    assert_ne!(self_db_url, drive_db_url);

    let self_pw = self_db_url
        .split('@')
        .next()
        .unwrap()
        .rsplit(':')
        .next()
        .unwrap();
    let self_log = dep_self["build_log"].as_str().unwrap_or("");
    assert!(
        !self_log.contains(self_pw),
        "plaintext DB password must never leak in build_log"
    );

    // Verify StageRelease received shared_network = true and aliases for both projects
    let stage_calls: Vec<(String, bool, Option<String>)> = agent
        .calls()
        .into_iter()
        .filter_map(|env| match env.operation {
            AgentOperation::StageRelease {
                project_slug,
                shared_network,
                network_alias,
                ..
            } => Some((project_slug, shared_network, network_alias)),
            _ => None,
        })
        .collect();
    assert_eq!(
        stage_calls,
        vec![
            ("self".to_owned(), true, Some("self".to_owned())),
            ("drive".to_owned(), true, Some("drive".to_owned())),
        ]
    );

    // 2. Re-deploying "self" must reuse the exact same DATABASE_URL password (idempotent)
    let (st, dep_self2_resp) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/self/deploy",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let dep_self2 =
        wait_for_deployment(&app, dep_self2_resp["deployment_id"].as_str().unwrap()).await;
    assert_eq!(dep_self2["state"], "succeeded");
    let self_secrets_after =
        SecretRepo::decrypt_all_for_project(&db.reader, &cipher, &self_proj.id)
            .await
            .unwrap();
    let self_db_url_after = self_secrets_after
        .iter()
        .find(|(k, _)| k == "DATABASE_URL")
        .map(|(_, v)| v.clone())
        .unwrap();
    assert_eq!(
        self_db_url_after, self_db_url,
        "redeploy must preserve existing managed DATABASE_URL password"
    );

    // 3. User-configured external DATABASE_URL must skip managed provisioning and be preserved
    let ext_repo = create_git_repo_with_manifest(
        &tmp.path().join("ext-repo"),
        r#"
schema_version = 1
[project]
name = "ext-app"
runtime = "static"
[services]
postgres = true
[env]
required = ["DATABASE_URL"]
"#,
    )
    .await;
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "ext-app",
            "name": "External DB App",
            "repository_url": ext_repo,
            "branch": "main",
            "runtime": "auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let custom_url = "postgres://extuser:extsecret12345678@db.external.io:5432/prod";
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/ext-app/secrets",
        Some(json!({ "key": "DATABASE_URL", "value": custom_url })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let prov_count_before = agent.provisioned_postgres().len();
    let (st, dep_ext_resp) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/ext-app/deploy",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let dep_ext = wait_for_deployment(&app, dep_ext_resp["deployment_id"].as_str().unwrap()).await;
    assert_eq!(dep_ext["state"], "succeeded");
    assert_eq!(
        agent.provisioned_postgres().len(),
        prov_count_before,
        "manual external DATABASE_URL must skip managed ProvisionPostgres"
    );
    let ext_proj = ProjectRepo::get_by_id_or_slug(&db.reader, "ext-app")
        .await
        .unwrap()
        .unwrap();
    let ext_secrets = SecretRepo::decrypt_all_for_project(&db.reader, &cipher, &ext_proj.id)
        .await
        .unwrap();
    assert_eq!(
        ext_secrets
            .iter()
            .find(|(k, _)| k == "DATABASE_URL")
            .map(|(_, v)| v.as_str()),
        Some(custom_url)
    );

    // 4. Another project trying to hijack "self"'s DNS alias must be blocked
    let hijack_repo = create_git_repo_with_manifest(
        &tmp.path().join("hijack-repo"),
        r#"
schema_version = 1
[project]
name = "rogue"
runtime = "static"
[network]
shared_network = true
alias = "self"
"#,
    )
    .await;
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "rogue",
            "name": "Rogue App",
            "repository_url": hijack_repo,
            "branch": "main",
            "runtime": "auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, dep_hijack_resp) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/rogue/deploy",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let dep_hijack =
        wait_for_deployment(&app, dep_hijack_resp["deployment_id"].as_str().unwrap()).await;
    assert_eq!(dep_hijack["state"], "failed");
    assert!(
        dep_hijack["error_message"]
            .as_str()
            .unwrap_or("")
            .contains("conflicts with existing project")
    );

    shutdown.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn database_wizard_dedicated_pg_multipart_stack_migrations_and_infra_api_work_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let db = DbPools::connect(&tmp.path().join("wizard_stack.db"))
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
        events,
        jobs,
        cipher: cipher.clone(),
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig::default(),
    });
    let app = build_router(state);

    let drive_repo = create_real_git_repo(&tmp.path().join("drive-multi")).await;
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "drive",
            "name": "Drive Platform",
            "repository_url": drive_repo,
            "branch": "main",
            "runtime": "auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 1. Run Database Wizard: choose Dedicated PostgreSQL + migrate_command + provision_now
    let (st, wiz) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/drive/database/apply",
        Some(json!({
            "db_mode": "dedicated_postgres",
            "db_env_key": "DATABASE_URL",
            "shared_network": true,
            "network_alias": "drive",
            "migrate_command": "npx prisma migrate deploy",
            "provision_now": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "wizard response: {wiz}");
    assert_eq!(wiz["project"]["db_mode"], "dedicated_postgres");
    assert_eq!(wiz["project"]["shared_network"], true);
    assert_eq!(wiz["provisioned"]["mode"], "dedicated");
    assert_eq!(wiz["provisioned"]["host"], "rustops-pg-drive");

    let modes = agent.provisioned_postgres_with_modes();
    assert_eq!(modes.len(), 1);
    assert_eq!(modes[0].3, PostgresMode::Dedicated);

    // Verify encrypted DATABASE_URL points to dedicated container rustops-pg-drive
    let drive_proj = ProjectRepo::get_by_id_or_slug(&db.reader, "drive")
        .await
        .unwrap()
        .unwrap();
    let secrets = SecretRepo::decrypt_all_for_project(&db.reader, &cipher, &drive_proj.id)
        .await
        .unwrap();
    let db_url = secrets
        .iter()
        .find(|(k, _)| k == "DATABASE_URL")
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert!(db_url.contains("@rustops-pg-drive:5432/app_drive_"));

    // 2. Save a 3-part Compose-like stack (api + worker + redis) via PATCH /projects/drive
    let (st, upd) = cli_json(
        &app,
        Method::PATCH,
        "/api/v1/projects/drive",
        Some(json!({
            "stack_services": [
                {
                    "name": "api",
                    "context": "./api",
                    "dockerfile": "Dockerfile",
                    "port": 4000,
                    "container_port": 4000,
                    "command": [],
                    "volumes": ["uploads:/data/uploads"],
                    "depends_on": ["redis"],
                    "primary": true
                },
                {
                    "name": "worker",
                    "context": "./api",
                    "dockerfile": "Dockerfile",
                    "command": ["node", "dist/worker.js"],
                    "volumes": [],
                    "depends_on": ["redis"],
                    "primary": false
                },
                {
                    "name": "redis",
                    "image": "redis:7-alpine",
                    "command": [],
                    "volumes": ["redis_data:/data"],
                    "depends_on": [],
                    "primary": false
                }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "stack update: {upd}");
    assert_eq!(
        upd["project"]["stack_services"].as_array().unwrap().len(),
        3
    );

    // 3. Deploy -> StageRelease receives all 3 components & post-activate runs migrate_command!
    let (st, dep_resp) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/drive/deploy",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let dep = wait_for_deployment(&app, dep_resp["deployment_id"].as_str().unwrap()).await;
    assert_eq!(dep["state"], "succeeded", "drive deploy: {dep}");

    let staged_component_counts: Vec<usize> = agent
        .calls()
        .into_iter()
        .filter_map(|env| match env.operation {
            AgentOperation::StageRelease { components, .. } => Some(components.len()),
            _ => None,
        })
        .collect();
    assert_eq!(staged_component_counts, vec![3]);

    let cmd_runs = agent.command_runs();
    assert_eq!(cmd_runs.len(), 1);
    assert_eq!(cmd_runs[0].0, "drive");
    assert_eq!(cmd_runs[0].1.as_deref(), Some("api"));
    assert_eq!(cmd_runs[0].2, "npx prisma migrate deploy");

    // 4. On-demand migration API works
    let (st, mig) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/drive/migrate",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(mig["ok"], true);

    // 5. Infra Overview + Backup + Restore guardrails
    let (st, overview) = cli_json(&app, Method::GET, "/api/v1/infra/overview", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(overview["infra"]["network"]["name"], "rustops-shared");
    assert_eq!(
        overview["infra"]["dedicated_postgres"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(overview["project_names"]["drive"], "Drive Platform");

    let db_name = modes[0].1.clone();
    let (st, bak) = cli_json(
        &app,
        Method::POST,
        "/api/v1/infra/postgres/backup",
        Some(json!({
            "container_name": "rustops-pg-drive",
            "db_name": db_name
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "backup: {bak}");
    let fname = bak["backup"]["filename"].as_str().unwrap().to_owned();

    // Restore without confirm=true must be rejected (400)
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/infra/postgres/restore",
        Some(json!({
            "container_name": "rustops-pg-drive",
            "db_name": db_name,
            "backup_filename": fname,
            "confirm": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Restore with confirm=true succeeds
    let (st, rest) = cli_json(
        &app,
        Method::POST,
        "/api/v1/infra/postgres/restore",
        Some(json!({
            "container_name": "rustops-pg-drive",
            "db_name": db_name,
            "backup_filename": fname,
            "confirm": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "restore: {rest}");
    assert_eq!(rest["restored"], true);

    // 6. SQLite mode via Database Wizard mounts persistent volume and injects connection value
    let bot_repo = create_real_git_repo(&tmp.path().join("sqlite-bot")).await;
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "notes-bot",
            "name": "Notes Bot",
            "repository_url": bot_repo,
            "branch": "main",
            "runtime": "auto"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, sq_wiz) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/notes-bot/database/apply",
        Some(json!({
            "db_mode": "sqlite",
            "db_env_key": "DATABASE_URL",
            "sqlite_path": "/data/notes.db",
            "sqlite_value": "file:/data/notes.db",
            "shared_network": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "sqlite wizard: {sq_wiz}");
    assert_eq!(sq_wiz["project"]["db_mode"], "sqlite");
    assert_eq!(sq_wiz["provisioned"]["volume"], "rustops_sqlite_notes_bot");

    let (st, dep_sq_resp) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/notes-bot/deploy",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let dep_sq = wait_for_deployment(&app, dep_sq_resp["deployment_id"].as_str().unwrap()).await;
    assert_eq!(dep_sq["state"], "succeeded", "sqlite deploy: {dep_sq}");

    let sqlite_vols: Vec<Option<(String, String)>> = agent
        .calls()
        .into_iter()
        .filter_map(|env| match env.operation {
            AgentOperation::StageRelease {
                project_slug,
                sqlite_volume,
                ..
            } if project_slug == "notes-bot" => Some(sqlite_volume),
            _ => None,
        })
        .collect();
    assert_eq!(
        sqlite_vols,
        vec![Some((
            "rustops_sqlite_notes_bot".to_owned(),
            "/data".to_owned()
        ))]
    );

    shutdown.cancel();
    let _ = handle.await;
}
