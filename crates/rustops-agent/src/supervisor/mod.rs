use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use rustops_protocol::supervisor::{
    FAULT_ALREADY_STARTED, FAULT_NOT_RUNNING, build_xmlrpc_call, decode_http_response,
    extract_conf_programs, parse_all_process_info, parse_daemon_state, parse_process_info,
    parse_reload_config_result, parse_tail_log_result, parse_xmlrpc_response,
    validate_supervisor_config_filename, validate_supervisor_signal,
    validate_supervisor_target_name,
};
use rustops_protocol::{
    RpcError, RpcErrorCode, SupervisorActionKind, SupervisorActionResult, SupervisorConfigFile,
    SupervisorConfigFileSummary, SupervisorDaemonInfo, SupervisorLogChunk, SupervisorLogStream,
    SupervisorProcessInfo, SupervisorSnapshot, XmlRpcFault, XmlRpcValue,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};

use crate::policy_engine::{PolicyEngine, glob_match};

const DEFAULT_SUPERVISOR_SOCKETS: &[&str] = &[
    "/run/supervisor.sock",
    "/var/run/supervisor.sock",
    "/run/supervisord.sock",
    "/var/run/supervisord.sock",
];

const DEFAULT_SUPERVISOR_CONFS: &[&str] =
    &["/etc/supervisor/supervisord.conf", "/etc/supervisord.conf"];

const DEFAULT_CONF_DIRS: &[&str] = &["/etc/supervisor/conf.d", "/etc/supervisord.d"];

const MAX_XMLRPC_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CONFIG_FILE_BYTES: usize = 256 * 1024;
const SNAPSHOT_CALL_TIMEOUT: Duration = Duration::from_secs(6);
const ACTION_CALL_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone)]
pub enum LocalSupervisorEndpoint {
    Unix(PathBuf),
    LoopbackHttp {
        addr: String,
        path: String,
        auth_header: Option<String>,
    },
}

impl LocalSupervisorEndpoint {
    pub fn display_endpoint(&self) -> String {
        match self {
            Self::Unix(p) => format!("unix://{}", p.display()),
            Self::LoopbackHttp { addr, path, .. } => format!("http://{addr}{path}"),
        }
    }
}

#[derive(Debug)]
enum SupervisorCallError {
    Transport(String),
    Fault(XmlRpcFault),
}

impl SupervisorCallError {
    fn to_rpc_error(&self) -> RpcError {
        match self {
            Self::Transport(msg) => RpcError {
                code: RpcErrorCode::RuntimeError,
                message: msg.clone(),
            },
            Self::Fault(f) => RpcError {
                code: RpcErrorCode::RuntimeError,
                message: f.to_string(),
            },
        }
    }
}

fn validate_explicit_socket_path(raw: &str) -> Result<PathBuf, RpcError> {
    let trimmed = raw.trim();
    let path_str = trimmed.strip_prefix("unix://").unwrap_or(trimmed);
    if path_str.is_empty()
        || path_str.contains('\0')
        || path_str.chars().any(|c| c.is_control())
        || path_str.contains("..")
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("invalid supervisor socket path '{raw}'"),
        });
    }
    #[cfg(not(test))]
    {
        const ALLOWED_PREFIXES: &[&str] = &[
            "/run/",
            "/var/run/",
            "/var/lib/",
            "/srv/",
            "/etc/supervisor/",
        ];
        if !ALLOWED_PREFIXES.iter().any(|p| path_str.starts_with(p)) {
            return Err(RpcError {
                code: RpcErrorCode::PolicyDenied,
                message: format!(
                    "supervisor socket path '{path_str}' must reside under /run, /var/run, /var/lib, /srv, or /etc/supervisor"
                ),
            });
        }
    }
    Ok(PathBuf::from(path_str))
}

/// Auto-detects the local supervisord endpoint from an explicit socket override, standard Unix
/// sockets, or `/etc/supervisor/supervisord.conf`.
pub fn resolve_local_endpoint(
    socket_path: Option<&str>,
) -> Result<LocalSupervisorEndpoint, RpcError> {
    if let Some(raw) = socket_path.map(str::trim).filter(|s| !s.is_empty()) {
        let p = validate_explicit_socket_path(raw)?;
        if !p.exists() {
            return Err(RpcError {
                code: RpcErrorCode::NotFound,
                message: format!("supervisor socket '{}' does not exist", p.display()),
            });
        }
        return Ok(LocalSupervisorEndpoint::Unix(p));
    }

    for candidate in DEFAULT_SUPERVISOR_SOCKETS {
        let p = Path::new(candidate);
        if p.exists() {
            return Ok(LocalSupervisorEndpoint::Unix(p.to_path_buf()));
        }
    }

    for conf_path in DEFAULT_SUPERVISOR_CONFS {
        if let Ok(content) = fs::read_to_string(conf_path)
            && let Some(ep) = parse_endpoint_from_supervisord_conf(&content)
        {
            return Ok(ep);
        }
    }

    Err(RpcError {
        code: RpcErrorCode::NotFound,
        message: "no local supervisord socket or loopback inet_http_server found (checked /run/supervisor.sock, /var/run/supervisor.sock, and /etc/supervisor/supervisord.conf)".to_owned(),
    })
}

fn strip_ini_comment(raw: &str) -> &str {
    // Supervisor treats ';' and '#' (when preceded by whitespace or at start) as comments.
    let s = raw.trim();
    let mut prev_ws = true;
    for (i, ch) in s.char_indices() {
        if ch == ';' || (ch == '#' && prev_ws) {
            return s[..i].trim();
        }
        prev_ws = ch.is_whitespace();
    }
    s
}

