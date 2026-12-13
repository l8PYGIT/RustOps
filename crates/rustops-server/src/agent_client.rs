use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rustops_protocol::{
    AgentOperation, AgentResponse, DiscoverySnapshot, FramingError, HostInfoSnapshot, LogEntry,
    MAX_FRAME_BYTES, OperationState, OperationStatusView, PROTOCOL_VERSION, PolicySummaryView,
    ProjectDirSummary, RpcError, RpcErrorCode, RpcRequestEnvelope, RpcResponseEnvelope, Runtime,
    ServiceActionKind, ServiceLogsPage, ServiceMetrics, ServiceStatus, read_frame, write_frame,
};
use tokio::net::UnixStream;

pub const DEFAULT_AGENT_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_AGENT_TIMEOUT: Duration = Duration::from_secs(900);

#[async_trait]
pub trait AgentClient: Send + Sync {
    async fn call(&self, req: RpcRequestEnvelope) -> Result<AgentResponse, RpcError>;
}

#[derive(Debug, Clone)]
pub struct UnixAgentClient {
    socket_path: PathBuf,
    timeout: Duration,
    max_frame_bytes: usize,
}

impl UnixAgentClient {
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
            timeout: DEFAULT_AGENT_TIMEOUT,
            max_frame_bytes: MAX_FRAME_BYTES,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout.max(Duration::from_secs(1));
        self
    }

    pub fn with_max_frame_bytes(mut self, max_frame_bytes: usize) -> Self {
        self.max_frame_bytes = max_frame_bytes;
        self
    }

    pub fn socket_path(&self) -> &std::path::Path {
        &self.socket_path
    }
}

#[async_trait]
impl AgentClient for UnixAgentClient {
    async fn call(&self, req: RpcRequestEnvelope) -> Result<AgentResponse, RpcError> {
        let effective_timeout = req
            .timeout_secs
            .map(|secs| Duration::from_secs(u64::from(secs.max(1))).min(MAX_AGENT_TIMEOUT))
            .unwrap_or(self.timeout);

        let socket_path = self.socket_path.clone();
        let max_frame_bytes = self.max_frame_bytes;
        let expected_request_id = req.request_id.clone();

        let fut = async move {
            let mut stream = UnixStream::connect(&socket_path)
                .await
                .map_err(|err| RpcError {
                    code: RpcErrorCode::RuntimeError,
                    message: format!("failed to connect to agent socket: {err}"),
                })?;

            write_frame(&mut stream, &req, max_frame_bytes)
                .await
                .map_err(map_framing_error)?;

            let response: RpcResponseEnvelope = read_frame(&mut stream, max_frame_bytes)
                .await
                .map_err(map_framing_error)?;

            if response.version != PROTOCOL_VERSION {
                return Err(RpcError {
                    code: RpcErrorCode::UnsupportedVersion,
                    message: format!(
                        "unexpected agent protocol version {}, expected {PROTOCOL_VERSION}",
                        response.version
                    ),
                });
            }

            if !response.request_id.is_empty() && response.request_id != expected_request_id {
                return Err(RpcError {
                    code: RpcErrorCode::RuntimeError,
                    message: format!(
                        "mismatched response request_id: expected '{expected_request_id}', got '{}'",
                        response.request_id
                    ),
                });
            }

            response.result
        };

        match tokio::time::timeout(effective_timeout, fut).await {
            Ok(res) => res,
            Err(_) => Err(RpcError {
                code: RpcErrorCode::Timeout,
                message: format!("agent RPC timed out after {}s", effective_timeout.as_secs()),
            }),
        }
    }
}

fn map_framing_error(err: FramingError) -> RpcError {
    match err {
        FramingError::TooLarge { len, max_bytes } => RpcError {
            code: RpcErrorCode::FrameTooLarge,
            message: format!("frame length {len} exceeds maximum {max_bytes} bytes"),
        },
        FramingError::EmptyFrame => RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "empty frame from agent".to_owned(),
        },
        other => RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("agent framing/transport error: {other}"),
        },
    }
}

#[derive(Debug, Clone)]
pub struct FakeAgentClient {
    state: Arc<Mutex<FakeAgentState>>,
}

#[derive(Debug)]
struct FakeAgentState {
    agent_version: String,
    uptime_secs: u64,
    host_info: HostInfoSnapshot,
    policy_summary: PolicySummaryView,
    target_policies: HashMap<(Runtime, String), Result<(bool, String), RpcError>>,
    operations: HashMap<String, OperationStatusView>,
    discovery_snapshot: DiscoverySnapshot,
    service_statuses: HashMap<(Runtime, String), ServiceStatus>,
    service_logs: HashMap<(Runtime, String), Vec<LogEntry>>,
    healthcheck_healthy: bool,
    activated_releases: Vec<String>,
    scripted: VecDeque<Result<AgentResponse, RpcError>>,
    calls: Vec<RpcRequestEnvelope>,
}

