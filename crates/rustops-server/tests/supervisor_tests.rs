use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use http_body_util::BodyExt;
use rustops_server::agent_client::FakeAgentClient;
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, PeerInfo};
use rustops_server::config::ServerConfig;
use rustops_server::crypto::SecretsCipher;
use rustops_server::db::{AuditRepo, DbPools};
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

async fn setup_app() -> (TempDir, Arc<AppState>, axum::Router) {
    let dir = TempDir::new().unwrap();
    let db = DbPools::connect(&dir.path().join("supervisor.db"))
        .await
        .unwrap();
    let cipher = SecretsCipher::ephemeral();
    let agent = Arc::new(FakeAgentClient::new());
    let events = Arc::new(EventBus::new());
    let jobs =
        JobRunner::new(db.clone(), agent.clone(), (*events).clone()).with_cipher(cipher.clone());

    let state = Arc::new(AppState {
        db,
        agent,
        events,
        jobs,
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config: ServerConfig::default(),
    });
    let app = build_router(Arc::clone(&state));
    (dir, state, app)
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    authed: bool,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = if let Some(b) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(b.to_string())
    } else {
        Body::empty()
    };
    let mut req = builder.body(body).unwrap();
    if authed {
        req.extensions_mut().insert(PeerInfo::UnixCli { uid: 0 });
    }
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, val)
}

