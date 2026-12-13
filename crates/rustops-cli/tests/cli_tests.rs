use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use rustops_agent::{AgentServer, PolicyEngine};
use rustops_protocol::{JobState, PolicyConfig};
use rustops_server::agent_client::{AgentClient, UnixAgentClient};
use rustops_server::api::{AppState, build_router};
use rustops_server::auth::{LoginRateLimiter, hash_password};
use rustops_server::config::ServerConfig;
use rustops_server::db::{AuditRepo, DbPools, HostRepo, NewAuditEntry, UserRepo, new_id};
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use rustops_server::{AuthorizedUnixListener, serve_with_listeners};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

fn rustops_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_rustops"))
}

fn sibling_bin(name: &str) -> Option<PathBuf> {
    let exe = rustops_bin();
    let dir = exe.parent()?;
    let candidate = dir.join(name);
    candidate.is_file().then_some(candidate)
}

fn current_uid() -> u32 {
    let out = Command::new("id").arg("-u").output().expect("run `id -u`");
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse::<u32>()
        .unwrap()
}

async fn spawn_test_agent(socket_path: &Path) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let policy = Arc::new(RwLock::new(
        PolicyEngine::new(PolicyConfig::strict_deny_default(), true)
            .with_loaded_from("test-strict-deny"),
    ));
    let agent = AgentServer::bind(socket_path, policy, vec![current_uid()]).expect("bind agent");
    let shutdown = CancellationToken::new();
    let agent_shutdown = shutdown.clone();
    let handle = tokio::spawn(async move {
        agent.serve(agent_shutdown).await.expect("serve agent");
    });
    (shutdown, handle)
}

async fn spawn_in_process_server(
    db_path: &Path,
    agent_socket: &Path,
    cli_socket: &Path,
) -> (
    Arc<AppState>,
    SocketAddr,
    CancellationToken,
    tokio::task::JoinHandle<()>,
    tokio::task::JoinHandle<()>,
) {
    let db = DbPools::connect(db_path).await.expect("connect db");
    let agent: Arc<dyn AgentClient> = Arc::new(UnixAgentClient::new(agent_socket));
    let events = Arc::new(EventBus::new());
    let jobs = JobRunner::new(db.clone(), Arc::clone(&agent), (*events).clone());
    let reconcile = jobs.reconcile_on_startup().await.expect("reconcile");
    assert_eq!(reconcile.failed, 0);

    let tcp_listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
        .await
        .expect("bind tcp");
    let tcp_addr = tcp_listener.local_addr().expect("local tcp addr");
    let unix_listener =
        AuthorizedUnixListener::bind(cli_socket, vec![current_uid()]).expect("bind cli.sock");

    let config = ServerConfig {
        bind_addr: tcp_addr,
        db_path: db_path.to_path_buf(),
        agent_socket: agent_socket.to_path_buf(),
        cli_socket: cli_socket.to_path_buf(),
        ..ServerConfig::default()
    };

    let state = Arc::new(AppState {
        db,
        agent,
        events,
        jobs: jobs.clone(),
        cipher: rustops_server::crypto::SecretsCipher::ephemeral(),
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config,
    });

    let shutdown = CancellationToken::new();
    let runner_handle = jobs.spawn(shutdown.clone());
    let serve_state = Arc::clone(&state);
    let serve_shutdown = shutdown.clone();
    let server_handle = tokio::spawn(async move {
        serve_with_listeners(serve_state, tcp_listener, unix_listener, serve_shutdown)
            .await
            .expect("serve_with_listeners");
    });

    (state, tcp_addr, shutdown, runner_handle, server_handle)
}

async fn run_cli(args: Vec<String>) -> std::process::Output {
    tokio::task::spawn_blocking(move || {
        Command::new(rustops_bin())
            .args(&args)
            .output()
            .expect("execute rustops CLI")
    })
    .await
    .expect("join CLI task")
}