fn parse_endpoint_from_supervisord_conf(content: &str) -> Option<LocalSupervisorEndpoint> {
    let mut section = String::new();
    let mut unix_file: Option<String> = None;
    let mut inet_port: Option<String> = None;
    let mut inet_user: Option<String> = None;
    let mut inet_pass: Option<String> = None;

    for raw_line in content.lines() {
        let line = strip_ini_comment(raw_line);
        if line.is_empty() {
            continue;
        }
        if let Some(sec) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = sec.trim().to_ascii_lowercase();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        match section.as_str() {
            "unix_http_server" if key == "file" => {
                unix_file = Some(val.to_owned());
            }
            "inet_http_server" => match key.as_str() {
                "port" => inet_port = Some(val.to_owned()),
                "username" => inet_user = Some(val.to_owned()),
                "password" => inet_pass = Some(val.to_owned()),
                _ => {}
            },
            _ => {}
        }
    }

    if let Some(file) = unix_file {
        let p = PathBuf::from(&file);
        if p.exists() {
            return Some(LocalSupervisorEndpoint::Unix(p));
        }
    }

    if let Some(port_spec) = inet_port {
        let port_num = port_spec
            .rsplit_once(':')
            .map(|(_, p)| p)
            .unwrap_or(port_spec.as_str())
            .trim()
            .parse::<u16>()
            .ok()?;
        let auth_header = match (inet_user, inet_pass) {
            (Some(u), Some(p)) if !u.is_empty() || !p.is_empty() => {
                Some(format!("Basic {}", BASE64.encode(format!("{u}:{p}"))))
            }
            (Some(u), None) if !u.is_empty() => {
                Some(format!("Basic {}", BASE64.encode(format!("{u}:"))))
            }
            _ => None,
        };
        return Some(LocalSupervisorEndpoint::LoopbackHttp {
            addr: format!("127.0.0.1:{port_num}"),
            path: "/RPC2".to_owned(),
            auth_header,
        });
    }

    None
}

async fn call_xmlrpc(
    endpoint: &LocalSupervisorEndpoint,
    method: &str,
    params: &[XmlRpcValue],
    timeout: Duration,
) -> Result<XmlRpcValue, SupervisorCallError> {
    let body = build_xmlrpc_call(method, params);
    let (path, host, auth_header) = match endpoint {
        LocalSupervisorEndpoint::Unix(_) => ("/RPC2", "localhost", None),
        LocalSupervisorEndpoint::LoopbackHttp {
            addr,
            path,
            auth_header,
        } => (path.as_str(), addr.as_str(), auth_header.as_deref()),
    };

    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(auth) = auth_header {
        req.push_str("Authorization: ");
        req.push_str(auth);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");
    req.push_str(&body);

    let io_fut = async {
        let mut resp = Vec::new();
        match endpoint {
            LocalSupervisorEndpoint::Unix(sock) => {
                let mut stream = UnixStream::connect(sock).await.map_err(|err| {
                    SupervisorCallError::Transport(format!(
                        "cannot connect to {}: {err}",
                        sock.display()
                    ))
                })?;
                stream.write_all(req.as_bytes()).await.map_err(|err| {
                    SupervisorCallError::Transport(format!("failed writing XML-RPC request: {err}"))
                })?;
                stream
                    .take(MAX_XMLRPC_RESPONSE_BYTES as u64)
                    .read_to_end(&mut resp)
                    .await
                    .map_err(|err| {
                        SupervisorCallError::Transport(format!(
                            "failed reading XML-RPC response: {err}"
                        ))
                    })?;
            }
            LocalSupervisorEndpoint::LoopbackHttp { addr, .. } => {
                let mut stream = TcpStream::connect(addr).await.map_err(|err| {
                    SupervisorCallError::Transport(format!("cannot connect to {addr}: {err}"))
                })?;
                stream.write_all(req.as_bytes()).await.map_err(|err| {
                    SupervisorCallError::Transport(format!("failed writing XML-RPC request: {err}"))
                })?;
                stream
                    .take(MAX_XMLRPC_RESPONSE_BYTES as u64)
                    .read_to_end(&mut resp)
                    .await
                    .map_err(|err| {
                        SupervisorCallError::Transport(format!(
                            "failed reading XML-RPC response: {err}"
                        ))
                    })?;
            }
        }
        Ok::<Vec<u8>, SupervisorCallError>(resp)
    };

    let raw = tokio::time::timeout(timeout, io_fut).await.map_err(|_| {
        SupervisorCallError::Transport(format!(
            "supervisor XML-RPC call '{method}' timed out after {}s",
            timeout.as_secs()
        ))
    })??;

    let (status, xml_body) = decode_http_response(&raw).map_err(SupervisorCallError::Transport)?;
    if !(200..300).contains(&status) {
        return Err(SupervisorCallError::Transport(format!(
            "supervisord returned HTTP {status}"
        )));
    }

    parse_xmlrpc_response(&xml_body).map_err(SupervisorCallError::Fault)
}

/// Reads VmRSS (bytes) and Threads from `/proc/<pid>/status` on Linux.
pub fn read_proc_memory_and_threads(pid: u32) -> (Option<u64>, Option<u32>) {
    if pid == 0 {
        return (None, None);
    }
    let Ok(content) = fs::read_to_string(format!("/proc/{pid}/status")) else {
        return (None, None);
    };
    let mut rss_bytes = None;
    let mut threads = None;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok());
            if let Some(v) = kb {
                rss_bytes = Some(v.saturating_mul(1024));
            }
        } else if let Some(rest) = line.strip_prefix("Threads:") {
            threads = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u32>().ok());
        }
        if rss_bytes.is_some() && threads.is_some() {
            break;
        }
    }
    (rss_bytes, threads)
}

