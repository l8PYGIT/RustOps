use std::io::Cursor;
use std::path::PathBuf;
use std::str::FromStr;

use rustops_protocol::{
    AgentOperation, AgentResponse, FramingError, HostInfoSnapshot, JobState, MAX_FRAME_BYTES,
    OperationState, OperationStatusView, Ownership, PROTOCOL_VERSION, PolicyConfig,
    PolicyParseError, PolicySummaryView, RpcError, RpcErrorCode, RpcRequestEnvelope,
    RpcResponseEnvelope, Runtime, ServiceStatus, read_frame, write_frame,
};

#[tokio::test]
async fn roundtrip_rpc_envelope() {
    let req = RpcRequestEnvelope {
        version: PROTOCOL_VERSION,
        request_id: "01J00000000000000000000001".to_owned(),
        actor: "admin".to_owned(),
        timeout_secs: Some(15),
        operation: AgentOperation::CheckTargetPolicy {
            runtime: Runtime::Compose,
            target: "/srv/rustops/stacks/web".to_owned(),
        },
    };

    let mut wire = Vec::new();
    write_frame(&mut wire, &req, MAX_FRAME_BYTES)
        .await
        .expect("write request frame");

    let mut cursor = Cursor::new(wire);
    let decoded_req: RpcRequestEnvelope = read_frame(&mut cursor, MAX_FRAME_BYTES)
        .await
        .expect("read request frame");
    assert_eq!(decoded_req, req);
    assert_eq!(decoded_req.version, PROTOCOL_VERSION);

    let resp_ok = RpcResponseEnvelope {
        version: PROTOCOL_VERSION,
        request_id: req.request_id.clone(),
        result: Ok(AgentResponse::OperationStatus(OperationStatusView {
            op_id: "op-123".to_owned(),
            state: OperationState::Succeeded,
            progress_message: Some("done".to_owned()),
            finished_result: Some(serde_json::json!({ "ok": true })),
        })),
    };

    let mut resp_wire = Vec::new();
    write_frame(&mut resp_wire, &resp_ok, MAX_FRAME_BYTES)
        .await
        .expect("write response frame");
    let decoded_resp: RpcResponseEnvelope =
        read_frame(&mut Cursor::new(resp_wire), MAX_FRAME_BYTES)
            .await
            .expect("read response frame");
    assert_eq!(decoded_resp, resp_ok);

    let ping_req = RpcRequestEnvelope {
        version: PROTOCOL_VERSION,
        request_id: "01J00000000000000000000002".to_owned(),
        actor: "system".to_owned(),
        timeout_secs: None,
        operation: AgentOperation::Ping,
    };
    let mut ping_wire = Vec::new();
    write_frame(&mut ping_wire, &ping_req, MAX_FRAME_BYTES)
        .await
        .expect("write ping");
    let decoded_ping: RpcRequestEnvelope = read_frame(&mut Cursor::new(ping_wire), MAX_FRAME_BYTES)
        .await
        .expect("read ping");
    assert_eq!(decoded_ping, ping_req);

    let host_resp = RpcResponseEnvelope {
        version: PROTOCOL_VERSION,
        request_id: ping_req.request_id,
        result: Ok(AgentResponse::HostInfo(HostInfoSnapshot {
            hostname: "prod-1".to_owned(),
            os_pretty: "Ubuntu 24.04 LTS".to_owned(),
            kernel: "6.8.0".to_owned(),
            arch: "x86_64".to_owned(),
            cpu_count: 2,
            mem_total_bytes: 4_000_000_000,
            mem_available_bytes: 2_500_000_000,
            swap_total_bytes: 1_000_000_000,
            swap_used_bytes: 0,
            disk_root_total_bytes: 50_000_000_000,
            disk_root_used_bytes: 12_000_000_000,
        })),
    };
    let mut host_wire = Vec::new();
    write_frame(&mut host_wire, &host_resp, MAX_FRAME_BYTES)
        .await
        .expect("write host resp");
    let decoded_host: RpcResponseEnvelope =
        read_frame(&mut Cursor::new(host_wire), MAX_FRAME_BYTES)
            .await
            .expect("read host resp");
    assert_eq!(decoded_host, host_resp);

    let err_resp = RpcResponseEnvelope {
        version: PROTOCOL_VERSION,
        request_id: "01J00000000000000000000003".to_owned(),
        result: Err(RpcError {
            code: RpcErrorCode::ProtectedService,
            message: "sshd.service is protected".to_owned(),
        }),
    };
    let mut err_wire = Vec::new();
    write_frame(&mut err_wire, &err_resp, MAX_FRAME_BYTES)
        .await
        .expect("write err resp");
    let decoded_err: RpcResponseEnvelope = read_frame(&mut Cursor::new(err_wire), MAX_FRAME_BYTES)
        .await
        .expect("read err resp");
    assert_eq!(decoded_err, err_resp);

    let policy_resp = AgentResponse::PolicySummary(PolicySummaryView {
        schema_version: 1,
        loaded_from: "/etc/rustops/policy.toml".to_owned(),
        strict_deny_mode: false,
        allow_systemd_count: 2,
        allow_compose_roots: vec!["/srv/rustops/stacks".to_owned()],
        build_enabled_on_host: false,
    });
    let json = serde_json::to_string(&policy_resp).expect("serialize policy summary");
    let parsed: AgentResponse = serde_json::from_str(&json).expect("deserialize policy summary");
    assert_eq!(parsed, policy_resp);
}

