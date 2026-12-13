use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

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
    pub network: ManifestNetwork,
    #[serde(default)]
    pub service: ManifestService,
    #[serde(default)]
    pub compose: ManifestCompose,
    #[serde(default)]
    pub env: ManifestEnv,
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEnv {
    #[serde(default)]
    pub required: Vec<String>,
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
        if let Some(file) = &self.compose.file
            && (file.contains("..") || file.starts_with('/') || file.contains('\0'))
        {
            return Err(ManifestError::Validation(
                "compose.file must be a safe relative path without '..'".to_owned(),
            ));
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
}
