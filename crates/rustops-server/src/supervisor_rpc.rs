use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use rustops_protocol::supervisor::{
    FAULT_ALREADY_STARTED, FAULT_NOT_RUNNING, build_xmlrpc_call, decode_http_response,
    parse_all_process_info, parse_daemon_state, parse_reload_config_result, parse_tail_log_result,
    parse_xmlrpc_response, validate_supervisor_signal, validate_supervisor_target_name,
};
use rustops_protocol::{
    SupervisorActionKind, SupervisorActionResult, SupervisorDaemonInfo, SupervisorLogChunk,
    SupervisorLogStream, SupervisorSnapshot, XmlRpcFault, XmlRpcValue,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command;

const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(5);
const ACTION_TIMEOUT: Duration = Duration::from_secs(15);

/// Validates and normalizes a Supervisor endpoint URL (`http://`, `https://`, or `unix://`).
pub fn validate_supervisor_url(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 512 {
        return Err("supervisor URL must be 1..512 characters".to_owned());
    }
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("supervisor URL must not contain whitespace or control characters".to_owned());
    }

    if let Some(sock_path) = s.strip_prefix("unix://") {
        if !sock_path.starts_with('/') || sock_path.contains("..") {
            return Err("unix:// URL must specify an absolute socket path without '..'".to_owned());
        }
        return Ok(format!("unix://{sock_path}"));
    }

    let (scheme, rest) = if let Some(r) = s.strip_prefix("http://") {
        ("http", r)
    } else if let Some(r) = s.strip_prefix("https://") {
        ("https", r)
    } else {
        return Err("supervisor URL must start with http://, https://, or unix://".to_owned());
    };

    let (authority, path_raw) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };

    if authority.is_empty() {
        return Err("supervisor URL is missing a host".to_owned());
    }
    if authority.contains('@') {
        return Err(
            "do not embed credentials in the URL; use the Username and Password fields instead"
                .to_owned(),
        );
    }

    // Validate host[:port] (supporting IPv6 [::1]:9001 as well).
    if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((host, tail)) = after_bracket.split_once(']') else {
            return Err("unclosed IPv6 bracket in supervisor URL".to_owned());
        };
        if host.is_empty() {
            return Err("empty IPv6 host in supervisor URL".to_owned());
        }
        if let Some(port_str) = tail.strip_prefix(':') {
            let port = port_str
                .parse::<u16>()
                .map_err(|_| format!("invalid port '{port_str}' in supervisor URL"))?;
            if port == 0 {
                return Err("port must be between 1 and 65535".to_owned());
            }
        } else if !tail.is_empty() {
            return Err("invalid authority in supervisor URL".to_owned());
        }
    } else if let Some((host, port_str)) = authority.rsplit_once(':') {
        if host.is_empty() {
            return Err("empty host in supervisor URL".to_owned());
        }
        let port = port_str
            .parse::<u16>()
            .map_err(|_| format!("invalid port '{port_str}' in supervisor URL"))?;
        if port == 0 {
            return Err("port must be between 1 and 65535".to_owned());
        }
    }

    let path = if path_raw.is_empty() || path_raw == "/" {
        "/RPC2"
    } else {
        path_raw
    };

    Ok(format!("{scheme}://{authority}{path}"))
}

#[derive(Debug, Clone)]
pub struct RemoteSupervisorClient {
    url: String,
    username: Option<String>,
    password: Option<String>,
}

#[derive(Debug)]
pub enum RemoteSupervisorError {
    Transport(String),
    Fault(XmlRpcFault),
    Invalid(String),
}

impl std::fmt::Display for RemoteSupervisorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(m) | Self::Invalid(m) => f.write_str(m),
            Self::Fault(fault) => write!(f, "{fault}"),
        }
    }
}

impl RemoteSupervisorClient {
    pub fn new(url: String, username: Option<String>, password: Option<String>) -> Self {
        Self {
            url,
            username,
            password,
        }
    }

