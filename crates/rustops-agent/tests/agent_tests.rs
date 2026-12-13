use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use rustops_agent::{AgentServer, PolicyEngine};
use rustops_protocol::{
    AgentOperation, AgentResponse, FramingError, MAX_FRAME_BYTES, OperationState, PROTOCOL_VERSION,
    PolicyConfig, RpcErrorCode, RpcRequestEnvelope, RpcResponseEnvelope, Runtime, read_frame,
    write_frame,
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio_util::sync::CancellationToken;

fn current_uid() -> u32 {
    unsafe { libc::geteuid() }
}

fn make_request(id: &str, op: AgentOperation) -> RpcRequestEnvelope {
    RpcRequestEnvelope {
        version: PROTOCOL_VERSION,
        request_id: id.to_owned(),
        actor: "test-admin".to_owned(),
        timeout_secs: Some(5),
        operation: op,
    }
}

#[test]
fn protected_unit_denied_even_if_configured_in_allowlist() {
    let mut cfg = PolicyConfig::strict_deny_default();
    cfg.protected.extra_deny_systemd = vec!["critical-db.service".into()];
    cfg.protected.extra_deny_docker_prefixes = vec!["infra-".into()];
    cfg.adopt_boundaries.allow_systemd_patterns = vec![
        "sshd.service".into(),
        "rustops-agent.service".into(),
        "critical-db.service".into(),
        "myapp.service".into(),
        "worker-*".into(),
    ];
    cfg.adopt_boundaries.allow_docker_names = vec!["*".into()];
    cfg.adopt_boundaries.allow_supervisor_programs = vec!["celery-*".into()];

    let engine = PolicyEngine::new(cfg, false);

    for protected_unit in [
        "sshd.service",
        "sshd",
        "ssh.service",
        "ssh",
        "rustops-agent.service",
        "rustops-agent",
        "rustops.service",
        "ufw.service",
        "ufw",
        "nftables.service",
        "iptables-persistent.service",
        "docker.service",
        "docker.socket",
        "containerd.service",
        "systemd-journald.service",
        "dbus.service",
        "networking.service",
        "NetworkManager.service",
        "critical-db.service",
        "critical-db",
    ] {
        let err = engine
            .evaluate_target(Runtime::Systemd, protected_unit)
            .expect_err("protected systemd unit must be denied");
        assert_eq!(
            err.code,
            RpcErrorCode::ProtectedService,
            "expected ProtectedService for {protected_unit}"
        );
    }

    assert!(
        engine
            .evaluate_target(Runtime::Systemd, "myapp.service")
            .is_ok()
    );
    assert!(
        engine
            .evaluate_target(Runtime::Systemd, "worker-email.service")
            .is_ok()
    );
    assert_eq!(
        engine
            .evaluate_target(Runtime::Systemd, "other.service")
            .unwrap_err()
            .code,
        RpcErrorCode::PolicyDenied
    );

    // Docker immutable & extra prefix
    assert_eq!(
        engine
            .evaluate_target(Runtime::Docker, "rustops-postgres")
            .unwrap_err()
            .code,
        RpcErrorCode::ProtectedService
    );
    assert_eq!(
        engine
            .evaluate_target(Runtime::Docker, "infra-redis")
            .unwrap_err()
            .code,
        RpcErrorCode::ProtectedService
    );
    assert!(engine.evaluate_target(Runtime::Docker, "web-app").is_ok());

    // Supervisor
    assert!(
        engine
            .evaluate_target(Runtime::Supervisor, "celery-default")
            .is_ok()
    );
    assert_eq!(
        engine
            .evaluate_target(Runtime::Supervisor, "other-proc")
            .unwrap_err()
            .code,
        RpcErrorCode::PolicyDenied
    );

    // Python / Native always denied
    assert_eq!(
        engine
            .evaluate_target(Runtime::Python, "app.py")
            .unwrap_err()
            .code,
        RpcErrorCode::PolicyDenied
    );
    assert_eq!(
        engine
            .evaluate_target(Runtime::Native, "mybin")
            .unwrap_err()
            .code,
        RpcErrorCode::PolicyDenied
    );

    // Input hygiene rejections
    assert_eq!(
        engine
            .evaluate_target(Runtime::Systemd, "")
            .unwrap_err()
            .code,
        RpcErrorCode::InvalidRequest
    );
    assert_eq!(
        engine
            .evaluate_target(Runtime::Systemd, "myapp\0.service")
            .unwrap_err()
            .code,
        RpcErrorCode::InvalidRequest
    );
    assert_eq!(
        engine
            .evaluate_target(Runtime::Systemd, "foo/bar.service")
            .unwrap_err()
            .code,
        RpcErrorCode::InvalidRequest
    );
    assert_eq!(
        engine
            .evaluate_target(Runtime::Systemd, " myapp.service ")
            .unwrap_err()
            .code,
        RpcErrorCode::InvalidRequest
    );
}

#[test]
fn strict_deny_mode_blocks_allowed_targets_but_still_flags_protected() {
    let mut cfg = PolicyConfig::strict_deny_default();
    cfg.adopt_boundaries.allow_systemd_patterns = vec!["myapp.service".into()];
    let engine = PolicyEngine::new(cfg, true);

    assert_eq!(
        engine
            .evaluate_target(Runtime::Systemd, "sshd.service")
            .unwrap_err()
            .code,
        RpcErrorCode::ProtectedService
    );
    assert_eq!(
        engine
            .evaluate_target(Runtime::Systemd, "myapp.service")
            .unwrap_err()
            .code,
        RpcErrorCode::PolicyDenied
    );
}

#[test]
fn symlink_escaping_allowed_root_is_rejected_and_regular_path_allowed() {
    let tmp = TempDir::new().unwrap();
    let allowed = tmp.path().join("allowed");
    let nested = allowed.join("stack-a");
    fs::create_dir_all(&nested).unwrap();

    let valid_compose = nested.join("docker-compose.yml");
    fs::write(&valid_compose, "services: {}\n").unwrap();

    let escape_leaf = allowed.join("escape");
    symlink("/etc/passwd", &escape_leaf).unwrap();

    let escape_dir = allowed.join("dir_link");
    symlink("/etc", &escape_dir).unwrap();

    let dangling_link = allowed.join("dangling");
    symlink("/nonexistent/target/file", &dangling_link).unwrap();

    let mut cfg = PolicyConfig::strict_deny_default();
    cfg.adopt_boundaries.allow_compose_roots = vec![allowed.clone()];
    let engine = PolicyEngine::new(cfg, false);

    // Valid non-symlink compose path succeeds
    let canonical = engine
        .validate_path_within_roots(&valid_compose, std::slice::from_ref(&allowed))
        .expect("regular file under allowed root should succeed");
    assert!(canonical.starts_with(fs::canonicalize(&allowed).unwrap()));
    assert!(
        engine
            .evaluate_target(Runtime::Compose, &valid_compose.to_string_lossy())
            .is_ok()
    );

    // Valid symlink to /etc/passwd rejected
    let err = engine
        .validate_path_within_roots(&escape_leaf, std::slice::from_ref(&allowed))
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::PolicyDenied);

    // Intermediate symlink component rejected
    let err = engine
        .validate_path_within_roots(&escape_dir.join("passwd"), std::slice::from_ref(&allowed))
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::PolicyDenied);

    // Dangling symlink rejected
    let err = engine
        .validate_path_within_roots(&dangling_link, std::slice::from_ref(&allowed))
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::PolicyDenied);

    // Traversal '..' rejected
    let traversal = allowed.join("stack-a/../stack-a/docker-compose.yml");
    let err = engine
        .evaluate_target(Runtime::Compose, &traversal.to_string_lossy())
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::PolicyDenied);

    // Empty / nonexistent roots rejected
    let err = engine
        .validate_path_within_roots(&valid_compose, &[PathBuf::from("/nonexistent/root/path")])
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::PolicyDenied);
}

