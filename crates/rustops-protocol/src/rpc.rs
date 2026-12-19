use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::deploy_ci::ResolvedImageDigest;
use crate::discovery::{DiscoverySnapshot, ProjectDirSummary};
use crate::domain::{Runtime, ServiceStatus};
use crate::manifest::{HealthcheckKind, ManifestComponent, PostgresMode, RedisMode};
use crate::redis_storage::{
    DockerVolumeInfo, RedisBackupInfo, RedisMetricsSnapshot, RedisOverviewSnapshot,
    RedisProvisionRequest, RedisProvisionedInfo, VolumeBackupInfo, VolumeCleanupPreview,
};
use crate::runtime_services::{
    ExpectedProjectService, ProjectLogsResponse, ProjectRuntimeSnapshot, ProjectServiceActionKind,
    SanitizedServiceInspect, ServiceReconcileState,
};
use crate::supervisor::{
    SupervisorActionKind, SupervisorActionResult, SupervisorConfigFile,
    SupervisorConfigFileSummary, SupervisorLogChunk, SupervisorLogStream, SupervisorSnapshot,
};

/// Decrypted container registry credential passed strictly over the authenticated
/// server -> agent Unix socket during `ActivateRelease` (never written to `.env` or repo files).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryAuth {
    pub registry: String,
    pub username: String,
    pub password_or_token: String,
}

impl fmt::Debug for RegistryAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryAuth")
            .field("registry", &self.registry)
            .field("username", &self.username)
            .field("password_or_token", &"[REDACTED]")
            .finish()
    }
}

pub const DOCKER_HUB_CONFIG_KEY: &str = "https://index.docker.io/v1/";

/// Validates and normalizes a container registry host for storage/display:
/// - Strips optional `https://` / `http://` scheme and trailing path/slashes.
/// - Normalizes Docker Hub aliases (`docker.io`, `index.docker.io`, `registry-1.docker.io`,
///   `registry.hub.docker.com`, `hub.docker.com`) to `docker.io`.
/// - Preserves host[:port] for `ghcr.io` and custom registries (e.g. `registry.example.com:5000`).
pub fn normalize_registry_host(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("registry host is required".to_owned());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("registry host must not contain whitespace or control characters".to_owned());
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("HTTPS://"))
        .or_else(|| trimmed.strip_prefix("HTTP://"))
        .unwrap_or(trimmed);
    if without_scheme.contains("://")
        || without_scheme.contains('@')
        || without_scheme.contains('?')
        || without_scheme.contains('#')
        || without_scheme.contains("..")
    {
        return Err(format!("invalid registry host '{raw}'"));
    }
    let host_port = without_scheme
        .split('/')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if host_port.is_empty() || host_port.len() > 253 {
        return Err(format!("invalid registry host '{raw}'"));
    }
    let (host, port_opt) = match host_port.rsplit_once(':') {
        Some((h, p)) => {
            let port_num: u16 = p
                .parse()
                .map_err(|_| format!("invalid registry port in '{raw}'"))?;
            if port_num == 0 {
                return Err(format!("invalid registry port in '{raw}'"));
            }
            (h, Some(port_num))
        }
        None => (host_port.as_str(), None),
    };
    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.starts_with('-')
        || host.ends_with('-')
        || !host
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-'))
    {
        return Err(format!("invalid registry host '{raw}'"));
    }
    if port_opt.is_none()
        && matches!(
            host,
            "docker.io"
                | "index.docker.io"
                | "registry-1.docker.io"
                | "registry.hub.docker.com"
                | "hub.docker.com"
        )
    {
        return Ok("docker.io".to_owned());
    }
    match port_opt {
        Some(p) => Ok(format!("{host}:{p}")),
        None => Ok(host.to_owned()),
    }
}

