use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceOrigin {
    RepositoryManaged,
    RustOpsManaged,
    UiManaged,
    External,
}

impl ServiceOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RepositoryManaged => "repository_managed",
            Self::RustOpsManaged => "rustops_managed",
            Self::UiManaged => "ui_managed",
            Self::External => "external",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceReconcileState {
    Running,
    Stopped,
    Missing,
    Orphaned,
    Drift,
    Degraded,
    Starting,
    Restarting,
    Failed,
}

impl ServiceReconcileState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Missing => "missing",
            Self::Orphaned => "orphaned",
            Self::Drift => "drift",
            Self::Degraded => "degraded",
            Self::Starting => "starting",
            Self::Restarting => "restarting",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectServiceActionKind {
    Start,
    Stop,
    Restart,
    Recreate,
    Pull,
    Rebuild,
}

impl ProjectServiceActionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Recreate => "recreate",
            Self::Pull => "pull",
            Self::Rebuild => "rebuild",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "start" => Ok(Self::Start),
            "stop" => Ok(Self::Stop),
            "restart" => Ok(Self::Restart),
            "recreate" => Ok(Self::Recreate),
            "pull" | "pull_image" => Ok(Self::Pull),
            "rebuild" => Ok(Self::Rebuild),
            other => Err(format!(
                "unsupported service action '{other}'; expected start, stop, restart, recreate, pull, or rebuild"
            )),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortBindingInfo {
    pub host_ip: Option<String>,
    pub host_port: Option<u16>,
    pub container_port: u16,
    pub protocol: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeMountInfo {
    pub source: String,
    pub destination: String,
    pub read_only: bool,
    pub mount_type: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuntimeContainerStats {
    pub cpu_percent: Option<f64>,
    pub memory_bytes: Option<u64>,
    pub memory_limit_bytes: Option<u64>,
    pub net_rx_bytes: Option<u64>,
    pub net_tx_bytes: Option<u64>,
    pub block_read_bytes: Option<u64>,
    pub block_write_bytes: Option<u64>,
    pub pids: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedProjectService {
    pub service_name: String,
    pub origin: ServiceOrigin,
    #[serde(default)]
    pub expected_image: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub is_primary: bool,
    #[serde(default)]
    pub is_redis: bool,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub managed_container_name: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectRuntimeService {
    pub service_name: String,
    pub container_name: Option<String>,
    pub container_id: Option<String>,
    pub origin: ServiceOrigin,
    pub state: ServiceReconcileState,
    #[serde(default)]
    pub drift_reasons: Vec<String>,
    pub image: Option<String>,
    pub image_digest: Option<String>,
    pub uptime_secs: Option<u64>,
    pub health_status: Option<String>,
    pub restart_count: u32,
    pub last_exit_code: Option<i64>,
    pub last_failure_reason: Option<String>,
    #[serde(default)]
    pub oom_killed: bool,
    #[serde(default)]
    pub stats: RuntimeContainerStats,
    #[serde(default)]
    pub networks: Vec<String>,
    #[serde(default)]
    pub ports: Vec<PortBindingInfo>,
    #[serde(default)]
    pub volumes: Vec<VolumeMountInfo>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub active_release: Option<String>,
    #[serde(default)]
    pub is_primary: bool,
    #[serde(default)]
    pub is_redis: bool,
    #[serde(default = "default_true")]
    pub required: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectRuntimeSnapshot {
    pub project_slug: String,
    pub active_release: Option<String>,
    pub services: Vec<ProjectRuntimeService>,
    pub collected_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizedServiceInspect {
    pub service_name: String,
    pub container_name: String,
    pub container_id: String,
    pub image: String,
    pub image_digest: Option<String>,
    pub state: String,
    pub health_status: Option<String>,
    pub restart_count: u32,
    pub last_exit_code: Option<i64>,
    pub oom_killed: bool,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub command: Vec<String>,
    pub entrypoint: Vec<String>,
    pub working_dir: Option<String>,
    pub networks: Vec<String>,
    pub ports: Vec<PortBindingInfo>,
    pub volumes: Vec<VolumeMountInfo>,
    pub env_redacted: Vec<(String, String)>,
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectLogEntry {
    pub timestamp: Option<String>,
    pub service: String,
    pub stream: String,
    pub level: String,
    pub line: String,
    #[serde(default)]
    pub previous: bool,
    #[serde(default)]
    pub deployment_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashTimelineEvent {
    pub timestamp: String,
    pub service: String,
    pub exit_code: Option<i64>,
    pub oom_killed: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectLogsResponse {
    pub project_slug: String,
    pub entries: Vec<ProjectLogEntry>,
    pub services: Vec<String>,
    pub truncated: bool,
    #[serde(default)]
    pub crash_timeline: Vec<CrashTimelineEvent>,
}

/// Classifies a raw log line into a normalized log level (`error`, `warn`, `debug`, `info`).
pub fn classify_log_level(line: &str) -> &'static str {
    let lower = line.to_ascii_lowercase();
    if lower.contains("fatal")
        || lower.contains("panic")
        || lower.contains("traceback")
        || lower.contains(" error")
        || lower.starts_with("error")
        || lower.contains("[error]")
        || lower.contains("\"level\":\"error\"")
        || lower.contains("level=error")
        || lower.contains("err:")
    {
        "error"
    } else if lower.contains(" warn")
        || lower.starts_with("warn")
        || lower.contains("[warn]")
        || lower.contains("\"level\":\"warn\"")
        || lower.contains("level=warn")
    {
        "warn"
    } else if lower.contains(" debug")
        || lower.starts_with("debug")
        || lower.contains("[debug]")
        || lower.contains(" trace")
        || lower.contains("\"level\":\"debug\"")
    {
        "debug"
    } else {
        "info"
    }
}

/// Returns true if an environment variable key likely holds a sensitive value and must be redacted
/// during sanitized container inspection.
pub fn is_sensitive_env_key(key: &str) -> bool {
    let up = key.trim().to_ascii_uppercase();
    up.contains("SECRET")
        || up.contains("TOKEN")
        || up.contains("PASS")
        || up.contains("KEY")
        || up.contains("AUTH")
        || up.contains("CREDENTIAL")
        || up.contains("DATABASE_URL")
        || up.contains("POSTGRES_URL")
        || up.contains("REDIS_URL")
        || up.contains("DSN")
        || up.contains("COOKIE")
        || up.contains("PRIVATE")
        || up.contains("WEBHOOK")
}

/// Sanitizes an environment variable list (`KEY=VALUE`) for operator inspection.
pub fn sanitize_env_pairs(raw_env: &[String], known_secrets: &[String]) -> Vec<(String, String)> {
    raw_env
        .iter()
        .filter_map(|entry| {
            let (k, v) = entry.split_once('=')?;
            let key = k.trim().to_owned();
            let val = if is_sensitive_env_key(&key)
                || known_secrets
                    .iter()
                    .any(|s| s.len() >= 4 && v.contains(s.as_str()))
            {
                "[REDACTED]".to_owned()
            } else {
                crate::redact::redact_log_line(v, known_secrets)
            };
            Some((key, val))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_log_levels_and_sanitizes_env_pairs() {
        assert_eq!(classify_log_level("ERROR failed to connect"), "error");
        assert_eq!(classify_log_level("2026-12-15 WARN retrying"), "warn");
        assert_eq!(classify_log_level("[debug] cache miss"), "debug");
        assert_eq!(classify_log_level("listening on 0.0.0.0:8051"), "info");

        let env = vec![
            "BIND_ADDR=0.0.0.0:8051".to_owned(),
            "DATABASE_URL=postgres://user:pw@rustops-postgres:5432/app".to_owned(),
            "PRIMARY_BOT_TOKEN=123456:ABCDEF".to_owned(),
            "CUSTOM_VAR=contains-my-super-secret-value".to_owned(),
        ];
        let sanitized = sanitize_env_pairs(&env, &["my-super-secret".to_owned()]);
        assert_eq!(sanitized[0], ("BIND_ADDR".into(), "0.0.0.0:8051".into()));
        assert_eq!(sanitized[1], ("DATABASE_URL".into(), "[REDACTED]".into()));
        assert_eq!(
            sanitized[2],
            ("PRIMARY_BOT_TOKEN".into(), "[REDACTED]".into())
        );
        assert_eq!(sanitized[3], ("CUSTOM_VAR".into(), "[REDACTED]".into()));
    }
}