impl Default for FakeAgentClient {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeAgentClient {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeAgentState {
                agent_version: env!("CARGO_PKG_VERSION").to_owned(),
                uptime_secs: 42,
                host_info: HostInfoSnapshot {
                    hostname: "rustops-test".to_owned(),
                    os_pretty: "Ubuntu 24.04 LTS".to_owned(),
                    kernel: "6.8.0-generic".to_owned(),
                    arch: "x86_64".to_owned(),
                    cpu_count: 2,
                    mem_total_bytes: 3_972_000_000,
                    mem_available_bytes: 2_800_000_000,
                    swap_total_bytes: 1_073_741_824,
                    swap_used_bytes: 67_108_864,
                    disk_root_total_bytes: 52_613_000_000,
                    disk_root_used_bytes: 12_400_000_000,
                },
                policy_summary: PolicySummaryView {
                    schema_version: 1,
                    loaded_from: "fake-policy".to_owned(),
                    strict_deny_mode: true,
                    allow_systemd_count: 0,
                    allow_compose_roots: Vec::new(),
                    build_enabled_on_host: false,
                },
                target_policies: HashMap::new(),
                operations: HashMap::new(),
                discovery_snapshot: DiscoverySnapshot::default(),
                service_statuses: HashMap::new(),
                service_logs: HashMap::new(),
                healthcheck_healthy: true,
                activated_releases: Vec::new(),
                scripted: VecDeque::new(),
                calls: Vec::new(),
            })),
        }
    }

    pub fn set_host_info(&self, snapshot: HostInfoSnapshot) {
        let mut guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.host_info = snapshot;
    }

    pub fn set_policy_summary(&self, summary: PolicySummaryView) {
        let mut guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.policy_summary = summary;
    }

    pub fn set_target_policy(
        &self,
        runtime: Runtime,
        target: impl Into<String>,
        decision: Result<(bool, String), RpcError>,
    ) {
        let mut guard = self.state.lock().expect("fake agent mutex poisoned");
        guard
            .target_policies
            .insert((runtime, target.into()), decision);
    }

    pub fn set_operation(&self, status: OperationStatusView) {
        let mut guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.operations.insert(status.op_id.clone(), status);
    }

    pub fn set_discovery_snapshot(&self, snapshot: DiscoverySnapshot) {
        let mut guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.discovery_snapshot = snapshot;
    }

    pub fn set_service_logs(
        &self,
        runtime: Runtime,
        target: impl Into<String>,
        entries: Vec<LogEntry>,
    ) {
        let mut guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.service_logs.insert((runtime, target.into()), entries);
    }

    pub fn set_healthcheck_healthy(&self, healthy: bool) {
        let mut guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.healthcheck_healthy = healthy;
    }

    pub fn activated_releases(&self) -> Vec<String> {
        let guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.activated_releases.clone()
    }

    pub fn push_scripted_result(&self, result: Result<AgentResponse, RpcError>) {
        let mut guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.scripted.push_back(result);
    }

    pub fn call_count(&self) -> usize {
        let guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.calls.len()
    }

    pub fn calls(&self) -> Vec<RpcRequestEnvelope> {
        let guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.calls.clone()
    }

    pub fn reset_calls(&self) {
        let mut guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.calls.clear();
    }
}

