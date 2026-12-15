use std::collections::BTreeMap;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const SHARED_DOCKER_NETWORK: &str = "rustops-shared";
pub const STACK_NETWORK_PREFIX: &str = "rustops-stack-";
pub const SHARED_POSTGRES_HOST: &str = "rustops-postgres";
pub const SHARED_POSTGRES_PORT: u16 = 5432;
pub const SHARED_REDIS_HOST: &str = "rustops-redis-shared";
pub const SHARED_REDIS_PORT: u16 = 6379;
pub const DEFAULT_REDIS_IMAGE: &str = "redis:7.4-alpine";
pub const DEFAULT_VALKEY_IMAGE: &str = "valkey/valkey:8-alpine";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthcheckKind {
    Http,
    Tcp,
    Process,
    DockerNative,
    RedisPing,
    PostgresReady,
    UnixSocket,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectManifest {
    #[serde(default = "default_manifest_schema")]
    pub schema_version: u32,
    pub project: ManifestProject,
    #[serde(default)]
    pub git: ManifestGit,
    #[serde(default)]
    pub network: ManifestNetwork,
    #[serde(default)]
    pub service: ManifestService,
    #[serde(default)]
    pub compose: ManifestCompose,
    #[serde(default)]
    pub env: ManifestEnv,
    #[serde(default)]
    pub services: ManifestServices,
    #[serde(default)]
    pub components: Vec<ManifestComponent>,
    #[serde(default)]
    pub healthcheck: Option<ManifestHealthcheck>,
    #[serde(default)]
    pub deployment: ManifestDeployment,
}

fn default_manifest_schema() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestProject {
    pub name: String,
    #[serde(default = "default_runtime")]
    pub runtime: String,
}

fn default_runtime() -> String {
    "auto".to_owned()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestGit {
    #[serde(default = "default_branch")]
    pub branch: String,
    #[serde(default)]
    pub auto_deploy: bool,
}

fn default_branch() -> String {
    "main".to_owned()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestNetwork {
    pub port: Option<u16>,
    pub domain: Option<String>,
    pub subdomain: Option<String>,
    pub websocket: Option<bool>,
    pub max_body_size: Option<String>,
    #[serde(default)]
    pub shared_network: bool,
    #[serde(default)]
    pub alias: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestService {
    #[serde(default)]
    pub command: Vec<String>,
    pub unit: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestCompose {
    pub file: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEnv {
    #[serde(default)]
    pub required: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostgresMode {
    #[default]
    Shared,
    Dedicated,
}

impl PostgresMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Dedicated => "dedicated",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedisMode {
    #[default]
    Dedicated,
    Shared,
    Existing,
    External,
    Unix,
}

impl RedisMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dedicated => "dedicated",
            Self::Shared => "shared",
            Self::Existing => "existing",
            Self::External => "external",
            Self::Unix => "unix",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dedicated" => Ok(Self::Dedicated),
            "shared" => Ok(Self::Shared),
            "existing" => Ok(Self::Existing),
            "external" => Ok(Self::External),
            "unix" | "unix_socket" => Ok(Self::Unix),
            other => Err(format!(
                "redis mode '{other}' must be one of: dedicated, shared, existing, external, unix"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedisEngine {
    #[default]
    Redis,
    Valkey,
}

impl RedisEngine {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Redis => "redis",
            Self::Valkey => "valkey",
        }
    }

    pub const fn default_image(self) -> &'static str {
        match self {
            Self::Redis => DEFAULT_REDIS_IMAGE,
            Self::Valkey => DEFAULT_VALKEY_IMAGE,
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "redis" => Ok(Self::Redis),
            "valkey" => Ok(Self::Valkey),
            other => Err(format!(
                "redis engine '{other}' must be one of: redis, valkey"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedisConnectionKind {
    #[default]
    Tcp,
    Unix,
}

impl RedisConnectionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Unix => "unix",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tcp" => Ok(Self::Tcp),
            "unix" | "unix_socket" => Ok(Self::Unix),
            other => Err(format!(
                "redis connection '{other}' must be one of: tcp, unix"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RedisServiceSpec {
    Enabled(bool),
    Config {
        #[serde(default = "default_true")]
        enabled: bool,
        #[serde(default)]
        mode: RedisMode,
        #[serde(default)]
        engine: Option<RedisEngine>,
        #[serde(default)]
        image: Option<String>,
        #[serde(default)]
        connection: Option<RedisConnectionKind>,
        #[serde(default)]
        maxmemory: Option<String>,
        #[serde(default)]
        eviction_policy: Option<String>,
        #[serde(default)]
        persistence: bool,
        #[serde(default)]
        appendonly: Option<bool>,
        #[serde(default)]
        rdb_save: Option<String>,
        #[serde(default, alias = "env")]
        env_key: Option<String>,
        #[serde(default)]
        required: bool,
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        unix_socket_path: Option<String>,
        #[serde(default)]
        database_index: Option<u8>,
        #[serde(default)]
        public_expose: bool,
    },
}

impl RedisServiceSpec {
    pub fn is_enabled(&self) -> bool {
        match self {
            Self::Enabled(v) => *v,
            Self::Config { enabled, .. } => *enabled,
        }
    }

    pub fn mode(&self) -> RedisMode {
        match self {
            Self::Enabled(_) => RedisMode::Dedicated,
            Self::Config {
                mode, connection, ..
            } => {
                if *mode == RedisMode::Dedicated && *connection == Some(RedisConnectionKind::Unix) {
                    RedisMode::Unix
                } else {
                    *mode
                }
            }
        }
    }

    pub fn engine(&self) -> RedisEngine {
        match self {
            Self::Enabled(_) => RedisEngine::Redis,
            Self::Config { engine, image, .. } => {
                if let Some(eng) = engine {
                    *eng
                } else if image
                    .as_deref()
                    .is_some_and(|i| i.to_ascii_lowercase().contains("valkey"))
                {
                    RedisEngine::Valkey
                } else {
                    RedisEngine::Redis
                }
            }
        }
    }

    pub fn image(&self) -> String {
        match self {
            Self::Enabled(_) => DEFAULT_REDIS_IMAGE.to_owned(),
            Self::Config { image, .. } => image
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| self.engine().default_image().to_owned()),
        }
    }

    pub fn connection(&self) -> RedisConnectionKind {
        match self {
            Self::Enabled(_) => RedisConnectionKind::Tcp,
            Self::Config {
                mode, connection, ..
            } => connection.unwrap_or(if *mode == RedisMode::Unix {
                RedisConnectionKind::Unix
            } else {
                RedisConnectionKind::Tcp
            }),
        }
    }

    pub fn env_key(&self) -> &str {
        match self {
            Self::Enabled(_) => "REDIS_URL",
            Self::Config { env_key, .. } => env_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("REDIS_URL"),
        }
    }

    pub fn maxmemory(&self) -> &str {
        match self {
            Self::Enabled(_) => "64mb",
            Self::Config { maxmemory, .. } => maxmemory
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("64mb"),
        }
    }

    pub fn eviction_policy(&self) -> &str {
        match self {
            Self::Enabled(_) => "allkeys-lru",
            Self::Config {
                eviction_policy, ..
            } => eviction_policy
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("allkeys-lru"),
        }
    }

    pub fn is_persistent(&self) -> bool {
        match self {
            Self::Enabled(_) => false,
            Self::Config {
                persistence,
                appendonly,
                ..
            } => *persistence || appendonly.unwrap_or(false),
        }
    }

    pub fn is_required(&self) -> bool {
        match self {
            Self::Enabled(_) => false,
            Self::Config { required, .. } => *required,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestServices {
    #[serde(default)]
    pub postgres: Option<PostgresServiceSpec>,
    #[serde(default)]
    pub sqlite: Option<SqliteServiceSpec>,
    #[serde(default)]
    pub redis: Option<RedisServiceSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SqliteUrlFormat {
    /// `file:<path>` (e.g. `file:/data/app.db` for Prisma / Drizzle / libSQL).
    File,
    /// `sqlite://<path>` (e.g. `sqlite:///data/app.db` for Rust SQLx / Go).
    Sqlite,
    /// `sqlite:///<path>` (e.g. `sqlite:////data/app.db` for Python SQLAlchemy).
    Sqlalchemy,
    /// `<path>` (e.g. `/data/app.db` for raw filesystem path consumers).
    Raw,
}

impl SqliteUrlFormat {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "file" => Ok(Self::File),
            "sqlite" => Ok(Self::Sqlite),
            "sqlalchemy" => Ok(Self::Sqlalchemy),
            "raw" => Ok(Self::Raw),
            other => Err(format!(
                "sqlite format '{other}' must be one of: file, sqlite, sqlalchemy, raw"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Sqlite => "sqlite",
            Self::Sqlalchemy => "sqlalchemy",
            Self::Raw => "raw",
        }
    }

    /// Backward-compatible default: `file:<path>` when the env key ends with `_URL`, otherwise raw `<path>`.
    pub fn default_for_env_key(env_key: &str) -> Self {
        if env_key.trim().ends_with("_URL") {
            Self::File
        } else {
            Self::Raw
        }
    }

    /// Formats a validated container path (e.g. `/data/app.db`) into the env var value.
    pub fn format_path(self, path: &str) -> String {
        let clean = path.trim();
        match self {
            Self::File => format!("file:{clean}"),
            Self::Sqlite => format!("sqlite://{clean}"),
            Self::Sqlalchemy => format!("sqlite:///{clean}"),
            Self::Raw => clean.to_owned(),
        }
    }

    /// Returns true if `value` exactly equals one of the 4 standard RustOps presets for `path`.
    pub fn matches_any_preset(value: &str, path: &str) -> bool {
        let v = value.trim();
        [Self::File, Self::Sqlite, Self::Sqlalchemy, Self::Raw]
            .into_iter()
            .any(|fmt| fmt.format_path(path) == v)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SqliteServiceSpec {
    Enabled(bool),
    Config {
        #[serde(default = "default_true")]
        enabled: bool,
        #[serde(default)]
        env: Option<String>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        format: Option<String>,
    },
}

impl SqliteServiceSpec {
    pub fn is_enabled(&self) -> bool {
        match self {
            Self::Enabled(v) => *v,
            Self::Config { enabled, .. } => *enabled,
        }
    }

    pub fn env_key(&self) -> &str {
        match self {
            Self::Enabled(_) => "DATABASE_URL",
            Self::Config { env, .. } => env
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("DATABASE_URL"),
        }
    }

    pub fn db_path(&self) -> &str {
        match self {
            Self::Enabled(_) => "/data/app.db",
            Self::Config { path, .. } => path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("/data/app.db"),
        }
    }

    /// Returns the explicit `SqliteUrlFormat` configured in `[services.sqlite]`, if any.
    pub fn url_format(&self) -> Option<SqliteUrlFormat> {
        match self {
            Self::Enabled(_) => None,
            Self::Config { format, .. } => format
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| SqliteUrlFormat::parse(s).ok()),
        }
    }

    /// Returns the effective `SqliteUrlFormat`, falling back to backward-compatible `_URL` inference.
    pub fn effective_format(&self) -> SqliteUrlFormat {
        self.url_format()
            .unwrap_or_else(|| SqliteUrlFormat::default_for_env_key(self.env_key()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PostgresServiceSpec {
    Enabled(bool),
    Config {
        #[serde(default = "default_true")]
        enabled: bool,
        #[serde(default)]
        mode: PostgresMode,
        #[serde(default)]
        env: Option<String>,
    },
}

impl PostgresServiceSpec {
    pub fn is_enabled(&self) -> bool {
        match self {
            Self::Enabled(v) => *v,
            Self::Config { enabled, .. } => *enabled,
        }
    }

    pub fn mode(&self) -> PostgresMode {
        match self {
            Self::Enabled(_) => PostgresMode::Shared,
            Self::Config { mode, .. } => *mode,
        }
    }

    pub fn env_key(&self) -> &str {
        match self {
            Self::Enabled(_) => "DATABASE_URL",
            Self::Config { env, .. } => env
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("DATABASE_URL"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyCondition {
    #[default]
    ServiceStarted,
    ServiceHealthy,
    ServiceCompletedSuccessfully,
}

impl DependencyCondition {
    pub const fn as_compose_str(self) -> &'static str {
        match self {
            Self::ServiceStarted => "service_started",
            Self::ServiceHealthy => "service_healthy",
            Self::ServiceCompletedSuccessfully => "service_completed_successfully",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImagePullPolicy {
    Always,
    IfNotPresent,
    Missing,
    Never,
}

impl ImagePullPolicy {
    pub const fn as_compose_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::IfNotPresent | Self::Missing => "missing",
            Self::Never => "never",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentHealthcheck {
    pub test: Vec<String>,
    #[serde(default)]
    pub interval_secs: Option<u32>,
    #[serde(default)]
    pub timeout_secs: Option<u32>,
    #[serde(default)]
    pub retries: Option<u32>,
    #[serde(default)]
    pub start_period_secs: Option<u32>,
}

/// Multi-part / multi-service component definition (Compose-like stack inside a single project).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestComponent {
    pub name: String,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub dockerfile: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub container_port: Option<u16>,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub volumes: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub depends_on_conditions: BTreeMap<String, DependencyCondition>,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub cpu_limit: Option<String>,
    #[serde(default)]
    pub memory_limit: Option<String>,
    #[serde(default)]
    pub cpu_reservation: Option<String>,
    #[serde(default)]
    pub memory_reservation: Option<String>,
    #[serde(default)]
    pub restart_policy: Option<String>,
    #[serde(default)]
    pub healthcheck: Option<ComponentHealthcheck>,
    #[serde(default)]
    pub env_allowlist: Vec<String>,
    #[serde(default)]
    pub networks: Vec<String>,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub stop_grace_period_secs: Option<u32>,
    #[serde(default)]
    pub pull_policy: Option<ImagePullPolicy>,
    #[serde(default)]
    pub replicas: Option<u32>,
}

impl Default for ManifestComponent {
    fn default() -> Self {
        Self {
            name: String::new(),
            context: None,
            dockerfile: None,
            image: None,
            port: None,
            container_port: None,
            command: Vec::new(),
            volumes: Vec::new(),
            depends_on: Vec::new(),
            depends_on_conditions: BTreeMap::new(),
            primary: false,
            cpu_limit: None,
            memory_limit: None,
            cpu_reservation: None,
            memory_reservation: None,
            restart_policy: None,
            healthcheck: None,
            env_allowlist: Vec::new(),
            networks: Vec::new(),
            required: true,
            stop_grace_period_secs: None,
            pull_policy: None,
            replicas: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSource {
    Repository,
    UiOverride,
    Stack,
    Project,
    Default,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveConfigField {
    pub key: String,
    pub value: serde_json::Value,
    pub source: ConfigSource,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestValidationResult {
    pub valid: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveConfigPreview {
    pub validation: ManifestValidationResult,
    pub fields: Vec<EffectiveConfigField>,
    pub detected_compose_services: Vec<String>,
    pub detected_redis_services: Vec<String>,
    pub duplicate_redis_prevented: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestHealthcheck {
    #[serde(rename = "type")]
    pub kind: HealthcheckKind,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default = "default_hc_timeout")]
    pub timeout_secs: u32,
}

impl ManifestHealthcheck {
    /// Resolves the concrete healthcheck target from explicit `target` or `path` + `port`.
    pub fn resolve_target(&self, effective_port: Option<u16>) -> Result<String, String> {
        if let Some(target) = self
            .target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_ssrf_safe_healthcheck(self.kind, target)?;
            return Ok(target.to_owned());
        }
        if let Some(path) = self
            .path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if self.kind != HealthcheckKind::Http {
                return Err("healthcheck.path is only valid when type = \"http\"".to_owned());
            }
            let port = effective_port.ok_or_else(|| {
                "healthcheck.path requires [network].port (or a project port)".to_owned()
            })?;
            let clean_path = if path.starts_with('/') {
                path.to_owned()
            } else {
                format!("/{path}")
            };
            let url = format!("http://127.0.0.1:{port}{clean_path}");
            validate_ssrf_safe_healthcheck(HealthcheckKind::Http, &url)?;
            return Ok(url);
        }
        Err("healthcheck requires either 'target' or 'path'".to_owned())
    }
}

fn default_hc_timeout() -> u32 {
    5
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestDeployment {
    #[serde(default = "default_keep_releases")]
    pub keep_releases: u32,
    #[serde(default = "default_true")]
    pub rollback_on_failure: bool,
    #[serde(default)]
    pub run_on_host_build: bool,
    #[serde(default)]
    pub migrate_command: Option<String>,
    #[serde(default)]
    pub graceful_shutdown_secs: Option<u32>,
    #[serde(default)]
    pub zero_downtime: bool,
    #[serde(default)]
    pub polling_bot_guard: Option<bool>,
    #[serde(default)]
    pub trigger: Option<String>,
    #[serde(default)]
    pub ci_workflow: Option<String>,
}

impl Default for ManifestDeployment {
    fn default() -> Self {
        Self {
            keep_releases: default_keep_releases(),
            rollback_on_failure: true,
            run_on_host_build: false,
            migrate_command: None,
            graceful_shutdown_secs: None,
            zero_downtime: false,
            polling_bot_guard: None,
            trigger: None,
            ci_workflow: None,
        }
    }
}

fn default_keep_releases() -> u32 {
    3
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("failed to parse rustops.toml: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("invalid manifest: {0}")]
    Validation(String),
}

impl ProjectManifest {
    pub fn from_toml_str(s: &str) -> Result<Self, ManifestError> {
        let parsed: Self = toml::from_str(s)?;
        parsed.validate()?;
        Ok(parsed)
    }

    /// Returns true if this project should attach to the shared internal Docker network.
    /// Enabling managed PostgreSQL or Shared Redis automatically opts into `rustops-shared`.
    pub fn uses_shared_network(&self) -> bool {
        self.network.shared_network
            || self
                .services
                .postgres
                .as_ref()
                .is_some_and(PostgresServiceSpec::is_enabled)
            || self
                .services
                .redis
                .as_ref()
                .is_some_and(|r| r.is_enabled() && r.mode() == RedisMode::Shared)
    }

    /// Returns the enabled Redis service specification, if any.
    pub fn redis_spec(&self) -> Option<&RedisServiceSpec> {
        self.services.redis.as_ref().filter(|r| r.is_enabled())
    }

    /// Returns the target environment variable name when managed PostgreSQL is enabled.
    pub fn postgres_env_key(&self) -> Option<&str> {
        self.services
            .postgres
            .as_ref()
            .filter(|pg| pg.is_enabled())
            .map(PostgresServiceSpec::env_key)
    }

    /// Returns `(mode, env_key)` when managed PostgreSQL is enabled in `rustops.toml`.
    pub fn postgres_spec(&self) -> Option<(PostgresMode, &str)> {
        self.services
            .postgres
            .as_ref()
            .filter(|pg| pg.is_enabled())
            .map(|pg| (pg.mode(), pg.env_key()))
    }

    /// Returns `(env_key, container_db_path)` when persistent SQLite is enabled in `rustops.toml`.
    pub fn sqlite_spec(&self) -> Option<(&str, &str)> {
        self.services
            .sqlite
            .as_ref()
            .filter(|sq| sq.is_enabled())
            .map(|sq| (sq.env_key(), sq.db_path()))
    }

    /// Returns the explicitly configured `[services.sqlite].format` when SQLite is enabled.
    pub fn sqlite_format(&self) -> Option<SqliteUrlFormat> {
        self.services
            .sqlite
            .as_ref()
            .filter(|sq| sq.is_enabled())
            .and_then(SqliteServiceSpec::url_format)
    }

    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.schema_version != 1 {
            return Err(ManifestError::Validation(format!(
                "unsupported manifest schema_version {}; expected 1",
                self.schema_version
            )));
        }
        let name = self.project.name.trim();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            return Err(ManifestError::Validation(
                "project.name must be alphanumeric with '-' or '_'".to_owned(),
            ));
        }
        let rt = self.project.runtime.trim().to_ascii_lowercase();
        if !matches!(
            rt.as_str(),
            "auto"
                | "compose"
                | "docker"
                | "static"
                | "python"
                | "systemd"
                | "supervisor"
                | "native"
                | "files"
                | "local"
        ) {
            return Err(ManifestError::Validation(format!(
                "unsupported project.runtime '{rt}'"
            )));
        }
        if let Some(0) = self.network.port {
            return Err(ManifestError::Validation(
                "network.port must be between 1 and 65535".to_owned(),
            ));
        }
        if let Some(sub) = self
            .network
            .subdomain
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let clean = sub.to_ascii_lowercase();
            if clean.len() > 63
                || clean.starts_with('-')
                || clean.ends_with('-')
                || !clean
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            {
                return Err(ManifestError::Validation(format!(
                    "network.subdomain '{sub}' must be a single DNS label (a-z, 0-9, '-')"
                )));
            }
        }
        if let Some(sz) = self
            .network
            .max_body_size
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let digits = match sz.chars().last() {
                Some('k' | 'K' | 'm' | 'M' | 'g' | 'G') => &sz[..sz.len() - 1],
                _ => sz,
            };
            if sz.len() > 8 || digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
                return Err(ManifestError::Validation(format!(
                    "network.max_body_size '{sz}' must be a valid Nginx size (e.g. 20m, 100m)"
                )));
            }
        }
        if let Some(alias) = self
            .network
            .alias
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_network_alias(alias).map_err(ManifestError::Validation)?;
        }
        if let Some(file) = &self.compose.file
            && (file.contains("..") || file.starts_with('/') || file.contains('\0'))
        {
            return Err(ManifestError::Validation(
                "compose.file must be a safe relative path without '..'".to_owned(),
            ));
        }
        if let Some(svc) = self
            .compose
            .service
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && (svc.len() > 64
                || !svc
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        {
            return Err(ManifestError::Validation(format!(
                "compose.service '{svc}' must be alphanumeric with '-', '_', or '.' (max 64 chars)"
            )));
        }
        if let Some(PostgresServiceSpec::Config {
            env: Some(raw_env), ..
        }) = &self.services.postgres
        {
            let k = raw_env.trim();
            if k.is_empty()
                || !k
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                return Err(ManifestError::Validation(format!(
                    "services.postgres.env '{raw_env}' must be UPPER_SNAKE_CASE"
                )));
            }
            if k == "GIT_TOKEN" || k == "WEBHOOK_SECRET" {
                return Err(ManifestError::Validation(format!(
                    "services.postgres.env '{k}' cannot use reserved internal credential key"
                )));
            }
        }
        if let Some(SqliteServiceSpec::Config {
            env, path, format, ..
        }) = &self.services.sqlite
        {
            if let Some(raw_env) = env {
                let k = raw_env.trim();
                if k.is_empty()
                    || !k
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                {
                    return Err(ManifestError::Validation(format!(
                        "services.sqlite.env '{raw_env}' must be UPPER_SNAKE_CASE"
                    )));
                }
                if k == "GIT_TOKEN" || k == "WEBHOOK_SECRET" {
                    return Err(ManifestError::Validation(format!(
                        "services.sqlite.env '{k}' cannot use reserved internal credential key"
                    )));
                }
            }
            if let Some(raw_path) = path {
                validate_sqlite_container_path(raw_path).map_err(ManifestError::Validation)?;
            }
            if let Some(raw_fmt) = format {
                let trimmed = raw_fmt.trim();
                if !trimmed.is_empty() {
                    SqliteUrlFormat::parse(trimmed).map_err(ManifestError::Validation)?;
                }
            }
        }
        if let Some(redis_spec) = &self.services.redis {
            validate_redis_spec(redis_spec).map_err(ManifestError::Validation)?;
        }
        if let Some(grace) = self.deployment.graceful_shutdown_secs
            && !(1..=600).contains(&grace)
        {
            return Err(ManifestError::Validation(
                "deployment.graceful_shutdown_secs must be between 1 and 600".to_owned(),
            ));
        }
        if let Some(trig) = self
            .deployment
            .trigger
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !matches!(
                trig.to_ascii_lowercase().as_str(),
                "git_push" | "github_actions" | "registry_push" | "manual" | "scheduled"
            )
        {
            return Err(ManifestError::Validation(format!(
                "deployment.trigger '{trig}' must be one of: git_push, github_actions, registry_push, manual, scheduled"
            )));
        }
        for key in &self.env.required {
            let k = key.trim();
            if k.is_empty()
                || !k
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                return Err(ManifestError::Validation(format!(
                    "env.required key '{key}' must be UPPER_SNAKE_CASE"
                )));
            }
        }
        for arg in &self.service.command {
            if arg.contains('\0') {
                return Err(ManifestError::Validation(
                    "service.command contains NUL byte".to_owned(),
                ));
            }
        }
        if let Some(cmd) = self
            .deployment
            .migrate_command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && (cmd.len() > 512
                || cmd.contains('\0')
                || cmd.chars().any(|c| matches!(c, '\n' | '\r')))
        {
            return Err(ManifestError::Validation(
                "deployment.migrate_command must be a single line (max 512 chars)".to_owned(),
            ));
        }
        if !self.components.is_empty() {
            validate_manifest_components(&self.components).map_err(ManifestError::Validation)?;
        }
        if let Some(hc) = &self.healthcheck {
            if let Some(target) = hc
                .target
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                validate_ssrf_safe_healthcheck(hc.kind, target)
                    .map_err(ManifestError::Validation)?;
            } else if let Some(path) = hc.path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if hc.kind != HealthcheckKind::Http {
                    return Err(ManifestError::Validation(
                        "healthcheck.path is only valid when type = \"http\"".to_owned(),
                    ));
                }
                if path.contains('\0') || path.chars().any(|c| c.is_control() || c.is_whitespace())
                {
                    return Err(ManifestError::Validation(
                        "healthcheck.path contains invalid characters".to_owned(),
                    ));
                }
            } else {
                return Err(ManifestError::Validation(
                    "healthcheck must set either 'path' or 'target'".to_owned(),
                ));
            }
        }
        Ok(())
    }
}

/// Validates an in-container SQLite database file path (e.g. `/data/app.db`) and returns its
/// clean mount directory (e.g. `/data`). Rejects traversal, root-level files, and sensitive paths.
pub fn validate_sqlite_container_path(raw: &str) -> Result<String, String> {
    let p = raw.trim();
    if p.is_empty()
        || p.len() > 160
        || !p.starts_with('/')
        || p.contains("..")
        || p.contains('\0')
        || p.contains("docker.sock")
        || p.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!(
            "sqlite path '{raw}' must be a safe absolute container path (e.g. /data/app.db)"
        ));
    }
    let Some((dir, file)) = p.rsplit_once('/') else {
        return Err("sqlite path must include a parent directory (e.g. /data/app.db)".to_owned());
    };
    if dir.is_empty() || file.is_empty() {
        return Err(
            "sqlite path must be inside a subdirectory like /data/app.db (not root '/')".to_owned(),
        );
    }
    if matches!(
        dir,
        "/etc" | "/root" | "/proc" | "/sys" | "/dev" | "/run" | "/var/run"
    ) || dir.starts_with("/etc/")
        || dir.starts_with("/root/")
    {
        return Err(format!("sqlite mount directory '{dir}' is not permitted"));
    }
    Ok(dir.to_owned())
}

/// Validates a list of multi-part stack components (Compose-like services inside one project).
pub fn validate_manifest_components(components: &[ManifestComponent]) -> Result<(), String> {
    if components.len() > 16 {
        return Err("at most 16 stack components are allowed per project".to_owned());
    }
    let mut names: Vec<String> = Vec::with_capacity(components.len());
    for comp in components {
        let name = comp.name.trim();
        if name.is_empty()
            || name.len() > 63
            || !name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
        {
            return Err(format!(
                "component name '{name}' must start with a-z/0-9 and use only lowercase a-z, 0-9, '-', '_'"
            ));
        }
        if names.iter().any(|n| n == name) {
            return Err(format!("duplicate component name '{name}'"));
        }
        names.push(name.to_owned());

        if let Some(0) = comp.port {
            return Err(format!("component '{name}' port must be 1..=65535"));
        }
        if let Some(0) = comp.container_port {
            return Err(format!(
                "component '{name}' container_port must be 1..=65535"
            ));
        }

        if let Some(ctx) = comp
            .context
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && (ctx.starts_with('/')
                || ctx.contains("..")
                || ctx.contains('\0')
                || ctx.chars().any(|c| c.is_control()))
        {
            return Err(format!(
                "component '{name}' context '{ctx}' must be a safe relative path"
            ));
        }

        if let Some(df) = comp
            .dockerfile
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && (df.starts_with('/')
                || df.contains("..")
                || df.contains('\0')
                || df.chars().any(|c| c.is_control()))
        {
            return Err(format!(
                "component '{name}' dockerfile '{df}' must be a safe relative path"
            ));
        }

        if let Some(img) = comp
            .image
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && (img.len() > 256
                || !img.chars().all(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':' | '@')
                }))
        {
            return Err(format!(
                "component '{name}' image '{img}' contains invalid characters"
            ));
        }

        for arg in &comp.command {
            if arg.contains('\0') || arg.chars().any(|c| matches!(c, '\n' | '\r')) {
                return Err(format!(
                    "component '{name}' command contains forbidden control characters"
                ));
            }
        }

        for vol in &comp.volumes {
            let trimmed = vol.trim();
            let Some((vol_name, target)) = trimmed.split_once(':') else {
                return Err(format!(
                    "component '{name}' volume '{vol}' must be formatted as '<volume_name>:/container/path'"
                ));
            };
            if vol_name.is_empty()
                || vol_name.len() > 63
                || !vol_name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
            {
                return Err(format!(
                    "component '{name}' volume '{vol}' must use a named Docker volume (no host bind paths)"
                ));
            }
            let mut target_parts = target.split(':');
            let mount_path = target_parts.next().unwrap_or("");
            if !mount_path.starts_with('/')
                || mount_path.contains("..")
                || mount_path.contains('\0')
                || mount_path.contains("docker.sock")
            {
                return Err(format!(
                    "component '{name}' volume target '{target}' must be a safe absolute container path"
                ));
            }
            if let Some(mode) = target_parts.next()
                && !matches!(mode, "ro" | "rw" | "z" | "Z")
            {
                return Err(format!(
                    "component '{name}' volume mount option '{mode}' must be one of: ro, rw"
                ));
            }
        }

        if let Some(cpu) = comp
            .cpu_limit
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_cpu_quantity(cpu, name, "cpu_limit")?;
        }
        if let Some(cpu) = comp
            .cpu_reservation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_cpu_quantity(cpu, name, "cpu_reservation")?;
        }
        if let Some(mem) = comp
            .memory_limit
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_memory_quantity(mem, name, "memory_limit")?;
        }
        if let Some(mem) = comp
            .memory_reservation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_memory_quantity(mem, name, "memory_reservation")?;
        }
        if let Some(rp) = comp
            .restart_policy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !matches!(rp, "no" | "always" | "on-failure" | "unless-stopped")
        {
            return Err(format!(
                "component '{name}' restart_policy '{rp}' must be one of: no, always, on-failure, unless-stopped"
            ));
        }
        for key in &comp.env_allowlist {
            let k = key.trim();
            if k.is_empty()
                || !k
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                return Err(format!(
                    "component '{name}' env_allowlist key '{key}' must be UPPER_SNAKE_CASE"
                ));
            }
        }
        for net_name in &comp.networks {
            let n = net_name.trim();
            if n.is_empty()
                || n.len() > 64
                || !n
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
            {
                return Err(format!(
                    "component '{name}' network '{net_name}' contains invalid characters"
                ));
            }
        }
        if let Some(grace) = comp.stop_grace_period_secs
            && !(1..=600).contains(&grace)
        {
            return Err(format!(
                "component '{name}' stop_grace_period_secs must be 1..=600"
            ));
        }
        if let Some(reps) = comp.replicas
            && !(1..=16).contains(&reps)
        {
            return Err(format!("component '{name}' replicas must be 1..=16"));
        }
        if let Some(hc) = &comp.healthcheck {
            if hc.test.is_empty() {
                return Err(format!(
                    "component '{name}' healthcheck.test must not be empty"
                ));
            }
            for arg in &hc.test {
                if arg.contains('\0') || arg.chars().any(|c| matches!(c, '\n' | '\r')) {
                    return Err(format!(
                        "component '{name}' healthcheck.test contains control characters"
                    ));
                }
            }
        }
    }

    for comp in components {
        for dep in comp
            .depends_on
            .iter()
            .map(String::as_str)
            .chain(comp.depends_on_conditions.keys().map(String::as_str))
        {
            let d = dep.trim();
            if d == comp.name.trim() {
                return Err(format!("component '{}' cannot depend on itself", comp.name));
            }
            if !names.iter().any(|n| n == d) {
                return Err(format!(
                    "component '{}' depends_on unknown component '{d}'",
                    comp.name
                ));
            }
        }
    }
    Ok(())
}

pub fn validate_redis_spec(spec: &RedisServiceSpec) -> Result<(), String> {
    let RedisServiceSpec::Config {
        image,
        maxmemory,
        eviction_policy,
        env_key,
        port,
        unix_socket_path,
        database_index,
        rdb_save,
        ..
    } = spec
    else {
        return Ok(());
    };

    if let Some(raw_env) = env_key {
        let k = raw_env.trim();
        if k.is_empty()
            || !k
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            return Err(format!(
                "services.redis.env_key '{raw_env}' must be UPPER_SNAKE_CASE"
            ));
        }
        if k == "GIT_TOKEN" || k == "WEBHOOK_SECRET" {
            return Err(format!(
                "services.redis.env_key '{k}' cannot use reserved internal credential key"
            ));
        }
    }
    if let Some(img) = image.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && (img.len() > 256
            || !img.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':' | '@')
            }))
    {
        return Err(format!(
            "services.redis.image '{img}' contains invalid characters"
        ));
    }
    if let Some(mem) = maxmemory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_memory_quantity(mem, "services.redis", "maxmemory")?;
    }
    if let Some(pol) = eviction_policy
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !matches!(
            pol,
            "noeviction"
                | "allkeys-lru"
                | "volatile-lru"
                | "allkeys-lfu"
                | "volatile-lfu"
                | "allkeys-random"
                | "volatile-random"
                | "volatile-ttl"
        )
    {
        return Err(format!(
            "services.redis.eviction_policy '{pol}' is not a valid Redis maxmemory-policy"
        ));
    }
    if let Some(0) = port {
        return Err("services.redis.port must be between 1 and 65535".to_owned());
    }
    if let Some(sock) = unix_socket_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_sqlite_container_path(sock)
            .map_err(|_| format!("services.redis.unix_socket_path '{sock}' must be a safe absolute container path (e.g. /run/rustops-redis/redis.sock)"))?;
    }
    if let Some(idx) = database_index
        && *idx > 15
    {
        return Err("services.redis.database_index must be 0..=15".to_owned());
    }
    if let Some(save) = rdb_save
        && (save.len() > 64 || save.contains('\0') || save.chars().any(|c| c.is_control()))
    {
        return Err("services.redis.rdb_save contains invalid characters".to_owned());
    }
    Ok(())
}

fn validate_cpu_quantity(raw: &str, scope: &str, field: &str) -> Result<(), String> {
    let parsed: f64 = raw
        .parse()
        .map_err(|_| format!("{scope}.{field} '{raw}' must be a positive number (e.g. 0.5, 2)"))?;
    if !parsed.is_finite() || parsed <= 0.0 || parsed > 64.0 {
        return Err(format!(
            "{scope}.{field} '{raw}' must be > 0 and <= 64 cores"
        ));
    }
    Ok(())
}

pub fn validate_memory_quantity(raw: &str, scope: &str, field: &str) -> Result<(), String> {
    let lower = raw.trim().to_ascii_lowercase();
    let digits = lower
        .strip_suffix("gb")
        .or_else(|| lower.strip_suffix("mb"))
        .or_else(|| lower.strip_suffix("kb"))
        .or_else(|| lower.strip_suffix('g'))
        .or_else(|| lower.strip_suffix('m'))
        .or_else(|| lower.strip_suffix('k'))
        .or_else(|| lower.strip_suffix('b'))
        .unwrap_or(&lower);
    let val: u64 = digits.parse().map_err(|_| {
        format!("{scope}.{field} '{raw}' must be a valid memory size (e.g. 64mb, 512m, 1g)")
    })?;
    if val == 0 {
        return Err(format!("{scope}.{field} '{raw}' must be greater than 0"));
    }
    Ok(())
}

/// Validates a single DNS label alias for the shared internal Docker network (`rustops-shared`),
/// rejecting reserved infrastructure names so untrusted manifests cannot spoof shared services.
pub fn validate_network_alias(raw: &str) -> Result<String, String> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty()
        || clean.len() > 63
        || clean.starts_with('-')
        || clean.ends_with('-')
        || !clean
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(format!(
            "network.alias '{raw}' must be a single DNS label (a-z, 0-9, '-', max 63 chars)"
        ));
    }
    if matches!(
        clean.as_str(),
        "localhost"
            | "host"
            | "shared"
            | "postgres"
            | "postgresql"
            | "redis"
            | "mysql"
            | "mariadb"
            | "mongo"
            | "mongodb"
    ) || clean.starts_with("rustops-")
    {
        return Err(format!(
            "network.alias '{clean}' is reserved for host or shared infrastructure"
        ));
    }
    Ok(clean)
}

/// Validates a stack slug used to derive an isolated Docker bridge network (`rustops-stack-<slug>`).
pub fn validate_stack_slug(raw: &str) -> Result<String, String> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty()
        || clean.len() > 40
        || clean.starts_with('-')
        || clean.ends_with('-')
        || !clean
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(format!(
            "stack slug '{raw}' must use lowercase letters, digits, and '-' (1..=40 chars, no leading/trailing '-')"
        ));
    }
    if matches!(
        clean.as_str(),
        "shared" | "default" | "host" | "bridge" | "none" | "postgres" | "rustops"
    ) {
        return Err(format!("stack slug '{clean}' is reserved"));
    }
    Ok(clean)
}

/// Derives the isolated Docker bridge network name (`rustops-stack-<slug>`) for a stack.
pub fn stack_network_name(stack_slug: &str) -> Result<String, String> {
    let clean = validate_stack_slug(stack_slug)?;
    Ok(format!("{STACK_NETWORK_PREFIX}{clean}"))
}

/// Validates a Docker stack network name strictly against the `rustops-stack-<slug>` namespace.
pub fn validate_stack_network_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let Some(suffix) = trimmed.strip_prefix(STACK_NETWORK_PREFIX) else {
        return Err(format!(
            "stack network '{raw}' must start with '{STACK_NETWORK_PREFIX}'"
        ));
    };
    let clean = validate_stack_slug(suffix)?;
    Ok(format!("{STACK_NETWORK_PREFIX}{clean}"))
}

/// Enforces SSRF protection for healthchecks: only loopback (`127.0.0.1`, `::1`, `localhost`)
/// or private RFC1918 container bridge IPs are permitted. Cloud metadata (`169.254.169.254`)
/// and arbitrary external internet hosts are strictly rejected.
pub fn validate_ssrf_safe_healthcheck(kind: HealthcheckKind, target: &str) -> Result<(), String> {
    let trimmed = target.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.chars().any(|c| c.is_control()) {
        return Err("healthcheck target is empty or contains control characters".to_owned());
    }
    match kind {
        HealthcheckKind::Process | HealthcheckKind::DockerNative => {
            if trimmed.contains('/') || trimmed.contains("..") {
                return Err(
                    "process/docker healthcheck target must be a unit/service/container identifier"
                        .to_owned(),
                );
            }
            Ok(())
        }
        HealthcheckKind::UnixSocket => {
            if !trimmed.starts_with('/')
                || trimmed.contains("..")
                || trimmed.contains("docker.sock")
            {
                return Err(
                    "unix socket healthcheck target must be a safe absolute path".to_owned(),
                );
            }
            Ok(())
        }
        HealthcheckKind::RedisPing | HealthcheckKind::PostgresReady => {
            if trimmed.len() > 256 || trimmed.contains("..") {
                return Err("service readiness target is invalid".to_owned());
            }
            Ok(())
        }
        HealthcheckKind::Tcp => {
            let (host, port_str) = split_host_port(trimmed)
                .ok_or_else(|| "TCP healthcheck must be formatted as host:port".to_owned())?;
            let _port: u16 = port_str
                .parse()
                .map_err(|_| "invalid TCP healthcheck port".to_owned())?;
            validate_allowed_hc_host(host)
        }
        HealthcheckKind::Http => {
            let rest = trimmed
                .strip_prefix("http://")
                .ok_or_else(|| "HTTP healthcheck must start with http://".to_owned())?;
            let authority = rest.split('/').next().unwrap_or("");
            if authority.contains('@') {
                return Err("HTTP healthcheck authority must not contain userinfo".to_owned());
            }
            let (host, port_str) = split_host_port(authority).unwrap_or((authority, "80"));
            let _port: u16 = port_str
                .parse()
                .map_err(|_| "invalid HTTP healthcheck port".to_owned())?;
            validate_allowed_hc_host(host)
        }
    }
}

fn split_host_port(s: &str) -> Option<(&str, &str)> {
    if let Some(rest) = s.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = tail.strip_prefix(':')?;
        Some((host, port))
    } else {
        s.rsplit_once(':')
    }
}

fn validate_allowed_hc_host(host: &str) -> Result<(), String> {
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(());
    }
    let ip: IpAddr = host.parse().map_err(|_| {
        format!(
            "SSRF protection: healthcheck host '{host}' must be localhost or a local/private IP"
        )
    })?;
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() || v4.is_private() {
                Ok(())
            } else {
                Err(format!(
                    "SSRF protection: healthcheck IP '{v4}' is outside loopback/private ranges"
                ))
            }
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                Ok(())
            } else {
                Err(format!(
                    "SSRF protection: IPv6 healthcheck host '{v6}' must be ::1"
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_validator_allows_loopback_and_blocks_metadata_and_external_hosts() {
        assert!(
            validate_ssrf_safe_healthcheck(HealthcheckKind::Http, "http://127.0.0.1:8000/health")
                .is_ok()
        );
        assert!(
            validate_ssrf_safe_healthcheck(HealthcheckKind::Http, "http://172.18.0.4:8000/health")
                .is_ok()
        );
        assert!(validate_ssrf_safe_healthcheck(HealthcheckKind::Tcp, "127.0.0.1:5432").is_ok());
        assert!(
            validate_ssrf_safe_healthcheck(
                HealthcheckKind::Http,
                "http://169.254.169.254/latest/meta-data"
            )
            .is_err()
        );
        assert!(validate_ssrf_safe_healthcheck(HealthcheckKind::Http, "http://8.8.8.8/").is_err());
        assert!(
            validate_ssrf_safe_healthcheck(HealthcheckKind::Http, "http://evil.example.com/")
                .is_err()
        );
    }

    #[test]
    fn rejects_manifest_with_compose_path_traversal() {
        let toml = r#"
schema_version = 1
[project]
name = "demo"
runtime = "compose"
[compose]
file = "../../etc/passwd"
"#;
        assert!(ProjectManifest::from_toml_str(toml).is_err());
    }

    #[test]
    fn parses_manifest_with_network_port_healthcheck_path_and_required_env() {
        let toml = r#"
schema_version = 1

[project]
name = "shop-api"
runtime = "docker"

[network]
port = 3000

[env]
required = ["DATABASE_URL", "JWT_SECRET"]

[healthcheck]
type = "http"
path = "/health"
timeout_secs = 8

[deployment]
rollback_on_failure = true
"#;
        let m = ProjectManifest::from_toml_str(toml).expect("valid manifest");
        assert_eq!(m.network.port, Some(3000));
        assert_eq!(m.env.required, vec!["DATABASE_URL", "JWT_SECRET"]);
        let hc = m.healthcheck.as_ref().unwrap();
        assert_eq!(
            hc.resolve_target(m.network.port).unwrap(),
            "http://127.0.0.1:3000/health"
        );
    }

    #[test]
    fn validates_network_subdomain_and_max_body_size() {
        let valid = r#"
schema_version = 1
[project]
name = "balepay"
runtime = "compose"
[network]
port = 8065
subdomain = "pay"
websocket = true
max_body_size = "50m"
"#;
        let m = ProjectManifest::from_toml_str(valid).expect("valid subdomain manifest");
        assert_eq!(m.network.subdomain.as_deref(), Some("pay"));
        assert_eq!(m.network.websocket, Some(true));
        assert_eq!(m.network.max_body_size.as_deref(), Some("50m"));

        let bad_sub = r#"
schema_version = 1
[project]
name = "balepay"
[network]
subdomain = "evil.other.com"
"#;
        assert!(ProjectManifest::from_toml_str(bad_sub).is_err());

        let bad_size = r#"
schema_version = 1
[project]
name = "balepay"
[network]
max_body_size = "20m; return 200"
"#;
        assert!(ProjectManifest::from_toml_str(bad_size).is_err());
    }

    #[test]
    fn parses_shared_network_and_managed_postgres_variants() {
        let bool_form = r#"
schema_version = 1
[project]
name = "self"
runtime = "docker"
[network]
port = 3000
shared_network = true
alias = "self"
[services]
postgres = true
"#;
        let m = ProjectManifest::from_toml_str(bool_form).expect("valid bool postgres manifest");
        assert!(m.uses_shared_network());
        assert_eq!(m.network.alias.as_deref(), Some("self"));
        assert_eq!(m.postgres_env_key(), Some("DATABASE_URL"));

        let table_form = r#"
schema_version = 1
[project]
name = "drive"
runtime = "compose"
[compose]
file = "compose.yml"
service = "api"
[services.postgres]
enabled = true
env = "PRIMARY_DB_URL"
"#;
        let m2 = ProjectManifest::from_toml_str(table_form).expect("valid table postgres manifest");
        assert!(
            m2.uses_shared_network(),
            "enabling postgres must imply shared_network"
        );
        assert_eq!(m2.compose.service.as_deref(), Some("api"));
        assert_eq!(m2.postgres_env_key(), Some("PRIMARY_DB_URL"));

        let disabled_form = r#"
schema_version = 1
[project]
name = "static-site"
[services]
postgres = false
"#;
        let m3 = ProjectManifest::from_toml_str(disabled_form).expect("valid disabled postgres");
        assert!(!m3.uses_shared_network());
        assert_eq!(m3.postgres_env_key(), None);
    }

    #[test]
    fn rejects_reserved_aliases_and_invalid_service_config() {
        for bad_alias in [
            "rustops-postgres",
            "postgres",
            "localhost",
            "redis",
            "self.evil",
            "-bad",
        ] {
            let toml = format!(
                "schema_version = 1\n[project]\nname = \"app\"\n[network]\nalias = \"{bad_alias}\"\n"
            );
            assert!(
                ProjectManifest::from_toml_str(&toml).is_err(),
                "alias '{bad_alias}' must be rejected"
            );
        }

        let bad_env = r#"
schema_version = 1
[project]
name = "app"
[services.postgres]
enabled = true
env = "GIT_TOKEN"
"#;
        assert!(ProjectManifest::from_toml_str(bad_env).is_err());

        let lowercase_env = r#"
schema_version = 1
[project]
name = "app"
[services.postgres]
enabled = true
env = "database_url"
"#;
        assert!(ProjectManifest::from_toml_str(lowercase_env).is_err());

        let bad_service = r#"
schema_version = 1
[project]
name = "app"
[compose]
service = "api; rm -rf /"
"#;
        assert!(ProjectManifest::from_toml_str(bad_service).is_err());
    }

    #[test]
    fn parses_dedicated_postgres_migrate_command_and_multi_part_components() {
        let toml = r#"
schema_version = 1
[project]
name = "drive"
runtime = "auto"

[network]
port = 4000
shared_network = true
alias = "drive"

[services.postgres]
enabled = true
mode = "dedicated"
env = "DATABASE_URL"

[deployment]
migrate_command = "npx prisma migrate deploy"

[[components]]
name = "api"
context = "./api"
dockerfile = "Dockerfile"
port = 4000
container_port = 4000
volumes = ["uploads:/data/uploads"]
depends_on = ["redis"]
primary = true

[[components]]
name = "worker"
context = "./api"
command = ["node", "dist/worker.js"]
depends_on = ["redis"]

[[components]]
name = "redis"
image = "redis:7-alpine"
"#;
        let m = ProjectManifest::from_toml_str(toml).expect("valid multi-part manifest");
        assert_eq!(
            m.postgres_spec(),
            Some((PostgresMode::Dedicated, "DATABASE_URL"))
        );
        assert_eq!(
            m.deployment.migrate_command.as_deref(),
            Some("npx prisma migrate deploy")
        );
        assert_eq!(m.components.len(), 3);
        assert!(m.components[0].primary);

        // Reject host bind mount in component volumes
        let bad_vol = r#"
schema_version = 1
[project]
name = "drive"
[[components]]
name = "api"
volumes = ["/etc/passwd:/etc/passwd"]
"#;
        assert!(ProjectManifest::from_toml_str(bad_vol).is_err());

        // Reject unknown depends_on
        let bad_dep = r#"
schema_version = 1
[project]
name = "drive"
[[components]]
name = "api"
depends_on = ["ghost"]
"#;
        assert!(ProjectManifest::from_toml_str(bad_dep).is_err());

        // SQLite bool & table variants
        let sq_bool = "schema_version = 1\n[project]\nname = \"bot\"\n[services]\nsqlite = true\n";
        let ms1 = ProjectManifest::from_toml_str(sq_bool).expect("valid bool sqlite");
        assert_eq!(ms1.sqlite_spec(), Some(("DATABASE_URL", "/data/app.db")));
        assert_eq!(ms1.sqlite_format(), None);

        let sq_cfg = "schema_version = 1\n[project]\nname = \"bot\"\n[services.sqlite]\nenabled = true\nenv = \"DATABASE_PATH\"\npath = \"/data/bot.sqlite\"\n";
        let ms2 = ProjectManifest::from_toml_str(sq_cfg).expect("valid config sqlite");
        assert_eq!(
            ms2.sqlite_spec(),
            Some(("DATABASE_PATH", "/data/bot.sqlite"))
        );
        assert_eq!(ms2.sqlite_format(), None);

        // SQLite explicit URL format presets (file, sqlite, sqlalchemy, raw)
        for (raw_fmt, expected_fmt, expected_val) in [
            ("file", SqliteUrlFormat::File, "file:/data/app.db"),
            ("sqlite", SqliteUrlFormat::Sqlite, "sqlite:///data/app.db"),
            (
                "sqlalchemy",
                SqliteUrlFormat::Sqlalchemy,
                "sqlite:////data/app.db",
            ),
            ("raw", SqliteUrlFormat::Raw, "/data/app.db"),
        ] {
            let toml = format!(
                "schema_version = 1\n[project]\nname = \"bot\"\n[services.sqlite]\nenabled = true\nenv = \"DATABASE_URL\"\npath = \"/data/app.db\"\nformat = \"{raw_fmt}\"\n"
            );
            let m = ProjectManifest::from_toml_str(&toml).expect("valid sqlite format");
            assert_eq!(m.sqlite_format(), Some(expected_fmt));
            assert_eq!(expected_fmt.format_path("/data/app.db"), expected_val);
        }

        // Backward-compatible default format inference
        assert_eq!(
            SqliteUrlFormat::default_for_env_key("DATABASE_URL"),
            SqliteUrlFormat::File
        );
        assert_eq!(
            SqliteUrlFormat::default_for_env_key("DATABASE_URL").format_path("/data/app.db"),
            "file:/data/app.db"
        );
        assert_eq!(
            SqliteUrlFormat::default_for_env_key("SQLITE_PATH"),
            SqliteUrlFormat::Raw
        );
        assert_eq!(
            SqliteUrlFormat::default_for_env_key("SQLITE_PATH").format_path("/data/app.db"),
            "/data/app.db"
        );

        let sq_bad_fmt = "schema_version = 1\n[project]\nname = \"bot\"\n[services.sqlite]\nformat = \"postgres\"\n";
        assert!(ProjectManifest::from_toml_str(sq_bad_fmt).is_err());

        let sq_bad = "schema_version = 1\n[project]\nname = \"bot\"\n[services.sqlite]\npath = \"/etc/app.db\"\n";
        assert!(ProjectManifest::from_toml_str(sq_bad).is_err());
    }
}
