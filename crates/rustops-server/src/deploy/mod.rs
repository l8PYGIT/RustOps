pub mod git;
pub mod secret_scan;

pub use git::{GitCloneResult, clone_repository, validate_git_branch, validate_git_url};
pub use secret_scan::{SecretFinding, scan_directory_for_secrets};
