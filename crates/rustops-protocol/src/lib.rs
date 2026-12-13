pub mod discovery;
pub mod domain;
pub mod framing;
pub mod policy;
pub mod rpc;

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_BYTES: usize = 1_048_576;

pub use discovery::{
    Confidence, DiscoveredService, DiscoverySnapshot, ListeningPort, NginxSite, ProjectDirSummary,
};
pub use domain::{JobState, Ownership, ParseDomainEnumError, Runtime, ServiceStatus};
pub use framing::{FramingError, read_frame, write_frame};
pub use policy::{
    AdoptBoundariesConfig, BuildPolicyConfig, DiscoveryPolicyConfig, PolicyConfig,
    PolicyParseError, ProtectedPolicyConfig, RpcPolicyConfig,
};
pub use rpc::{
    AgentOperation, AgentResponse, HostInfoSnapshot, OperationState, OperationStatusView,
    PolicySummaryView, RpcError, RpcErrorCode, RpcRequestEnvelope, RpcResponseEnvelope,
};
