use std::sync::Arc;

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
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;

fn cli_req(method: Method, uri: &str, body: Option<serde_json::Value>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    let body = if let Some(val) = body {
        b = b.header("content-type", "application/json");
        Body::from(val.to_string())
    } else {
        Body::empty()
    };
    let mut req = b.body(body).unwrap();
    req.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    req
}

#[tokio::test]
async fn online_sqlite_backup_passes_restore_drill_and_rejects_tampering_stale_plans_and_volumes() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("rustops.db");
    let db = DbPools::connect(&db_path).await.unwrap();
    let agent = Arc::new(FakeAgentClient::new());
    let events = Arc::new(EventBus::new());
    let jobs = JobRunner::new(db.clone(), agent.clone(), (*events).clone());

    let state = Arc::new(AppState {
        db: db.clone(),
        agent,
        events,
        jobs,
        cipher: SecretsCipher::ephemeral(),
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig {
            db_path,
            ..ServerConfig::default()
        },
    });
    let app = build_router(state);

    // 1. Create WAL-safe online SQLite backup
    let create_resp = app
        .clone()
        .oneshot(cli_req(
            Method::POST,
            "/api/v1/backups",
            Some(json!({ "label": "nightly-panel" })),
        ))
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: serde_json::Value =
        serde_json::from_slice(&create_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let backup_id = created["backup"]["id"].as_str().unwrap().to_owned();
    let artifact_path = created["backup"]["artifact_path"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(created["backup"]["size_bytes"].as_i64().unwrap() > 0);

    // 2. Isolated restore drill MUST succeed
    let verify_resp = app
        .clone()
        .oneshot(cli_req(
            Method::POST,
            &format!("/api/v1/backups/{backup_id}/verify-restore"),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(verify_resp.status(), StatusCode::OK);
    let ver_json: serde_json::Value =
        serde_json::from_slice(&verify_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(ver_json["verified"], true);
    assert_eq!(ver_json["backup"]["restore_verified"], true);

    // 3. Tampering artifact MUST fail checksum verification (422)
    std::fs::write(&artifact_path, b"corrupted").unwrap();
    let bad_verify = app
        .clone()
        .oneshot(cli_req(
            Method::POST,
            &format!("/api/v1/backups/{backup_id}/verify-restore"),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(bad_verify.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // 4. Stale/expired cleanup plan MUST be rejected with 409 Conflict
    let stale_plan_resp = app
        .clone()
        .oneshot(cli_req(
            Method::POST,
            "/api/v1/cleanup/plan",
            Some(json!({ "ttl_minutes": -5 })),
        ))
        .await
        .unwrap();
    let stale_json: serde_json::Value = serde_json::from_slice(
        &stale_plan_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let stale_id = stale_json["plan"]["id"].as_str().unwrap().to_owned();

    let exec_stale = app
        .clone()
        .oneshot(cli_req(
            Method::POST,
            "/api/v1/cleanup/execute",
            Some(json!({ "plan_id": stale_id, "confirm": true })),
        ))
        .await
        .unwrap();
    assert_eq!(exec_stale.status(), StatusCode::CONFLICT);

    // 5. Cleanup plan targeting a Docker volume MUST be rejected with 403 Forbidden
    let vol_plan_resp = app
        .clone()
        .oneshot(cli_req(
            Method::POST,
            "/api/v1/cleanup/plan",
            Some(json!({
                "extra_items": [{
                    "id": "v1",
                    "kind": "docker_volume",
                    "path_or_target": "pgdata",
                    "estimated_bytes": 1000,
                    "risk": "high",
                    "reason": "test",
                    "protected": false
                }]
            })),
        ))
        .await
        .unwrap();
    let vol_json: serde_json::Value = serde_json::from_slice(
        &vol_plan_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let vol_id = vol_json["plan"]["id"].as_str().unwrap().to_owned();

    let exec_vol = app
        .oneshot(cli_req(
            Method::POST,
            "/api/v1/cleanup/execute",
            Some(json!({ "plan_id": vol_id, "confirm": true })),
        ))
        .await
        .unwrap();
    assert_eq!(exec_vol.status(), StatusCode::FORBIDDEN);
}