/// Fetches a full snapshot of local supervisord daemon info and all processes.
/// Returns `daemon.available = false` with an informative error when supervisord is absent or down.
pub async fn fetch_snapshot(socket_path: Option<&str>) -> SupervisorSnapshot {
    let endpoint = match resolve_local_endpoint(socket_path) {
        Ok(ep) => ep,
        Err(err) => {
            return SupervisorSnapshot {
                daemon: SupervisorDaemonInfo {
                    available: false,
                    endpoint: socket_path.unwrap_or("local").to_owned(),
                    error: Some(err.message),
                    ..Default::default()
                },
                processes: Vec::new(),
            };
        }
    };

    let endpoint_str = endpoint.display_endpoint();
    let procs_val = match call_xmlrpc(
        &endpoint,
        "supervisor.getAllProcessInfo",
        &[],
        SNAPSHOT_CALL_TIMEOUT,
    )
    .await
    {
        Ok(v) => v,
        Err(err) => {
            return SupervisorSnapshot {
                daemon: SupervisorDaemonInfo {
                    available: false,
                    endpoint: endpoint_str,
                    error: Some(err.to_rpc_error().message),
                    ..Default::default()
                },
                processes: Vec::new(),
            };
        }
    };

    let mut processes = parse_all_process_info(&procs_val);
    for proc_info in &mut processes {
        if proc_info.pid > 0 {
            let (mem, threads) = read_proc_memory_and_threads(proc_info.pid);
            proc_info.memory_bytes = mem;
            proc_info.threads = threads;
        }
    }

    let (state_res, pid_res, ver_res, api_res, id_res) = tokio::join!(
        call_xmlrpc(&endpoint, "supervisor.getState", &[], SNAPSHOT_CALL_TIMEOUT),
        call_xmlrpc(&endpoint, "supervisor.getPID", &[], SNAPSHOT_CALL_TIMEOUT),
        call_xmlrpc(
            &endpoint,
            "supervisor.getSupervisorVersion",
            &[],
            SNAPSHOT_CALL_TIMEOUT
        ),
        call_xmlrpc(
            &endpoint,
            "supervisor.getAPIVersion",
            &[],
            SNAPSHOT_CALL_TIMEOUT
        ),
        call_xmlrpc(
            &endpoint,
            "supervisor.getIdentification",
            &[],
            SNAPSHOT_CALL_TIMEOUT
        ),
    );

    let (state_code, state_name) = state_res
        .ok()
        .and_then(|v| parse_daemon_state(&v))
        .map(|(c, n)| (Some(c), Some(n)))
        .unwrap_or((None, None));
    let pid = pid_res
        .ok()
        .and_then(|v| v.as_i64())
        .and_then(|p| u32::try_from(p).ok());
    let supervisor_version = ver_res.ok().and_then(|v| v.as_str().map(str::to_owned));
    let api_version = api_res.ok().and_then(|v| v.as_str().map(str::to_owned));
    let identification = id_res.ok().and_then(|v| v.as_str().map(str::to_owned));

    SupervisorSnapshot {
        daemon: SupervisorDaemonInfo {
            available: true,
            endpoint: endpoint_str,
            supervisor_version,
            api_version,
            identification,
            state_code,
            state_name,
            pid,
            error: None,
        },
        processes,
    }
}

/// Fetches a single process info entry from local supervisord (used by `runtime/mod.rs`).
pub async fn get_process_info(
    socket_path: Option<&str>,
    target: &str,
) -> Result<SupervisorProcessInfo, RpcError> {
    let clean_target = validate_supervisor_target_name(target).map_err(|msg| RpcError {
        code: RpcErrorCode::InvalidRequest,
        message: msg,
    })?;
    let endpoint = resolve_local_endpoint(socket_path)?;
    let val = call_xmlrpc(
        &endpoint,
        "supervisor.getProcessInfo",
        &[XmlRpcValue::String(clean_target.to_owned())],
        SNAPSHOT_CALL_TIMEOUT,
    )
    .await
    .map_err(|e| e.to_rpc_error())?;

    let mut info = parse_process_info(&val).ok_or_else(|| RpcError {
        code: RpcErrorCode::NotFound,
        message: format!("supervisor process '{clean_target}' not found"),
    })?;
    if info.pid > 0 {
        let (mem, threads) = read_proc_memory_and_threads(info.pid);
        info.memory_bytes = mem;
        info.threads = threads;
    }
    Ok(info)
}

fn check_supervisor_allowlist(policy: &PolicyEngine, target: &str) -> Result<(), RpcError> {
    let patterns = &policy.config().adopt_boundaries.allow_supervisor_programs;
    if patterns.is_empty() {
        return Ok(());
    }
    let bare_name = target.split_once(':').map(|(_, n)| n).unwrap_or(target);
    let allowed = patterns
        .iter()
        .any(|pat| !pat.is_empty() && (glob_match(pat, target) || glob_match(pat, bare_name)));
    if allowed {
        Ok(())
    } else {
        Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: format!(
                "supervisor target '{target}' is not allowed by allow_supervisor_programs policy"
            ),
        })
    }
}

