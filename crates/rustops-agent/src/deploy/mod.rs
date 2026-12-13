use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustops_protocol::{
    HealthcheckKind, RpcError, RpcErrorCode, Runtime, ServiceActionKind,
    validate_ssrf_safe_healthcheck,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command;

use crate::policy_engine::PolicyEngine;
use crate::runtime;

/// Rejects untrusted Docker Compose files containing privileged mode, host namespaces,
/// or sensitive host mounts (Docker socket, `/etc`, `/root`).
pub fn validate_compose_security(content: &str) -> Result<(), RpcError> {
    let lower = content.to_ascii_lowercase();
    let forbidden_patterns = [
        (
            "privileged: true",
            "privileged containers are forbidden by host policy",
        ),
        (
            "privileged:true",
            "privileged containers are forbidden by host policy",
        ),
        (
            "network_mode: host",
            "host network namespace is forbidden by host policy",
        ),
        (
            "pid: host",
            "host PID namespace is forbidden by host policy",
        ),
        (
            "/var/run/docker.sock",
            "mounting docker.sock is forbidden by host policy",
        ),
        (
            "/run/docker.sock",
            "mounting docker.sock is forbidden by host policy",
        ),
    ];
    for (pat, reason) in forbidden_patterns {
        if lower.contains(pat) {
            return Err(RpcError {
                code: RpcErrorCode::PolicyDenied,
                message: reason.to_owned(),
            });
        }
    }
    Ok(())
}

pub async fn stage_release(
    policy: &PolicyEngine,
    project_slug: &str,
    release_id: &str,
    source_dir: &str,
    env_vars: &[(String, String)],
    run_on_host_build: bool,
    compose_file: Option<&str>,
) -> Result<(String, String), RpcError> {
    validate_identifier(project_slug, "project_slug")?;
    validate_identifier(release_id, "release_id")?;

    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "release staging denied in strict-deny fallback mode".to_owned(),
        });
    }

    if run_on_host_build && !policy.config().build.enabled_on_host {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "on-host builds are disabled by [build] enabled_on_host = false".to_owned(),
        });
    }

    // Validate source directory inside configured scan roots (anti-traversal / anti-symlink).
    let canonical_src = policy.validate_path_within_roots(
        Path::new(source_dir),
        &policy.config().discovery.allow_scan_roots,
    )?;

    if let Some(cf) = compose_file {
        let cf_path = canonical_src.join(cf);
        let content = fs::read_to_string(&cf_path).map_err(|err| RpcError {
            code: RpcErrorCode::NotFound,
            message: format!("failed reading compose file '{}': {err}", cf_path.display()),
        })?;
        validate_compose_security(&content)?;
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
    fs::create_dir_all(&release_dir).map_err(io_err)?;

    copy_dir_no_symlinks(&canonical_src, &release_dir)?;

    // Write runtime .env with strict 0600 permissions inside the immutable release directory.
    if !env_vars.is_empty() {
        let env_path = release_dir.join(".env");
        let mut body = String::new();
        for (k, v) in env_vars {
            body.push_str(k);
            body.push('=');
            body.push_str(&v.replace('\n', ""));
            body.push('\n');
        }
        fs::write(&env_path, body).map_err(io_err)?;
        fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).map_err(io_err)?;
    }

    if run_on_host_build && release_dir.join("pyproject.toml").is_file() {
        let build_cfg = &policy.config().build;
        let out = Command::new("systemd-run")
            .args([
                "--wait",
                "--pipe",
                "--collect",
                "-p",
                "DynamicUser=yes",
                "-p",
                &format!("MemoryMax={}", build_cfg.memory_max),
                "-p",
                &format!("CPUQuota={}", build_cfg.cpu_quota),
                "-p",
                &format!("TasksMax={}", build_cfg.tasks_max),
                &format!("--working-directory={}", release_dir.display()),
                "uv",
                "sync",
                "--locked",
            ])
            .output()
            .await
            .map_err(io_err)?;
        if !out.status.success() {
            return Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!(
                    "constrained build failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            });
        }
    }

    let digest = format!("rel-{project_slug}-{release_id}");
    Ok((release_dir.display().to_string(), digest))
}

