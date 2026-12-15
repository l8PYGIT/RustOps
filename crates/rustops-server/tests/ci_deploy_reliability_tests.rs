use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use hmac::{Hmac, Mac};
use http_body_util::BodyExt;
use rustops_protocol::{DeployDryRunReport, Ownership, ResolvedImageDigest};
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, PeerInfo};
use rustops_server::config::ServerConfig;
use rustops_server::crypto::SecretsCipher;
use rustops_server::db::{
    DbPools, DeploymentMetadataRecord, DeploymentMetadataRepo, DeploymentProgress, DeploymentRepo,
    NewDeployment, NewProject, ProjectRepo, SecretRepo, now_rfc3339,
};
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use serde_json::{Value, json};
use sha2::Sha256;
use tempfile::TempDir;
use tower::ServiceExt;

type HmacSha256 = Hmac<Sha256>;

fn sign_webhook(secret: &str, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

async fn setup_test_app() -> (TempDir, Arc<AppState>, Arc<FakeAgentClient>, axum::Router) {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("rustops.db");
    let db = DbPools::connect(&db_path).await.expect("connect db");
    let fake_agent = Arc::new(FakeAgentClient::new());
    let agent: Arc<dyn rustops_server::agent_client::AgentClient> = fake_agent.clone();
    let events = Arc::new(EventBus::new());
    let cipher = SecretsCipher::ephemeral();
    let jobs = JobRunner::new(db.clone(), agent.clone(), (*events).clone())
        .with_cipher(cipher.clone())
        .with_staging_root(dir.path().join("staging"));
    let state = Arc::new(AppState {
        db,
        agent,
        events,
        jobs,
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::default()),
        config: ServerConfig::default(),
    });
    let app = build_router(Arc::clone(&state));
    (dir, state, fake_agent, app)
}