/// Executes a Supervisor lifecycle, group, signal, clear-log, reread, update, or daemon action.
pub async fn execute_action(
    policy: &PolicyEngine,
    socket_path: Option<&str>,
    action: SupervisorActionKind,
    target: Option<&str>,
    signal: Option<&str>,
) -> Result<SupervisorActionResult, RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "supervisor actions are denied in strict-deny fallback mode".to_owned(),
        });
    }

    let validated_target = if action.requires_target() {
        let raw = target
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!(
                    "action '{}' requires a target process or group",
                    action.as_str()
                ),
            })?;
        let clean = validate_supervisor_target_name(raw).map_err(|msg| RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: msg,
        })?;
        check_supervisor_allowlist(policy, clean)?;
        Some(clean.to_owned())
    } else {
        None
    };

    let endpoint = resolve_local_endpoint(socket_path)?;

    match action {
        SupervisorActionKind::Start => {
            let t = validated_target.unwrap();
            match call_xmlrpc(
                &endpoint,
                "supervisor.startProcess",
                &[XmlRpcValue::String(t.clone()), XmlRpcValue::Bool(true)],
                ACTION_CALL_TIMEOUT,
            )
            .await
            {
                Ok(_) => Ok(SupervisorActionResult {
                    ok: true,
                    message: format!("Started {t}"),
                    ..Default::default()
                }),
                Err(SupervisorCallError::Fault(f)) if f.code == FAULT_ALREADY_STARTED => {
                    Ok(SupervisorActionResult {
                        ok: true,
                        message: format!("{t} is already running"),
                        ..Default::default()
                    })
                }
                Err(err) => Err(err.to_rpc_error()),
            }
        }
        SupervisorActionKind::Stop => {
            let t = validated_target.unwrap();
            match call_xmlrpc(
                &endpoint,
                "supervisor.stopProcess",
                &[XmlRpcValue::String(t.clone()), XmlRpcValue::Bool(true)],
                ACTION_CALL_TIMEOUT,
            )
            .await
            {
                Ok(_) => Ok(SupervisorActionResult {
                    ok: true,
                    message: format!("Stopped {t}"),
                    ..Default::default()
                }),
                Err(SupervisorCallError::Fault(f)) if f.code == FAULT_NOT_RUNNING => {
                    Ok(SupervisorActionResult {
                        ok: true,
                        message: format!("{t} is already stopped"),
                        ..Default::default()
                    })
                }
                Err(err) => Err(err.to_rpc_error()),
            }
        }
        SupervisorActionKind::Restart => {
            let t = validated_target.unwrap();
            match call_xmlrpc(
                &endpoint,
                "supervisor.stopProcess",
                &[XmlRpcValue::String(t.clone()), XmlRpcValue::Bool(true)],
                ACTION_CALL_TIMEOUT,
            )
            .await
            {
                Ok(_) => {}
                Err(SupervisorCallError::Fault(f)) if f.code == FAULT_NOT_RUNNING => {}
                Err(err) => return Err(err.to_rpc_error()),
            }
            call_xmlrpc(
                &endpoint,
                "supervisor.startProcess",
                &[XmlRpcValue::String(t.clone()), XmlRpcValue::Bool(true)],
                ACTION_CALL_TIMEOUT,
            )
            .await
            .map_err(|e| e.to_rpc_error())?;
            Ok(SupervisorActionResult {
                ok: true,
                message: format!("Restarted {t}"),
                ..Default::default()
            })
        }
        SupervisorActionKind::StartGroup => {
            let g = validated_target.unwrap();
            call_xmlrpc(
                &endpoint,
                "supervisor.startProcessGroup",
                &[XmlRpcValue::String(g.clone()), XmlRpcValue::Bool(true)],
                ACTION_CALL_TIMEOUT,
            )
            .await
            .map_err(|e| e.to_rpc_error())?;
            Ok(SupervisorActionResult {
                ok: true,
                message: format!("Started group {g}"),
                ..Default::default()
            })
        }
        SupervisorActionKind::StopGroup => {
            let g = validated_target.unwrap();
            match call_xmlrpc(
                &endpoint,
                "supervisor.stopProcessGroup",
                &[XmlRpcValue::String(g.clone()), XmlRpcValue::Bool(true)],
                ACTION_CALL_TIMEOUT,
            )
            .await
            {
                Ok(_) => Ok(SupervisorActionResult {
                    ok: true,
                    message: format!("Stopped group {g}"),
                    ..Default::default()
                }),
                Err(SupervisorCallError::Fault(f)) if f.code == FAULT_NOT_RUNNING => {
                    Ok(SupervisorActionResult {
                        ok: true,
                        message: format!("Group {g} is already stopped"),
                        ..Default::default()
                    })
                }
                Err(err) => Err(err.to_rpc_error()),
            }
        }
        SupervisorActionKind::RestartGroup => {
            let g = validated_target.unwrap();
            match call_xmlrpc(
                &endpoint,
                "supervisor.stopProcessGroup",
                &[XmlRpcValue::String(g.clone()), XmlRpcValue::Bool(true)],
                ACTION_CALL_TIMEOUT,
            )
            .await
            {
                Ok(_) => {}
                Err(SupervisorCallError::Fault(f)) if f.code == FAULT_NOT_RUNNING => {}
                Err(err) => return Err(err.to_rpc_error()),
            }
            call_xmlrpc(
                &endpoint,
                "supervisor.startProcessGroup",
                &[XmlRpcValue::String(g.clone()), XmlRpcValue::Bool(true)],
                ACTION_CALL_TIMEOUT,
            )
            .await
            .map_err(|e| e.to_rpc_error())?;
            Ok(SupervisorActionResult {
                ok: true,
                message: format!("Restarted group {g}"),
                ..Default::default()
            })
        }
        SupervisorActionKind::StartAll => {
            call_xmlrpc(
                &endpoint,
                "supervisor.startAllProcesses",
                &[XmlRpcValue::Bool(true)],
                ACTION_CALL_TIMEOUT,
            )
            .await
            .map_err(|e| e.to_rpc_error())?;
            Ok(SupervisorActionResult {
                ok: true,
                message: "Started all processes".to_owned(),
                ..Default::default()
            })
        }
        SupervisorActionKind::StopAll => {
            call_xmlrpc(
                &endpoint,
                "supervisor.stopAllProcesses",
                &[XmlRpcValue::Bool(true)],
                ACTION_CALL_TIMEOUT,
            )
            .await
            .map_err(|e| e.to_rpc_error())?;
            Ok(SupervisorActionResult {
                ok: true,
                message: "Stopped all processes".to_owned(),
                ..Default::default()
            })
        }
        SupervisorActionKind::RestartAll => {
            call_xmlrpc(
                &endpoint,
                "supervisor.stopAllProcesses",
                &[XmlRpcValue::Bool(true)],
                ACTION_CALL_TIMEOUT,
            )
            .await
            .map_err(|e| e.to_rpc_error())?;
            call_xmlrpc(
                &endpoint,
                "supervisor.startAllProcesses",
                &[XmlRpcValue::Bool(true)],
                ACTION_CALL_TIMEOUT,
            )
            .await
            .map_err(|e| e.to_rpc_error())?;
            Ok(SupervisorActionResult {
                ok: true,
                message: "Restarted all processes".to_owned(),
                ..Default::default()
            })
        }
        SupervisorActionKind::ClearLog => {
            let t = validated_target.unwrap();
            call_xmlrpc(
                &endpoint,
                "supervisor.clearProcessLogs",
                &[XmlRpcValue::String(t.clone())],
                ACTION_CALL_TIMEOUT,
            )
            .await
            .map_err(|e| e.to_rpc_error())?;
            Ok(SupervisorActionResult {
                ok: true,
                message: format!("Cleared logs for {t}"),
                ..Default::default()
            })
        }
        SupervisorActionKind::ClearAllLogs => {
            call_xmlrpc(
                &endpoint,
                "supervisor.clearAllProcessLogs",
                &[],
                ACTION_CALL_TIMEOUT,
            )
            .await
            .map_err(|e| e.to_rpc_error())?;
            Ok(SupervisorActionResult {
                ok: true,
                message: "Cleared logs for all processes".to_owned(),
                ..Default::default()
            })
        }
        SupervisorActionKind::Signal => {
            let t = validated_target.unwrap();
            let sig = validate_supervisor_signal(signal.unwrap_or("")).map_err(|msg| RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: msg,
            })?;
            call_xmlrpc(
                &endpoint,
                "supervisor.signalProcess",
                &[
                    XmlRpcValue::String(t.clone()),
                    XmlRpcValue::String(sig.to_owned()),
                ],
                ACTION_CALL_TIMEOUT,
            )
            .await
            .map_err(|e| e.to_rpc_error())?;
            Ok(SupervisorActionResult {
                ok: true,
                message: format!("Sent SIG{sig} to {t}"),
                ..Default::default()
            })
        }
        SupervisorActionKind::Reread => {
            let val = call_xmlrpc(
                &endpoint,
                "supervisor.reloadConfig",
                &[],
                ACTION_CALL_TIMEOUT,
            )
            .await
            .map_err(|e| e.to_rpc_error())?;
            let (added, changed, removed) =
                parse_reload_config_result(&val).map_err(|msg| RpcError {
                    code: RpcErrorCode::RuntimeError,
                    message: msg,
                })?;
            let message = if added.is_empty() && changed.is_empty() && removed.is_empty() {
                "No config updates to processes".to_owned()
            } else {
                format!(
                    "Reread complete: {} added, {} changed, {} removed",
                    added.len(),
                    changed.len(),
                    removed.len()
                )
            };
            Ok(SupervisorActionResult {
                ok: true,
                message,
                added,
                changed,
                removed,
            })
        }
        SupervisorActionKind::Update => {
            let val = call_xmlrpc(
                &endpoint,
                "supervisor.reloadConfig",
                &[],
                ACTION_CALL_TIMEOUT,
            )
            .await
            .map_err(|e| e.to_rpc_error())?;
            let (added, changed, removed) =
                parse_reload_config_result(&val).map_err(|msg| RpcError {
                    code: RpcErrorCode::RuntimeError,
                    message: msg,
                })?;

            for g in removed.iter().chain(changed.iter()) {
                match call_xmlrpc(
                    &endpoint,
                    "supervisor.stopProcessGroup",
                    &[XmlRpcValue::String(g.clone()), XmlRpcValue::Bool(true)],
                    ACTION_CALL_TIMEOUT,
                )
                .await
                {
                    Ok(_) => {}
                    Err(SupervisorCallError::Fault(f)) if f.code == FAULT_NOT_RUNNING => {}
                    Err(err) => return Err(err.to_rpc_error()),
                }
                call_xmlrpc(
                    &endpoint,
                    "supervisor.removeProcessGroup",
                    &[XmlRpcValue::String(g.clone())],
                    ACTION_CALL_TIMEOUT,
                )
                .await
                .map_err(|e| e.to_rpc_error())?;
            }

            for g in changed.iter().chain(added.iter()) {
                call_xmlrpc(
                    &endpoint,
                    "supervisor.addProcessGroup",
                    &[XmlRpcValue::String(g.clone())],
                    ACTION_CALL_TIMEOUT,
                )
                .await
                .map_err(|e| e.to_rpc_error())?;
            }

            let message = if added.is_empty() && changed.is_empty() && removed.is_empty() {
                "Supervisor configuration is already up to date".to_owned()
            } else {
                format!(
                    "Updated groups: {} added, {} changed, {} removed",
                    added.len(),
                    changed.len(),
                    removed.len()
                )
            };
            Ok(SupervisorActionResult {
                ok: true,
                message,
                added,
                changed,
                removed,
            })
        }
        SupervisorActionKind::RestartDaemon => {
            call_xmlrpc(&endpoint, "supervisor.restart", &[], ACTION_CALL_TIMEOUT)
                .await
                .map_err(|e| e.to_rpc_error())?;
            Ok(SupervisorActionResult {
                ok: true,
                message: "Requested supervisord daemon restart".to_owned(),
                ..Default::default()
            })
        }
    }
}

