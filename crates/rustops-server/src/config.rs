use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::auth::AuthConfig;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/rustops/config.toml";

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file '{path}': {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("failed to parse config TOML: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("refusing to bind to non-loopback address without allow_non_loopback_bind = true")]
    NonLoopbackBindForbidden,
    #[error(
        "refusing to serve non-loopback address with cookie_secure = false without allow_insecure_http_on_vpn = true"
    )]
    InsecureCookieOnNonLoopback,
    #[error("session_idle_hours and session_max_days must be greater than 0")]
    InvalidSessionTtl,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub allow_non_loopback_bind: bool,
    pub cookie_secure: bool,
    pub allow_insecure_http_on_vpn: bool,
    pub trusted_proxies: Vec<IpAddr>,
    pub db_path: PathBuf,
    pub agent_socket: PathBuf,
    pub cli_socket: PathBuf,
    pub session_idle_hours: u64,
    pub session_max_days: u64,
    pub disable_external_notifications: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8440),
            allow_non_loopback_bind: false,
            cookie_secure: false,
            allow_insecure_http_on_vpn: false,
            trusted_proxies: Vec::new(),
            db_path: PathBuf::from("/var/lib/rustops/rustops.db"),
            agent_socket: PathBuf::from("/run/rustops-agent/agent.sock"),
            cli_socket: PathBuf::from("/run/rustops/cli.sock"),
            session_idle_hours: 24,
            session_max_days: 7,
            disable_external_notifications: false,
        }
    }
}

impl ServerConfig {
    pub fn from_toml_str(s: &str) -> Result<Self, ConfigError> {
        let cfg: Self = toml::from_str(s)?;
        Ok(cfg)
    }

    pub fn load_optional(path: Option<&Path>) -> Result<Self, ConfigError> {
        match path {
            Some(explicit) => {
                let raw = fs::read_to_string(explicit).map_err(|source| ConfigError::Io {
                    path: explicit.to_path_buf(),
                    source,
                })?;
                Self::from_toml_str(&raw)
            }
            None => {
                let default_path = Path::new(DEFAULT_CONFIG_PATH);
                match fs::read_to_string(default_path) {
                    Ok(raw) => Self::from_toml_str(&raw),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
                    Err(source) => Err(ConfigError::Io {
                        path: default_path.to_path_buf(),
                        source,
                    }),
                }
            }
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if !self.bind_addr.ip().is_loopback() && !self.allow_non_loopback_bind {
            return Err(ConfigError::NonLoopbackBindForbidden);
        }

        if !self.bind_addr.ip().is_loopback()
            && !self.cookie_secure
            && !self.allow_insecure_http_on_vpn
        {
            return Err(ConfigError::InsecureCookieOnNonLoopback);
        }

        if self.session_idle_hours == 0 || self.session_max_days == 0 {
            return Err(ConfigError::InvalidSessionTtl);
        }

        Ok(())
    }

    pub fn to_auth_config(&self) -> AuthConfig {
        AuthConfig {
            trusted_proxies: self.trusted_proxies.clone(),
            session_idle_hours: self.session_idle_hours,
            session_max_days: self.session_max_days,
        }
    }
}