async fn spawn_remote_supervisor_http(expected_user: &str, expected_pass: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let expected_auth = format!(
        "Basic {}",
        BASE64.encode(format!("{expected_user}:{expected_pass}"))
    );

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let auth = expected_auth.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                let auth_ok = raw
                    .lines()
                    .any(|line| line.eq_ignore_ascii_case(&format!("Authorization: {auth}")));
                if !auth_ok {
                    let unauth = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(unauth.as_bytes()).await;
                    return;
                }

                let method = raw
                    .split_once("<methodName>")
                    .and_then(|(_, rest)| rest.split_once("</methodName>"))
                    .map(|(m, _)| m.to_owned())
                    .unwrap_or_default();

                let xml = match method.as_str() {
                    "supervisor.getAllProcessInfo" => {
                        r#"<?xml version='1.0'?><methodResponse><params><param><value><array><data>
                      <value><struct>
                        <member><name>name</name><value><string>remote-api</string></value></member>
                        <member><name>group</name><value><string>edge</string></value></member>
                        <member><name>state</name><value><int>200</int></value></member>
                        <member><name>statename</name><value><string>FATAL</string></value></member>
                        <member><name>pid</name><value><int>0</int></value></member>
                        <member><name>start</name><value><int>1000</int></value></member>
                        <member><name>stop</name><value><int>1001</int></value></member>
                        <member><name>now</name><value><int>2000</int></value></member>
                        <member><name>exitstatus</name><value><int>1</int></value></member>
                        <member><name>spawnerr</name><value><string>Exited too quickly</string></value></member>
                        <member><name>description</name><value><string>Exited too quickly (process log may have details)</string></value></member>
                        <member><name>stdout_logfile</name><value><string>/var/log/remote-api.log</string></value></member>
                        <member><name>stderr_logfile</name><value><string>/var/log/remote-api.err</string></value></member>
                      </struct></value>
                    </data></array></value></param></params></methodResponse>"#
                    }
                    "supervisor.getState" => {
                        r#"<methodResponse><params><param><value><struct><member><name>statecode</name><value><int>1</int></value></member><member><name>statename</name><value><string>RUNNING</string></value></member></struct></value></param></params></methodResponse>"#
                    }
                    "supervisor.getPID" => {
                        r#"<methodResponse><params><param><value><int>888</int></value></param></params></methodResponse>"#
                    }
                    "supervisor.getSupervisorVersion" => {
                        r#"<methodResponse><params><param><value><string>4.2.4</string></value></param></params></methodResponse>"#
                    }
                    "supervisor.tailProcessStderrLog" => {
                        r#"<methodResponse><params><param><value><array><data>
                      <value><string>fatal: PASSWORD=supersecret42 failed&#10;</string></value>
                      <value><int>37</int></value>
                      <value><boolean>0</boolean></value>
                    </data></array></value></param></params></methodResponse>"#
                    }
                    _ => {
                        r#"<methodResponse><params><param><value><boolean>1</boolean></value></param></params></methodResponse>"#
                    }
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    xml.len(),
                    xml
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    format!("http://{addr}")
}

#[tokio::test]
async fn supervisor_requires_auth_and_manages_local_remote_bulk_logs_and_configs() {
    let (_dir, state, app) = setup_app().await;

    // 1. Unauthenticated access rejected with 401.
    let (status, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/supervisor/overview",
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 2. Local overview returns seeded FakeAgent processes & summary.
    let (status, overview) =
        send_json(&app, Method::GET, "/api/v1/supervisor/overview", None, true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(overview["summary"]["total_instances"], 1);
    assert_eq!(overview["summary"]["online_instances"], 1);
    assert_eq!(overview["summary"]["running"], 1);
    assert_eq!(overview["summary"]["stopped"], 1);

    // 3. Start stopped local process, verify state transitions & audit entry.
    let (status, act) = send_json(
        &app,
        Method::POST,
        "/api/v1/supervisor/instances/local/action",
        Some(json!({ "action": "start", "target": "workers:worker-02" })),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(act["result"]["ok"], true);
    let procs = act["snapshot"]["processes"].as_array().unwrap();
    assert!(procs.iter().all(|p| p["statename"] == "RUNNING"));

    // 4. Local log tail redacts BOT_TOKEN secrets.
    let (status, logs) = send_json(
        &app,
        Method::GET,
        "/api/v1/supervisor/instances/local/processes/workers:worker-01/logs?stream=stdout&offset=0",
        None,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let log_text = logs["data"].as_str().unwrap();
    assert!(log_text.contains("[REDACTED]"));
    assert!(!log_text.contains("fake-secret-value"));

    // 5. Register a real HTTP remote supervisord instance with Basic Auth + verify password never exposed.
    let remote_url = spawn_remote_supervisor_http("ops", "topsecret99").await;

    // Test draft connection first (wrong password fails, right password succeeds).
    let (status, bad_draft) = send_json(
        &app,
        Method::POST,
        "/api/v1/supervisor/instances/test-draft",
        Some(json!({ "url": remote_url, "username": "ops", "password": "wrong" })),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bad_draft["ok"], false);

    let (status, ok_draft) = send_json(
        &app,
        Method::POST,
        "/api/v1/supervisor/instances/test-draft",
        Some(json!({ "url": remote_url, "username": "ops", "password": "topsecret99" })),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ok_draft["ok"], true);
    assert_eq!(ok_draft["process_count"], 1);

    let (status, created) = send_json(
        &app,
        Method::POST,
        "/api/v1/supervisor/instances",
        Some(json!({
            "name": "edge-eu-01",
            "url": remote_url,
            "username": "ops",
            "password": "topsecret99",
            "tags": "prod, edge"
        })),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let remote_id = created["instance"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["instance"]["has_password"], true);
    assert!(!created.to_string().contains("topsecret99"));

    // Register an unreachable instance to verify graceful partial degradation.
    let (status, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/supervisor/instances",
        Some(json!({
            "name": "offline-node",
            "url": "http://127.0.0.1:1/RPC2"
        })),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Overview aggregates local + remote + offline without failing.
    let (status, multi) =
        send_json(&app, Method::GET, "/api/v1/supervisor/overview", None, true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(multi["summary"]["total_instances"], 3);
    assert_eq!(multi["summary"]["online_instances"], 2);
    assert_eq!(multi["summary"]["failed"], 1);
    assert_eq!(multi["summary"]["total_processes"], 3);

    // Remote stderr log tail redacts PASSWORD=...
    let (status, remote_logs) = send_json(
        &app,
        Method::GET,
        &format!(
            "/api/v1/supervisor/instances/{remote_id}/processes/edge:remote-api/logs?stream=stderr"
        ),
        None,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(remote_logs["data"].as_str().unwrap().contains("[REDACTED]"));
    assert!(
        !remote_logs["data"]
            .as_str()
            .unwrap()
            .contains("supersecret42")
    );

    // Bulk action across local + remote instances.
    let (status, bulk) = send_json(
        &app,
        Method::POST,
        "/api/v1/supervisor/bulk-action",
        Some(json!({
            "action": "restart",
            "items": [
                { "instance_id": "local", "target": "workers:worker-01" },
                { "instance_id": remote_id, "target": "edge:remote-api" }
            ]
        })),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bulk["succeeded"], 2);
    assert_eq!(bulk["failed"], 0);

    // Local config CRUD + path traversal rejection.
    let (status, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/supervisor/configs/bad.ini",
        Some(json!({ "content": "[program:x]\n" })),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, written) = send_json(
        &app,
        Method::PUT,
        "/api/v1/supervisor/configs/demo-bot.conf",
        Some(json!({
            "content": "[program:demo-bot]\ncommand=/usr/bin/python3 bot.py\n",
            "apply_update": true
        })),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(written["filename"], "demo-bot.conf");
    assert_eq!(written["update_result"]["ok"], true);

    let (status, cfg_read) = send_json(
        &app,
        Method::GET,
        "/api/v1/supervisor/configs/demo-bot.conf",
        None,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cfg_read["config"]["programs"], json!(["demo-bot"]));

    let (status, _) = send_json(
        &app,
        Method::DELETE,
        "/api/v1/supervisor/configs/demo-bot.conf",
        None,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Built-in local instance cannot be deleted.
    let (status, _) = send_json(
        &app,
        Method::DELETE,
        "/api/v1/supervisor/instances/local",
        None,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Audit log recorded our mutations.
    let (audits, _total) = AuditRepo::list(&state.db.reader, 50, 0).await.unwrap();
    assert!(audits.iter().any(|a| a.action == "supervisor.start"));
    assert!(
        audits
            .iter()
            .any(|a| a.action == "supervisor.instance.create")
    );
    assert!(audits.iter().any(|a| a.action == "supervisor.bulk_restart"));
    assert!(audits.iter().any(|a| a.action == "supervisor.config.write"));
}