async fn send_cli_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    let body_stream = if let Some(v) = body {
        b = b.header("content-type", "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let mut req = b.body(body_stream).unwrap();
    req.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(json!({}));
    (status, json)
}

async fn send_webhook(
    app: &axum::Router,
    slug: &str,
    secret: &str,
    event: &str,
    delivery_id: &str,
    body: Value,
) -> (StatusCode, Value) {
    let raw = body.to_string().into_bytes();
    let sig = sign_webhook(secret, &raw);
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/webhooks/git/{slug}"))
        .header("content-type", "application/json")
        .header("x-hub-signature-256", sig)
        .header("x-github-event", event)
        .header("x-github-delivery", delivery_id)
        .body(Body::from(raw))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(json!({}));
    (status, json)
}

#[tokio::test]
async fn github_actions_trigger_prevents_stale_push_handles_out_of_order_and_cancelled_runs() {
    let (dir, state, fake_agent, app) = setup_test_app().await;
    let repo_dir = dir.path().join("selfl8");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::write(
        repo_dir.join("docker-compose.yml"),
        "services:\n  selfl8-server:\n    image: ghcr.io/l8pygit/selfl8py-userbot:latest\n",
    )
    .unwrap();
    std::fs::write(
        repo_dir.join("rustops.toml"),
        "schema_version = 1\n[project]\nname = \"selfl8\"\n[env]\nrequired = [\"PRIMARY_BOT_TOKEN\"]\n",
    )
    .unwrap();

    let project = ProjectRepo::create(
        &state.db.writer,
        NewProject {
            slug: "selfl8".to_owned(),
            name: "SELF".to_owned(),
            ownership: Ownership::Managed,
            working_dir: repo_dir.display().to_string(),
            repository_url: None,
            branch: Some("main".to_owned()),
            runtime: "compose".to_owned(),
            port: Some(8051),
            auto_deploy: true,
            compose_file: Some("docker-compose.yml".to_owned()),
            healthcheck_path: None,
            credential_id: None,
            registry_credential_id: None,
            reuse_git_credential_for_ghcr: false,
            db_mode: "auto".to_owned(),
            db_env_key: None,
            sqlite_format: None,
            shared_network: false,
            network_alias: None,
            migrate_command: None,
            stack_services: Vec::new(),
            stack_id: None,
            deploy_order: 10,
        },
    )
    .await
    .unwrap();

    SecretRepo::upsert(
        &state.db.writer,
        &state.cipher,
        &project.id,
        "WEBHOOK_SECRET",
        "whsec-test-123",
    )
    .await
    .unwrap();
    SecretRepo::upsert(
        &state.db.writer,
        &state.cipher,
        &project.id,
        "PRIMARY_BOT_TOKEN",
        "tok-abc",
    )
    .await
    .unwrap();

    // Configure GitHub Actions workflow trigger + polling_bot_guard
    let (pol_st, _) = send_cli_json(
        &app,
        Method::PUT,
        "/api/v1/projects/selfl8/deploy-policy",
        Some(json!({
            "trigger_mode": "github_actions",
            "ci_workflow_name": "Build and Publish",
            "ci_branch": "main",
            "image_tag_strategy": "digest",
            "polling_bot_guard": true,
            "zero_downtime_enabled": true,
            "graceful_shutdown_secs": 25
        })),
    )
    .await;
    assert_eq!(pol_st, StatusCode::OK);

    // 1. Git push while CI is building MUST NOT deploy stale :latest
    let (push_st, push_body) = send_webhook(
        &app,
        "selfl8",
        "whsec-test-123",
        "push",
        "deliv-push-1",
        json!({ "ref": "refs/heads/main", "after": "aaa111" }),
    )
    .await;
    assert_eq!(push_st, StatusCode::OK);
    assert_eq!(push_body["phase"], "waiting_for_ci");
    assert!(push_body["deployment_id"].is_null());

    // 2. Cancelled workflow_run MUST NOT deploy
    let (canc_st, canc_body) = send_webhook(
        &app,
        "selfl8",
        "whsec-test-123",
        "workflow_run",
        "deliv-wf-cancel",
        json!({
            "action": "completed",
            "workflow_run": {
                "id": 100,
                "name": "Build and Publish",
                "head_branch": "main",
                "head_sha": "aaa111",
                "run_number": 42,
                "status": "completed",
                "conclusion": "cancelled"
            }
        }),
    )
    .await;
    assert_eq!(canc_st, StatusCode::OK);
    assert!(canc_body["deployment_id"].is_null());

    // 3. Completed + success workflow_run #43 MUST deploy
    let (ok_st, ok_body) = send_webhook(
        &app,
        "selfl8",
        "whsec-test-123",
        "workflow_run",
        "deliv-wf-43",
        json!({
            "action": "completed",
            "workflow_run": {
                "id": 101,
                "name": "Build and Publish",
                "head_branch": "main",
                "head_sha": "bbb222",
                "run_number": 43,
                "status": "completed",
                "conclusion": "success"
            }
        }),
    )
    .await;
    assert_eq!(ok_st, StatusCode::OK);
    assert!(ok_body["deployment_id"].is_string());

    // 4. Out-of-order older run #41 MUST be ignored
    let (ooo_st, ooo_body) = send_webhook(
        &app,
        "selfl8",
        "whsec-test-123",
        "workflow_run",
        "deliv-wf-41",
        json!({
            "action": "completed",
            "workflow_run": {
                "id": 99,
                "name": "Build and Publish",
                "head_branch": "main",
                "head_sha": "000old",
                "run_number": 41,
                "status": "completed",
                "conclusion": "success"
            }
        }),
    )
    .await;
    assert_eq!(ooo_st, StatusCode::OK);
    assert!(ooo_body["deployment_id"].is_null());

    // 5. Duplicate delivery ID returns 409 replay_detected
    let (dup_st, _) = send_webhook(
        &app,
        "selfl8",
        "whsec-test-123",
        "workflow_run",
        "deliv-wf-43",
        json!({}),
    )
    .await;
    assert_eq!(dup_st, StatusCode::CONFLICT);

    // 6. Image-aware dry-run detects changed digest even with unchanged Git & disables zero-downtime for polling bot
    let dep1 = DeploymentRepo::create(
        &state.db.writer,
        NewDeployment {
            project_id: project.id.clone(),
            release_id: "rel-v1".to_owned(),
            commit_sha: Some("bbb222".to_owned()),
            previous_release_id: None,
            created_by: "test".to_owned(),
        },
    )
    .await
    .unwrap();
    DeploymentRepo::update_progress(
        &state.db.writer,
        &dep1.id,
        DeploymentProgress {
            state: "succeeded",
            commit_sha: Some("bbb222"),
            artifact_digest: None,
            release_path: None,
            health_result: Some("healthy"),
            error_message: None,
            build_log: None,
            finished: true,
        },
    )
    .await
    .unwrap();
    let old_digest = ResolvedImageDigest {
        service_name: "selfl8-server".to_owned(),
        image_ref: "ghcr.io/l8pygit/selfl8py-userbot:latest".to_owned(),
        digest: "sha256:old111".to_owned(),
    };
    DeploymentMetadataRepo::upsert(
        &state.db.writer,
        DeploymentMetadataRecord {
            deployment_id: dep1.id.clone(),
            phase: "ready".to_owned(),
            resolved_image_digests: vec![old_digest.clone()],
            previous_image_digests: Vec::new(),
            trigger_source: "workflow_run".to_owned(),
            ci_run_id: Some("101".to_owned()),
            ci_workflow: Some("Build and Publish".to_owned()),
            env_fingerprint: Some("fp1".to_owned()),
            duration_ms: Some(12000),
            updated_at: now_rfc3339(),
        },
    )
    .await
    .unwrap();

    fake_agent.set_image_digest("ghcr.io/l8pygit/selfl8py-userbot:latest", "sha256:new222");
    let (dry_st, dry_body) = send_cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/selfl8/deploy/dry-run",
        None,
    )
    .await;
    assert_eq!(dry_st, StatusCode::OK);
    let report: DeployDryRunReport = serde_json::from_value(dry_body).unwrap();
    assert!(report.image_changed_despite_same_git);
    assert!(report.polling_bot_guard);
    assert!(
        !report.zero_downtime_effective,
        "polling bot guard must block overlapping zero-downtime rollout"
    );

    // 7. Rollback pins the exact previous immutable image digest
    let dep2 = DeploymentRepo::create(
        &state.db.writer,
        NewDeployment {
            project_id: project.id.clone(),
            release_id: "rel-v2".to_owned(),
            commit_sha: Some("ccc333".to_owned()),
            previous_release_id: Some("rel-v1".to_owned()),
            created_by: "test".to_owned(),
        },
    )
    .await
    .unwrap();
    DeploymentMetadataRepo::upsert(
        &state.db.writer,
        DeploymentMetadataRecord {
            deployment_id: dep2.id.clone(),
            phase: "ready".to_owned(),
            resolved_image_digests: vec![ResolvedImageDigest {
                service_name: "selfl8-server".to_owned(),
                image_ref: "ghcr.io/l8pygit/selfl8py-userbot:latest".to_owned(),
                digest: "sha256:new222".to_owned(),
            }],
            previous_image_digests: vec![old_digest.clone()],
            trigger_source: "workflow_run".to_owned(),
            ci_run_id: None,
            ci_workflow: None,
            env_fingerprint: Some("fp1".to_owned()),
            duration_ms: Some(15000),
            updated_at: now_rfc3339(),
        },
    )
    .await
    .unwrap();

    let (rb_st, rb_body) = send_cli_json(
        &app,
        Method::POST,
        &format!("/api/v1/deployments/{}/rollback-digest", dep2.id),
        None,
    )
    .await;
    assert_eq!(rb_st, StatusCode::OK, "body={rb_body}");
    assert_eq!(rb_body["database_migrations_preserved"], true);
    let pinned = fake_agent.pinned_digests();
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].1, "rel-v1");
    assert_eq!(pinned[0].2[0].digest, "sha256:old111");
}