/// Converts a validated registry host into the exact key Docker CLI looks up under `auths`
/// in `$DOCKER_CONFIG/config.json` (`docker.io` -> `https://index.docker.io/v1/`).
pub fn docker_config_registry_key(raw: &str) -> Result<String, String> {
    let canonical = normalize_registry_host(raw)?;
    if canonical == "docker.io" {
        Ok(DOCKER_HUB_CONFIG_KEY.to_owned())
    } else {
        Ok(canonical)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcRequestEnvelope {
    pub version: u16,
    pub request_id: String,
    pub actor: String,
    pub timeout_secs: Option<u32>,
    pub operation: AgentOperation,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcResponseEnvelope {
    pub version: u16,
    pub request_id: String,
    pub result: Result<AgentResponse, RpcError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[error("{code}: {message}")]
pub struct RpcError {
    pub code: RpcErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RpcErrorCode {
    UnsupportedVersion,
    UnauthorizedPeer,
    FrameTooLarge,
    InvalidRequest,
    PolicyDenied,
    ProtectedService,
    NotFound,
    UnsupportedRuntime,
    Timeout,
    Cancelled,
    RuntimeError,
}

impl RpcErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedVersion => "unsupported_version",
            Self::UnauthorizedPeer => "unauthorized_peer",
            Self::FrameTooLarge => "frame_too_large",
            Self::InvalidRequest => "invalid_request",
            Self::PolicyDenied => "policy_denied",
            Self::ProtectedService => "protected_service",
            Self::NotFound => "not_found",
            Self::UnsupportedRuntime => "unsupported_runtime",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::RuntimeError => "runtime_error",
        }
    }
}

impl fmt::Display for RpcErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", content = "payload", rename_all = "snake_case")]
pub enum AgentOperation {
    Ping,
    HostInfo,
    PolicySummary,
    CheckTargetPolicy {
        runtime: Runtime,
        target: String,
    },
    OperationStatus {
        op_id: String,
    },
    CancelOperation {
        op_id: String,
    },
    DiscoverAll,
    InspectProjectDir {
        path: String,
    },
    ServiceStatus {
        runtime: Runtime,
        target: String,
    },
    ServiceAction {
        runtime: Runtime,
        target: String,
        action: ServiceActionKind,
    },
    ServiceLogs {
        runtime: Runtime,
        target: String,
        limit: usize,
        cursor: Option<String>,
    },
    ServiceMetrics {
        runtime: Runtime,
        target: String,
    },
    StageRelease {
        project_slug: String,
        release_id: String,
        source_dir: String,
        env_vars: Vec<(String, String)>,
        run_on_host_build: bool,
        compose_file: Option<String>,
        #[serde(default)]
        runtime_mode: Option<String>,
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        shared_network: bool,
        #[serde(default)]
        network_alias: Option<String>,
        #[serde(default)]
        compose_service: Option<String>,
        #[serde(default)]
        components: Vec<ManifestComponent>,
        #[serde(default)]
        sqlite_volume: Option<(String, String)>,
        #[serde(default)]
        stack_network: Option<String>,
        #[serde(default)]
        stack_alias: Option<String>,
        #[serde(default = "default_true")]
        shared_network_expose_alias: bool,
    },
    ProjectLifecycle {
        project_slug: String,
        action: ServiceActionKind,
        #[serde(default)]
        compose_file: Option<String>,
    },
    FetchProjectLogs {
        project_slug: String,
        #[serde(default = "default_project_log_tail")]
        tail_lines: u32,
        #[serde(default)]
        compose_file: Option<String>,
        #[serde(default)]
        redact_values: Vec<String>,
    },
    InspectProjectServices {
        project_slug: String,
        #[serde(default)]
        compose_file: Option<String>,
        #[serde(default)]
        expected_services: Vec<ExpectedProjectService>,
        #[serde(default)]
        active_release: Option<String>,
        #[serde(default = "default_true")]
        include_stats: bool,
    },
    ProjectServiceAction {
        project_slug: String,
        service_name: String,
        #[serde(default)]
        container_name: Option<String>,
        #[serde(default)]
        compose_file: Option<String>,
        action: ProjectServiceActionKind,
        #[serde(default)]
        registry_auths: Vec<RegistryAuth>,
        #[serde(default)]
        stop_timeout_secs: Option<u32>,
    },
    InspectProjectServiceDetail {
        project_slug: String,
        service_name: String,
        #[serde(default)]
        container_name: Option<String>,
        #[serde(default)]
        redact_values: Vec<String>,
    },
    QueryProjectLogs {
        project_slug: String,
        #[serde(default)]
        service_name: Option<String>,
        #[serde(default)]
        compose_file: Option<String>,
        #[serde(default = "default_project_log_tail")]
        tail_lines: u32,
        #[serde(default)]
        since: Option<String>,
        #[serde(default)]
        until: Option<String>,
        #[serde(default)]
        previous: bool,
        #[serde(default)]
        redact_values: Vec<String>,
    },
    RemoveStackNetwork {
        network_name: String,
    },
    ProvisionPostgres {
        project_slug: String,
        db_name: String,
        db_user: String,
        db_password: String,
        #[serde(default)]
        mode: PostgresMode,
    },
    InfraSnapshot,
    EnsureSharedPostgres,
    BackupPostgresDatabase {
        container_name: String,
        db_name: String,
    },
    RestorePostgresDatabase {
        container_name: String,
        db_name: String,
        backup_filename: String,
        #[serde(default)]
        target_role: Option<String>,
    },
    DeletePostgresBackup {
        filename: String,
    },
    ImportPostgresBackup {
        staged_path: String,
        container_name: String,
        db_name: String,
        #[serde(default)]
        target_role: Option<String>,
        #[serde(default)]
        original_filename: Option<String>,
    },
    DumpExternalPostgres {
        external_url: String,
        label: String,
    },
    RestoreExternalPostgres {
        external_url: String,
        backup_filename: String,
    },
    DropPostgresDatabase {
        container_name: String,
        db_name: String,
        #[serde(default)]
        db_role: Option<String>,
        #[serde(default)]
        remove_dedicated_container: bool,
        #[serde(default)]
        backup_first: bool,
    },
    BackupSqliteVolume {
        project_slug: String,
        volume_name: String,
        db_path: String,
    },
    RestoreSqliteBackup {
        project_slug: String,
        volume_name: String,
        db_path: String,
        backup_filename: String,
    },
    ImportSqliteDatabase {
        project_slug: String,
        volume_name: String,
        db_path: String,
        staged_path: String,
    },
    DeleteSqliteBackup {
        filename: String,
    },
    ProvisionRedis(RedisProvisionRequest),
    InspectRedisOverview,
    InspectRedisMetrics {
        container_name: String,
        #[serde(default)]
        unix_socket_path: Option<String>,
        #[serde(default)]
        password: Option<String>,
    },
    TestRedisConnection {
        target: String,
        #[serde(default)]
        unix_socket_path: Option<String>,
        #[serde(default)]
        password: Option<String>,
    },
    RotateRedisPassword {
        container_name: String,
        #[serde(default)]
        acl_username: Option<String>,
        new_password: String,
        mode: RedisMode,
    },
    BackupRedis {
        project_slug: String,
        container_name: String,
        volume_name: String,
        #[serde(default)]
        password: Option<String>,
    },
    RestoreRedis {
        project_slug: String,
        container_name: String,
        volume_name: String,
        backup_filename: String,
    },
    DeleteRedisBackup {
        filename: String,
    },
    ListVolumes {
        #[serde(default)]
        project_slugs: Vec<String>,
    },
    BackupVolume {
        volume_name: String,
        #[serde(default)]
        project_slug: Option<String>,
    },
    RestoreVolume {
        volume_name: String,
        backup_filename: String,
    },
    MigrateVolume {
        source_volume: String,
        target_volume: String,
    },
    PreviewVolumeCleanup {
        #[serde(default)]
        project_slugs: Vec<String>,
    },
    PruneOrphanedVolumes {
        volume_names: Vec<String>,
    },
    ResolveImageDigests {
        project_slug: String,
        images: Vec<(String, String)>,
        #[serde(default)]
        registry_auths: Vec<RegistryAuth>,
    },
    PinReleaseDigests {
        project_slug: String,
        release_id: String,
        digests: Vec<ResolvedImageDigest>,
    },
    RunProjectCommand {
        project_slug: String,
        #[serde(default)]
        service: Option<String>,
        command: String,
        #[serde(default)]
        timeout_secs: Option<u32>,
    },
    ActivateRelease {
        project_slug: String,
        release_id: String,
        systemd_unit: Option<String>,
        #[serde(default)]
        runtime_mode: Option<String>,
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        compose_file: Option<String>,
        #[serde(default)]
        registry_auths: Vec<RegistryAuth>,
    },
    RunHealthcheck {
        kind: HealthcheckKind,
        target: String,
        timeout_secs: u32,
    },
    ApplyNginxSite {
        domain: String,
        upstream: String,
        ssl_enabled: bool,
        #[serde(default)]
        spec: Option<NginxSiteSpec>,
    },
    DeleteNginxSite {
        domain: String,
        #[serde(default)]
        config_path: Option<String>,
    },
    IssueCertbotCert {
        domain: String,
        #[serde(default)]
        email: Option<String>,
    },
    ScanLegacyNginx,
    MigrateLegacyNginxFile {
        source_path: String,
        sites: Vec<NginxSiteSpec>,
        #[serde(default = "default_true")]
        disable_source: bool,
    },
    CheckSslRenewal,
    OptimizeSystem(SystemOptimizeRequest),
    SelfUpdate {
        target_tag: String,
    },
    SupervisorSnapshot {
        #[serde(default)]
        socket_path: Option<String>,
    },
    SupervisorAction {
        #[serde(default)]
        socket_path: Option<String>,
        action: SupervisorActionKind,
        #[serde(default)]
        target: Option<String>,
        #[serde(default)]
        signal: Option<String>,
    },
    SupervisorTailLog {
        #[serde(default)]
        socket_path: Option<String>,
        target: String,
        stream: SupervisorLogStream,
        offset: i64,
        length: usize,
    },
    SupervisorListConfigs,
    SupervisorReadConfig {
        filename: String,
    },
    SupervisorWriteConfig {
        filename: String,
        content: String,
    },
    SupervisorDeleteConfig {
        filename: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemOptimizeRequest {
    #[serde(default = "default_true")]
    pub drop_caches: bool,
    #[serde(default = "default_true")]
    pub clear_swap: bool,
    #[serde(default = "default_true")]
    pub vacuum_journal: bool,
    #[serde(default)]
    pub target_swap_mb: Option<u32>,
    #[serde(default)]
    pub swappiness: Option<u8>,
    #[serde(default)]
    pub prune_docker_cache: bool,
    #[serde(default)]
    pub prune_unused_images: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemOptimizeReport {
    pub before: HostInfoSnapshot,
    pub after: HostInfoSnapshot,
    pub actions: Vec<String>,
    pub warnings: Vec<String>,
    pub swappiness: Option<u8>,
}

fn default_true() -> bool {
    true
}

fn default_proxy_read_timeout() -> u32 {
    120
}

fn default_project_log_tail() -> u32 {
    40
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NginxSslMode {
    #[default]
    Http,
    Certbot,
    Custom,
}

impl NginxSslMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Certbot => "certbot",
            Self::Custom => "custom",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "http" | "none" | "" => Some(Self::Http),
            "certbot" | "letsencrypt" => Some(Self::Certbot),
            "custom" | "wildcard" => Some(Self::Custom),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NginxSiteSpec {
    pub domain: String,
    pub upstream: String,
    #[serde(default)]
    pub ssl_mode: NginxSslMode,
    #[serde(default)]
    pub ssl_cert_path: Option<String>,
    #[serde(default)]
    pub ssl_key_path: Option<String>,
    #[serde(default = "default_true")]
    pub force_https: bool,
    #[serde(default = "default_true")]
    pub websocket: bool,
    #[serde(default)]
    pub proxy_buffering: bool,
    #[serde(default)]
    pub client_max_body_size: Option<String>,
    #[serde(default = "default_proxy_read_timeout")]
    pub proxy_read_timeout_secs: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertbotCertInfo {
    pub name: String,
    pub domains: Vec<String>,
    pub expiry: Option<String>,
    pub expired: bool,
    pub cert_path: Option<String>,
    pub key_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyNginxSite {
    pub domain: String,
    pub upstream: Option<String>,
    pub listen_ports: Vec<u16>,
    pub ssl_mode: NginxSslMode,
    pub ssl_cert_path: Option<String>,
    pub ssl_key_path: Option<String>,
    pub client_max_body_size: Option<String>,
    pub proxy_buffering: bool,
    pub websocket: bool,
    pub proxy_read_timeout_secs: u32,
    pub cert_expired: Option<bool>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyNginxFile {
    pub path: String,
    pub canonical_path: String,
    pub is_symlink: bool,
    pub is_rustops_managed: bool,
    pub has_stream_or_unsupported: bool,
    pub sites: Vec<LegacyNginxSite>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceActionKind {
    Start,
    Stop,
    Restart,
}

impl ServiceActionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    pub timestamp: Option<String>,
    pub stream: String,
    pub line: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceLogsPage {
    pub entries: Vec<LogEntry>,
    pub next_cursor: Option<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ServiceMetrics {
    pub cpu_percent: Option<f64>,
    pub memory_bytes: Option<u64>,
    pub pids: Option<u64>,
    pub uptime_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AgentResponse {
    Pong {
        agent_version: String,
        protocol_version: u16,
        uptime_secs: u64,
    },
    HostInfo(HostInfoSnapshot),
    PolicySummary(PolicySummaryView),
    PolicyDecision {
        allowed: bool,
        reason: String,
    },
    OperationAccepted {
        op_id: String,
    },
    OperationStatus(OperationStatusView),
    CancelAck {
        op_id: String,
        cancelled: bool,
    },
    DiscoverySnapshot(DiscoverySnapshot),
    ProjectDirSummary(ProjectDirSummary),
    ServiceStatus(ServiceStatus),
    ServiceActionResult {
        status: ServiceStatus,
        message: String,
    },
    ServiceLogs(ServiceLogsPage),
    ServiceMetrics(ServiceMetrics),
    ReleaseStaged {
        release_path: String,
        artifact_digest: String,
        #[serde(default)]
        build_log: Option<String>,
        #[serde(default)]
        detected_runtime: Option<String>,
    },
    PostgresProvisioned {
        host: String,
        port: u16,
        database: String,
        username: String,
        created_server: bool,
        created_database: bool,
        detail: String,
    },
    InfraSnapshot(InfraSnapshot),
    PostgresBackupCreated(PostgresBackupInfo),
    PostgresRestored {
        container_name: String,
        db_name: String,
        backup_filename: String,
        detail: String,
    },
    PostgresBackupDeleted {
        filename: String,
    },
    PostgresDatabaseDropped {
        container_name: String,
        db_name: String,
        removed_container: bool,
        backup_filename: Option<String>,
        detail: String,
    },
    SqliteBackupCreated(SqliteBackupInfo),
    SqliteRestored {
        project_slug: String,
        volume_name: String,
        db_path: String,
        pre_backup_filename: Option<String>,
        detail: String,
    },
    SqliteBackupDeleted {
        filename: String,
    },
    RedisProvisioned(RedisProvisionedInfo),
    RedisOverview(RedisOverviewSnapshot),
    RedisMetrics(RedisMetricsSnapshot),
    RedisConnectionTested {
        reachable: bool,
        latency_ms: f64,
        detail: String,
    },
    RedisPasswordRotated {
        container_name: String,
        detail: String,
    },
    RedisBackupCreated(RedisBackupInfo),
    RedisRestored {
        container_name: String,
        backup_filename: String,
        detail: String,
    },
    RedisBackupDeleted {
        filename: String,
    },
    VolumesList {
        volumes: Vec<DockerVolumeInfo>,
        backups: Vec<VolumeBackupInfo>,
    },
    VolumeBackupCreated(VolumeBackupInfo),
    VolumeRestored {
        volume_name: String,
        backup_filename: String,
        detail: String,
    },
    VolumeMigrated {
        source_volume: String,
        target_volume: String,
        detail: String,
    },
    VolumeCleanupPreview(VolumeCleanupPreview),
    VolumesPruned {
        removed: Vec<String>,
        skipped_protected: Vec<String>,
        reclaimed_bytes: u64,
    },
    ImageDigestsResolved(Vec<ResolvedImageDigest>),
    ReleaseDigestsPinned {
        override_path: String,
    },
    ProjectCommandResult {
        exit_code: i32,
        stdout: String,
        stderr: String,
        service: String,
    },
    ProjectLogs {
        logs: String,
    },
    ProjectRuntimeSnapshot(ProjectRuntimeSnapshot),
    ProjectServiceActionResult {
        service_name: String,
        action: ProjectServiceActionKind,
        status: ServiceReconcileState,
        message: String,
        #[serde(default)]
        output: Option<String>,
    },
    SanitizedServiceInspect(SanitizedServiceInspect),
    ProjectLogsPage(ProjectLogsResponse),
    StackNetworkRemoved {
        network_name: String,
        removed: bool,
        message: String,
    },
    ReleaseActivated {
        active_symlink: String,
        release_path: String,
        #[serde(default)]
        runtime_log: Option<String>,
        #[serde(default)]
        service_target: Option<String>,
    },
    HealthcheckResult {
        healthy: bool,
        detail: String,
    },
    NginxApplied {
        config_path: String,
        reloaded: bool,
    },
    NginxDeleted {
        domain: String,
        removed_path: String,
        reloaded: bool,
    },
    CertbotIssued {
        domain: String,
        cert_path: String,
        key_path: String,
        detail: String,
    },
    LegacyNginxScan {
        nginx_available: bool,
        conf_d_dir: String,
        files: Vec<LegacyNginxFile>,
        certbot_certs: Vec<CertbotCertInfo>,
    },
    LegacyNginxMigrated {
        source_path: String,
        backup_path: String,
        source_disabled: bool,
        applied_configs: Vec<(String, String)>,
        reloaded: bool,
    },
    SslRenewalStatus {
        certbot_available: bool,
        detail: String,
    },
    SystemOptimized(SystemOptimizeReport),
    SelfUpdateApplied {
        target_tag: String,
        restarted: bool,
        message: String,
    },
    SupervisorSnapshot(SupervisorSnapshot),
    SupervisorActionResult(SupervisorActionResult),
    SupervisorLogChunk(SupervisorLogChunk),
    SupervisorConfigList {
        conf_dir: String,
        available: bool,
        files: Vec<SupervisorConfigFileSummary>,
    },
    SupervisorConfigRead(SupervisorConfigFile),
    SupervisorConfigWritten {
        filename: String,
        path: String,
        backup_path: Option<String>,
    },
    SupervisorConfigDeleted {
        filename: String,
        path: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedNetworkMember {
    pub container_id: String,
    pub container_name: String,
    pub ipv4: Option<String>,
    pub aliases: Vec<String>,
    pub project_slug: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedNetworkStatus {
    pub name: String,
    pub exists: bool,
    pub subnet: Option<String>,
    pub gateway: Option<String>,
    pub members: Vec<SharedNetworkMember>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostgresDatabaseInfo {
    pub name: String,
    pub owner: String,
    pub size_bytes: u64,
    pub active_connections: u32,
    pub container_name: String,
    pub mode: PostgresMode,
    pub project_slug: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostgresServerStatus {
    pub container_name: String,
    pub host: String,
    pub port: u16,
    pub mode: PostgresMode,
    pub running: bool,
    pub image: Option<String>,
    pub volume: String,
    pub project_slug: Option<String>,
    pub databases: Vec<PostgresDatabaseInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostgresBackupInfo {
    pub filename: String,
    pub db_name: String,
    pub container_name: String,
    pub size_bytes: u64,
    pub sha256_hex: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqliteVolumeInfo {
    pub volume_name: String,
    pub project_slug: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqliteBackupInfo {
    pub filename: String,
    pub project_slug: String,
    pub volume_name: String,
    pub size_bytes: u64,
    pub sha256_hex: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfraSnapshot {
    pub network: SharedNetworkStatus,
    pub shared_postgres: PostgresServerStatus,
    pub dedicated_postgres: Vec<PostgresServerStatus>,
    pub backups: Vec<PostgresBackupInfo>,
    pub backup_dir: String,
    #[serde(default)]
    pub sqlite_volumes: Vec<SqliteVolumeInfo>,
    #[serde(default)]
    pub sqlite_backups: Vec<SqliteBackupInfo>,
    #[serde(default)]
    pub sqlite_backup_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInfoSnapshot {
    pub hostname: String,
    pub os_pretty: String,
    pub kernel: String,
    pub arch: String,
    pub cpu_count: u32,
    pub mem_total_bytes: u64,
    pub mem_available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub disk_root_total_bytes: u64,
    pub disk_root_used_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicySummaryView {
    pub schema_version: u32,
    pub loaded_from: String,
    pub strict_deny_mode: bool,
    pub allow_systemd_count: usize,
    pub allow_compose_roots: Vec<String>,
    pub build_enabled_on_host: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationStatusView {
    pub op_id: String,
    pub state: OperationState,
    pub progress_message: Option<String>,
    pub finished_result: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationState {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}
