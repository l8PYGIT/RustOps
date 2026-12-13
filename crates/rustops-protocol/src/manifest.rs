use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::Runtime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthcheckKind {
    Http,
    Tcp,
    Process,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectManifest {
    #[serde(default = "default_manifest_schema")]
    pub schema_version: u32,
    pub project: ManifestProject,
    #[serde(default)]
    pub git: ManifestGit,
    #[serde(default)]
    pub service: ManifestService,
    #[serde(default)]
    pub compose: ManifestCompose,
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
    pub runtime: Runtime,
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
pub struct ManifestService {
    #[serde(default)]
    pub command: Vec<String>,
    pub unit: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestCompose {
    pub file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestHealthcheck {
    #[serde(rename = "type")]
    pub kind: HealthcheckKind,
    pub target: String,
    #[serde(default = "default_hc_timeout")]
    pub timeout_secs: u32,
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
}

impl Default for ManifestDeployment {
    fn default() -> Self {
        Self {
            keep_releases: default_keep_releases(),
            rollback_on_failure: true,
            run_on_host_build: false,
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
        if let Some(file) = &self.compose.file
            && (file.contains("..") || file.starts_with('/') || file.contains('\0'))
        {
            return Err(ManifestError::Validation(
                "compose.file must be a safe relative path without '..'".to_owned(),
            ));
        }
        for arg in &self.service.command {
            if arg.contains('\0') {
                return Err(ManifestError::Validation(
                    "service.command contains NUL byte".to_owned(),
                ));
            }
        }
        if let Some(hc) = &self.healthcheck {
            validate_ssrf_safe_healthcheck(hc.kind, &hc.target)
                .map_err(ManifestError::Validation)?;
        }
        Ok(())
    }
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
        HealthcheckKind::Process => {
            if trimmed.contains('/') || trimmed.contains("..") {
                return Err(
                    "process healthcheck target must be a unit/service identifier".to_owned(),
                );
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
}