/// Fetches a tail chunk from a Supervisor process's stdout or stderr log.
pub async fn tail_log(
    socket_path: Option<&str>,
    target: &str,
    stream: SupervisorLogStream,
    offset: i64,
    length: usize,
) -> Result<SupervisorLogChunk, RpcError> {
    let clean_target = validate_supervisor_target_name(target).map_err(|msg| RpcError {
        code: RpcErrorCode::InvalidRequest,
        message: msg,
    })?;
    let clamped_len = length.clamp(1, 65_536) as i64;
    let clamped_offset = offset.max(0);
    let endpoint = resolve_local_endpoint(socket_path)?;
    let method = match stream {
        SupervisorLogStream::Stdout => "supervisor.tailProcessStdoutLog",
        SupervisorLogStream::Stderr => "supervisor.tailProcessStderrLog",
    };

    let val = call_xmlrpc(
        &endpoint,
        method,
        &[
            XmlRpcValue::String(clean_target.to_owned()),
            XmlRpcValue::Int(clamped_offset),
            XmlRpcValue::Int(clamped_len),
        ],
        SNAPSHOT_CALL_TIMEOUT,
    )
    .await
    .map_err(|e| e.to_rpc_error())?;

    parse_tail_log_result(stream, &val).map_err(|msg| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: msg,
    })
}

