use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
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
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

async fn setup_app() -> (
    TempDir,
    axum::Router,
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
    let staging = tmp.path().join("staging");
    let jobs = JobRunner::new(db.clone(), agent.clone(), (*events).clone())
        .with_cipher(cipher.clone())
        .with_staging_root(staging);

    let shutdown = CancellationToken::new();
    let _handle = jobs.clone().spawn(shutdown.clone());

    let state = Arc::new(AppState {
        db,
        agent: agent.clone(),
        events,
        jobs,
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig::default(),
    });
    (tmp, build_router(state), agent, shutdown)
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

async fn cli_binary(app: &axum::Router, uri: &str, bytes: Vec<u8>) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("content-type", "application/octet-stream")
        .body(Body::from(bytes))
        .unwrap();
    req.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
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
async fn connection_reveal_password_rotate_postgres_migrate_and_safe_drop() {
    let (_tmp, app, _agent, shutdown) = setup_app().await;

    // 1. Create a project and provision Shared PostgreSQL
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "billing-api",
            "name": "Billing API",
            "working_dir": "/tmp/billing-api",
            "runtime": "docker"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, wiz) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/billing-api/database/apply",
        Some(json!({
            "db_mode": "shared_postgres",
            "db_env_key": "DATABASE_URL",
            "provision_now": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "wizard failed: {wiz}");
    let db_name = wiz["provisioned"]["database"].as_str().unwrap().to_owned();

    // 2. Reveal cross-project connection string
    let (st, conn) = cli_json(
        &app,
        Method::GET,
        "/api/v1/projects/billing-api/database/connection",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let initial_url = conn["connection_url"].as_str().unwrap().to_owned();
    assert!(initial_url.contains("@rustops-postgres:5432/"));
    assert_eq!(conn["stack_reference"], "${{billing-api.DATABASE_URL}}");
    assert_eq!(conn["shared_network_required"], true);

    // 3. Rotate password and verify URL changed
    let (st, rot) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/billing-api/database/rotate-password",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "rotate failed: {rot}");
    let rotated_url = rot["connection_url"].as_str().unwrap().to_owned();
    assert_ne!(rotated_url, initial_url);
    assert!(rotated_url.contains("@rustops-postgres:5432/"));

    // 4. Migrate Shared Postgres -> Dedicated Postgres (durable async job)
    let (st, mig_resp) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects/billing-api/database/migrate-target",
        Some(json!({
            "target_mode": "dedicated_postgres",
            "stop_app": true,
            "redeploy_after": false
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::ACCEPTED,
        "migrate enqueue failed: {mig_resp}"
    );
    let job_id = mig_resp["job"]["id"].as_str().unwrap();
    let job = wait_job_finished(&app, job_id).await;
    assert_eq!(job["state"], "succeeded", "migration job failed: {job}");
    assert_eq!(job["result_json"]["source_mode"], "shared_postgres");
    assert_eq!(job["result_json"]["target_mode"], "dedicated_postgres");

    // Verify project now points to dedicated Postgres
    let (st, conn_after) = cli_json(
        &app,
        Method::GET,
        "/api/v1/projects/billing-api/database/connection",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(conn_after["db_mode"], "dedicated_postgres");
    assert!(
        conn_after["connection_url"]
            .as_str()
            .unwrap()
            .contains("@rustops-pg-billing-api:5432/")
    );

    // 5. Safe Drop: mismatched confirm_name must be rejected
    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/infra/postgres/drop",
        Some(json!({
            "container_name": "rustops-postgres",
            "db_name": db_name,
            "confirm_name": "wrong_name",
            "confirm": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Matching confirm_name succeeds and creates final backup
    let (st, dropped) = cli_json(
        &app,
        Method::POST,
        "/api/v1/infra/postgres/drop",
        Some(json!({
            "container_name": "rustops-postgres",
            "db_name": db_name,
            "confirm_name": db_name,
            "confirm": true,
            "backup_first": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "drop failed: {dropped}");
    assert_eq!(dropped["dropped"], true);
    let backup_file = dropped["backup_filename"].as_str().unwrap();

    // 6. Delete saved Postgres backup
    let (st, del) = cli_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/infra/postgres/backups/{backup_file}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "delete pg backup failed: {del}");
    assert_eq!(del["deleted"], true);

    shutdown.cancel();
}

#[tokio::test]
async fn sqlite_and_postgres_file_uploads_backup_restore_and_delete() {
    let (tmp, app, _agent, shutdown) = setup_app().await;

    let (st, _) = cli_json(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "slug": "notes-app",
            "name": "Notes App",
            "working_dir": "/tmp/notes-app",
            "runtime": "docker"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 1. Invalid SQLite upload rejected immediately
    let (st, err) = cli_binary(
        &app,
        "/api/v1/projects/notes-app/database/upload-sqlite?path=/data/notes.db",
        b"definitely not sqlite".to_vec(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400: {err}");

    // 2. Valid SQLite 3 binary accepted, sets db_mode=sqlite + DATABASE_URL, cleans staging file
    let mut sqlite_bytes = vec![0u8; 4096];
    sqlite_bytes[..16].copy_from_slice(b"SQLite format 3\0");
    let (st, up) = cli_binary(
        &app,
        "/api/v1/projects/notes-app/database/upload-sqlite?path=/data/notes.db&format=file",
        sqlite_bytes,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "sqlite upload failed: {up}");
    assert_eq!(up["imported"], true);
    assert_eq!(up["project"]["db_mode"], "sqlite");
    assert_eq!(up["env_value"], "file:/data/notes.db");
    assert_eq!(up["volume_name"], "rustops_sqlite_notes_app");

    // Ensure staging uploads dir has zero leftover files
    let uploads_dir = tmp.path().join("staging").join("uploads");
    if uploads_dir.exists() {
        let count = std::fs::read_dir(&uploads_dir).unwrap().count();
        assert_eq!(count, 0, "staged upload file must be deleted after RPC");
    }

    // 3. SQLite backup, restore & delete
    let (st, bkp) = cli_json(
        &app,
        Method::POST,
        "/api/v1/infra/sqlite/backup",
        Some(json!({
            "project_slug": "notes-app",
            "db_path": "/data/notes.db"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "sqlite backup failed: {bkp}");
    let sq_file = bkp["backup"]["filename"].as_str().unwrap();

    let (st, rst) = cli_json(
        &app,
        Method::POST,
        "/api/v1/infra/sqlite/restore",
        Some(json!({
            "project_slug": "notes-app",
            "backup_filename": sq_file,
            "db_path": "/data/notes.db",
            "confirm": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "sqlite restore failed: {rst}");
    assert_eq!(rst["restored"], true);

    let (st, del) = cli_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/infra/sqlite/backups/{sq_file}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "sqlite delete failed: {del}");

    // 4. Upload PostgreSQL .dump directly onto project (auto-provisions shared Postgres & imports)
    let (st, pg_up) = cli_binary(
        &app,
        "/api/v1/projects/notes-app/database/upload-postgres?filename=seed.dump&target_mode=shared_postgres",
        b"PGDMP\x01\x0e\x00fake-dump-payload".to_vec(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "postgres upload failed: {pg_up}");
    assert_eq!(pg_up["imported"], true);
    assert_eq!(pg_up["project"]["db_mode"], "shared_postgres");

    shutdown.cancel();
}
