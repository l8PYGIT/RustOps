pub mod env_resolver;
pub mod git;
pub mod secret_scan;

pub use env_resolver::{
    AvailableReferenceChip, DetectedTopologyEdge, PeerContext, ResolvedEnvOutput,
    build_available_reference_chips, compute_env_fingerprint, effective_project_alias,
    extract_topology_edges_best_effort, is_reserved_secret_key, load_stack_env_context,
    resolve_project_env_pure, resolve_project_environment_from_db,
};
pub use git::{
    GitCloneError, GitCloneResult, clone_repository, clone_repository_cancellable, remote_head_sha,
    validate_git_branch, validate_git_url,
};
pub use secret_scan::{SecretFinding, scan_directory_for_secrets};