// ============================================================================
// Local Supervisor conf.d file manager
// ============================================================================

pub fn detect_conf_dir() -> PathBuf {
    for dir in DEFAULT_CONF_DIRS {
        let p = Path::new(dir);
        if p.is_dir() {
            return p.to_path_buf();
        }
    }
    for conf_path in DEFAULT_SUPERVISOR_CONFS {
        if let Ok(content) = fs::read_to_string(conf_path)
            && let Some(dir) = parse_include_dir_from_conf(&content, Path::new(conf_path))
        {
            return dir;
        }
    }
    PathBuf::from("/etc/supervisor/conf.d")
}

fn parse_include_dir_from_conf(content: &str, conf_path: &Path) -> Option<PathBuf> {
    let mut in_include = false;
    for raw_line in content.lines() {
        let line = strip_ini_comment(raw_line);
        if line.is_empty() {
            continue;
        }
        if let Some(sec) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_include = sec.trim().eq_ignore_ascii_case("include");
            continue;
        }
        if in_include
            && let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("files")
        {
            for token in v.split_whitespace() {
                let candidate = Path::new(token);
                let dir_part = candidate.parent()?;
                let resolved = if dir_part.is_absolute() {
                    dir_part.to_path_buf()
                } else {
                    conf_path.parent()?.join(dir_part)
                };
                if resolved.is_dir() {
                    return Some(resolved);
                }
            }
        }
    }
    None
}

pub fn list_configs() -> (String, bool, Vec<SupervisorConfigFileSummary>) {
    let dir = detect_conf_dir();
    list_configs_in_dir(&dir)
}

pub fn list_configs_in_dir(dir: &Path) -> (String, bool, Vec<SupervisorConfigFileSummary>) {
    let dir_str = dir.display().to_string();
    if !dir.is_dir() {
        return (dir_str, false, Vec::new());
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return (dir_str, false, Vec::new());
    };

    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if validate_supervisor_config_filename(name).is_err() {
            continue;
        }
        let programs = if meta.len() <= MAX_CONFIG_FILE_BYTES as u64 {
            fs::read_to_string(&path)
                .map(|c| extract_conf_programs(&c))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let modified_at = meta.modified().ok().and_then(|t| {
            t.duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs().to_string())
        });
        files.push(SupervisorConfigFileSummary {
            filename: name.to_owned(),
            path: path.display().to_string(),
            size_bytes: meta.len(),
            modified_at,
            programs,
        });
    }
    files.sort_by(|a, b| a.filename.cmp(&b.filename));
    (dir_str, true, files)
}

pub fn read_config(filename: &str) -> Result<SupervisorConfigFile, RpcError> {
    let dir = detect_conf_dir();
    read_config_in_dir(&dir, filename)
}

pub fn read_config_in_dir(dir: &Path, filename: &str) -> Result<SupervisorConfigFile, RpcError> {
    let clean = validate_supervisor_config_filename(filename).map_err(|msg| RpcError {
        code: RpcErrorCode::InvalidRequest,
        message: msg,
    })?;
    let path = dir.join(clean);
    let meta = fs::symlink_metadata(&path).map_err(|_| RpcError {
        code: RpcErrorCode::NotFound,
        message: format!("supervisor config '{clean}' not found"),
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: format!("supervisor config '{clean}' must be a regular file (not a symlink)"),
        });
    }
    if meta.len() > MAX_CONFIG_FILE_BYTES as u64 {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("supervisor config '{clean}' exceeds 256 KiB limit"),
        });
    }
    let content = fs::read_to_string(&path).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed reading supervisor config '{clean}': {err}"),
    })?;
    let programs = extract_conf_programs(&content);
    Ok(SupervisorConfigFile {
        filename: clean.to_owned(),
        path: path.display().to_string(),
        content,
        programs,
    })
}

pub fn write_config(
    policy: &PolicyEngine,
    filename: &str,
    content: &str,
) -> Result<(String, String, Option<String>), RpcError> {
    let dir = detect_conf_dir();
    write_config_in_dir(policy, &dir, filename, content)
}