    fn auth_header(&self) -> Option<String> {
        let user = self.username.as_deref().unwrap_or("");
        let pass = self.password.as_deref().unwrap_or("");
        if user.is_empty() && pass.is_empty() {
            return None;
        }
        Some(format!("Basic {}", BASE64.encode(format!("{user}:{pass}"))))
    }

    async fn call_xmlrpc(
        &self,
        method: &str,
        params: &[XmlRpcValue],
        timeout: Duration,
    ) -> Result<XmlRpcValue, RemoteSupervisorError> {
        let body = build_xmlrpc_call(method, params);
        if self.url.starts_with("http://") {
            self.call_http(&body, method, timeout).await
        } else if self.url.starts_with("https://") {
            self.call_https_via_curl(&body, timeout).await
        } else {
            Err(RemoteSupervisorError::Invalid(format!(
                "unsupported remote supervisor URL scheme: {}",
                self.url
            )))
        }
    }

    async fn call_http(
        &self,
        body: &str,
        method: &str,
        timeout: Duration,
    ) -> Result<XmlRpcValue, RemoteSupervisorError> {
        let rest = self
            .url
            .strip_prefix("http://")
            .ok_or_else(|| RemoteSupervisorError::Invalid("expected http:// URL".to_owned()))?;
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/RPC2"),
        };
        let connect_addr = if authority.starts_with('[') {
            if authority.contains("]:") {
                authority.to_owned()
            } else {
                format!("{authority}:80")
            }
        } else if authority.contains(':') {
            authority.to_owned()
        } else {
            format!("{authority}:80")
        };

        let mut req = format!(
            "POST {path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        if let Some(auth) = self.auth_header() {
            req.push_str("Authorization: ");
            req.push_str(&auth);
            req.push_str("\r\n");
        }
        req.push_str("\r\n");
        req.push_str(body);

        let io_fut = async {
            let mut stream = TcpStream::connect(&connect_addr).await.map_err(|err| {
                RemoteSupervisorError::Transport(format!("cannot connect to {connect_addr}: {err}"))
            })?;
            stream.write_all(req.as_bytes()).await.map_err(|err| {
                RemoteSupervisorError::Transport(format!("failed writing XML-RPC request: {err}"))
            })?;
            let mut raw = Vec::new();
            stream
                .take(MAX_RESPONSE_BYTES as u64)
                .read_to_end(&mut raw)
                .await
                .map_err(|err| {
                    RemoteSupervisorError::Transport(format!(
                        "failed reading XML-RPC response: {err}"
                    ))
                })?;
            Ok::<Vec<u8>, RemoteSupervisorError>(raw)
        };

        let raw = tokio::time::timeout(timeout, io_fut)
            .await
            .map_err(|_| {
                RemoteSupervisorError::Transport(format!(
                    "remote supervisor call '{method}' timed out after {}s",
                    timeout.as_secs()
                ))
            })??;

        let (status, xml_body) =
            decode_http_response(&raw).map_err(RemoteSupervisorError::Transport)?;
        if status == 401 || status == 403 {
            return Err(RemoteSupervisorError::Transport(format!(
                "remote supervisord authentication failed (HTTP {status})"
            )));
        }
        if !(200..300).contains(&status) {
            return Err(RemoteSupervisorError::Transport(format!(
                "remote supervisord returned HTTP {status}"
            )));
        }

