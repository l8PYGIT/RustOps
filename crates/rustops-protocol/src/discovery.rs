use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::domain::{ParseDomainEnumError, Runtime, ServiceStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

impl Confidence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

impl fmt::Display for Confidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Confidence {
    type Err = ParseDomainEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "high" => Ok(Self::High),
            "medium" => Ok(Self::Medium),
            "low" => Ok(Self::Low),
            _ => Err(ParseDomainEnumError {
                kind: "Confidence",
                value: s.to_owned(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredService {
    pub external_id: String,
    pub runtime: Runtime,
    pub name: String,
    pub status: ServiceStatus,
    pub pid: Option<u32>,
    pub working_dir: Option<String>,
    pub ports: Vec<u16>,
    pub project_hint: Option<String>,
    pub compose_file: Option<String>,
    pub image: Option<String>,
    pub evidence: Vec<String>,
    pub metadata: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListeningPort {
    pub protocol: String,
    pub bind_addr: String,
    pub port: u16,
    pub pid: Option<u32>,
    pub process_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NginxSite {
    pub server_names: Vec<String>,
    pub listen_ports: Vec<u16>,
    pub upstreams: Vec<String>,
    pub config_path: String,
    pub ssl: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDirSummary {
    pub path: String,
    pub has_git: bool,
    pub git_branch: Option<String>,
    pub git_commit: Option<String>,
    pub has_pyproject: bool,
    pub has_requirements: bool,
    pub has_venv: bool,
    pub compose_files: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiscoverySnapshot {
    pub systemd: Vec<DiscoveredService>,
    pub docker: Vec<DiscoveredService>,
    pub supervisor: Vec<DiscoveredService>,
    pub ports: Vec<ListeningPort>,
    pub nginx: Vec<NginxSite>,
    pub directories: Vec<ProjectDirSummary>,
    pub warnings: Vec<String>,
}