pub fn write_config_in_dir(
    policy: &PolicyEngine,
    dir: &Path,
    filename: &str,
    content: &str,
) -> Result<(String, String, Option<String>), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "writing supervisor configs is denied in strict-deny fallback mode".to_owned(),
        });
    }
    let clean = validate_supervisor_config_filename(filename).map_err(|msg| RpcError {
        code: RpcErrorCode::InvalidRequest,
        message: msg,
    })?;
    if content.len() > MAX_CONFIG_FILE_BYTES {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "supervisor config content exceeds 256 KiB limit".to_owned(),
        });
    }
    if content.contains('\0') {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "supervisor config content must not contain NUL bytes".to_owned(),
        });
    }

    fs::create_dir_all(dir).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed ensuring config dir '{}': {err}", dir.display()),
    })?;

    let target = dir.join(clean);
    let mut backup_path = None;
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(RpcError {
                code: RpcErrorCode::PolicyDenied,
                message: format!("refusing to overwrite non-regular file '{clean}'"),
            });
        }
        backup_path = create_config_backup(dir, &target, clean).ok();
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = dir.join(format!(".rustops-tmp-{}-{ts}", std::process::id()));
    let mut normalized = content.to_owned();
    if !normalized.ends_with('\n') {
        normalized.push('\n');
    }
    fs::write(&tmp_path, normalized.as_bytes()).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed writing temp supervisor config: {err}"),
    })?;
    let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o644));
    fs::rename(&tmp_path, &target).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed atomically replacing '{}': {err}", target.display()),
        }
    })?;

    Ok((clean.to_owned(), target.display().to_string(), backup_path))
}

pub fn delete_config(policy: &PolicyEngine, filename: &str) -> Result<(String, String), RpcError> {
    let dir = detect_conf_dir();
    delete_config_in_dir(policy, &dir, filename)
}

pub fn delete_config_in_dir(
    policy: &PolicyEngine,
    dir: &Path,
    filename: &str,
) -> Result<(String, String), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "deleting supervisor configs is denied in strict-deny fallback mode"
                .to_owned(),
        });
    }
    let clean = validate_supervisor_config_filename(filename).map_err(|msg| RpcError {
        code: RpcErrorCode::InvalidRequest,
        message: msg,
    })?;
    let target = dir.join(clean);
    let meta = fs::symlink_metadata(&target).map_err(|_| RpcError {
        code: RpcErrorCode::NotFound,
        message: format!("supervisor config '{clean}' not found"),
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: format!("refusing to delete non-regular file '{clean}'"),
        });
    }
    let _ = create_config_backup(dir, &target, clean);
    fs::remove_file(&target).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed removing supervisor config '{clean}': {err}"),
    })?;
    Ok((clean.to_owned(), target.display().to_string()))
}