#[tokio::test]
async fn cli_status_and_doctor_work_against_live_server_and_agent_sockets() {
    let dir = TempDir::new().expect("create tempdir");
    let agent_sock = dir.path().join("agent.sock");
    let cli_sock = dir.path().join("cli.sock");
    let db_path = dir.path().join("rustops.db");

    let (agent_shutdown, agent_handle) = spawn_test_agent(&agent_sock).await;
    let (_state, _tcp_addr, srv_shutdown, runner_handle, server_handle) =
        spawn_in_process_server(&db_path, &agent_sock, &cli_sock).await;

    let sock_arg = cli_sock.to_string_lossy().into_owned();

    // 1. `rustops --socket <cli.sock> status --json`
    let status_out = run_cli(vec![
        "--socket".into(),
        sock_arg.clone(),
        "status".into(),
        "--json".into(),
    ])
    .await;
    assert!(
        status_out.status.success(),
        "status --json failed: {}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let status_json: Value =
        serde_json::from_slice(&status_out.stdout).expect("valid JSON from status --json");
    assert_eq!(status_json["agent"]["connected"], true);
    assert_eq!(status_json["policy"]["strict_deny_mode"], true);
    assert!(
        !status_json["host"]["hostname"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
    );

    // 2. Human-readable `status`
    let status_human = run_cli(vec!["--socket".into(), sock_arg.clone(), "status".into()]).await;
    assert!(status_human.status.success());
    let human_stdout = String::from_utf8_lossy(&status_human.stdout);
    assert!(
        human_stdout.contains("Agent:    connected"),
        "{human_stdout}"
    );

    // 3. `rustops --socket <cli.sock> doctor --async`
    let doctor_out = run_cli(vec![
        "--socket".into(),
        sock_arg.clone(),
        "doctor".into(),
        "--async".into(),
    ])
    .await;
    assert!(
        doctor_out.status.success(),
        "doctor --async failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&doctor_out.stdout),
        String::from_utf8_lossy(&doctor_out.stderr)
    );
    let doctor_stdout = String::from_utf8_lossy(&doctor_out.stdout);
    assert!(doctor_stdout.contains("[OK]"), "{doctor_stdout}");
    assert!(doctor_stdout.contains("succeeded"), "{doctor_stdout}");

    // 4. `rustops --socket <cli.sock> jobs list`
    let jobs_out = run_cli(vec![
        "--socket".into(),
        sock_arg,
        "jobs".into(),
        "list".into(),
    ])
    .await;
    assert!(
        jobs_out.status.success(),
        "jobs list failed: {}",
        String::from_utf8_lossy(&jobs_out.stderr)
    );
    let jobs_stdout = String::from_utf8_lossy(&jobs_out.stdout);
    assert!(jobs_stdout.contains("system.check"), "{jobs_stdout}");
    assert!(jobs_stdout.contains("succeeded"), "{jobs_stdout}");

    srv_shutdown.cancel();
    server_handle.await.unwrap();
    runner_handle.await.unwrap();
    agent_shutdown.cancel();
    agent_handle.await.unwrap();
}

#[tokio::test]
async fn cli_doctor_reports_clear_error_when_socket_missing() {
    let dir = TempDir::new().expect("create tempdir");
    let missing_sock = dir.path().join("does-not-exist.sock");

    let out = run_cli(vec![
        "--socket".into(),
        missing_sock.to_string_lossy().into_owned(),
        "doctor".into(),
    ])
    .await;

    assert!(
        !out.status.success(),
        "expected non-zero exit when socket is missing"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("does not exist"), "stderr={stderr}");
    assert!(stderr.contains("remediation:"), "stderr={stderr}");
    assert!(!stderr.contains("panicked"), "stderr={stderr}");
}

#[tokio::test]
async fn server_restart_preserves_users_jobs_host_and_audit() {
    if let Some(server_bin) = sibling_bin("rustops-server") {
        run_subprocess_restart_persistence_test(&server_bin).await;
    } else {
        run_in_process_restart_persistence_test().await;
    }
}

async fn run_subprocess_restart_persistence_test(server_bin: &Path) {
    let dir = TempDir::new().expect("create tempdir");
    let agent_sock = dir.path().join("agent.sock");
    let cli_sock = dir.path().join("cli.sock");
    let db_path = dir.path().join("persist.db");
    let config_path = dir.path().join("config.toml");

    // Reserve an ephemeral loopback port for the test server config.
    let probe = TcpListener::bind("127.0.0.1:0").await.expect("bind probe");
    let tcp_addr = probe.local_addr().expect("probe addr");
    drop(probe);

    let config_toml = format!(
        r#"bind_addr = "{tcp_addr}"
allow_non_loopback_bind = false
cookie_secure = false
allow_insecure_http_on_vpn = false
trusted_proxies = []
db_path = "{}"
agent_socket = "{}"
cli_socket = "{}"
session_idle_hours = 24
session_max_days = 7
"#,
        db_path.display(),
        agent_sock.display(),
        cli_sock.display(),
    );
    fs::write(&config_path, config_toml).expect("write config.toml");

    // 1. Run `rustops init-admin --username admin --password-stdin --config <config>`
    let admin_pass = "CorrectHorseBatteryStaple123!";
    let init_out = tokio::task::spawn_blocking({
        let config_path = config_path.clone();
        let admin_pass = admin_pass.to_owned();
        move || {
            let mut child = Command::new(rustops_bin())
                .args([
                    "init-admin",
                    "--username",
                    "admin",
                    "--password-stdin",
                    "--config",
                    config_path.to_str().unwrap(),
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn rustops init-admin");
            {
                use std::io::Write;
                let mut stdin = child.stdin.take().unwrap();
                stdin.write_all(admin_pass.as_bytes()).unwrap();
            }
            child.wait_with_output().expect("wait init-admin")
        }
    })
    .await
    .unwrap();
    assert!(
        init_out.status.success(),
        "rustops init-admin failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    // 2. Start agent and first `rustops-server serve` process.
    let (agent_shutdown, agent_handle) = spawn_test_agent(&agent_sock).await;
    let mut srv1 = Command::new(server_bin)
        .args(["serve", "--config", config_path.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rustops-server 1");

    wait_for_socket(&cli_sock).await;

    // 3. Run `rustops doctor --async` against first server.
    let sock_arg = cli_sock.to_string_lossy().into_owned();
    let doc_out = run_cli(vec![
        "--socket".into(),
        sock_arg.clone(),
        "doctor".into(),
        "--async".into(),
    ])
    .await;
    assert!(
        doc_out.status.success(),
        "doctor --async failed: {}",
        String::from_utf8_lossy(&doc_out.stderr)
    );

    // 4. Gracefully stop first `rustops-server` via SIGTERM.
    let _ = Command::new("kill")
        .args(["-TERM", &srv1.id().to_string()])
        .status();
    let status1 = tokio::task::spawn_blocking(move || srv1.wait().expect("wait srv1"))
        .await
        .unwrap();
    assert!(status1.success(), "first server did not exit cleanly");

    // Stop agent too so second server proves cached host snapshot persists in SQLite.
    agent_shutdown.cancel();
    agent_handle.await.unwrap();

    // 5. Restart `rustops-server serve` against the SAME SQLite DB file.
    let mut srv2 = Command::new(server_bin)
        .args(["serve", "--config", config_path.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rustops-server 2");

    wait_for_socket(&cli_sock).await;

    // 6. Verify jobs list still contains the succeeded system.check job.
    let jobs_out = run_cli(vec![
        "--socket".into(),
        sock_arg.clone(),
        "jobs".into(),
        "list".into(),
    ])
    .await;
    assert!(jobs_out.status.success());
    let jobs_stdout = String::from_utf8_lossy(&jobs_out.stdout);
    assert!(jobs_stdout.contains("system.check"), "{jobs_stdout}");
    assert!(jobs_stdout.contains("succeeded"), "{jobs_stdout}");

    // 7. Verify cached host snapshot is still served by status --json while agent is offline.
    let status_out = run_cli(vec![
        "--socket".into(),
        sock_arg,
        "status".into(),
        "--json".into(),
    ])
    .await;
    assert!(status_out.status.success());
    let status_json: Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(status_json["agent"]["connected"], false);
    assert!(
        !status_json["host"]["hostname"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "cached host snapshot should persist after restart: {status_json}"
    );

    // 8. Verify admin login succeeds over TCP HTTP against the restarted server,
    //    and audit_logs persist across restart.
    let (session_cookie, login_status) = http_login_tcp(tcp_addr, "admin", admin_pass).await;
    assert_eq!(login_status, StatusCode::OK);
    let audit_json = http_get_json_tcp(tcp_addr, "/api/v1/audit?limit=50", &session_cookie).await;
    let actions: Vec<&str> = audit_json["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert!(actions.contains(&"admin.init"), "actions={actions:?}");
    assert!(
        actions.contains(&"system.check.enqueued"),
        "actions={actions:?}"
    );
    assert!(actions.contains(&"system.check"), "actions={actions:?}");
    assert!(actions.contains(&"auth.login"), "actions={actions:?}");

    let _ = Command::new("kill")
        .args(["-TERM", &srv2.id().to_string()])
        .status();
    let _ = tokio::task::spawn_blocking(move || srv2.wait()).await;
}

async fn run_in_process_restart_persistence_test() {
    let dir = TempDir::new().expect("create tempdir");
    let agent_sock = dir.path().join("agent.sock");
    let cli_sock = dir.path().join("cli.sock");
    let db_path = dir.path().join("persist.db");

    let (agent_shutdown, agent_handle) = spawn_test_agent(&agent_sock).await;
    let (state1, _tcp1, srv1_shutdown, runner1, server1) =
        spawn_in_process_server(&db_path, &agent_sock, &cli_sock).await;

    let admin_pass = "CorrectHorseBatteryStaple123!";
    let pw_hash = hash_password(admin_pass).expect("hash password");
    let user = UserRepo::create_user(&state1.db.writer, "admin", &pw_hash, "admin")
        .await
        .expect("create admin");
    AuditRepo::record(
        &state1.db.writer,
        NewAuditEntry {
            actor: "admin".into(),
            actor_type: "cli".into(),
            action: "admin.init".into(),
            target_type: Some("user".into()),
            target_id: Some(user.id),
            result: "ok".into(),
            request_id: new_id(),
            details_json: json!({ "role": "admin" }),
        },
    )
    .await
    .expect("record admin.init");

    let sock_arg = cli_sock.to_string_lossy().into_owned();
    let doc_out = run_cli(vec![
        "--socket".into(),
        sock_arg.clone(),
        "doctor".into(),
        "--async".into(),
    ])
    .await;
    assert!(doc_out.status.success());

    srv1_shutdown.cancel();
    server1.await.unwrap();
    runner1.await.unwrap();
    state1.db.close().await;
    drop(state1);

    agent_shutdown.cancel();
    agent_handle.await.unwrap();

    // Restart server against the SAME SQLite DB file.
    let (state2, _tcp2, srv2_shutdown, runner2, server2) =
        spawn_in_process_server(&db_path, &agent_sock, &cli_sock).await;

    // 1. Admin login succeeds on restarted router.
    let app = build_router(Arc::clone(&state2));
    let login_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "username": "admin", "password": admin_pass }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login_resp.status(), StatusCode::OK);

    // 2. Jobs, hosts, and audit_logs persisted.
    let (jobs, total_jobs) = rustops_server::db::JobRepo::list_with_total(&state2.db.reader, 10, 0)
        .await
        .unwrap();
    assert_eq!(total_jobs, 1);
    assert_eq!(jobs[0].kind, "system.check");
    assert_eq!(jobs[0].state, JobState::Succeeded);

    let host = HostRepo::get_primary_host(&state2.db.reader)
        .await
        .unwrap()
        .expect("cached host snapshot persisted");
    assert!(!host.hostname.is_empty());

    let (audits, _) = AuditRepo::list(&state2.db.reader, 50, 0).await.unwrap();
    let actions: Vec<&str> = audits.iter().map(|a| a.action.as_str()).collect();
    assert!(actions.contains(&"admin.init"));
    assert!(actions.contains(&"system.check"));
    assert!(actions.contains(&"auth.login"));

    srv2_shutdown.cancel();
    server2.await.unwrap();
    runner2.await.unwrap();
    state2.db.close().await;
}

async fn wait_for_socket(sock: &Path) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if tokio::net::UnixStream::connect(sock).await.is_ok() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for socket {}",
            sock.display()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn http_login_tcp(addr: SocketAddr, username: &str, password: &str) -> (String, StatusCode) {
    let username = username.to_owned();
    let password = password.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut stream = TcpStream::connect(addr).expect("connect tcp");
        let body = json!({ "username": username, "password": password }).to_string();
        let req = format!(
            "POST /api/v1/auth/login HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8_lossy(&raw);
        let status_line = text.lines().next().unwrap_or("");
        let code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .unwrap_or("500")
            .parse()
            .unwrap_or(500);
        let mut session_cookie = String::new();
        for line in text.lines() {
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("set-cookie:")
                && let Some(val) = line.split_once(':').map(|(_, v)| v.trim())
                && let Some(pair) = val.split(';').next()
                && pair.starts_with("rustops_session=")
            {
                session_cookie = pair.to_owned();
            }
        }
        (session_cookie, StatusCode::from_u16(code).unwrap())
    })
    .await
    .unwrap()
}

async fn http_get_json_tcp(addr: SocketAddr, path: &str, cookie: &str) -> Value {
    let path = path.to_owned();
    let cookie = cookie.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut stream = TcpStream::connect(addr).expect("connect tcp");
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8_lossy(&raw);
        let (_, body) = text
            .split_once("\r\n\r\n")
            .expect("HTTP headers/body split");
        serde_json::from_str(body).expect("parse HTTP JSON body")
    })
    .await
    .unwrap()
}

#[test]
fn packaging_example_configs_parse_and_validate() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();

    let policy_raw = fs::read_to_string(repo_root.join("packaging/policy.example.toml"))
        .expect("read packaging/policy.example.toml");
    let policy = PolicyConfig::from_toml_str(&policy_raw).expect("parse policy.example.toml");
    assert_eq!(policy.schema_version, 1);
    assert!(!policy.discovery.follow_symlinks);
    assert!(!policy.build.enabled_on_host);

    let config_raw = fs::read_to_string(repo_root.join("packaging/config.example.toml"))
        .expect("read packaging/config.example.toml");
    let server_cfg = ServerConfig::from_toml_str(&config_raw).expect("parse config.example.toml");
    server_cfg
        .validate()
        .expect("config.example.toml passes validate()");
}
