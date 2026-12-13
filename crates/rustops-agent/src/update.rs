use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustops_protocol::{RpcError, RpcErrorCode};
use tokio::process::Command;

use crate::policy_engine::PolicyEngine;

/// Hardcoded official repository so a compromised web server can never redirect self-updates
/// to an untrusted URL.
const OFFICIAL_REPO: &str = "l8PYGIT/RustOps";

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Validates a semantic release tag like `v1.4.0` or `v1.4.0-rc1`.
pub fn validate_release_tag(raw: &str) -> Result<String, RpcError> {
    let tag = raw.trim();
    let Some(rest) = tag.strip_prefix('v') else {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("invalid release tag '{tag}': must start with 'v'"),
        });
    };
    if tag.len() > 32
        || rest.is_empty()
        || !rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        || rest.contains("..")
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("invalid release tag '{tag}'"),
        });
    }
    let core = rest.split('-').next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()))
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("invalid semver release tag '{tag}' (expected vMAJOR.MINOR.PATCH)"),
        });
    }
    Ok(tag.to_owned())
}

/// Downloads the official GitHub Release tarball for `target_tag`, strictly verifies `SHA256SUMS.txt`,
/// atomically replaces `/usr/local/bin/{rustops,rustops-agent,rustops-server}` and systemd units,
/// and schedules a detached systemd restart ~1.5s later so the RPC response completes cleanly.
pub async fn perform_self_update(
    policy: &PolicyEngine,
    target_tag: &str,
) -> Result<(String, bool, String), RpcError> {
    let tag = validate_release_tag(target_tag)?;

    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "self-update denied in strict-deny fallback mode".to_owned(),
        });
    }

    if std::env::consts::ARCH != "x86_64" {
        return Err(RpcError {
            code: RpcErrorCode::UnsupportedRuntime,
            message: format!(
                "prebuilt self-update only supports linux-x86_64 (host arch: {})",
                std::env::consts::ARCH
            ),
        });
    }

    let archive = format!("rustops-{tag}-linux-x86_64.tar.gz");
    let base_url = format!("https://github.com/{OFFICIAL_REPO}/releases/download/{tag}");

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_dir =
        std::env::temp_dir().join(format!("rustops-update-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&tmp_dir).map_err(io_err)?;
    fs::set_permissions(&tmp_dir, fs::Permissions::from_mode(0o700)).map_err(io_err)?;
    let _guard = TempDirGuard(tmp_dir.clone());

    let archive_path = tmp_dir.join(&archive);
    let sums_path = tmp_dir.join("SHA256SUMS.txt");

    // 1. Download archive & SHA256SUMS.txt over TLS 1.2+
    for (url, dest) in [
        (format!("{base_url}/{archive}"), &archive_path),
        (format!("{base_url}/SHA256SUMS.txt"), &sums_path),
    ] {
        let out = Command::new("curl")
            .args([
                "-fsSL",
                "--proto",
                "=https",
                "--tlsv1.2",
                "--retry",
                "3",
                "--max-time",
                "120",
                &url,
                "-o",
                &dest.display().to_string(),
            ])
            .output()
            .await
            .map_err(|err| RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("failed executing curl: {err}"),
            })?;
        if !out.status.success() {
            return Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!(
                    "failed downloading {url}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            });
        }
    }

    // 2. Verify SHA256SUMS.txt contains a valid 64-hex entry for our exact archive, then verify digest.
    let sums_text = fs::read_to_string(&sums_path).map_err(io_err)?;
    let valid_entry = sums_text.lines().any(|line| {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            return false;
        };
        let Some(file) = parts.next() else {
            return false;
        };
        hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) && file == archive
    });
    if !valid_entry {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: format!("SHA256SUMS.txt missing valid digest entry for {archive}"),
        });
    }

    let check_out = Command::new("sha256sum")
        .args(["-c", "SHA256SUMS.txt"])
        .current_dir(&tmp_dir)
        .output()
        .await
        .map_err(io_err)?;
    if !check_out.status.success() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: format!(
                "SHA-256 verification failed: {}",
                String::from_utf8_lossy(&check_out.stderr).trim()
            ),
        });
    }

    // 3. Extract release bundle safely.
    let bundle_dir = tmp_dir.join("bundle");
    fs::create_dir_all(&bundle_dir).map_err(io_err)?;
    let tar_out = Command::new("tar")
        .args([
            "--no-same-owner",
            "--no-same-permissions",
            "-xzf",
            &archive_path.display().to_string(),
            "-C",
            &bundle_dir.display().to_string(),
        ])
        .output()
        .await
        .map_err(io_err)?;
    if !tar_out.status.success() {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "failed extracting archive: {}",
                String::from_utf8_lossy(&tar_out.stderr).trim()
            ),
        });
    }

    let bin_dest = PathBuf::from(
        std::env::var("RUSTOPS_BIN_DIR").unwrap_or_else(|_| "/usr/local/bin".to_owned()),
    );
    for bin in ["rustops-agent", "rustops-server", "rustops"] {
        let src = bundle_dir.join(bin);
        if !src.is_file() {
            return Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("release bundle missing binary '{bin}'"),
            });
        }
        let dst = bin_dest.join(bin);
        let inst = Command::new("install")
            .args([
                "-o",
                "root",
                "-g",
                "root",
                "-m",
                "0755",
                &src.display().to_string(),
                &dst.display().to_string(),
            ])
            .output()
            .await
            .map_err(io_err)?;
        if !inst.status.success() {
            return Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!(
                    "failed installing {bin} to {}: {}",
                    dst.display(),
                    String::from_utf8_lossy(&inst.stderr).trim()
                ),
            });
        }
    }

    // 4. Refresh systemd unit files if running on systemd host & reload daemon.
    let systemd_dir = Path::new("/etc/systemd/system");
    let mut restarted = false;
    if systemd_dir.is_dir() {
        for unit in ["rustops-agent.service", "rustops.service"] {
            let src = bundle_dir.join("packaging/systemd").join(unit);
            if src.is_file() {
                let _ = Command::new("install")
                    .args([
                        "-o",
                        "root",
                        "-g",
                        "root",
                        "-m",
                        "0644",
                        &src.display().to_string(),
                        &systemd_dir.join(unit).display().to_string(),
                    ])
                    .status()
                    .await;
            }
        }
        if Path::new("/run/systemd/system").is_dir() {
            let reload_out = Command::new("systemctl")
                .arg("daemon-reload")
                .output()
                .await;
            if let Ok(out) = &reload_out
                && !out.status.success()
            {
                tracing::warn!(
                    stderr = %String::from_utf8_lossy(&out.stderr).trim(),
                    "systemctl daemon-reload returned non-zero during self-update"
                );
            }

            // Schedule restart OUTSIDE rustops-agent's own cgroup via a transient systemd timer
            // so restarting rustops-agent never terminates the restart command before rustops.service restarts.
            let systemctl_bin = if Path::new("/usr/bin/systemctl").is_file() {
                "/usr/bin/systemctl"
            } else {
                "/bin/systemctl"
            };
            let transient_unit = format!("rustops-self-update-{nonce}");
            let scheduled_via_timer = Command::new("systemd-run")
                .args([
                    "--unit",
                    &transient_unit,
                    "--on-active=2s",
                    "--collect",
                    systemctl_bin,
                    "restart",
                    "rustops.service",
                    "rustops-agent.service",
                ])
                .output()
                .await
                .map(|out| {
                    if !out.status.success() {
                        tracing::warn!(
                            stderr = %String::from_utf8_lossy(&out.stderr).trim(),
                            "systemd-run restart scheduling failed; falling back to direct systemctl"
                        );
                    }
                    out.status.success()
                })
                .unwrap_or(false);

            if !scheduled_via_timer {
                // Fallback: restart rustops.service FIRST, then rustops-agent.service LAST.
                tokio::spawn(async {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    let res = Command::new("systemctl")
                        .args([
                            "restart",
                            "--no-block",
                            "rustops.service",
                            "rustops-agent.service",
                        ])
                        .output()
                        .await;
                    if let Ok(out) = res
                        && !out.status.success()
                    {
                        tracing::error!(
                            stderr = %String::from_utf8_lossy(&out.stderr).trim(),
                            "fallback systemctl restart failed during self-update"
                        );
                    }
                });
            }
            restarted = true;
        }
    }

    let message = if restarted {
        format!(
            "Verified & installed RustOps {tag}. Restarting rustops-agent and rustops services."
        )
    } else {
        format!(
            "Verified & installed RustOps {tag} into {}.",
            bin_dest.display()
        )
    };
    Ok((tag, restarted, message))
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
    fn validates_semver_release_tags_and_rejects_injection() {
        assert_eq!(validate_release_tag("v1.4.0").unwrap(), "v1.4.0");
        assert_eq!(validate_release_tag("v2.10.3-rc1").unwrap(), "v2.10.3-rc1");
        assert!(validate_release_tag("1.4.0").is_err());
        assert!(validate_release_tag("v1.4/../../etc").is_err());
        assert!(validate_release_tag("v1.4.0; id").is_err());
        assert!(validate_release_tag("latest").is_err());
    }
}