fn create_config_backup(dir: &Path, source: &Path, clean_name: &str) -> std::io::Result<String> {
    let backup_dir = dir.join(".rustops-backups");
    fs::create_dir_all(&backup_dir)?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dest = backup_dir.join(format!("{clean_name}.{ts}.bak"));
    fs::copy(source, &dest)?;
    Ok(dest.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustops_protocol::PolicyConfig;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;
    use tokio::net::UnixListener;

    async fn spawn_fake_supervisor_socket() -> (TempDir, PathBuf, Arc<Mutex<Vec<String>>>) {
        let dir = TempDir::new().expect("tempdir");
        let sock_path = dir.path().join("supervisor.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind unix socket");
        let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_bg = Arc::clone(&calls);

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let calls_ref = Arc::clone(&calls_bg);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let method = req
                        .split_once("<methodName>")
                        .and_then(|(_, rest)| rest.split_once("</methodName>"))
                        .map(|(m, _)| m.to_owned())
                        .unwrap_or_default();
                    calls_ref.lock().unwrap().push(method.clone());

                    let xml = match method.as_str() {
                        "supervisor.getAllProcessInfo" => {
                            r#"<?xml version='1.0'?><methodResponse><params><param><value><array><data>
                          <value><struct>
                            <member><name>name</name><value><string>bot-a</string></value></member>
                            <member><name>group</name><value><string>bots</string></value></member>
                            <member><name>state</name><value><int>20</int></value></member>
                            <member><name>statename</name><value><string>RUNNING</string></value></member>
                            <member><name>pid</name><value><int>999999</int></value></member>
                            <member><name>start</name><value><int>1000</int></value></member>
                            <member><name>stop</name><value><int>0</int></value></member>
                            <member><name>now</name><value><int>1360</int></value></member>
                            <member><name>exitstatus</name><value><int>0</int></value></member>
                            <member><name>spawnerr</name><value><string/></value></member>
                            <member><name>description</name><value><string>pid 999999, uptime 0:06:00</string></value></member>
                            <member><name>stdout_logfile</name><value><string>/var/log/bot-a.log</string></value></member>
                            <member><name>stderr_logfile</name><value><string>/var/log/bot-a.err</string></value></member>
                          </struct></value>
                        </data></array></value></param></params></methodResponse>"#
                        }
                        "supervisor.getState" => {
                            r#"<methodResponse><params><param><value><struct><member><name>statecode</name><value><int>1</int></value></member><member><name>statename</name><value><string>RUNNING</string></value></member></struct></value></param></params></methodResponse>"#
                        }
                        "supervisor.getPID" => {
                            r#"<methodResponse><params><param><value><int>123</int></value></param></params></methodResponse>"#
                        }
                        "supervisor.getSupervisorVersion" => {
                            r#"<methodResponse><params><param><value><string>4.2.5</string></value></param></params></methodResponse>"#
                        }
                        "supervisor.getAPIVersion" => {
                            r#"<methodResponse><params><param><value><string>3.0</string></value></param></params></methodResponse>"#
                        }
                        "supervisor.getIdentification" => {
                            r#"<methodResponse><params><param><value><string>supervisor</string></value></param></params></methodResponse>"#
                        }
                        "supervisor.stopProcess" if req.contains("stopped-proc") => {
                            r#"<methodResponse><fault><value><struct><member><name>faultCode</name><value><int>70</int></value></member><member><name>faultString</name><value><string>NOT_RUNNING</string></value></member></struct></value></fault></methodResponse>"#
                        }
                        "supervisor.reloadConfig" => {
                            r#"<methodResponse><params><param><value><array><data><value><array><data>
                          <value><array><data><value><string>newgrp</string></value></data></array></value>
                          <value><array><data><value><string>bots</string></value></data></array></value>
                          <value><array><data><value><string>oldgrp</string></value></data></array></value>
                        </data></array></value></data></array></value></param></params></methodResponse>"#
                        }
                        "supervisor.tailProcessStdoutLog" => {
                            r#"<methodResponse><params><param><value><array><data>
                          <value><string>hello from bot-a&#10;second line</string></value>
                          <value><int>27</int></value>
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

        (dir, sock_path, calls)
    }

    #[tokio::test]
    async fn snapshot_actions_update_and_tail_over_unix_socket() {
        let (_dir, sock_path, calls) = spawn_fake_supervisor_socket().await;
        let sock_str = sock_path.to_str().unwrap();

        let snap = fetch_snapshot(Some(sock_str)).await;
        assert!(snap.daemon.available);
        assert_eq!(snap.daemon.supervisor_version.as_deref(), Some("4.2.5"));
        assert_eq!(snap.daemon.pid, Some(123));
        assert_eq!(snap.processes.len(), 1);
        assert_eq!(snap.processes[0].full_name, "bots:bot-a");
        assert_eq!(snap.processes[0].uptime_secs, Some(360));

        let strict_policy = PolicyEngine::new(PolicyConfig::strict_deny_default(), true);
        let denied = execute_action(
            &strict_policy,
            Some(sock_str),
            SupervisorActionKind::Restart,
            Some("bots:bot-a"),
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(denied.code, RpcErrorCode::PolicyDenied);

        let policy = PolicyEngine::new(PolicyConfig::strict_deny_default(), false);
        // Restart on already-stopped proc tolerates FAULT_NOT_RUNNING (70) before starting.
        let restart_res = execute_action(
            &policy,
            Some(sock_str),
            SupervisorActionKind::Restart,
            Some("bots:stopped-proc"),
            None,
        )
        .await
        .expect("restart tolerates NOT_RUNNING");
        assert!(restart_res.ok);

        // Signal validates signal names.
        let sig_res = execute_action(
            &policy,
            Some(sock_str),
            SupervisorActionKind::Signal,
            Some("bots:bot-a"),
            Some("sighup"),
        )
        .await
        .expect("signal");
        assert!(sig_res.message.contains("SIGHUP"));

        // Update calls reloadConfig -> stopProcessGroup/removeProcessGroup -> addProcessGroup.
        let upd_res = execute_action(
            &policy,
            Some(sock_str),
            SupervisorActionKind::Update,
            None,
            None,
        )
        .await
        .expect("update");
        assert_eq!(upd_res.added, vec!["newgrp"]);
        assert_eq!(upd_res.changed, vec!["bots"]);
        assert_eq!(upd_res.removed, vec!["oldgrp"]);

        let recorded = calls.lock().unwrap().clone();
        assert!(
            recorded
                .iter()
                .any(|m| m == "supervisor.removeProcessGroup")
        );
        assert!(recorded.iter().any(|m| m == "supervisor.addProcessGroup"));

        // Tail log works with entity decoding.
        let chunk = tail_log(
            Some(sock_str),
            "bots:bot-a",
            SupervisorLogStream::Stdout,
            0,
            4096,
        )
        .await
        .expect("tail log");
        assert_eq!(chunk.data, "hello from bot-a\nsecond line");
        assert_eq!(chunk.offset, 27);
        assert!(!chunk.overflow);
    }

    #[test]
    fn config_crud_and_security_guards() {
        let dir = TempDir::new().expect("tempdir");
        let policy = PolicyEngine::new(PolicyConfig::strict_deny_default(), false);
        let strict = PolicyEngine::new(PolicyConfig::strict_deny_default(), true);

        // Strict deny blocks write.
        assert_eq!(
            write_config_in_dir(&strict, dir.path(), "bot.conf", "[program:bot]\n")
                .unwrap_err()
                .code,
            RpcErrorCode::PolicyDenied
        );
        // Traversal rejected.
        assert_eq!(
            write_config_in_dir(&policy, dir.path(), "../evil.conf", "x")
                .unwrap_err()
                .code,
            RpcErrorCode::InvalidRequest
        );

        let (name, _path, bak) = write_config_in_dir(
            &policy,
            dir.path(),
            "bot.conf",
            "[program:my-bot]\ncommand=/usr/bin/python3 bot.py",
        )
        .expect("write");
        assert_eq!(name, "bot.conf");
        assert!(bak.is_none());

        let (_, avail, list) = list_configs_in_dir(dir.path());
        assert!(avail);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].programs, vec!["my-bot"]);

        let read = read_config_in_dir(dir.path(), "bot.conf").expect("read");
        assert!(read.content.contains("command=/usr/bin/python3 bot.py"));

        // Overwriting creates a backup.
        let (_, _, bak2) = write_config_in_dir(
            &policy,
            dir.path(),
            "bot.conf",
            "[program:my-bot]\ncommand=/usr/bin/python3 bot2.py",
        )
        .expect("overwrite");
        assert!(bak2.is_some());

        delete_config_in_dir(&policy, dir.path(), "bot.conf").expect("delete");
        let (_, _, list_after) = list_configs_in_dir(dir.path());
        assert!(list_after.is_empty());
    }
}
