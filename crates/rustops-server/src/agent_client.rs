use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rustops_protocol::supervisor::{
    extract_conf_programs, validate_supervisor_config_filename, validate_supervisor_signal,
};
use rustops_protocol::{
    AgentOperation, AgentResponse, DiscoverySnapshot, DockerVolumeInfo, FramingError,
    HostInfoSnapshot, InfraSnapshot, LogEntry, MAX_FRAME_BYTES, OperationState,
    OperationStatusView, PROTOCOL_VERSION, PolicySummaryView, PostgresBackupInfo,
    PostgresDatabaseInfo, PostgresMode, PostgresServerStatus, ProjectDirSummary, ProjectLogEntry,
    ProjectLogsResponse, ProjectRuntimeService, ProjectRuntimeSnapshot, ProjectServiceActionKind,
    RedisBackupInfo, RedisConnectionKind, RedisInstanceStatus, RedisMetricsSnapshot, RedisMode,
    RedisOverviewSnapshot, RedisProvisionedInfo, ResolvedImageDigest, RpcError, RpcErrorCode,
    RpcRequestEnvelope, RpcResponseEnvelope, Runtime, RuntimeContainerStats, SHARED_DOCKER_NETWORK,
    SHARED_POSTGRES_HOST, SHARED_POSTGRES_PORT, SHARED_REDIS_HOST, SHARED_REDIS_PORT,
    SanitizedServiceInspect, ServiceActionKind, ServiceLogsPage, ServiceMetrics,
    ServiceReconcileState, ServiceStatus, SharedNetworkMember, SharedNetworkStatus,
    SqliteBackupInfo, SqliteVolumeInfo, SupervisorActionKind, SupervisorActionResult,
    SupervisorConfigFile, SupervisorConfigFileSummary, SupervisorDaemonInfo, SupervisorLogChunk,
    SupervisorLogStream, SupervisorProcessInfo, SupervisorSnapshot, VolumeBackupInfo,
    VolumeCleanupPreview, classify_log_level, read_frame, redact_log_line, write_frame,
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
    project_logs: HashMap<String, String>,
    project_runtime_services: HashMap<String, Vec<ProjectRuntimeService>>,
    project_service_actions: Vec<(String, String, ProjectServiceActionKind)>,
    healthcheck_healthy: bool,
    activated_releases: Vec<String>,
    provisioned_postgres: Vec<(String, String, String, PostgresMode)>,
    postgres_backups: Vec<PostgresBackupInfo>,
    sqlite_volumes: Vec<SqliteVolumeInfo>,
    sqlite_backups: Vec<SqliteBackupInfo>,
    redis_instances: Vec<RedisInstanceStatus>,
    redis_backups: Vec<RedisBackupInfo>,
    docker_volumes: Vec<DockerVolumeInfo>,
    volume_backups: Vec<VolumeBackupInfo>,
    image_digests: HashMap<String, String>,
    pinned_digests: Vec<(String, String, Vec<ResolvedImageDigest>)>,
    backup_seq: u64,
    command_runs: Vec<(String, Option<String>, String)>,
    supervisor_processes: Vec<SupervisorProcessInfo>,
    supervisor_configs: BTreeMap<String, String>,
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
                project_logs: HashMap::new(),
                project_runtime_services: HashMap::new(),
                project_service_actions: Vec::new(),
                healthcheck_healthy: true,
                activated_releases: Vec::new(),
                provisioned_postgres: Vec::new(),
                postgres_backups: Vec::new(),
                sqlite_volumes: Vec::new(),
                sqlite_backups: Vec::new(),
                redis_instances: Vec::new(),
                redis_backups: Vec::new(),
                docker_volumes: vec![
                    DockerVolumeInfo {
                        name: "rustops_shared_pgdata".to_owned(),
                        driver: "local".to_owned(),
                        mountpoint: "/var/lib/docker/volumes/rustops_shared_pgdata/_data"
                            .to_owned(),
                        project_slug: None,
                        attached_containers: vec!["rustops-postgres".to_owned()],
                        mount_paths: vec!["/var/lib/postgresql/data".to_owned()],
                        size_bytes: Some(64 * 1024 * 1024),
                        created_at: Some("2026-12-14T00:00:00Z".to_owned()),
                        backup_count: 1,
                        last_backup_at: Some("2026-12-15T00:00:00Z".to_owned()),
                        orphaned: false,
                        persistent_protected: true,
                    },
                    DockerVolumeInfo {
                        name: "unused_temp_cache_vol".to_owned(),
                        driver: "local".to_owned(),
                        mountpoint: "/var/lib/docker/volumes/unused_temp_cache_vol/_data"
                            .to_owned(),
                        project_slug: None,
                        attached_containers: Vec::new(),
                        mount_paths: Vec::new(),
                        size_bytes: Some(12 * 1024 * 1024),
                        created_at: Some("2026-12-10T00:00:00Z".to_owned()),
                        backup_count: 0,
                        last_backup_at: None,
                        orphaned: true,
                        persistent_protected: false,
                    },
                ],
                volume_backups: Vec::new(),
                image_digests: HashMap::new(),
                pinned_digests: Vec::new(),
                backup_seq: 0,
                command_runs: Vec::new(),
                supervisor_processes: default_fake_supervisor_processes(),
                supervisor_configs: default_fake_supervisor_configs(),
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

    pub fn set_project_runtime_services(
        &self,
        project_slug: impl Into<String>,
        services: Vec<ProjectRuntimeService>,
    ) {
        self.state
            .lock()
            .expect("fake agent mutex poisoned")
            .project_runtime_services
            .insert(project_slug.into(), services);
    }

    pub fn project_service_actions(&self) -> Vec<(String, String, ProjectServiceActionKind)> {
        self.state
            .lock()
            .expect("fake agent mutex poisoned")
            .project_service_actions
            .clone()
    }

    pub fn set_image_digest(&self, image_ref: impl Into<String>, digest: impl Into<String>) {
        self.state
            .lock()
            .expect("fake agent mutex poisoned")
            .image_digests
            .insert(image_ref.into(), digest.into());
    }

    pub fn pinned_digests(&self) -> Vec<(String, String, Vec<ResolvedImageDigest>)> {
        self.state
            .lock()
            .expect("fake agent mutex poisoned")
            .pinned_digests
            .clone()
    }

    pub fn set_project_logs(&self, project_slug: impl Into<String>, logs: impl Into<String>) {
        let mut guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.project_logs.insert(project_slug.into(), logs.into());
    }

    pub fn set_healthcheck_healthy(&self, healthy: bool) {
        let mut guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.healthcheck_healthy = healthy;
    }

    pub fn activated_releases(&self) -> Vec<String> {
        let guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.activated_releases.clone()
    }

    pub fn provisioned_postgres(&self) -> Vec<(String, String, String)> {
        let guard = self.state.lock().expect("fake agent mutex poisoned");
        guard
            .provisioned_postgres
            .iter()
            .map(|(slug, db, user, _)| (slug.clone(), db.clone(), user.clone()))
            .collect()
    }

    pub fn provisioned_postgres_with_modes(&self) -> Vec<(String, String, String, PostgresMode)> {
        let guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.provisioned_postgres.clone()
    }

    pub fn command_runs(&self) -> Vec<(String, Option<String>, String)> {
        let guard = self.state.lock().expect("fake agent mutex poisoned");
        guard.command_runs.clone()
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
            AgentOperation::ProjectLifecycle {
                project_slug,
                action,
                ..
            } => {
                let status = match action {
                    ServiceActionKind::Start | ServiceActionKind::Restart => ServiceStatus::Running,
                    ServiceActionKind::Stop => ServiceStatus::Stopped,
                };
                Ok(AgentResponse::ServiceActionResult {
                    status,
                    message: format!("fake {} project '{project_slug}'", action.as_str()),
                })
            }
            AgentOperation::FetchProjectLogs {
                project_slug,
                redact_values,
                ..
            } => {
                let raw = guard
                    .project_logs
                    .get(&project_slug)
                    .cloned()
                    .unwrap_or_default();
                let logs = rustops_protocol::redact_multiline_logs(&raw, &redact_values);
                Ok(AgentResponse::ProjectLogs { logs })
            }
            AgentOperation::InspectProjectServices {
                project_slug,
                expected_services,
                active_release,
                ..
            } => {
                let services = if let Some(preset) =
                    guard.project_runtime_services.get(&project_slug).cloned()
                {
                    preset
                } else {
                    expected_services
                        .into_iter()
                        .map(|exp| ProjectRuntimeService {
                            service_name: exp.service_name.clone(),
                            container_name: Some(exp.managed_container_name.unwrap_or_else(|| {
                                format!("rustops-{project_slug}-{}-1", exp.service_name)
                            })),
                            container_id: Some("fake12345678".to_owned()),
                            origin: exp.origin,
                            state: ServiceReconcileState::Running,
                            drift_reasons: Vec::new(),
                            image: exp.expected_image,
                            image_digest: Some("sha256:fake000011112222".to_owned()),
                            uptime_secs: Some(3600),
                            health_status: Some("healthy".to_owned()),
                            restart_count: 0,
                            last_exit_code: Some(0),
                            last_failure_reason: None,
                            oom_killed: false,
                            stats: RuntimeContainerStats {
                                cpu_percent: Some(1.2),
                                memory_bytes: Some(32 * 1024 * 1024),
                                memory_limit_bytes: Some(256 * 1024 * 1024),
                                net_rx_bytes: Some(10240),
                                net_tx_bytes: Some(20480),
                                block_read_bytes: Some(4096),
                                block_write_bytes: Some(8192),
                                pids: Some(4),
                            },
                            networks: vec!["default".to_owned()],
                            ports: Vec::new(),
                            volumes: Vec::new(),
                            depends_on: exp.depends_on,
                            active_release: active_release.clone(),
                            is_primary: exp.is_primary,
                            is_redis: exp.is_redis,
                            required: exp.required,
                        })
                        .collect()
                };
                Ok(AgentResponse::ProjectRuntimeSnapshot(
                    ProjectRuntimeSnapshot {
                        project_slug,
                        active_release,
                        services,
                        collected_at: chrono::Utc::now().to_rfc3339(),
                    },
                ))
            }
            AgentOperation::ProjectServiceAction {
                project_slug,
                service_name,
                action,
                ..
            } => {
                guard.project_service_actions.push((
                    project_slug.clone(),
                    service_name.clone(),
                    action,
                ));
                let next_state = match action {
                    ProjectServiceActionKind::Stop => ServiceReconcileState::Stopped,
                    _ => ServiceReconcileState::Running,
                };
                if let Some(svcs) = guard.project_runtime_services.get_mut(&project_slug)
                    && let Some(target) = svcs.iter_mut().find(|s| s.service_name == service_name)
                {
                    target.state = next_state;
                    if action == ProjectServiceActionKind::Restart {
                        target.restart_count = target.restart_count.saturating_add(1);
                    }
                }
                Ok(AgentResponse::ProjectServiceActionResult {
                    service_name: service_name.clone(),
                    action,
                    status: next_state,
                    message: format!(
                        "fake {} on '{project_slug}/{service_name}' (isolated)",
                        action.as_str()
                    ),
                    output: None,
                })
            }
            AgentOperation::InspectProjectServiceDetail {
                project_slug,
                service_name,
                container_name,
                redact_values,
            } => {
                let raw_env = vec![
                    "BIND_ADDR=0.0.0.0:8051".to_owned(),
                    "DATABASE_URL=postgres://secret:pw@rustops-postgres:5432/app".to_owned(),
                ];
                Ok(AgentResponse::SanitizedServiceInspect(
                    SanitizedServiceInspect {
                        service_name: service_name.clone(),
                        container_name: container_name
                            .unwrap_or_else(|| format!("rustops-{project_slug}-{service_name}-1")),
                        container_id: "fake1234567890abcdef".to_owned(),
                        image: "ghcr.io/l8pygit/selfl8py-userbot:latest".to_owned(),
                        image_digest: Some("sha256:fake000011112222".to_owned()),
                        state: "running".to_owned(),
                        health_status: Some("healthy".to_owned()),
                        restart_count: 0,
                        last_exit_code: Some(0),
                        oom_killed: false,
                        started_at: Some(chrono::Utc::now().to_rfc3339()),
                        finished_at: None,
                        command: Vec::new(),
                        entrypoint: Vec::new(),
                        working_dir: Some("/app".to_owned()),
                        networks: vec!["default".to_owned()],
                        ports: Vec::new(),
                        volumes: Vec::new(),
                        env_redacted: rustops_protocol::sanitize_env_pairs(
                            &raw_env,
                            &redact_values,
                        ),
                        labels: BTreeMap::new(),
                    },
                ))
            }
            AgentOperation::QueryProjectLogs {
                project_slug,
                service_name,
                tail_lines,
                previous,
                redact_values,
                ..
            } => {
                let raw = guard
                    .project_logs
                    .get(&project_slug)
                    .cloned()
                    .unwrap_or_default();
                let mut entries = Vec::new();
                let mut services = Vec::new();
                for line in raw.lines().take(tail_lines as usize) {
                    let (svc, msg) = match line.split_once(" | ") {
                        Some((s, m)) => (s.trim().to_owned(), m.trim()),
                        None => (
                            service_name.clone().unwrap_or_else(|| "app".to_owned()),
                            line,
                        ),
                    };
                    if let Some(filter) = &service_name
                        && &svc != filter
                    {
                        continue;
                    }
                    if !services.contains(&svc) {
                        services.push(svc.clone());
                    }
                    let redacted = redact_log_line(msg, &redact_values);
                    let level = classify_log_level(&redacted).to_owned();
                    entries.push(ProjectLogEntry {
                        timestamp: Some(chrono::Utc::now().to_rfc3339()),
                        service: svc,
                        stream: if level == "error" {
                            "stderr".to_owned()
                        } else {
                            "stdout".to_owned()
                        },
                        level,
                        line: redacted,
                        previous,
                        deployment_id: None,
                    });
                }
                Ok(AgentResponse::ProjectLogsPage(ProjectLogsResponse {
                    project_slug,
                    entries,
                    services,
                    truncated: false,
                    crash_timeline: Vec::new(),
                }))
            }
            AgentOperation::RemoveStackNetwork { network_name } => {
                Ok(AgentResponse::StackNetworkRemoved {
                    message: format!("fake removed stack network '{network_name}'"),
                    network_name,
                    removed: true,
                })
            }
            AgentOperation::ProvisionPostgres {
                project_slug,
                db_name,
                db_user,
                mode,
                ..
            } => {
                let already_exists = guard
                    .provisioned_postgres
                    .iter()
                    .any(|(_, d, _, m)| d == &db_name && *m == mode);
                guard.provisioned_postgres.push((
                    project_slug.clone(),
                    db_name.clone(),
                    db_user.clone(),
                    mode,
                ));
                let host = match mode {
                    PostgresMode::Shared => SHARED_POSTGRES_HOST.to_owned(),
                    PostgresMode::Dedicated => {
                        format!("rustops-pg-{}", project_slug.replace('_', "-"))
                    }
                };
                Ok(AgentResponse::PostgresProvisioned {
                    host: host.clone(),
                    port: SHARED_POSTGRES_PORT,
                    database: db_name.clone(),
                    username: db_user.clone(),
                    created_server: guard.provisioned_postgres.len() == 1,
                    created_database: !already_exists,
                    detail: format!(
                        "fake {} postgres ready (host={host}:{SHARED_POSTGRES_PORT}, db={db_name}, user={db_user})",
                        mode.as_str()
                    ),
                })
            }
            AgentOperation::InfraSnapshot | AgentOperation::EnsureSharedPostgres => {
                let mut shared_dbs = Vec::new();
                let mut dedicated_servers = Vec::new();
                let mut members = vec![SharedNetworkMember {
                    container_id: "fake00000001".to_owned(),
                    container_name: SHARED_POSTGRES_HOST.to_owned(),
                    ipv4: Some("172.24.0.2".to_owned()),
                    aliases: vec![SHARED_POSTGRES_HOST.to_owned()],
                    project_slug: None,
                    status: "running".to_owned(),
                }];
                let mut seen_shared = std::collections::HashSet::new();
                let mut seen_ded = std::collections::HashSet::new();
                for (slug, db, user, mode) in &guard.provisioned_postgres {
                    match mode {
                        PostgresMode::Shared => {
                            if seen_shared.insert(db.clone()) {
                                shared_dbs.push(PostgresDatabaseInfo {
                                    name: db.clone(),
                                    owner: user.clone(),
                                    size_bytes: 16 * 1024 * 1024,
                                    active_connections: 1,
                                    container_name: SHARED_POSTGRES_HOST.to_owned(),
                                    mode: PostgresMode::Shared,
                                    project_slug: Some(slug.clone()),
                                });
                            }
                        }
                        PostgresMode::Dedicated => {
                            let cname = format!("rustops-pg-{}", slug.replace('_', "-"));
                            if seen_ded.insert(cname.clone()) {
                                dedicated_servers.push(PostgresServerStatus {
                                    container_name: cname.clone(),
                                    host: cname.clone(),
                                    port: SHARED_POSTGRES_PORT,
                                    mode: PostgresMode::Dedicated,
                                    running: true,
                                    image: Some("postgres:16-alpine".to_owned()),
                                    volume: format!("rustops_pg_{}", slug.replace('-', "_")),
                                    project_slug: Some(slug.clone()),
                                    databases: vec![PostgresDatabaseInfo {
                                        name: db.clone(),
                                        owner: user.clone(),
                                        size_bytes: 12 * 1024 * 1024,
                                        active_connections: 1,
                                        container_name: cname.clone(),
                                        mode: PostgresMode::Dedicated,
                                        project_slug: Some(slug.clone()),
                                    }],
                                });
                                members.push(SharedNetworkMember {
                                    container_id: format!("fakeded{:05}", members.len()),
                                    container_name: cname.clone(),
                                    ipv4: Some(format!("172.24.0.{}", 10 + members.len())),
                                    aliases: vec![cname],
                                    project_slug: Some(slug.clone()),
                                    status: "running".to_owned(),
                                });
                            }
                        }
                    }
                }
                Ok(AgentResponse::InfraSnapshot(InfraSnapshot {
                    network: SharedNetworkStatus {
                        name: SHARED_DOCKER_NETWORK.to_owned(),
                        exists: true,
                        subnet: Some("172.24.0.0/16".to_owned()),
                        gateway: Some("172.24.0.1".to_owned()),
                        members,
                    },
                    shared_postgres: PostgresServerStatus {
                        container_name: SHARED_POSTGRES_HOST.to_owned(),
                        host: SHARED_POSTGRES_HOST.to_owned(),
                        port: SHARED_POSTGRES_PORT,
                        mode: PostgresMode::Shared,
                        running: true,
                        image: Some("postgres:16-alpine".to_owned()),
                        volume: "rustops_shared_pgdata".to_owned(),
                        project_slug: None,
                        databases: shared_dbs,
                    },
                    dedicated_postgres: dedicated_servers,
                    backups: guard.postgres_backups.clone(),
                    backup_dir: "/tmp/rustops-fake-pg-backups".to_owned(),
                    sqlite_volumes: guard.sqlite_volumes.clone(),
                    sqlite_backups: guard.sqlite_backups.clone(),
                    sqlite_backup_dir: "/tmp/rustops-fake-sqlite-backups".to_owned(),
                }))
            }
            AgentOperation::BackupPostgresDatabase {
                container_name,
                db_name,
            } => {
                guard.backup_seq += 1;
                let ts = 1_700_000_000 + guard.backup_seq;
                let info = PostgresBackupInfo {
                    filename: format!("{container_name}__{db_name}__{ts}.dump"),
                    db_name,
                    container_name,
                    size_bytes: 4096,
                    sha256_hex: "deadbeef0123456789".to_owned(),
                    created_at: ts.to_string(),
                };
                guard.postgres_backups.push(info.clone());
                Ok(AgentResponse::PostgresBackupCreated(info))
            }
            AgentOperation::RestorePostgresDatabase {
                container_name,
                db_name,
                backup_filename,
                ..
            } => Ok(AgentResponse::PostgresRestored {
                detail: format!("fake restored {backup_filename} into {container_name}/{db_name}"),
                container_name,
                db_name,
                backup_filename,
            }),
            AgentOperation::DeletePostgresBackup { filename } => {
                let before = guard.postgres_backups.len();
                guard.postgres_backups.retain(|b| b.filename != filename);
                if guard.postgres_backups.len() == before {
                    return Err(RpcError {
                        code: RpcErrorCode::NotFound,
                        message: format!("fake backup '{filename}' not found"),
                    });
                }
                Ok(AgentResponse::PostgresBackupDeleted { filename })
            }
            AgentOperation::ImportPostgresBackup {
                staged_path,
                container_name,
                db_name,
                original_filename,
                ..
            } => {
                let bytes = std::fs::read(&staged_path).map_err(|err| RpcError {
                    code: RpcErrorCode::NotFound,
                    message: format!("fake staged upload missing: {err}"),
                })?;
                let is_sql = original_filename
                    .as_deref()
                    .map(|s| s.to_ascii_lowercase().ends_with(".sql"))
                    .unwrap_or_else(|| !bytes.starts_with(b"PGDMP"));
                if !is_sql && !bytes.starts_with(b"PGDMP") {
                    return Err(RpcError {
                        code: RpcErrorCode::InvalidRequest,
                        message: "missing PGDMP header".to_owned(),
                    });
                }
                guard.backup_seq += 1;
                let ts = 1_700_000_000 + guard.backup_seq;
                let ext = if is_sql { "sql" } else { "dump" };
                let backup_filename = format!("{container_name}__{db_name}__upload_{ts}.{ext}");
                guard.postgres_backups.push(PostgresBackupInfo {
                    filename: backup_filename.clone(),
                    db_name: db_name.clone(),
                    container_name: container_name.clone(),
                    size_bytes: bytes.len() as u64,
                    sha256_hex: "fakeimport".to_owned(),
                    created_at: ts.to_string(),
                });
                Ok(AgentResponse::PostgresRestored {
                    detail: format!(
                        "fake imported {} bytes into {container_name}/{db_name}",
                        bytes.len()
                    ),
                    container_name,
                    db_name,
                    backup_filename,
                })
            }
            AgentOperation::DumpExternalPostgres {
                external_url,
                label,
            } => {
                if !(external_url.starts_with("postgres://")
                    || external_url.starts_with("postgresql://"))
                {
                    return Err(RpcError {
                        code: RpcErrorCode::InvalidRequest,
                        message: "invalid external postgres url".to_owned(),
                    });
                }
                guard.backup_seq += 1;
                let ts = 1_700_000_000 + guard.backup_seq;
                let info = PostgresBackupInfo {
                    filename: format!("external__{label}__{ts}.dump"),
                    db_name: label,
                    container_name: "external".to_owned(),
                    size_bytes: 2048,
                    sha256_hex: "fakeextdump".to_owned(),
                    created_at: ts.to_string(),
                };
                guard.postgres_backups.push(info.clone());
                Ok(AgentResponse::PostgresBackupCreated(info))
            }
            AgentOperation::RestoreExternalPostgres {
                external_url,
                backup_filename,
            } => {
                if !(external_url.starts_with("postgres://")
                    || external_url.starts_with("postgresql://"))
                {
                    return Err(RpcError {
                        code: RpcErrorCode::InvalidRequest,
                        message: "invalid external postgres url".to_owned(),
                    });
                }
                Ok(AgentResponse::PostgresRestored {
                    container_name: "external".to_owned(),
                    db_name: "external".to_owned(),
                    detail: format!("fake restored {backup_filename} into external postgres"),
                    backup_filename,
                })
            }
            AgentOperation::DropPostgresDatabase {
                container_name,
                db_name,
                remove_dedicated_container,
                backup_first,
                ..
            } => {
                let backup_filename = if backup_first {
                    guard.backup_seq += 1;
                    let ts = 1_700_000_000 + guard.backup_seq;
                    let fname = format!("{container_name}__{db_name}__{ts}.dump");
                    guard.postgres_backups.push(PostgresBackupInfo {
                        filename: fname.clone(),
                        db_name: db_name.clone(),
                        container_name: container_name.clone(),
                        size_bytes: 4096,
                        sha256_hex: "fakedropbackup".to_owned(),
                        created_at: ts.to_string(),
                    });
                    Some(fname)
                } else {
                    None
                };
                let target_mode = if container_name == SHARED_POSTGRES_HOST {
                    PostgresMode::Shared
                } else {
                    PostgresMode::Dedicated
                };
                guard
                    .provisioned_postgres
                    .retain(|(_, db, _, mode)| !(db == &db_name && *mode == target_mode));
                let removed_container =
                    target_mode == PostgresMode::Dedicated && remove_dedicated_container;
                Ok(AgentResponse::PostgresDatabaseDropped {
                    detail: format!("fake dropped {container_name}/{db_name}"),
                    container_name,
                    db_name,
                    removed_container,
                    backup_filename,
                })
            }
            AgentOperation::BackupSqliteVolume {
                project_slug,
                volume_name,
                ..
            } => {
                guard.backup_seq += 1;
                let ts = 1_700_000_000 + guard.backup_seq;
                if !guard
                    .sqlite_volumes
                    .iter()
                    .any(|v| v.volume_name == volume_name)
                {
                    guard.sqlite_volumes.push(SqliteVolumeInfo {
                        volume_name: volume_name.clone(),
                        project_slug: Some(project_slug.clone()),
                    });
                }
                let info = SqliteBackupInfo {
                    filename: format!("{project_slug}__{volume_name}__{ts}.db"),
                    project_slug,
                    volume_name,
                    size_bytes: 8192,
                    sha256_hex: "fakesqlitebackup".to_owned(),
                    created_at: ts.to_string(),
                };
                guard.sqlite_backups.push(info.clone());
                Ok(AgentResponse::SqliteBackupCreated(info))
            }
            AgentOperation::RestoreSqliteBackup {
                project_slug,
                volume_name,
                db_path,
                backup_filename,
            } => Ok(AgentResponse::SqliteRestored {
                detail: format!(
                    "fake restored SQLite {backup_filename} into {volume_name}:{db_path}"
                ),
                project_slug,
                volume_name,
                db_path,
                pre_backup_filename: None,
            }),
            AgentOperation::ImportSqliteDatabase {
                project_slug,
                volume_name,
                db_path,
                staged_path,
            } => {
                let bytes = std::fs::read(&staged_path).map_err(|err| RpcError {
                    code: RpcErrorCode::NotFound,
                    message: format!("fake staged sqlite upload missing: {err}"),
                })?;
                if bytes.len() < 100 || !bytes.starts_with(b"SQLite format 3\0") {
                    return Err(RpcError {
                        code: RpcErrorCode::InvalidRequest,
                        message: "file is not a valid SQLite 3 database".to_owned(),
                    });
                }
                if !guard
                    .sqlite_volumes
                    .iter()
                    .any(|v| v.volume_name == volume_name)
                {
                    guard.sqlite_volumes.push(SqliteVolumeInfo {
                        volume_name: volume_name.clone(),
                        project_slug: Some(project_slug.clone()),
                    });
                }
                Ok(AgentResponse::SqliteRestored {
                    detail: format!(
                        "fake imported SQLite ({} bytes) into {volume_name}:{db_path}",
                        bytes.len()
                    ),
                    project_slug,
                    volume_name,
                    db_path,
                    pre_backup_filename: None,
                })
            }
            AgentOperation::DeleteSqliteBackup { filename } => {
                let before = guard.sqlite_backups.len();
                guard.sqlite_backups.retain(|b| b.filename != filename);
                if guard.sqlite_backups.len() == before {
                    return Err(RpcError {
                        code: RpcErrorCode::NotFound,
                        message: format!("fake sqlite backup '{filename}' not found"),
                    });
                }
                Ok(AgentResponse::SqliteBackupDeleted { filename })
            }
            AgentOperation::ProvisionRedis(req) => {
                let is_shared = req.mode == RedisMode::Shared;
                let is_unix =
                    req.mode == RedisMode::Unix || req.connection == RedisConnectionKind::Unix;
                let container_name = if is_shared {
                    SHARED_REDIS_HOST.to_owned()
                } else {
                    format!("rustops-redis-{}", req.project_slug.replace('_', "-"))
                };
                let volume_name = if is_shared {
                    "rustops_shared_redis_data".to_owned()
                } else if is_unix {
                    format!("rustops_redis_sock_{}", req.project_slug.replace('-', "_"))
                } else {
                    format!("rustops_redis_{}", req.project_slug.replace('-', "_"))
                };
                let status = RedisInstanceStatus {
                    container_name: container_name.clone(),
                    mode: req.mode,
                    engine: req.engine,
                    image: Some(req.image.clone()),
                    running: true,
                    connection: if is_unix && !is_shared {
                        RedisConnectionKind::Unix
                    } else {
                        RedisConnectionKind::Tcp
                    },
                    host: container_name.clone(),
                    port: if is_unix && !is_shared {
                        None
                    } else {
                        Some(SHARED_REDIS_PORT)
                    },
                    unix_socket_path: if is_unix && !is_shared {
                        Some(
                            req.unix_socket_path
                                .clone()
                                .unwrap_or_else(|| "/run/rustops-redis/redis.sock".to_owned()),
                        )
                    } else {
                        None
                    },
                    volume_name: volume_name.clone(),
                    project_slug: (!is_shared).then(|| req.project_slug.clone()),
                    persistence_enabled: req.persistence,
                    maxmemory: Some(req.maxmemory.clone()),
                    eviction_policy: Some(req.eviction_policy.clone()),
                };
                guard
                    .redis_instances
                    .retain(|i| i.container_name != container_name);
                guard.redis_instances.push(status);
                Ok(AgentResponse::RedisProvisioned(RedisProvisionedInfo {
                    container_name: container_name.clone(),
                    mode: req.mode,
                    engine: req.engine,
                    connection: if is_unix && !is_shared {
                        RedisConnectionKind::Unix
                    } else {
                        RedisConnectionKind::Tcp
                    },
                    host: container_name.clone(),
                    port: if is_unix && !is_shared {
                        None
                    } else {
                        Some(SHARED_REDIS_PORT)
                    },
                    unix_socket_path: if is_unix && !is_shared {
                        Some(
                            req.unix_socket_path
                                .unwrap_or_else(|| "/run/rustops-redis/redis.sock".to_owned()),
                        )
                    } else {
                        None
                    },
                    volume_name,
                    acl_username: req.acl_username,
                    database_index: req.database_index,
                    detail: format!("fake provisioned Redis {container_name}"),
                }))
            }
            AgentOperation::InspectRedisOverview => {
                let shared_redis = guard
                    .redis_instances
                    .iter()
                    .find(|i| i.mode == RedisMode::Shared)
                    .cloned();
                let dedicated_instances = guard
                    .redis_instances
                    .iter()
                    .filter(|i| i.mode != RedisMode::Shared)
                    .cloned()
                    .collect();
                Ok(AgentResponse::RedisOverview(RedisOverviewSnapshot {
                    shared_redis,
                    dedicated_instances,
                    backups: guard.redis_backups.clone(),
                }))
            }
            AgentOperation::InspectRedisMetrics { container_name, .. } => {
                Ok(AgentResponse::RedisMetrics(RedisMetricsSnapshot {
                    container_name,
                    used_memory_bytes: 8 * 1024 * 1024,
                    peak_memory_bytes: 12 * 1024 * 1024,
                    maxmemory_bytes: 64 * 1024 * 1024,
                    connected_clients: 4,
                    ops_per_sec: 120,
                    keyspace_hits: 940,
                    keyspace_misses: 60,
                    hit_ratio: 94.0,
                    evicted_keys: 0,
                    expired_keys: 18,
                    fragmentation_ratio: 1.12,
                    uptime_secs: 7200,
                    persistence_status: "Cache-only (persistence disabled)".to_owned(),
                    ping_latency_ms: 0.35,
                }))
            }
            AgentOperation::TestRedisConnection { target, .. } => {
                Ok(AgentResponse::RedisConnectionTested {
                    reachable: true,
                    latency_ms: 0.42,
                    detail: format!("fake PONG from {target}"),
                })
            }
            AgentOperation::RotateRedisPassword { container_name, .. } => {
                Ok(AgentResponse::RedisPasswordRotated {
                    detail: format!("fake rotated Redis password on {container_name}"),
                    container_name,
                })
            }
            AgentOperation::BackupRedis {
                project_slug,
                container_name,
                ..
            } => {
                guard.backup_seq += 1;
                let ts = 1_700_000_000 + guard.backup_seq;
                let info = RedisBackupInfo {
                    filename: format!("{project_slug}__{container_name}__{ts}.tar.gz"),
                    project_slug,
                    container_name,
                    size_bytes: 4096,
                    sha256_hex: "fakeredisbackup".to_owned(),
                    created_at: ts.to_string(),
                };
                guard.redis_backups.push(info.clone());
                Ok(AgentResponse::RedisBackupCreated(info))
            }
            AgentOperation::RestoreRedis {
                container_name,
                backup_filename,
                ..
            } => Ok(AgentResponse::RedisRestored {
                detail: format!("fake restored {backup_filename} into {container_name}"),
                container_name,
                backup_filename,
            }),
            AgentOperation::DeleteRedisBackup { filename } => {
                let before = guard.redis_backups.len();
                guard.redis_backups.retain(|b| b.filename != filename);
                if guard.redis_backups.len() == before {
                    return Err(RpcError {
                        code: RpcErrorCode::NotFound,
                        message: format!("fake redis backup '{filename}' not found"),
                    });
                }
                Ok(AgentResponse::RedisBackupDeleted { filename })
            }
            AgentOperation::ListVolumes { .. } => Ok(AgentResponse::VolumesList {
                volumes: guard.docker_volumes.clone(),
                backups: guard.volume_backups.clone(),
            }),
            AgentOperation::BackupVolume {
                volume_name,
                project_slug,
            } => {
                guard.backup_seq += 1;
                let ts = 1_700_000_000 + guard.backup_seq;
                let info = VolumeBackupInfo {
                    filename: format!(
                        "{}__{volume_name}__{ts}.tar.gz",
                        project_slug.as_deref().unwrap_or("unassigned")
                    ),
                    volume_name,
                    project_slug,
                    size_bytes: 16384,
                    sha256_hex: "fakevolbackup".to_owned(),
                    created_at: ts.to_string(),
                };
                guard.volume_backups.push(info.clone());
                Ok(AgentResponse::VolumeBackupCreated(info))
            }
            AgentOperation::RestoreVolume {
                volume_name,
                backup_filename,
            } => Ok(AgentResponse::VolumeRestored {
                detail: format!("fake restored {backup_filename} into {volume_name}"),
                volume_name,
                backup_filename,
            }),
            AgentOperation::MigrateVolume {
                source_volume,
                target_volume,
            } => Ok(AgentResponse::VolumeMigrated {
                detail: format!("fake migrated {source_volume} -> {target_volume}"),
                source_volume,
                target_volume,
            }),
            AgentOperation::PreviewVolumeCleanup { .. } => {
                let orphaned: Vec<DockerVolumeInfo> = guard
                    .docker_volumes
                    .iter()
                    .filter(|v| v.orphaned && !v.persistent_protected)
                    .cloned()
                    .collect();
                let reclaimable: u64 = orphaned.iter().filter_map(|v| v.size_bytes).sum();
                let protected_skipped = guard
                    .docker_volumes
                    .iter()
                    .filter(|v| v.orphaned && v.persistent_protected)
                    .count();
                Ok(AgentResponse::VolumeCleanupPreview(VolumeCleanupPreview {
                    orphaned_volumes: orphaned,
                    reclaimable_bytes: reclaimable,
                    protected_skipped_count: protected_skipped,
                }))
            }
            AgentOperation::PruneOrphanedVolumes { volume_names } => {
                let mut removed = Vec::new();
                let mut skipped_protected = Vec::new();
                let mut reclaimed_bytes = 0u64;
                let mut remaining = Vec::new();
                for v in guard.docker_volumes.drain(..) {
                    if volume_names.contains(&v.name) {
                        if !v.orphaned || v.persistent_protected {
                            skipped_protected.push(v.name.clone());
                            remaining.push(v);
                        } else {
                            reclaimed_bytes += v.size_bytes.unwrap_or(0);
                            removed.push(v.name);
                        }
                    } else {
                        remaining.push(v);
                    }
                }
                guard.docker_volumes = remaining;
                Ok(AgentResponse::VolumesPruned {
                    removed,
                    skipped_protected,
                    reclaimed_bytes,
                })
            }
            AgentOperation::ResolveImageDigests { images, .. } => {
                let resolved = images
                    .into_iter()
                    .map(|(svc, img)| {
                        let dig = guard
                            .image_digests
                            .get(&img)
                            .cloned()
                            .unwrap_or_else(|| format!("sha256:fake_{}", svc));
                        ResolvedImageDigest {
                            service_name: svc,
                            image_ref: img,
                            digest: dig,
                        }
                    })
                    .collect();
                Ok(AgentResponse::ImageDigestsResolved(resolved))
            }
            AgentOperation::PinReleaseDigests {
                project_slug,
                release_id,
                digests,
            } => {
                guard
                    .pinned_digests
                    .push((project_slug.clone(), release_id.clone(), digests));
                Ok(AgentResponse::ReleaseDigestsPinned {
                    override_path: format!(
                        "/srv/rustops/releases/{project_slug}/{release_id}/docker-compose.rustops-digests.yml"
                    ),
                })
            }
            AgentOperation::RunProjectCommand {
                project_slug,
                service,
                command,
                ..
            } => {
                let svc = service.clone().unwrap_or_else(|| "app".to_owned());
                guard
                    .command_runs
                    .push((project_slug.clone(), service, command.clone()));
                Ok(AgentResponse::ProjectCommandResult {
                    exit_code: 0,
                    stdout: format!("fake ran '{command}' in {project_slug}/{svc}"),
                    stderr: String::new(),
                    service: svc,
                })
            }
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
            AgentOperation::SupervisorSnapshot { socket_path } => {
                Ok(AgentResponse::SupervisorSnapshot(SupervisorSnapshot {
                    daemon: SupervisorDaemonInfo {
                        available: true,
                        endpoint: socket_path
                            .unwrap_or_else(|| "unix:///run/supervisor.sock".to_owned()),
                        supervisor_version: Some("4.2.5".to_owned()),
                        api_version: Some("3.0".to_owned()),
                        identification: Some("supervisor".to_owned()),
                        state_code: Some(1),
                        state_name: Some("RUNNING".to_owned()),
                        pid: Some(410),
                        error: None,
                    },
                    processes: guard.supervisor_processes.clone(),
                }))
            }
            AgentOperation::SupervisorAction {
                action,
                target,
                signal,
                ..
            } => {
                let target_str = target.as_deref().unwrap_or("");
                match action {
                    SupervisorActionKind::Start | SupervisorActionKind::Restart => {
                        for p in &mut guard.supervisor_processes {
                            if p.full_name == target_str || p.name == target_str {
                                p.state = 20;
                                p.statename = "RUNNING".to_owned();
                                p.pid = if p.pid == 0 { 4201 } else { p.pid };
                                p.uptime_secs = Some(10);
                                p.spawnerr.clear();
                                p.description = format!("pid {}, uptime 0:00:10", p.pid);
                            }
                        }
                        Ok(AgentResponse::SupervisorActionResult(
                            SupervisorActionResult {
                                ok: true,
                                message: format!("{} {target_str} succeeded", action.as_str()),
                                ..Default::default()
                            },
                        ))
                    }
                    SupervisorActionKind::Stop => {
                        for p in &mut guard.supervisor_processes {
                            if p.full_name == target_str || p.name == target_str {
                                p.state = 0;
                                p.statename = "STOPPED".to_owned();
                                p.pid = 0;
                                p.uptime_secs = None;
                                p.description = "Stopped by user".to_owned();
                            }
                        }
                        Ok(AgentResponse::SupervisorActionResult(
                            SupervisorActionResult {
                                ok: true,
                                message: format!("Stopped {target_str}"),
                                ..Default::default()
                            },
                        ))
                    }
                    SupervisorActionKind::StartGroup | SupervisorActionKind::RestartGroup => {
                        for p in &mut guard.supervisor_processes {
                            if p.group == target_str {
                                p.state = 20;
                                p.statename = "RUNNING".to_owned();
                                p.pid = 4210;
                                p.uptime_secs = Some(5);
                            }
                        }
                        Ok(AgentResponse::SupervisorActionResult(
                            SupervisorActionResult {
                                ok: true,
                                message: format!("{} group {target_str}", action.as_str()),
                                ..Default::default()
                            },
                        ))
                    }
                    SupervisorActionKind::StopGroup => {
                        for p in &mut guard.supervisor_processes {
                            if p.group == target_str {
                                p.state = 0;
                                p.statename = "STOPPED".to_owned();
                                p.pid = 0;
                                p.uptime_secs = None;
                            }
                        }
                        Ok(AgentResponse::SupervisorActionResult(
                            SupervisorActionResult {
                                ok: true,
                                message: format!("Stopped group {target_str}"),
                                ..Default::default()
                            },
                        ))
                    }
                    SupervisorActionKind::StartAll | SupervisorActionKind::RestartAll => {
                        for p in &mut guard.supervisor_processes {
                            p.state = 20;
                            p.statename = "RUNNING".to_owned();
                            p.pid = 4220;
                            p.uptime_secs = Some(5);
                        }
                        Ok(AgentResponse::SupervisorActionResult(
                            SupervisorActionResult {
                                ok: true,
                                message: format!("{} succeeded", action.as_str()),
                                ..Default::default()
                            },
                        ))
                    }
                    SupervisorActionKind::StopAll => {
                        for p in &mut guard.supervisor_processes {
                            p.state = 0;
                            p.statename = "STOPPED".to_owned();
                            p.pid = 0;
                            p.uptime_secs = None;
                        }
                        Ok(AgentResponse::SupervisorActionResult(
                            SupervisorActionResult {
                                ok: true,
                                message: "Stopped all processes".to_owned(),
                                ..Default::default()
                            },
                        ))
                    }
                    SupervisorActionKind::ClearLog | SupervisorActionKind::ClearAllLogs => Ok(
                        AgentResponse::SupervisorActionResult(SupervisorActionResult {
                            ok: true,
                            message: "Cleared supervisor logs".to_owned(),
                            ..Default::default()
                        }),
                    ),
                    SupervisorActionKind::Signal => {
                        let sig = validate_supervisor_signal(signal.as_deref().unwrap_or(""))
                            .map_err(|msg| RpcError {
                                code: RpcErrorCode::InvalidRequest,
                                message: msg,
                            })?;
                        Ok(AgentResponse::SupervisorActionResult(
                            SupervisorActionResult {
                                ok: true,
                                message: format!("Sent SIG{sig} to {target_str}"),
                                ..Default::default()
                            },
                        ))
                    }
                    SupervisorActionKind::Reread => Ok(AgentResponse::SupervisorActionResult(
                        SupervisorActionResult {
                            ok: true,
                            message: "Reread complete: 1 changed".to_owned(),
                            added: vec![],
                            changed: vec!["workers".to_owned()],
                            removed: vec![],
                        },
                    )),
                    SupervisorActionKind::Update => Ok(AgentResponse::SupervisorActionResult(
                        SupervisorActionResult {
                            ok: true,
                            message: "Updated groups: 1 changed".to_owned(),
                            added: vec![],
                            changed: vec!["workers".to_owned()],
                            removed: vec![],
                        },
                    )),
                    SupervisorActionKind::RestartDaemon => Ok(
                        AgentResponse::SupervisorActionResult(SupervisorActionResult {
                            ok: true,
                            message: "Requested supervisord daemon restart".to_owned(),
                            ..Default::default()
                        }),
                    ),
                }
            }
            AgentOperation::SupervisorTailLog {
                target,
                stream,
                offset,
                ..
            } => {
                let sample = match stream {
                    SupervisorLogStream::Stdout => format!(
                        "[stdout] {target} ready\n[stdout] BOT_TOKEN=123456:fake-secret-value loaded\n"
                    ),
                    SupervisorLogStream::Stderr => {
                        format!("[stderr] {target} warning: minor retry\n")
                    }
                };
                let next_offset = sample.len() as i64;
                let data = if offset >= next_offset {
                    String::new()
                } else {
                    sample[offset.max(0) as usize..].to_owned()
                };
                Ok(AgentResponse::SupervisorLogChunk(SupervisorLogChunk {
                    stream,
                    data,
                    offset: next_offset,
                    overflow: false,
                }))
            }
            AgentOperation::SupervisorListConfigs => {
                let files = guard
                    .supervisor_configs
                    .iter()
                    .map(|(name, content)| SupervisorConfigFileSummary {
                        filename: name.clone(),
                        path: format!("/etc/supervisor/conf.d/{name}"),
                        size_bytes: content.len() as u64,
                        modified_at: None,
                        programs: extract_conf_programs(content),
                    })
                    .collect();
                Ok(AgentResponse::SupervisorConfigList {
                    conf_dir: "/etc/supervisor/conf.d".to_owned(),
                    available: true,
                    files,
                })
            }
            AgentOperation::SupervisorReadConfig { filename } => {
                let clean =
                    validate_supervisor_config_filename(&filename).map_err(|msg| RpcError {
                        code: RpcErrorCode::InvalidRequest,
                        message: msg,
                    })?;
                let content = guard
                    .supervisor_configs
                    .get(clean)
                    .cloned()
                    .ok_or_else(|| RpcError {
                        code: RpcErrorCode::NotFound,
                        message: format!("supervisor config '{clean}' not found"),
                    })?;
                Ok(AgentResponse::SupervisorConfigRead(SupervisorConfigFile {
                    filename: clean.to_owned(),
                    path: format!("/etc/supervisor/conf.d/{clean}"),
                    programs: extract_conf_programs(&content),
                    content,
                }))
            }
            AgentOperation::SupervisorWriteConfig { filename, content } => {
                let clean =
                    validate_supervisor_config_filename(&filename).map_err(|msg| RpcError {
                        code: RpcErrorCode::InvalidRequest,
                        message: msg,
                    })?;
                let existed = guard
                    .supervisor_configs
                    .insert(clean.to_owned(), content)
                    .is_some();
                Ok(AgentResponse::SupervisorConfigWritten {
                    filename: clean.to_owned(),
                    path: format!("/etc/supervisor/conf.d/{clean}"),
                    backup_path: existed
                        .then(|| format!("/etc/supervisor/conf.d/.rustops-backups/{clean}.bak")),
                })
            }
            AgentOperation::SupervisorDeleteConfig { filename } => {
                let clean =
                    validate_supervisor_config_filename(&filename).map_err(|msg| RpcError {
                        code: RpcErrorCode::InvalidRequest,
                        message: msg,
                    })?;
                if guard.supervisor_configs.remove(clean).is_none() {
                    return Err(RpcError {
                        code: RpcErrorCode::NotFound,
                        message: format!("supervisor config '{clean}' not found"),
                    });
                }
                Ok(AgentResponse::SupervisorConfigDeleted {
                    filename: clean.to_owned(),
                    path: format!("/etc/supervisor/conf.d/{clean}"),
                })
            }
        }
    }
}