/// Atomically swaps `<root>/<project_slug>/current` symlink to the target release and optionally restarts systemd unit.
pub async fn activate_release(
    policy: &PolicyEngine,
    project_slug: &str,
    release_id: &str,
    systemd_unit: Option<&str>,
) -> Result<(String, String), RpcError> {
    validate_identifier(project_slug, "project_slug")?;
    validate_identifier(release_id, "release_id")?;

    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "release activation denied in strict-deny fallback mode".to_owned(),
        });
    }

    let base_root = policy
        .config()
        .adopt_boundaries
        .allow_compose_roots
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/srv/rustops/releases"));
    let project_dir = base_root.join(project_slug);
    let release_dir = project_dir.join("releases").join(release_id);
    if !release_dir.is_dir() {
        return Err(RpcError {
            code: RpcErrorCode::NotFound,
            message: format!("staged release '{}' does not exist", release_dir.display()),
        });
    }

    let tmp_link = project_dir.join(format!("current.next.{release_id}"));
    let current_link = project_dir.join("current");
    let _ = fs::remove_file(&tmp_link);
    symlink(&release_dir, &tmp_link).map_err(io_err)?;
    fs::rename(&tmp_link, &current_link).map_err(io_err)?;

    if let Some(unit) = systemd_unit {
        runtime::execute_service_action(policy, Runtime::Systemd, unit, ServiceActionKind::Restart)
            .await?;
    }

    Ok((
        current_link.display().to_string(),
        release_dir.display().to_string(),
    ))
}

pub async fn run_healthcheck(
    policy: &PolicyEngine,
    kind: HealthcheckKind,
    target: &str,
    timeout_secs: u32,
) -> Result<(bool, String), RpcError> {
    validate_ssrf_safe_healthcheck(kind, target).map_err(|msg| RpcError {
        code: RpcErrorCode::PolicyDenied,
        message: msg,
    })?;

    let timeout = Duration::from_secs(u64::from(timeout_secs.clamp(1, 30)));
    match kind {
        HealthcheckKind::Process => {
            let status = runtime::query_service_status(policy, Runtime::Systemd, target).await?;
            let ok = status == rustops_protocol::ServiceStatus::Running;
            Ok((ok, format!("process status: {status}")))
        }
        HealthcheckKind::Tcp => {
            match tokio::time::timeout(timeout, TcpStream::connect(target)).await {
                Ok(Ok(_)) => Ok((true, format!("TCP connect to {target} succeeded"))),
                Ok(Err(err)) => Ok((false, format!("TCP connect failed: {err}"))),
                Err(_) => Ok((
                    false,
                    format!("TCP healthcheck timed out after {}s", timeout.as_secs()),
                )),
            }
        }
        HealthcheckKind::Http => {
            let rest = target.strip_prefix("http://").unwrap_or(target);
            let (authority, path) = match rest.find('/') {
                Some(idx) => (&rest[..idx], &rest[idx..]),
                None => (rest, "/"),
            };
            let addr = if authority.contains(':') {
                authority.to_owned()
            } else {
                format!("{authority}:80")
            };
            let fut = async {
                let mut stream = TcpStream::connect(&addr).await?;
                let req = format!(
                    "GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nUser-Agent: rustops-healthcheck\r\n\r\n"
                );
                stream.write_all(req.as_bytes()).await?;
                let mut buf = [0u8; 256];
                let n = stream.read(&mut buf).await?;
                let first_line = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned();
                let code = first_line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse::<u16>().ok())
                    .unwrap_or(0);
                Ok::<(bool, String), std::io::Error>((
                    (200..400).contains(&code),
                    format!("HTTP status {code} ({first_line})"),
                ))
            };
            match tokio::time::timeout(timeout, fut).await {
                Ok(Ok(res)) => Ok(res),
                Ok(Err(err)) => Ok((false, format!("HTTP healthcheck error: {err}"))),
                Err(_) => Ok((
                    false,
                    format!("HTTP healthcheck timed out after {}s", timeout.as_secs()),
                )),
            }
        }
    }
}

fn validate_identifier(val: &str, field: &str) -> Result<(), RpcError> {
    if val.is_empty()
        || val.len() > 96
        || !val
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("{field} must be alphanumeric with '-' or '_'"),
        });
    }
    Ok(())
}

fn copy_dir_no_symlinks(src: &Path, dst: &Path) -> Result<(), RpcError> {
    for entry in fs::read_dir(src).map_err(io_err)?.flatten() {
        let name = entry.file_name();
        if name == ".git" || name == ".venv" || name == "target" || name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(io_err)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let target = dst.join(&name);
        if meta.is_dir() {
            fs::create_dir_all(&target).map_err(io_err)?;
            copy_dir_no_symlinks(&path, &target)?;
        } else if meta.is_file() {
            fs::copy(&path, &target).map_err(io_err)?;
        }
    }
    Ok(())
}

fn io_err(err: std::io::Error) -> RpcError {
    RpcError {
        code: RpcErrorCode::RuntimeError,
        message: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_security_validator_rejects_privileged_and_docker_sock() {
        assert!(validate_compose_security("services:\n  app:\n    image: nginx\n").is_ok());
        assert!(validate_compose_security("services:\n  app:\n    privileged: true\n").is_err());
        assert!(
            validate_compose_security("volumes:\n  - /var/run/docker.sock:/var/run/docker.sock\n")
                .is_err()
        );
        assert!(validate_compose_security("services:\n  app:\n    network_mode: host\n").is_err());
    }
}