        parse_xmlrpc_response(&xml_body).map_err(RemoteSupervisorError::Fault)
    }

    async fn call_https_via_curl(
        &self,
        body: &str,
        timeout: Duration,
    ) -> Result<XmlRpcValue, RemoteSupervisorError> {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_path = std::env::temp_dir().join(format!(
            "rustops-sup-xmlrpc-{}-{ts}.xml",
            std::process::id()
        ));
        fs::write(&tmp_path, body.as_bytes()).map_err(|err| {
            RemoteSupervisorError::Transport(format!("failed staging XML-RPC payload: {err}"))
        })?;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
        let _guard = TempFileGuard(tmp_path.clone());

        let mut cfg = format!(
            "url = \"{}\"\nrequest = \"POST\"\nheader = \"Content-Type: text/xml\"\ndata-binary = \"@{}\"\n",
            escape_curl_config(&self.url),
            escape_curl_config(&tmp_path.display().to_string()),
        );
        if let Some(auth) = self.auth_header() {
            cfg.push_str(&format!(
                "header = \"Authorization: {}\"\n",
                escape_curl_config(&auth)
            ));
        }

        let max_time = timeout.as_secs().max(2).to_string();
        let mut child = Command::new("curl")
            .args([
                "--silent",
                "--show-error",
                "--max-time",
                &max_time,
                "--write-out",
                "\n%{http_code}",
                "--config",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| {
                RemoteSupervisorError::Transport(format!(
                    "failed spawning curl for HTTPS supervisor endpoint: {err}"
                ))
            })?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(cfg.as_bytes()).await.map_err(|err| {
                RemoteSupervisorError::Transport(format!("failed piping curl config: {err}"))
            })?;
        }

        let out = tokio::time::timeout(timeout + Duration::from_secs(2), child.wait_with_output())
            .await
            .map_err(|_| {
                RemoteSupervisorError::Transport(format!(
                    "HTTPS supervisor request timed out after {}s",
                    timeout.as_secs()
                ))
            })?
            .map_err(|err| RemoteSupervisorError::Transport(format!("curl failed: {err}")))?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(RemoteSupervisorError::Transport(if stderr.is_empty() {
                format!("HTTPS supervisor request failed (exit {})", out.status)
            } else {
                stderr
            }));
        }

        let stdout = String::from_utf8_lossy(&out.stdout);
        let (xml_body, status_line) = stdout
            .rsplit_once('\n')
            .unwrap_or((stdout.as_ref(), "200"));
        let status = status_line.trim().parse::<u16>().unwrap_or(0);
        if status == 401 || status == 403 {
            return Err(RemoteSupervisorError::Transport(format!(
                "remote supervisord authentication failed (HTTP {status})"
            )));
        }
        if !(200..300).contains(&status) {
            return Err(RemoteSupervisorError::Transport(format!(
                "remote supervisord returned HTTP {status}"
            )));
        }

        parse_xmlrpc_response(xml_body).map_err(RemoteSupervisorError::Fault)
    }

    pub async fn fetch_snapshot(&self) -> SupervisorSnapshot {
        let procs_val = match self
            .call_xmlrpc("supervisor.getAllProcessInfo", &[], SNAPSHOT_TIMEOUT)
            .await
        {
            Ok(v) => v,
            Err(err) => {
                return SupervisorSnapshot {
                    daemon: SupervisorDaemonInfo {
                        available: false,
                        endpoint: self.url.clone(),
                        error: Some(err.to_string()),
                        ..Default::default()
                    },
                    processes: Vec::new(),
                };
            }
        };

        let processes = parse_all_process_info(&procs_val);
        let (state_res, pid_res, ver_res, api_res, id_res) = tokio::join!(
            self.call_xmlrpc("supervisor.getState", &[], SNAPSHOT_TIMEOUT),
            self.call_xmlrpc("supervisor.getPID", &[], SNAPSHOT_TIMEOUT),
            self.call_xmlrpc("supervisor.getSupervisorVersion", &[], SNAPSHOT_TIMEOUT),
            self.call_xmlrpc("supervisor.getAPIVersion", &[], SNAPSHOT_TIMEOUT),
            self.call_xmlrpc("supervisor.getIdentification", &[], SNAPSHOT_TIMEOUT),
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
                endpoint: self.url.clone(),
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

    pub async fn execute_action(
        &self,
        action: SupervisorActionKind,
        target: Option<&str>,
        signal: Option<&str>,
    ) -> Result<SupervisorActionResult, RemoteSupervisorError> {
        let clean_target = if action.requires_target() {
            let raw = target
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RemoteSupervisorError::Invalid(format!(
                        "action '{}' requires a target",
                        action.as_str()
                    ))
                })?;
            Some(
                validate_supervisor_target_name(raw)
                    .map_err(RemoteSupervisorError::Invalid)?
                    .to_owned(),
            )
        } else {
            None
        };

        match action {
            SupervisorActionKind::Start => {
                let t = clean_target.unwrap();
                match self
                    .call_xmlrpc(
                        "supervisor.startProcess",
                        &[XmlRpcValue::String(t.clone()), XmlRpcValue::Bool(true)],
                        ACTION_TIMEOUT,
                    )
                    .await
                {
                    Ok(_) => Ok(SupervisorActionResult {
                        ok: true,
                        message: format!("Started {t}"),
                        ..Default::default()
                    }),
                    Err(RemoteSupervisorError::Fault(f)) if f.code == FAULT_ALREADY_STARTED => {
                        Ok(SupervisorActionResult {
                            ok: true,
                            message: format!("{t} is already running"),
                            ..Default::default()
                        })
                    }
                    Err(e) => Err(e),
                }
            }
            SupervisorActionKind::Stop => {
                let t = clean_target.unwrap();
                match self
                    .call_xmlrpc(
                        "supervisor.stopProcess",
                        &[XmlRpcValue::String(t.clone()), XmlRpcValue::Bool(true)],
                        ACTION_TIMEOUT,
                    )
                    .await
                {
                    Ok(_) => Ok(SupervisorActionResult {
                        ok: true,
                        message: format!("Stopped {t}"),
                        ..Default::default()
                    }),
                    Err(RemoteSupervisorError::Fault(f)) if f.code == FAULT_NOT_RUNNING => {
                        Ok(SupervisorActionResult {
                            ok: true,
                            message: format!("{t} is already stopped"),
                            ..Default::default()
                        })
                    }
                    Err(e) => Err(e),
                }
            }
            SupervisorActionKind::Restart => {
                let t = clean_target.unwrap();
                match self
                    .call_xmlrpc(
                        "supervisor.stopProcess",
                        &[XmlRpcValue::String(t.clone()), XmlRpcValue::Bool(true)],
                        ACTION_TIMEOUT,
                    )
                    .await
                {
                    Ok(_) => {}
                    Err(RemoteSupervisorError::Fault(f)) if f.code == FAULT_NOT_RUNNING => {}
                    Err(e) => return Err(e),
                }
                self.call_xmlrpc(
                    "supervisor.startProcess",
                    &[XmlRpcValue::String(t.clone()), XmlRpcValue::Bool(true)],
                    ACTION_TIMEOUT,
                )
                .await?;
                Ok(SupervisorActionResult {
                    ok: true,
                    message: format!("Restarted {t}"),
                    ..Default::default()
                })
            }
            SupervisorActionKind::StartGroup => {
                let g = clean_target.unwrap();
                self.call_xmlrpc(
                    "supervisor.startProcessGroup",
                    &[XmlRpcValue::String(g.clone()), XmlRpcValue::Bool(true)],
                    ACTION_TIMEOUT,
                )
                .await?;
                Ok(SupervisorActionResult {
                    ok: true,
                    message: format!("Started group {g}"),
                    ..Default::default()
                })
            }
            SupervisorActionKind::StopGroup => {
                let g = clean_target.unwrap();
                match self
                    .call_xmlrpc(
                        "supervisor.stopProcessGroup",
                        &[XmlRpcValue::String(g.clone()), XmlRpcValue::Bool(true)],
                        ACTION_TIMEOUT,
                    )
                    .await
                {
                    Ok(_) => Ok(SupervisorActionResult {
                        ok: true,
                        message: format!("Stopped group {g}"),
                        ..Default::default()
                    }),
                    Err(RemoteSupervisorError::Fault(f)) if f.code == FAULT_NOT_RUNNING => {
                        Ok(SupervisorActionResult {
                            ok: true,
                            message: format!("Group {g} is already stopped"),
                            ..Default::default()
                        })
                    }
                    Err(e) => Err(e),
                }
            }
            SupervisorActionKind::RestartGroup => {
                let g = clean_target.unwrap();
                match self
                    .call_xmlrpc(
                        "supervisor.stopProcessGroup",
                        &[XmlRpcValue::String(g.clone()), XmlRpcValue::Bool(true)],
                        ACTION_TIMEOUT,
                    )
                    .await
                {
                    Ok(_) => {}
                    Err(RemoteSupervisorError::Fault(f)) if f.code == FAULT_NOT_RUNNING => {}
                    Err(e) => return Err(e),
                }
                self.call_xmlrpc(
                    "supervisor.startProcessGroup",
                    &[XmlRpcValue::String(g.clone()), XmlRpcValue::Bool(true)],
                    ACTION_TIMEOUT,
                )
                .await?;
                Ok(SupervisorActionResult {
                    ok: true,
                    message: format!("Restarted group {g}"),
                    ..Default::default()
                })
            }
            SupervisorActionKind::StartAll => {
                self.call_xmlrpc(
                    "supervisor.startAllProcesses",
                    &[XmlRpcValue::Bool(true)],
                    ACTION_TIMEOUT,
                )
                .await?;
                Ok(SupervisorActionResult {
                    ok: true,
                    message: "Started all processes".to_owned(),
                    ..Default::default()
                })
            }
            SupervisorActionKind::StopAll => {
                self.call_xmlrpc(
                    "supervisor.stopAllProcesses",
                    &[XmlRpcValue::Bool(true)],
                    ACTION_TIMEOUT,
                )
                .await?;
                Ok(SupervisorActionResult {
                    ok: true,
                    message: "Stopped all processes".to_owned(),
                    ..Default::default()
                })
            }
            SupervisorActionKind::RestartAll => {
                self.call_xmlrpc(
                    "supervisor.stopAllProcesses",
                    &[XmlRpcValue::Bool(true)],
                    ACTION_TIMEOUT,
                )
                .await?;
                self.call_xmlrpc(
                    "supervisor.startAllProcesses",
                    &[XmlRpcValue::Bool(true)],
                    ACTION_TIMEOUT,
                )
                .await?;
                Ok(SupervisorActionResult {
                    ok: true,
                    message: "Restarted all processes".to_owned(),
                    ..Default::default()
                })
            }
            SupervisorActionKind::ClearLog => {
                let t = clean_target.unwrap();
                self.call_xmlrpc(
                    "supervisor.clearProcessLogs",
                    &[XmlRpcValue::String(t.clone())],
                    ACTION_TIMEOUT,
                )
                .await?;
                Ok(SupervisorActionResult {
                    ok: true,
                    message: format!("Cleared logs for {t}"),
                    ..Default::default()
                })
            }
            SupervisorActionKind::ClearAllLogs => {
                self.call_xmlrpc("supervisor.clearAllProcessLogs", &[], ACTION_TIMEOUT)
                    .await?;
                Ok(SupervisorActionResult {
                    ok: true,
                    message: "Cleared logs for all processes".to_owned(),
                    ..Default::default()
                })
            }
            SupervisorActionKind::Signal => {
                let t = clean_target.unwrap();
                let sig = validate_supervisor_signal(signal.unwrap_or(""))
                    .map_err(RemoteSupervisorError::Invalid)?;
                self.call_xmlrpc(
                    "supervisor.signalProcess",
                    &[
                        XmlRpcValue::String(t.clone()),
                        XmlRpcValue::String(sig.to_owned()),
                    ],
                    ACTION_TIMEOUT,
                )
                .await?;
                Ok(SupervisorActionResult {
                    ok: true,
                    message: format!("Sent SIG{sig} to {t}"),
                    ..Default::default()
                })
            }
            SupervisorActionKind::Reread => {
                let val = self
                    .call_xmlrpc("supervisor.reloadConfig", &[], ACTION_TIMEOUT)
                    .await?;
                let (added, changed, removed) = parse_reload_config_result(&val)
                    .map_err(RemoteSupervisorError::Transport)?;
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
                let val = self
                    .call_xmlrpc("supervisor.reloadConfig", &[], ACTION_TIMEOUT)
                    .await?;
                let (added, changed, removed) = parse_reload_config_result(&val)
                    .map_err(RemoteSupervisorError::Transport)?;
                for g in removed.iter().chain(changed.iter()) {
                    match self
                        .call_xmlrpc(
                            "supervisor.stopProcessGroup",
                            &[XmlRpcValue::String(g.clone()), XmlRpcValue::Bool(true)],
                            ACTION_TIMEOUT,
                        )
                        .await
                    {
                        Ok(_) => {}
                        Err(RemoteSupervisorError::Fault(f)) if f.code == FAULT_NOT_RUNNING => {}
                        Err(e) => return Err(e),
                    }
                    self.call_xmlrpc(
                        "supervisor.removeProcessGroup",
                        &[XmlRpcValue::String(g.clone())],
                        ACTION_TIMEOUT,
                    )
                    .await?;
                }
                for g in changed.iter().chain(added.iter()) {
                    self.call_xmlrpc(
                        "supervisor.addProcessGroup",
                        &[XmlRpcValue::String(g.clone())],
                        ACTION_TIMEOUT,
                    )
                    .await?;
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
                self.call_xmlrpc("supervisor.restart", &[], ACTION_TIMEOUT)
                    .await?;
                Ok(SupervisorActionResult {
                    ok: true,
                    message: "Requested supervisord daemon restart".to_owned(),
                    ..Default::default()
                })
            }
        }
    }

    pub async fn tail_log(
        &self,
        target: &str,
        stream: SupervisorLogStream,
        offset: i64,
        length: usize,
    ) -> Result<SupervisorLogChunk, RemoteSupervisorError> {
        let clean_target =
            validate_supervisor_target_name(target).map_err(RemoteSupervisorError::Invalid)?;
        let method = match stream {
            SupervisorLogStream::Stdout => "supervisor.tailProcessStdoutLog",
            SupervisorLogStream::Stderr => "supervisor.tailProcessStderrLog",
        };
        let val = self
            .call_xmlrpc(
                method,
                &[
                    XmlRpcValue::String(clean_target.to_owned()),
                    XmlRpcValue::Int(offset.max(0)),
                    XmlRpcValue::Int(length.clamp(1, 65_536) as i64),
                ],
                SNAPSHOT_TIMEOUT,
            )
            .await?;
        parse_tail_log_result(stream, &val).map_err(RemoteSupervisorError::Transport)
    }
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn escape_curl_config(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_normalizes_supervisor_urls() {
        assert_eq!(
            validate_supervisor_url("http://10.0.0.5:9001").unwrap(),
            "http://10.0.0.5:9001/RPC2"
        );
        assert_eq!(
            validate_supervisor_url("https://sup.example.com/").unwrap(),
            "https://sup.example.com/RPC2"
        );
        assert_eq!(
            validate_supervisor_url("http://127.0.0.1:9001/custom").unwrap(),
            "http://127.0.0.1:9001/custom"
        );
        assert_eq!(
            validate_supervisor_url("unix:///run/supervisor.sock").unwrap(),
            "unix:///run/supervisor.sock"
        );
        assert!(validate_supervisor_url("http://user:pass@10.0.0.5:9001/RPC2").is_err());
        assert!(validate_supervisor_url("ftp://10.0.0.5:9001").is_err());
        assert!(validate_supervisor_url("unix:///run/../etc/passwd").is_err());
    }
}
