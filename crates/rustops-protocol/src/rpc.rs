use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::discovery::{DiscoverySnapshot, ProjectDirSummary};
use crate::domain::Runtime;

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
    CheckTargetPolicy { runtime: Runtime, target: String },
    OperationStatus { op_id: String },
    CancelOperation { op_id: String },
    DiscoverAll,
    InspectProjectDir { path: String },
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
