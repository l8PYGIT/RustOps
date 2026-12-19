use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use rustops_protocol::{RegistryAuth, ResolvedImageDigest, RpcError, RpcErrorCode};
use tokio::process::Command;

use crate::deploy::{ScopedDockerConfig, resolve_writable_docker_home, validate_compose_security};
use crate::policy_engine::PolicyEngine;

pub const GENERATED_DIGEST_OVERRIDE_FILE: &str = "docker-compose.rustops-digests.yml";

/// Generates a non-invasive Compose override pinning each service to its exact immutable digest
/// (`image: repo@sha256:...`) so rollback restores the true previous image rather than floating `:latest`.
pub fn generate_digest_pin_override(digests: &[ResolvedImageDigest]) -> String {
    let mut out = String::from("services:\n");
    for d in digests {
        out.push_str(&format!(
            "  {}:\n    image: {}\n    pull_policy: missing\n",
            d.service_name,
            d.pinned_image_ref()
        ));
    }
    out
}

/// Resolves immutable `sha256:...` digests for the given `(service_name, image_ref)` list using
/// remote registry inspection (`docker buildx imagetools inspect` with scoped auth) or local Docker cache.
pub async fn resolve_image_digests(
    project_slug: &str,
    images: &[(String, String)],
    registry_auths: &[RegistryAuth],
) -> Result<Vec<ResolvedImageDigest>, RpcError> {
    let runtime_home = resolve_writable_docker_home();
    let default_docker_config = runtime_home.join(".docker");
    let _ = fs::create_dir_all(&default_docker_config);

    let scoped = if !registry_auths.is_empty() {
        Some(ScopedDockerConfig::write_for_deploy(
            &runtime_home,
            &format!("digest-{project_slug}"),
            registry_auths,
        )?)
    } else {
        None
    };
    let docker_cfg = scoped
        .as_ref()
        .map(ScopedDockerConfig::dir)
        .unwrap_or(default_docker_config.as_path());

    let mut out = Vec::with_capacity(images.len());
    for (svc, image_ref) in images {
        let clean_ref = image_ref.trim();
        if clean_ref.is_empty() {
            continue;
        }
        // Try remote manifest digest first so image-aware smart deploy detects registry updates
        // even when Git commit & env fingerprint haven't changed.
        let remote = Command::new("docker")
            .env("HOME", &runtime_home)
            .env("DOCKER_CONFIG", docker_cfg)
            .args([
                "buildx",
                "imagetools",
                "inspect",
                clean_ref,
                "--format",
                "{{json .Manifest.Digest}}",
            ])
            .output()
            .await
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .trim_matches('"')
                    .to_owned()
            })
            .filter(|d| d.starts_with("sha256:"));

        let digest = if let Some(d) = remote {
            d
        } else {
            // Fallback to local image RepoDigests / ID
            Command::new("docker")
                .env("HOME", &runtime_home)
                .env("DOCKER_CONFIG", docker_cfg)
                .args([
                    "image",
                    "inspect",
                    clean_ref,
                    "--format",
                    "{{if .RepoDigests}}{{index .RepoDigests 0}}{{else}}{{.Id}}{{end}}",
                ])
                .output()
                .await
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| "unresolved".to_owned())
        };

        out.push(ResolvedImageDigest {
            service_name: svc.clone(),
            image_ref: clean_ref.to_owned(),
            digest,
        });
    }
    Ok(out)
}

/// Persists a digest-pinned Compose override inside `<base_root>/<slug>/releases/<release_id>/`
/// so rolling back activates the exact previous immutable image digest.
pub fn pin_release_digests(
    policy: &PolicyEngine,
    project_slug: &str,
    release_id: &str,
    digests: &[ResolvedImageDigest],
) -> Result<String, RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "digest pinning denied in strict-deny fallback mode".to_owned(),
        });
    }
    let base_root = policy
        .config()
        .adopt_boundaries
        .allow_compose_roots
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/srv/rustops/releases"));
    let release_dir = base_root
        .join(project_slug)
        .join("releases")
        .join(release_id);
    fs::create_dir_all(&release_dir).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed preparing release dir for digest pin: {err}"),
    })?;
    let yaml = generate_digest_pin_override(digests);
    validate_compose_security(&yaml)?;
    let path = release_dir.join(GENERATED_DIGEST_OVERRIDE_FILE);
    fs::write(&path, yaml).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed writing digest override: {err}"),
    })?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o640));
    Ok(path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_digest_pin_compose_override() {
        let digests = vec![ResolvedImageDigest {
            service_name: "selfl8-server".to_owned(),
            image_ref: "ghcr.io/l8pygit/selfl8py-userbot:latest".to_owned(),
            digest: "sha256:abcdef0123456789".to_owned(),
        }];
        let yaml = generate_digest_pin_override(&digests);
        assert!(validate_compose_security(&yaml).is_ok());
        assert!(yaml.contains("image: ghcr.io/l8pygit/selfl8py-userbot@sha256:abcdef0123456789"));
        assert!(yaml.contains("pull_policy: missing"));
    }

    #[test]
    fn pin_release_digests_writes_under_releases_subdir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = rustops_protocol::PolicyConfig::strict_deny_default();
        cfg.adopt_boundaries
            .allow_compose_roots
            .push(tmp.path().to_path_buf());
        let policy = PolicyEngine::new(cfg, false);
        let digests = vec![ResolvedImageDigest {
            service_name: "api".to_owned(),
            image_ref: "ghcr.io/org/api:latest".to_owned(),
            digest: "sha256:1234567890abcdef".to_owned(),
        }];
        let written = pin_release_digests(&policy, "demo", "rel-abc123", &digests).unwrap();
        let expected = tmp
            .path()
            .join("demo")
            .join("releases")
            .join("rel-abc123")
            .join(GENERATED_DIGEST_OVERRIDE_FILE);
        assert_eq!(written, expected.display().to_string());
        assert!(expected.is_file());
    }
}