#[tokio::test]
async fn rejects_zero_and_oversized_frames_before_reading_body() {
    // 0-length frame with NO trailing body bytes must return EmptyFrame, not UnexpectedEof.
    let zero_header = 0u32.to_be_bytes().to_vec();
    let err = read_frame::<_, RpcRequestEnvelope>(&mut Cursor::new(zero_header), MAX_FRAME_BYTES)
        .await
        .expect_err("zero frame must fail");
    assert!(matches!(err, FramingError::EmptyFrame), "got {err:?}");

    // Oversized frame (MAX_FRAME_BYTES + 1) with NO trailing body bytes must return TooLarge.
    let over_len = (MAX_FRAME_BYTES as u32) + 1;
    let over_header = over_len.to_be_bytes().to_vec();
    let err = read_frame::<_, RpcRequestEnvelope>(&mut Cursor::new(over_header), MAX_FRAME_BYTES)
        .await
        .expect_err("oversized frame must fail");
    assert!(
        matches!(
            err,
            FramingError::TooLarge {
                len,
                max_bytes
            } if len == over_len as usize && max_bytes == MAX_FRAME_BYTES
        ),
        "got {err:?}"
    );

    // u32::MAX header with NO trailing body bytes must return TooLarge without allocating ~4 GiB.
    let max_u32_header = u32::MAX.to_be_bytes().to_vec();
    let err =
        read_frame::<_, RpcRequestEnvelope>(&mut Cursor::new(max_u32_header), MAX_FRAME_BYTES)
            .await
            .expect_err("u32::MAX frame must fail");
    assert!(
        matches!(
            err,
            FramingError::TooLarge {
                len,
                max_bytes
            } if len == u32::MAX as usize && max_bytes == MAX_FRAME_BYTES
        ),
        "got {err:?}"
    );

    // Clean EOF at byte 0 returns Eof; partial header returns UnexpectedEof.
    let err =
        read_frame::<_, RpcRequestEnvelope>(&mut Cursor::new(Vec::<u8>::new()), MAX_FRAME_BYTES)
            .await
            .expect_err("empty reader should return Eof");
    assert!(matches!(err, FramingError::Eof), "got {err:?}");

    let err =
        read_frame::<_, RpcRequestEnvelope>(&mut Cursor::new(vec![0x00, 0x01]), MAX_FRAME_BYTES)
            .await
            .expect_err("partial header should return UnexpectedEof");
    assert!(matches!(err, FramingError::UnexpectedEof), "got {err:?}");

    // write_frame enforces max_bytes as well.
    let mut out = Vec::new();
    let err = write_frame(&mut out, &serde_json::json!({ "hello": "world" }), 4)
        .await
        .expect_err("write_frame exceeding max_bytes must fail");
    assert!(matches!(err, FramingError::TooLarge { .. }), "got {err:?}");
    assert!(out.is_empty());
}

