use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::MAX_FRAME_BYTES;

pub const MAX_ALLOWED_FRAME_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum PolicyParseError {
    #[error("failed to parse policy TOML: {0}")]
    Toml(#[from] toml::de::Error),

    #[error("unsupported policy schema_version {0}; expected 1")]
    UnsupportedSchemaVersion(u32),

    #[error("discovery.follow_symlinks = true is forbidden")]
    FollowSymlinksForbidden,

    #[error("rpc.max_frame_bytes ({0}) must be between 1 and {MAX_ALLOWED_FRAME_BYTES}")]
    InvalidMaxFrameBytes(usize),

    #[error("rpc.default_timeout_secs ({0}) must be greater than 0")]
    InvalidDefaultTimeout(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyConfig {
    pub schema_version: u32,
    #[serde(default)]
    pub rpc: RpcPolicyConfig,
    #[serde(default)]
    pub protected: ProtectedPolicyConfig,
    #[serde(default)]
    pub adopt_boundaries: AdoptBoundariesConfig,
    #[serde(default)]
    pub discovery: DiscoveryPolicyConfig,
    #[serde(default)]
    pub build: BuildPolicyConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcPolicyConfig {
    #[serde(default = "default_allowed_peer_user")]
    pub allowed_peer_user: String,
    #[serde(default = "default_max_frame_bytes")]
    pub max_frame_bytes: usize,
    #[serde(default = "default_timeout_secs")]
    pub default_timeout_secs: u32,
}

impl Default for RpcPolicyConfig {
    fn default() -> Self {
        Self {
            allowed_peer_user: default_allowed_peer_user(),
            max_frame_bytes: default_max_frame_bytes(),
            default_timeout_secs: default_timeout_secs(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedPolicyConfig {
    #[serde(default)]
    pub extra_deny_systemd: Vec<String>,
    #[serde(default)]
    pub extra_deny_docker_prefixes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdoptBoundariesConfig {
    #[serde(default)]
    pub allow_systemd_patterns: Vec<String>,
    #[serde(default)]
    pub allow_compose_roots: Vec<PathBuf>,
    #[serde(default)]
    pub allow_docker_names: Vec<String>,
    #[serde(default)]
    pub allow_supervisor_programs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryPolicyConfig {
    #[serde(default)]
    pub allow_scan_roots: Vec<PathBuf>,
    #[serde(default = "default_max_depth")]
    pub max_depth: u32,
    #[serde(default = "default_max_entries")]
    pub max_entries: usize,
    #[serde(default)]
    pub follow_symlinks: bool,
    #[serde(default = "default_scan_timeout_secs")]
    pub scan_timeout_secs: u32,
}

impl Default for DiscoveryPolicyConfig {
    fn default() -> Self {
        Self {
            allow_scan_roots: Vec::new(),
            max_depth: default_max_depth(),
            max_entries: default_max_entries(),
            follow_symlinks: false,
            scan_timeout_secs: default_scan_timeout_secs(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildPolicyConfig {
    #[serde(default)]
    pub enabled_on_host: bool,
    #[serde(default = "default_memory_max")]
    pub memory_max: String,
    #[serde(default = "default_cpu_quota")]
    pub cpu_quota: String,
    #[serde(default = "default_tasks_max")]
    pub tasks_max: u32,
    #[serde(default = "default_build_timeout_secs")]
    pub timeout_secs: u32,
}

impl Default for BuildPolicyConfig {
    fn default() -> Self {
        Self {
            enabled_on_host: false,
            memory_max: default_memory_max(),
            cpu_quota: default_cpu_quota(),
            tasks_max: default_tasks_max(),
            timeout_secs: default_build_timeout_secs(),
        }
    }
}

impl PolicyConfig {
    pub fn from_toml_str(s: &str) -> Result<Self, PolicyParseError> {
        let cfg: Self = toml::from_str(s)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), PolicyParseError> {
        if self.schema_version != 1 {
            return Err(PolicyParseError::UnsupportedSchemaVersion(
                self.schema_version,
            ));
        }
        if self.discovery.follow_symlinks {
            return Err(PolicyParseError::FollowSymlinksForbidden);
        }
        if self.rpc.max_frame_bytes == 0 || self.rpc.max_frame_bytes > MAX_ALLOWED_FRAME_BYTES {
            return Err(PolicyParseError::InvalidMaxFrameBytes(
                self.rpc.max_frame_bytes,
            ));
        }
        if self.rpc.default_timeout_secs == 0 {
            return Err(PolicyParseError::InvalidDefaultTimeout(
                self.rpc.default_timeout_secs,
            ));
        }
        Ok(())
    }

    pub fn strict_deny_default() -> Self {
        Self {
            schema_version: 1,
            rpc: RpcPolicyConfig::default(),
            protected: ProtectedPolicyConfig::default(),
            adopt_boundaries: AdoptBoundariesConfig::default(),
            discovery: DiscoveryPolicyConfig::default(),
            build: BuildPolicyConfig::default(),
        }
    }
}

fn default_allowed_peer_user() -> String {
    "rustops".to_owned()
}

fn default_max_frame_bytes() -> usize {
    MAX_FRAME_BYTES
}

fn default_timeout_secs() -> u32 {
    30
}

fn default_max_depth() -> u32 {
    4
}

fn default_max_entries() -> usize {
    5000
}

fn default_scan_timeout_secs() -> u32 {
    20
}

fn default_memory_max() -> String {
    "1024M".to_owned()
}

fn default_cpu_quota() -> String {
    "100%".to_owned()
}

fn default_tasks_max() -> u32 {
    128
}

fn default_build_timeout_secs() -> u32 {
    600
}