fn default_fake_supervisor_processes() -> Vec<SupervisorProcessInfo> {
    vec![
        SupervisorProcessInfo {
            name: "worker-01".to_owned(),
            group: "workers".to_owned(),
            full_name: "workers:worker-01".to_owned(),
            state: 20,
            statename: "RUNNING".to_owned(),
            pid: 4201,
            start: 1_700_000_000,
            stop: 0,
            now: 1_700_007_200,
            uptime_secs: Some(7200),
            exitstatus: 0,
            spawnerr: String::new(),
            description: "pid 4201, uptime 2:00:00".to_owned(),
            stdout_logfile: "/var/log/supervisor/worker-01.log".to_owned(),
            stderr_logfile: "/var/log/supervisor/worker-01.err.log".to_owned(),
            memory_bytes: Some(48 * 1024 * 1024),
            threads: Some(4),
        },
        SupervisorProcessInfo {
            name: "worker-02".to_owned(),
            group: "workers".to_owned(),
            full_name: "workers:worker-02".to_owned(),
            state: 0,
            statename: "STOPPED".to_owned(),
            pid: 0,
            start: 1_700_000_000,
            stop: 1_700_003_600,
            now: 1_700_007_200,
            uptime_secs: None,
            exitstatus: 0,
            spawnerr: String::new(),
            description: "Dec 13 12:00 PM".to_owned(),
            stdout_logfile: "/var/log/supervisor/worker-02.log".to_owned(),
            stderr_logfile: "/var/log/supervisor/worker-02.err.log".to_owned(),
            memory_bytes: None,
            threads: None,
        },
    ]
}

fn default_fake_supervisor_configs() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert(
        "workers.conf".to_owned(),
        "[program:worker-01]\ncommand=/usr/bin/python3 /srv/workers/run.py\nautostart=true\nautorestart=true\n"
            .to_owned(),
    );
    map
}