#[test]
fn policy_rejects_follow_symlinks_true_and_unknown_schema_version() {
    let unknown_schema = r#"
schema_version = 99
"#;
    let err = PolicyConfig::from_toml_str(unknown_schema).expect_err("schema 99 must fail");
    assert!(
        matches!(err, PolicyParseError::UnsupportedSchemaVersion(99)),
        "got {err:?}"
    );

    let follow_symlinks = r#"
schema_version = 1

[discovery]
follow_symlinks = true
"#;
    let err =
        PolicyConfig::from_toml_str(follow_symlinks).expect_err("follow_symlinks=true must fail");
    assert!(
        matches!(err, PolicyParseError::FollowSymlinksForbidden),
        "got {err:?}"
    );

    let zero_frame = r#"
schema_version = 1

[rpc]
max_frame_bytes = 0
"#;
    let err = PolicyConfig::from_toml_str(zero_frame).expect_err("max_frame_bytes=0 must fail");
    assert!(
        matches!(err, PolicyParseError::InvalidMaxFrameBytes(0)),
        "got {err:?}"
    );

    let huge_frame = r#"
schema_version = 1

[rpc]
max_frame_bytes = 4194305
"#;
    let err =
        PolicyConfig::from_toml_str(huge_frame).expect_err("max_frame_bytes > 4MiB must fail");
    assert!(
        matches!(err, PolicyParseError::InvalidMaxFrameBytes(4_194_305)),
        "got {err:?}"
    );

    let zero_timeout = r#"
schema_version = 1

[rpc]
default_timeout_secs = 0
"#;
    let err = PolicyConfig::from_toml_str(zero_timeout).expect_err("default_timeout=0 must fail");
    assert!(
        matches!(err, PolicyParseError::InvalidDefaultTimeout(0)),
        "got {err:?}"
    );

    let valid_toml = r#"
schema_version = 1

[rpc]
allowed_peer_user = "rustops"
max_frame_bytes = 1048576
default_timeout_secs = 30

[protected]
extra_deny_systemd = ["postgresql.service"]
extra_deny_docker_prefixes = ["infra-"]

[adopt_boundaries]
allow_systemd_patterns = ["app-*.service"]
allow_compose_roots = ["/srv/rustops/stacks"]
allow_docker_names = ["web-*"]
allow_supervisor_programs = ["worker-*"]

[discovery]
allow_scan_roots = ["/srv/rustops"]
max_depth = 4
max_entries = 5000
follow_symlinks = false
scan_timeout_secs = 20

[build]
enabled_on_host = false
memory_max = "1024M"
cpu_quota = "100%"
tasks_max = 128
timeout_secs = 600
"#;
    let parsed = PolicyConfig::from_toml_str(valid_toml).expect("valid policy must parse");
    assert_eq!(parsed.schema_version, 1);
    assert_eq!(parsed.rpc.allowed_peer_user, "rustops");
    assert_eq!(parsed.rpc.max_frame_bytes, MAX_FRAME_BYTES);
    assert_eq!(parsed.rpc.default_timeout_secs, 30);
    assert!(!parsed.discovery.follow_symlinks);
    assert!(!parsed.build.enabled_on_host);
    assert_eq!(
        parsed.adopt_boundaries.allow_compose_roots,
        vec![PathBuf::from("/srv/rustops/stacks")]
    );

    let strict = PolicyConfig::strict_deny_default();
    assert_eq!(strict.schema_version, 1);
    assert!(!strict.discovery.follow_symlinks);
    assert!(!strict.build.enabled_on_host);
    assert!(strict.adopt_boundaries.allow_systemd_patterns.is_empty());
    assert!(strict.adopt_boundaries.allow_compose_roots.is_empty());
    assert!(strict.adopt_boundaries.allow_docker_names.is_empty());
    assert!(strict.adopt_boundaries.allow_supervisor_programs.is_empty());
    strict
        .validate()
        .expect("strict_deny_default must be valid");
}

#[test]
fn domain_enum_serde_and_display_roundtrip() {
    let runtimes = [
        (Runtime::Docker, "docker"),
        (Runtime::Compose, "compose"),
        (Runtime::Systemd, "systemd"),
        (Runtime::Python, "python"),
        (Runtime::Supervisor, "supervisor"),
        (Runtime::Native, "native"),
    ];
    for (variant, text) in runtimes {
        assert_eq!(variant.to_string(), text);
        assert_eq!(Runtime::from_str(text).unwrap(), variant);
        let json = serde_json::to_string(&variant).unwrap();
        assert_eq!(json, format!("\"{text}\""));
        assert_eq!(serde_json::from_str::<Runtime>(&json).unwrap(), variant);
    }
    assert!(Runtime::from_str("unknown_runtime").is_err());

    let ownerships = [
        (Ownership::Discovered, "discovered"),
        (Ownership::Adopted, "adopted"),
        (Ownership::Managed, "managed"),
        (Ownership::External, "external"),
        (Ownership::Archived, "archived"),
    ];
    for (variant, text) in ownerships {
        assert_eq!(variant.to_string(), text);
        assert_eq!(Ownership::from_str(text).unwrap(), variant);
        let json = serde_json::to_string(&variant).unwrap();
        assert_eq!(json, format!("\"{text}\""));
        assert_eq!(serde_json::from_str::<Ownership>(&json).unwrap(), variant);
    }
    assert!(Ownership::from_str("bogus").is_err());

    let job_states = [
        (JobState::Queued, "queued"),
        (JobState::Leased, "leased"),
        (JobState::Running, "running"),
        (JobState::Reconciling, "reconciling"),
        (JobState::Succeeded, "succeeded"),
        (JobState::Failed, "failed"),
        (JobState::Cancelled, "cancelled"),
    ];
    for (variant, text) in job_states {
        assert_eq!(variant.to_string(), text);
        assert_eq!(JobState::from_str(text).unwrap(), variant);
        let json = serde_json::to_string(&variant).unwrap();
        assert_eq!(json, format!("\"{text}\""));
        assert_eq!(serde_json::from_str::<JobState>(&json).unwrap(), variant);
    }
    assert!(JobState::from_str("pending").is_err());

    let statuses = [
        (ServiceStatus::Running, "running"),
        (ServiceStatus::Stopped, "stopped"),
        (ServiceStatus::Failed, "failed"),
        (ServiceStatus::Degraded, "degraded"),
        (ServiceStatus::Unknown, "unknown"),
    ];
    for (variant, text) in statuses {
        assert_eq!(variant.to_string(), text);
        assert_eq!(ServiceStatus::from_str(text).unwrap(), variant);
        let json = serde_json::to_string(&variant).unwrap();
        assert_eq!(json, format!("\"{text}\""));
        assert_eq!(
            serde_json::from_str::<ServiceStatus>(&json).unwrap(),
            variant
        );
    }
    assert!(ServiceStatus::from_str("paused").is_err());
}