#[async_trait]
impl AgentClient for FakeAgentClient {
    async fn call(&self, req: RpcRequestEnvelope) -> Result<AgentResponse, RpcError> {
        let mut guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.calls.push(req.clone());

        if req.version != PROTOCOL_VERSION {
            return Err(RpcError {
                code: RpcErrorCode::UnsupportedVersion,
                message: format!(
                    "unsupported protocol version {}, expected {PROTOCOL_VERSION}",
                    req.version
                ),
            });
        }

        if let Some(scripted) = guard.scripted.pop_front() {
            return scripted;
        }

        match req.operation {
            AgentOperation::Ping => Ok(AgentResponse::Pong {
                agent_version: guard.agent_version.clone(),
                protocol_version: PROTOCOL_VERSION,
                uptime_secs: guard.uptime_secs,
            }),
            AgentOperation::HostInfo => Ok(AgentResponse::HostInfo(guard.host_info.clone())),
            AgentOperation::PolicySummary => {
                Ok(AgentResponse::PolicySummary(guard.policy_summary.clone()))
            }
            AgentOperation::CheckTargetPolicy { runtime, target } => {
                if let Some(decision) = guard.target_policies.get(&(runtime, target)) {
                    match decision {
                        Ok((allowed, reason)) => Ok(AgentResponse::PolicyDecision {
                            allowed: *allowed,
                            reason: reason.clone(),
                        }),
                        Err(err) => Err(err.clone()),
                    }
                } else {
                    Ok(AgentResponse::PolicyDecision {
                        allowed: false,
                        reason: "denied by fake default policy".to_owned(),
                    })
                }
            }
            AgentOperation::OperationStatus { op_id } => guard
                .operations
                .get(&op_id)
                .cloned()
                .map(AgentResponse::OperationStatus)
                .ok_or_else(|| RpcError {
                    code: RpcErrorCode::NotFound,
                    message: format!("operation '{op_id}' not found"),
                }),
            AgentOperation::CancelOperation { op_id } => {
                let cancelled = if let Some(entry) = guard.operations.get_mut(&op_id) {
                    if matches!(
                        entry.state,
                        OperationState::Pending | OperationState::Running
                    ) {
                        entry.state = OperationState::Cancelled;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                Ok(AgentResponse::CancelAck { op_id, cancelled })
            }
            AgentOperation::DiscoverAll => Ok(AgentResponse::DiscoverySnapshot(
                guard.discovery_snapshot.clone(),
            )),
            AgentOperation::InspectProjectDir { path } => {
                if let Some(dir) = guard
                    .discovery_snapshot
                    .directories
                    .iter()
                    .find(|d| d.path == path)
                {
                    Ok(AgentResponse::ProjectDirSummary(dir.clone()))
                } else {
                    Ok(AgentResponse::ProjectDirSummary(ProjectDirSummary {
                        path,
                        has_git: false,
                        git_branch: None,
                        git_commit: None,
                        has_pyproject: false,
                        has_requirements: false,
                        has_venv: false,
                        compose_files: Vec::new(),
                    }))
                }
            }
            AgentOperation::ServiceStatus { runtime, target } => {
                let status = guard
                    .service_statuses
                    .get(&(runtime, target))
                    .copied()
                    .unwrap_or(ServiceStatus::Running);
                Ok(AgentResponse::ServiceStatus(status))
            }
            AgentOperation::ServiceAction {
                runtime,
                target,
                action,
            } => {
                // Honor configured target policy in FakeAgentClient too!
                if let Some(decision) = guard.target_policies.get(&(runtime, target.clone())) {
                    match decision {
                        Ok((true, _)) => {}
                        Ok((false, reason)) => {
                            return Err(RpcError {
                                code: RpcErrorCode::PolicyDenied,
                                message: reason.clone(),
                            });
                        }
                        Err(err) => return Err(err.clone()),
                    }
                } else {
                    return Err(RpcError {
                        code: RpcErrorCode::PolicyDenied,
                        message: "denied by fake default policy".to_owned(),
                    });
                }
                let next_status = match action {
                    ServiceActionKind::Start | ServiceActionKind::Restart => ServiceStatus::Running,
                    ServiceActionKind::Stop => ServiceStatus::Stopped,
                };
                guard
                    .service_statuses
                    .insert((runtime, target.clone()), next_status);
                Ok(AgentResponse::ServiceActionResult {
                    status: next_status,
                    message: format!("fake {} {} ok", action.as_str(), target),
                })
            }
            AgentOperation::ServiceLogs {
                runtime,
                target,
                limit,
                cursor: _,
            } => {
                let entries = guard
                    .service_logs
                    .get(&(runtime, target))
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .take(limit.clamp(1, 500))
                    .collect();
                Ok(AgentResponse::ServiceLogs(ServiceLogsPage {
                    entries,
                    next_cursor: None,
                    truncated: false,
                }))
            }
            AgentOperation::ServiceMetrics { .. } => {
                Ok(AgentResponse::ServiceMetrics(ServiceMetrics {
                    cpu_percent: Some(0.4),
                    memory_bytes: Some(32 * 1024 * 1024),
                    pids: Some(4),
                    uptime_secs: Some(1200),
                }))
            }
            AgentOperation::StageRelease {
                project_slug,
                release_id,
                runtime_mode,
                ..
            } => Ok(AgentResponse::ReleaseStaged {
                release_path: format!("/srv/rustops/releases/{project_slug}/{release_id}"),
                artifact_digest: format!("sha256:fake-{release_id}"),
                build_log: Some(format!("[fake-stage] staged {project_slug}/{release_id}")),
                detected_runtime: runtime_mode.or_else(|| Some("static".to_owned())),
            }),
            AgentOperation::ActivateRelease {
                project_slug,
                release_id,
                ..
            } => {
                guard.activated_releases.push(release_id.clone());
                Ok(AgentResponse::ReleaseActivated {
                    active_symlink: format!("/srv/rustops/apps/{project_slug}/current"),
                    release_path: format!("/srv/rustops/releases/{project_slug}/{release_id}"),
                    runtime_log: Some(format!("[fake-activate] activated {release_id}")),
                    service_target: Some(format!("compose:rustops-{project_slug}")),
                })
            }
            AgentOperation::RunHealthcheck { target, .. } => {
                let healthy = guard.healthcheck_healthy;
                Ok(AgentResponse::HealthcheckResult {
                    healthy,
                    detail: if healthy {
                        format!("fake healthy: {target}")
                    } else {
                        format!("fake unhealthy: {target}")
                    },
                })
            }
            AgentOperation::ApplyNginxSite { domain, .. } => Ok(AgentResponse::NginxApplied {
                config_path: format!("/etc/nginx/conf.d/rustops-{domain}.conf"),
                reloaded: true,
            }),
            AgentOperation::DeleteNginxSite { domain, .. } => Ok(AgentResponse::NginxDeleted {
                domain: domain.clone(),
                removed_path: format!("/etc/nginx/conf.d/rustops-{domain}.conf"),
                reloaded: true,
            }),
            AgentOperation::IssueCertbotCert { domain, .. } => Ok(AgentResponse::CertbotIssued {
                domain: domain.clone(),
                cert_path: format!("/etc/letsencrypt/live/{domain}/fullchain.pem"),
                key_path: format!("/etc/letsencrypt/live/{domain}/privkey.pem"),
                detail: "fake certbot issued".to_owned(),
            }),
            AgentOperation::ScanLegacyNginx => Ok(AgentResponse::LegacyNginxScan {
                nginx_available: true,
                conf_d_dir: "/etc/nginx/conf.d".to_owned(),
                files: vec![],
                certbot_certs: vec![],
            }),
            AgentOperation::MigrateLegacyNginxFile {
                source_path,
                sites,
                disable_source,
            } => Ok(AgentResponse::LegacyNginxMigrated {
                source_path: source_path.clone(),
                backup_path: "/etc/nginx/rustops-backups/fake.bak".to_owned(),
                source_disabled: disable_source,
                applied_configs: sites
                    .iter()
                    .map(|s| {
                        (
                            s.domain.clone(),
                            format!("/etc/nginx/conf.d/rustops-{}.conf", s.domain),
                        )
                    })
                    .collect(),
                reloaded: true,
            }),
            AgentOperation::CheckSslRenewal => Ok(AgentResponse::SslRenewalStatus {
                certbot_available: true,
                detail: "fake certbot ok".to_owned(),
            }),
            AgentOperation::OptimizeSystem(opt) => {
                let before = guard.host_info.clone();
                let mut after = before.clone();
                let mut actions = Vec::new();
                if opt.drop_caches {
                    after.mem_available_bytes = after
                        .mem_available_bytes
                        .saturating_add(128 * 1024 * 1024)
                        .min(after.mem_total_bytes);
                    actions.push("Synced disk buffers and reclaimed RAM page cache".to_owned());
                }
                if let Some(mb) = opt.target_swap_mb {
                    after.swap_total_bytes = u64::from(mb) * 1024 * 1024;
                    after.swap_used_bytes = 0;
                    actions.push(format!("Configured {mb} MiB /swapfile"));
                } else if opt.clear_swap {
                    after.swap_used_bytes = 0;
                    actions.push("Flushed active swap back into RAM".to_owned());
                }
                if opt.vacuum_journal {
                    actions.push("Journal cleanup completed (100 MiB cap)".to_owned());
                }
                guard.host_info = after.clone();
                Ok(AgentResponse::SystemOptimized(
                    rustops_protocol::SystemOptimizeReport {
                        before,
                        after,
                        actions,
                        warnings: vec![],
                        swappiness: opt.swappiness.or(Some(10)),
                    },
                ))
            }
            AgentOperation::SelfUpdate { target_tag } => Ok(AgentResponse::SelfUpdateApplied {
                target_tag: target_tag.clone(),
                restarted: false,
                message: format!("fake self-update to {target_tag} ok"),
            }),
        }
    }
}
