use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployTriggerMode {
    #[default]
    GitPush,
    GithubActions,
    RegistryPush,
    Manual,
    Scheduled,
}

impl DeployTriggerMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitPush => "git_push",
            Self::GithubActions => "github_actions",
            Self::RegistryPush => "registry_push",
            Self::Manual => "manual",
            Self::Scheduled => "scheduled",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "git_push" | "push" => Ok(Self::GitPush),
            "github_actions" | "workflow_run" | "ci" => Ok(Self::GithubActions),
            "registry_push" | "package" | "image_published" => Ok(Self::RegistryPush),
            "manual" => Ok(Self::Manual),
            "scheduled" => Ok(Self::Scheduled),
            other => Err(format!(
                "invalid deploy trigger_mode '{other}'; expected git_push, github_actions, registry_push, manual, or scheduled"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentPhase {
    WaitingForCi,
    BuildingImage,
    WaitingForRegistry,
    PullingImage,
    CreatingContainers,
    WaitingForDependencies,
    RunningMigrations,
    HealthChecking,
    Ready,
    Degraded,
    Failed,
    RollingBack,
    Cancelled,
}

impl DeploymentPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WaitingForCi => "waiting_for_ci",
            Self::BuildingImage => "building_image",
            Self::WaitingForRegistry => "waiting_for_registry",
            Self::PullingImage => "pulling_image",
            Self::CreatingContainers => "creating_containers",
            Self::WaitingForDependencies => "waiting_for_dependencies",
            Self::RunningMigrations => "running_migrations",
            Self::HealthChecking => "health_checking",
            Self::Ready => "ready",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
            Self::RollingBack => "rolling_back",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedImageDigest {
    pub service_name: String,
    pub image_ref: String,
    /// Immutable digest formatted as `sha256:<64hex>` (or `<repo>@sha256:<64hex>`).
    pub digest: String,
}

impl ResolvedImageDigest {
    /// Produces a pinned `repo@sha256:...` reference suitable for Compose rollback overrides.
    pub fn pinned_image_ref(&self) -> String {
        if self.digest.contains("@sha256:") {
            return self.digest.clone();
        }
        let repo = self
            .image_ref
            .split('@')
            .next()
            .unwrap_or(&self.image_ref)
            .split(':')
            .next()
            .unwrap_or(&self.image_ref);
        if self.digest.starts_with("sha256:") {
            format!("{repo}@{}", self.digest)
        } else {
            format!("{repo}@sha256:{}", self.digest)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageChangePreview {
    pub service_name: String,
    pub image_ref: String,
    pub previous_digest: Option<String>,
    pub next_digest: Option<String>,
    pub changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaskedEnvDiffItem {
    pub key: String,
    pub status: String, // "added" | "removed" | "present" | "missing_required"
    pub masked_preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyReadinessItem {
    pub name: String,
    pub kind: String,
    pub required: bool,
    pub ready: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeployDryRunReport {
    pub project_slug: String,
    pub trigger_mode: String,
    pub image_tag_strategy: String,
    pub polling_bot_guard: bool,
    pub zero_downtime_effective: bool,
    pub graceful_shutdown_secs: u32,
    pub image_changes: Vec<ImageChangePreview>,
    pub image_changed_despite_same_git: bool,
    pub masked_env_diff: Vec<MaskedEnvDiffItem>,
    pub dependency_checks: Vec<DependencyReadinessItem>,
    pub estimated_cpu_cores: f64,
    pub estimated_memory_mb: u64,
    pub consistency_warnings: Vec<String>,
    pub ready_to_deploy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentComparison {
    pub from_deployment_id: String,
    pub to_deployment_id: String,
    pub from_release_id: String,
    pub to_release_id: String,
    pub from_commit: Option<String>,
    pub to_commit: Option<String>,
    pub commit_changed: bool,
    pub env_fingerprint_changed: bool,
    pub from_phase: String,
    pub to_phase: String,
    pub digest_changes: Vec<ImageChangePreview>,
    pub duration_delta_ms: Option<i64>,
}

/// Computes image digest changes between previously deployed digests and newly resolved digests.
pub fn diff_image_digests(
    previous: &[ResolvedImageDigest],
    next: &[ResolvedImageDigest],
) -> Vec<ImageChangePreview> {
    let mut out = Vec::new();
    for n in next {
        let prev = previous
            .iter()
            .find(|p| p.service_name == n.service_name)
            .map(|p| p.digest.clone());
        let changed = prev.as_deref() != Some(n.digest.as_str());
        out.push(ImageChangePreview {
            service_name: n.service_name.clone(),
            image_ref: n.image_ref.clone(),
            previous_digest: prev,
            next_digest: Some(n.digest.clone()),
            changed,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_image_ref_formats_immutable_digest_and_detects_changed_digest() {
        let prev = vec![ResolvedImageDigest {
            service_name: "selfl8-server".to_owned(),
            image_ref: "ghcr.io/l8pygit/selfl8py-userbot:latest".to_owned(),
            digest: "sha256:1111111111111111111111111111111111111111111111111111111111111111"
                .to_owned(),
        }];
        let next = vec![ResolvedImageDigest {
            service_name: "selfl8-server".to_owned(),
            image_ref: "ghcr.io/l8pygit/selfl8py-userbot:latest".to_owned(),
            digest: "sha256:2222222222222222222222222222222222222222222222222222222222222222"
                .to_owned(),
        }];
        assert_eq!(
            prev[0].pinned_image_ref(),
            "ghcr.io/l8pygit/selfl8py-userbot@sha256:1111111111111111111111111111111111111111111111111111111111111111"
        );
        let changes = diff_image_digests(&prev, &next);
        assert_eq!(changes.len(), 1);
        assert!(changes[0].changed);
    }
}
