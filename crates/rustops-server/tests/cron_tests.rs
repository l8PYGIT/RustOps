use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use chrono::{Duration as ChronoDuration, Utc};
use http_body_util::BodyExt;
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, PeerInfo};
use rustops_server::config::ServerConfig;
use rustops_server::cron::CronScheduler;
use rustops_server::crypto::SecretsCipher;
use rustops_server::db::{CronRepo, DbPools};
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

async fn setup_app() -> (
    TempDir,
    axum::Router,
    DbPools,
    JobRunner,
    Arc<FakeAgentClient>,
    CancellationToken,
) {
    let tmp = TempDir::new().unwrap();
    let db = DbPools::connect(&tmp.path().join("rustops.db"))
        .await
        .unwrap();
    let agent = Arc::new(FakeAgentClient::new());
    let events = Arc::new(EventBus::new());
    let cipher = SecretsCipher::ephemeral();
    let jobs = JobRunner::new(db.clone(), agent.clone(), (*events).clone())
        .with_cipher(cipher.clone())
        .with_staging_root(tmp.path().join("staging"));

    let shutdown = CancellationToken::new();
    let _handle = jobs.clone().spawn(shutdown.clone());

    let state = Arc::new(AppState {
        db: db.clone(),
        agent: agent.clone(),
        events,
        jobs: jobs.clone(),
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig::default(),
    });
    (tmp, build_router(state), db, jobs, agent, shutdown)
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
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    panic!("job {job_id} did not finish in time");
}

#[tokio::test]
async fn cron_crud_preview_manual_run_scheduler_tick_and_backup_retention() {
    let (_tmp, app, db, jobs, _agent, shutdown) = setup_app().await;

    // 1. Preview valid & invalid schedules
    let (st, prev) = cli_json(
        &app,
        Method::POST,
        "/api/v1/cron-jobs/preview",
        Some(json!({ "schedule": "*/15 * * * *", "count": 5 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prev["next_runs"].as_array().unwrap().len(), 5);

    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/cron-jobs/preview",
        Some(json!({ "schedule": "invalid cron" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 2. Create project for cron targets
    let (st, proj) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "worker-app",
            "name": "Worker App",
            "working_dir": "/tmp/worker-app",
            "runtime": "docker"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let project_id = proj["project"]["id"].as_str().unwrap().to_owned();

    // Provision shared Postgres so backup retention can be tested
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/worker-app/database/apply",
        Some(json!({
            "db_mode": "shared_postgres",
            "provision_now": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 3. Create project_command cron job & trigger Run Now
    let (st, created) = cli_json(
        &app,
        Method::POST,
        "/api/v1/cron-jobs",
        Some(json!({
            "name": "Hourly Cleanup",
            "schedule": "@hourly",
            "action_kind": "project_command",
            "project_id": project_id,
            "payload_json": { "command": "echo cleanup-ok" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create cron failed: {created}");
    let cmd_cron_id = created["cron_job"]["id"].as_str().unwrap().to_owned();

    let (st, run_resp) = cli_json(
        &app,
        Method::POST,
        &format!("/api/v1/cron-jobs/{cmd_cron_id}/run"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let job = wait_job_finished(&app, run_resp["job"]["id"].as_str().unwrap()).await;
    assert_eq!(job["state"], "succeeded", "cron run failed: {job}");

    let (st, runs) = cli_json(
        &app,
        Method::GET,
        &format!("/api/v1/cron-jobs/{cmd_cron_id}/runs"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(runs["runs"][0]["status"], "succeeded");
    assert_eq!(runs["runs"][0]["trigger_kind"], "manual");

    // 4. Create postgres_backup cron job with retention_count = 2 and run 3 times
    let (st, pg_cron) = cli_json(
        &app,
        Method::POST,
        "/api/v1/cron-jobs",
        Some(json!({
            "name": "Nightly PG Backup",
            "schedule": "0 3 * * *",
            "action_kind": "postgres_backup",
            "project_id": project_id,
            "payload_json": { "retention_count": 2 }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create pg cron failed: {pg_cron}");
    let pg_cron_id = pg_cron["cron_job"]["id"].as_str().unwrap().to_owned();

    for _ in 0..3 {
        let (st, r) = cli_json(
            &app,
            Method::POST,
            &format!("/api/v1/cron-jobs/{pg_cron_id}/run"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::ACCEPTED);
        let j = wait_job_finished(&app, r["job"]["id"].as_str().unwrap()).await;
        assert_eq!(j["state"], "succeeded");
    }

    let (st, overview) = cli_json(&app, Method::GET, "/api/v1/infra/overview", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        overview["infra"]["backups"].as_array().unwrap().len(),
        2,
        "retention_count=2 must prune oldest postgres backup"
    );

    // 5. Scheduler tick_once dispatches due job and enforces overlap guard
    CronRepo::advance_next_run(
        &db.writer,
        &cmd_cron_id,
        Some(Utc::now() - ChronoDuration::minutes(2)),
    )
    .await
    .unwrap();
    let scheduler = CronScheduler::new(db.clone(), jobs.clone());
    let dispatched = scheduler.tick_once(Utc::now()).await.unwrap();
    assert_eq!(dispatched, 1);

    // Simulate active run and verify prevent_overlap skips
    CronRepo::create_run(
        &db.writer,
        &cmd_cron_id,
        None,
        "manual",
        "running",
        None,
        None,
        false,
    )
    .await
    .unwrap();
    CronRepo::advance_next_run(
        &db.writer,
        &cmd_cron_id,
        Some(Utc::now() - ChronoDuration::minutes(1)),
    )
    .await
    .unwrap();
    let skipped_dispatched = scheduler.tick_once(Utc::now()).await.unwrap();
    assert_eq!(skipped_dispatched, 0);

    // 6. Toggle disable and delete
    let (st, patched) = cli_json(
        &app,
        Method::PATCH,
        &format!("/api/v1/cron-jobs/{cmd_cron_id}"),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(patched["cron_job"]["enabled"], false);

    let (st, del) = cli_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/cron-jobs/{cmd_cron_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["deleted"], true);

    shutdown.cancel();
}