#[tokio::test]
async fn agent_socket_serves_ping_hostinfo_policy_and_rejects_unauthorized_uid() {
    let tmp = TempDir::new().unwrap();
    let sock_ok = tmp.path().join("ok.sock");
    let sock_denied = tmp.path().join("denied.sock");

    let mut cfg = PolicyConfig::strict_deny_default();
    cfg.adopt_boundaries.allow_systemd_patterns = vec!["myapp.service".into()];
    let policy = Arc::new(RwLock::new(
        PolicyEngine::new(cfg, false).with_loaded_from("/etc/rustops/policy.toml"),
    ));

    let shutdown = CancellationToken::new();

    let server_ok = AgentServer::bind(&sock_ok, Arc::clone(&policy), vec![current_uid()]).unwrap();
    let ops = server_ok.ops();
    let op_token = ops.register("op-123", Some("running check".into()));
    let h_ok = tokio::spawn(server_ok.serve(shutdown.clone()));

    let server_denied =
        AgentServer::bind(&sock_denied, Arc::clone(&policy), vec![u32::MAX - 1]).unwrap();
    let h_denied = tokio::spawn(server_denied.serve(shutdown.clone()));

    // Authorized client flow
    let mut stream = UnixStream::connect(&sock_ok).await.unwrap();

    // Ping
    write_frame(
        &mut stream,
        &make_request("req-1", AgentOperation::Ping),
        MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
    assert_eq!(resp.request_id, "req-1");
    match resp.result.unwrap() {
        AgentResponse::Pong {
            protocol_version, ..
        } => assert_eq!(protocol_version, PROTOCOL_VERSION),
        other => panic!("unexpected response: {other:?}"),
    }

    // HostInfo
    write_frame(
        &mut stream,
        &make_request("req-2", AgentOperation::HostInfo),
        MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
    match resp.result.unwrap() {
        AgentResponse::HostInfo(info) => {
            assert!(!info.hostname.is_empty());
            assert!(!info.os_pretty.is_empty());
            assert!(!info.kernel.is_empty());
            assert!(!info.arch.is_empty());
            assert!(info.cpu_count >= 1);
            assert!(info.mem_total_bytes > 0);
            assert!(info.disk_root_total_bytes > 0);
        }
        other => panic!("unexpected response: {other:?}"),
    }

    // PolicySummary
    write_frame(
        &mut stream,
        &make_request("req-3", AgentOperation::PolicySummary),
        MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
    match resp.result.unwrap() {
        AgentResponse::PolicySummary(summary) => {
            assert_eq!(summary.schema_version, 1);
            assert_eq!(summary.loaded_from, "/etc/rustops/policy.toml");
            assert!(!summary.strict_deny_mode);
            assert_eq!(summary.allow_systemd_count, 1);
        }
        other => panic!("unexpected response: {other:?}"),
    }

    // CheckTargetPolicy: allowed, denied, protected
    write_frame(
        &mut stream,
        &make_request(
            "req-4",
            AgentOperation::CheckTargetPolicy {
                runtime: Runtime::Systemd,
                target: "myapp.service".into(),
            },
        ),
        MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
    assert!(matches!(
        resp.result.unwrap(),
        AgentResponse::PolicyDecision { allowed: true, .. }
    ));

    write_frame(
        &mut stream,
        &make_request(
            "req-5",
            AgentOperation::CheckTargetPolicy {
                runtime: Runtime::Systemd,
                target: "unlisted.service".into(),
            },
        ),
        MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
    assert!(matches!(
        resp.result.unwrap(),
        AgentResponse::PolicyDecision { allowed: false, .. }
    ));

    write_frame(
        &mut stream,
        &make_request(
            "req-6",
            AgentOperation::CheckTargetPolicy {
                runtime: Runtime::Systemd,
                target: "sshd.service".into(),
            },
        ),
        MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
    assert_eq!(
        resp.result.unwrap_err().code,
        RpcErrorCode::ProtectedService
    );

    // OperationStatus & CancelOperation
    write_frame(
        &mut stream,
        &make_request(
            "req-7",
            AgentOperation::OperationStatus {
                op_id: "op-123".into(),
            },
        ),
        MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
    match resp.result.unwrap() {
        AgentResponse::OperationStatus(st) => assert_eq!(st.state, OperationState::Pending),
        other => panic!("unexpected response: {other:?}"),
    }

    write_frame(
        &mut stream,
        &make_request(
            "req-8",
            AgentOperation::CancelOperation {
                op_id: "op-123".into(),
            },
        ),
        MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
    assert!(matches!(
        resp.result.unwrap(),
        AgentResponse::CancelAck {
            cancelled: true,
            ..
        }
    ));
    assert!(op_token.is_cancelled());

    // Unauthorized peer is dropped without response
    let mut denied_stream = UnixStream::connect(&sock_denied).await.unwrap();
    let _ = write_frame(
        &mut denied_stream,
        &make_request("req-unauth", AgentOperation::Ping),
        MAX_FRAME_BYTES,
    )
    .await;
    let mut buf = [0u8; 16];
    let read_res = tokio::time::timeout(Duration::from_secs(2), denied_stream.read(&mut buf))
        .await
        .expect("unauthorized socket should close promptly");
    match read_res {
        Ok(0) => {}
        Err(_) => {}
        Ok(n) => panic!("unexpected {n} bytes from unauthorized peer"),
    }

    shutdown.cancel();
    h_ok.await.unwrap().unwrap();
    h_denied.await.unwrap().unwrap();
}

#[tokio::test]
async fn agent_rejects_unsupported_protocol_version_unknown_op_and_bad_frames() {
    let tmp = TempDir::new().unwrap();
    let sock = tmp.path().join("agent.sock");
    let policy = Arc::new(RwLock::new(PolicyEngine::new(
        PolicyConfig::strict_deny_default(),
        true,
    )));
    let shutdown = CancellationToken::new();
    let server = AgentServer::bind(&sock, policy, vec![current_uid()]).unwrap();
    let handle = tokio::spawn(server.serve(shutdown.clone()));

    // Unsupported version & unknown op_id
    let mut stream = UnixStream::connect(&sock).await.unwrap();
    let bad_ver = RpcRequestEnvelope {
        version: 99,
        request_id: "req-ver".into(),
        actor: "admin".into(),
        timeout_secs: None,
        operation: AgentOperation::Ping,
    };
    write_frame(&mut stream, &bad_ver, MAX_FRAME_BYTES)
        .await
        .unwrap();
    let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
    assert_eq!(
        resp.result.unwrap_err().code,
        RpcErrorCode::UnsupportedVersion
    );

    write_frame(
        &mut stream,
        &make_request(
            "req-missing",
            AgentOperation::OperationStatus {
                op_id: "missing".into(),
            },
        ),
        MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
    assert_eq!(resp.result.unwrap_err().code, RpcErrorCode::NotFound);
    drop(stream);

    // Empty frame header (length 0, no body) -> best-effort InvalidRequest + immediate close
    let mut empty_stream = UnixStream::connect(&sock).await.unwrap();
    empty_stream.write_all(&0u32.to_be_bytes()).await.unwrap();
    empty_stream.flush().await.unwrap();
    let resp: RpcResponseEnvelope = tokio::time::timeout(
        Duration::from_secs(2),
        read_frame(&mut empty_stream, MAX_FRAME_BYTES),
    )
    .await
    .expect("must not block waiting for body")
    .unwrap();
    assert_eq!(resp.result.unwrap_err().code, RpcErrorCode::InvalidRequest);
    assert!(matches!(
        read_frame::<_, RpcResponseEnvelope>(&mut empty_stream, MAX_FRAME_BYTES).await,
        Err(FramingError::Eof)
    ));

    // Oversized frame header (MAX_FRAME_BYTES + 1, no body) -> FrameTooLarge + immediate close
    let mut large_stream = UnixStream::connect(&sock).await.unwrap();
    large_stream
        .write_all(&((MAX_FRAME_BYTES as u32) + 1).to_be_bytes())
        .await
        .unwrap();
    large_stream.flush().await.unwrap();
    let resp: RpcResponseEnvelope = tokio::time::timeout(
        Duration::from_secs(2),
        read_frame(&mut large_stream, MAX_FRAME_BYTES),
    )
    .await
    .expect("must not block waiting for oversized body")
    .unwrap();
    assert_eq!(resp.result.unwrap_err().code, RpcErrorCode::FrameTooLarge);
    assert!(matches!(
        read_frame::<_, RpcResponseEnvelope>(&mut large_stream, MAX_FRAME_BYTES).await,
        Err(FramingError::Eof)
    ));

    shutdown.cancel();
    handle.await.unwrap().unwrap();
}

#[test]
fn cli_check_policy_validates_and_rejects_invalid_toml() {
    let tmp = TempDir::new().unwrap();
    let valid_path = tmp.path().join("valid.toml");
    let invalid_path = tmp.path().join("invalid.toml");

    fs::write(
        &valid_path,
        r#"
schema_version = 1

[adopt_boundaries]
allow_systemd_patterns = ["myapp.service"]
"#,
    )
    .unwrap();

    fs::write(
        &invalid_path,
        r#"
schema_version = 1

[discovery]
follow_symlinks = true
"#,
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_rustops-agent");

    let ok_out = Command::new(bin)
        .args(["--check-policy", "--policy"])
        .arg(&valid_path)
        .output()
        .unwrap();
    assert!(
        ok_out.status.success(),
        "valid policy failed: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );

    let bad_out = Command::new(bin)
        .args(["--check-policy", "--policy"])
        .arg(&invalid_path)
        .output()
        .unwrap();
    assert!(!bad_out.status.success());
}

struct KillOnDrop(Option<std::process::Child>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[tokio::test]
async fn daemon_falls_back_to_strict_deny_and_reloads_on_sighup() {
    let tmp = TempDir::new().unwrap();
    let sock_path = tmp.path().join("daemon.sock");
    let policy_path = tmp.path().join("policy.toml");
    let bin = env!("CARGO_BIN_EXE_rustops-agent");

    // Start daemon with missing policy file -> strict_deny_mode = true
    let mut child_guard = KillOnDrop(Some(
        Command::new(bin)
            .args(["--socket"])
            .arg(&sock_path)
            .args(["--policy"])
            .arg(&policy_path)
            .spawn()
            .unwrap(),
    ));
    let child_pid = child_guard.0.as_ref().unwrap().id() as libc::pid_t;

    // Wait for socket to appear
    for _ in 0..50 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(sock_path.exists(), "daemon socket did not appear in time");

    let mut stream = UnixStream::connect(&sock_path).await.unwrap();
    write_frame(
        &mut stream,
        &make_request("r1", AgentOperation::PolicySummary),
        MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
    match resp.result.unwrap() {
        AgentResponse::PolicySummary(summary) => {
            assert!(summary.strict_deny_mode);
            assert_eq!(summary.allow_systemd_count, 0);
        }
        other => panic!("unexpected response: {other:?}"),
    }

    // Write valid policy and send SIGHUP -> strict_deny_mode = false
    fs::write(
        &policy_path,
        r#"
schema_version = 1

[adopt_boundaries]
allow_systemd_patterns = ["demo.service"]
"#,
    )
    .unwrap();
    let rc = unsafe { libc::kill(child_pid, libc::SIGHUP) };
    assert_eq!(rc, 0);

    // Poll briefly until SIGHUP reload takes effect
    let mut reloaded = false;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        write_frame(
            &mut stream,
            &make_request("r2", AgentOperation::PolicySummary),
            MAX_FRAME_BYTES,
        )
        .await
        .unwrap();
        let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
        if let Ok(AgentResponse::PolicySummary(summary)) = resp.result
            && !summary.strict_deny_mode
            && summary.allow_systemd_count == 1
        {
            reloaded = true;
            break;
        }
    }
    assert!(reloaded, "SIGHUP should have reloaded valid policy");

    // Write invalid policy and send SIGHUP -> previous policy must be kept
    fs::write(&policy_path, "schema_version = 99\n").unwrap();
    let rc = unsafe { libc::kill(child_pid, libc::SIGHUP) };
    assert_eq!(rc, 0);
    tokio::time::sleep(Duration::from_millis(100)).await;

    write_frame(
        &mut stream,
        &make_request("r3", AgentOperation::PolicySummary),
        MAX_FRAME_BYTES,
    )
    .await
    .unwrap();
    let resp: RpcResponseEnvelope = read_frame(&mut stream, MAX_FRAME_BYTES).await.unwrap();
    match resp.result.unwrap() {
        AgentResponse::PolicySummary(summary) => {
            assert!(!summary.strict_deny_mode);
            assert_eq!(summary.allow_systemd_count, 1);
        }
        other => panic!("unexpected response: {other:?}"),
    }

    // Graceful SIGTERM shutdown
    let rc = unsafe { libc::kill(child_pid, libc::SIGTERM) };
    assert_eq!(rc, 0);
    let mut child = child_guard.0.take().unwrap();
    let status = tokio::task::spawn_blocking(move || child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "daemon should exit cleanly on SIGTERM");
}

#[test]
fn protected_denylist_handles_case_and_ssh_socket_template_units() {
    let mut cfg = PolicyConfig::strict_deny_default();
    cfg.protected.extra_deny_systemd = vec!["Critical-DB.service".into()];
    cfg.protected.extra_deny_docker_prefixes = vec!["Infra-".into()];
    cfg.adopt_boundaries.allow_systemd_patterns = vec!["*".into()];
    cfg.adopt_boundaries.allow_docker_names = vec!["*".into()];
    let engine = PolicyEngine::new(cfg, false);

    for protected_unit in [
        "SSHD.service",
        "SSH.service",
        "networkmanager.service",
        "sshd.socket",
        "ssh.socket",
        "sshd@.service",
        "sshd@10.service",
        "ssh@.service",
        "critical-db.service",
        "CRITICAL-DB",
    ] {
        let err = engine
            .evaluate_target(Runtime::Systemd, protected_unit)
            .expect_err("case/socket/template protected unit must be denied");
        assert_eq!(
            err.code,
            RpcErrorCode::ProtectedService,
            "expected ProtectedService for {protected_unit}"
        );
    }

    for protected_docker in ["RUSTOPS-web", "RustOps-agent", "INFRA-cache", "infra-db"] {
        let err = engine
            .evaluate_target(Runtime::Docker, protected_docker)
            .expect_err("case-insensitive protected docker prefix must be denied");
        assert_eq!(
            err.code,
            RpcErrorCode::ProtectedService,
            "expected ProtectedService for {protected_docker}"
        );
    }
}

#[test]
fn symlinked_compose_root_is_rejected_even_when_target_uses_canonical_path() {
    let tmp = TempDir::new().unwrap();
    let real_stacks = tmp.path().join("real_stacks");
    let app_dir = real_stacks.join("myapp");
    fs::create_dir_all(&app_dir).unwrap();
    fs::write(app_dir.join("docker-compose.yml"), "services: {}\n").unwrap();

    let stacks_link = tmp.path().join("stacks_link");
    symlink(&real_stacks, &stacks_link).unwrap();

    let mut cfg = PolicyConfig::strict_deny_default();
    cfg.adopt_boundaries.allow_compose_roots = vec![stacks_link.clone()];
    let engine = PolicyEngine::new(cfg, false);

    // Target via symlinked root -> denied
    let via_symlink = stacks_link.join("myapp/docker-compose.yml");
    let err = engine
        .evaluate_target(Runtime::Compose, &via_symlink.to_string_lossy())
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::PolicyDenied);

    // Target via canonical path -> MUST ALSO be denied because configured root is a symlink
    let via_canonical = app_dir.join("docker-compose.yml");
    let err = engine
        .evaluate_target(Runtime::Compose, &via_canonical.to_string_lossy())
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::PolicyDenied);
}
