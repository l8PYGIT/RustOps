pub mod discovery;
pub mod domain;
pub mod framing;
pub mod manifest;
pub mod policy;
pub mod redact;
pub mod rpc;
pub mod supervisor;

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_BYTES: usize = 1_048_576;

pub use discovery::{
    Confidence, DiscoveredService, DiscoverySnapshot, ListeningPort, NginxSite, ProjectDirSummary,
};
pub use domain::{JobState, Ownership, ParseDomainEnumError, Runtime, ServiceStatus};
pub use framing::{FramingError, read_frame, write_frame};
pub use manifest::{
    HealthcheckKind, ManifestComponent, ManifestError, ManifestServices, PostgresMode,
    PostgresServiceSpec, ProjectManifest, SHARED_DOCKER_NETWORK, SHARED_POSTGRES_HOST,
    SHARED_POSTGRES_PORT, STACK_NETWORK_PREFIX, SqliteServiceSpec, SqliteUrlFormat,
    stack_network_name, validate_manifest_components, validate_network_alias,
    validate_sqlite_container_path, validate_ssrf_safe_healthcheck, validate_stack_network_name,
    validate_stack_slug,
};
pub use policy::{
    AdoptBoundariesConfig, BuildPolicyConfig, DiscoveryPolicyConfig, PolicyConfig,
    PolicyParseError, ProtectedPolicyConfig, RpcPolicyConfig,
};
pub use redact::{redact_log_line, redact_multiline_logs};
pub use rpc::{
    AgentOperation, AgentResponse, CertbotCertInfo, DOCKER_HUB_CONFIG_KEY, HostInfoSnapshot,
    InfraSnapshot, LegacyNginxFile, LegacyNginxSite, LogEntry, NginxSiteSpec, NginxSslMode,
    OperationState, OperationStatusView, PolicySummaryView, PostgresBackupInfo,
    PostgresDatabaseInfo, PostgresServerStatus, RegistryAuth, RpcError, RpcErrorCode,
    RpcRequestEnvelope, RpcResponseEnvelope, ServiceActionKind, ServiceLogsPage, ServiceMetrics,
    SharedNetworkMember, SharedNetworkStatus, SqliteBackupInfo, SqliteVolumeInfo,
    SystemOptimizeReport, SystemOptimizeRequest, docker_config_registry_key,
    normalize_registry_host,
};
pub use supervisor::{
    SupervisorActionKind, SupervisorActionResult, SupervisorConfigFile,
    SupervisorConfigFileSummary, SupervisorDaemonInfo, SupervisorLogChunk, SupervisorLogStream,
    SupervisorProcessInfo, SupervisorSnapshot, XmlRpcFault, XmlRpcValue,
};
