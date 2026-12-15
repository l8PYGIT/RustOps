pub mod compose;
pub mod deploy_ci;
pub mod discovery;
pub mod domain;
pub mod framing;
pub mod manifest;
pub mod policy;
pub mod redact;
pub mod redis_storage;
pub mod rpc;
pub mod runtime_services;
pub mod supervisor;

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_BYTES: usize = 1_048_576;

pub use compose::{
    DetectedRedisService, ParsedComposeFile, ParsedComposeService, detect_redis_engine,
    detect_redis_service, parse_compose_file,
};
pub use deploy_ci::{
    DependencyReadinessItem, DeployDryRunReport, DeployTriggerMode, DeploymentComparison,
    DeploymentPhase, ImageChangePreview, MaskedEnvDiffItem, ResolvedImageDigest,
    diff_image_digests,
};
pub use discovery::{
    Confidence, DiscoveredService, DiscoverySnapshot, ListeningPort, NginxSite, ProjectDirSummary,
};
pub use domain::{JobState, Ownership, ParseDomainEnumError, Runtime, ServiceStatus};
pub use framing::{FramingError, read_frame, write_frame};
pub use manifest::{
    ComponentHealthcheck, ConfigSource, DEFAULT_REDIS_IMAGE, DEFAULT_VALKEY_IMAGE,
    DependencyCondition, EffectiveConfigField, EffectiveConfigPreview, HealthcheckKind,
    ImagePullPolicy, ManifestComponent, ManifestError, ManifestServices, ManifestValidationResult,
    PostgresMode, PostgresServiceSpec, ProjectManifest, RedisConnectionKind, RedisEngine,
    RedisMode, RedisServiceSpec, SHARED_DOCKER_NETWORK, SHARED_POSTGRES_HOST, SHARED_POSTGRES_PORT,
    SHARED_REDIS_HOST, SHARED_REDIS_PORT, STACK_NETWORK_PREFIX, SqliteServiceSpec, SqliteUrlFormat,
    stack_network_name, validate_manifest_components, validate_memory_quantity,
    validate_network_alias, validate_redis_spec, validate_sqlite_container_path,
    validate_ssrf_safe_healthcheck, validate_stack_network_name, validate_stack_slug,
};
pub use policy::{
    AdoptBoundariesConfig, BuildPolicyConfig, DiscoveryPolicyConfig, PolicyConfig,
    PolicyParseError, ProtectedPolicyConfig, RpcPolicyConfig,
};
pub use redact::{redact_log_line, redact_multiline_logs};
pub use redis_storage::{
    DockerVolumeInfo, RedisBackupInfo, RedisInstanceStatus, RedisMetricsSnapshot,
    RedisOverviewSnapshot, RedisProvisionRequest, RedisProvisionedInfo, VolumeBackupInfo,
    VolumeCleanupPreview, parse_redis_info_all,
};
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
pub use runtime_services::{
    CrashTimelineEvent, ExpectedProjectService, PortBindingInfo, ProjectLogEntry,
    ProjectLogsResponse, ProjectRuntimeService, ProjectRuntimeSnapshot, ProjectServiceActionKind,
    RuntimeContainerStats, SanitizedServiceInspect, ServiceOrigin, ServiceReconcileState,
    VolumeMountInfo, classify_log_level, is_sensitive_env_key, sanitize_env_pairs,
};
pub use supervisor::{
    SupervisorActionKind, SupervisorActionResult, SupervisorConfigFile,
    SupervisorConfigFileSummary, SupervisorDaemonInfo, SupervisorLogChunk, SupervisorLogStream,
    SupervisorProcessInfo, SupervisorSnapshot, XmlRpcFault, XmlRpcValue,
};
