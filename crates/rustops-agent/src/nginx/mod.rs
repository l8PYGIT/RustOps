use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rustops_protocol::{RpcError, RpcErrorCode};
use tokio::process::Command;
use tokio::sync::Mutex;

use crate::policy_engine::PolicyEngine;

static NGINX_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();

/// Strictly validates RFC 1035/1123 domain names to prevent Nginx directive/path injection.
pub fn validate_domain(domain: &str) -> Result<String, RpcError> {
    let d = domain.trim().to_ascii_lowercase();
    if d.is_empty()
        || d.len() > 253
        || !d.contains('.')
        || d.starts_with('.')
        || d.ends_with('.')
        || d.contains("..")
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("invalid domain '{domain}'"),
        });
    }
    for label in d.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!("invalid domain label '{label}'"),
            });
        }
    }
    Ok(d)
}

/// Strictly validates loopback upstream (`http://127.0.0.1:<port>` or `http://[::1]:<port>`).
pub fn validate_loopback_upstream(upstream: &str) -> Result<String, RpcError> {
    let u = upstream.trim();
    let rest = u.strip_prefix("http://").ok_or_else(|| RpcError {
        code: RpcErrorCode::InvalidRequest,
        message: "upstream must start with http://".to_owned(),
    })?;
    if rest.contains(['/', ';', '{', '}', '\n', '\r', ' ', '\t']) {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "upstream contains forbidden characters".to_owned(),
        });
    }
    let port_str = rest
        .strip_prefix("127.0.0.1:")
        .or_else(|| rest.strip_prefix("[::1]:"))
        .ok_or_else(|| RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "upstream must target loopback (127.0.0.1 or [::1])".to_owned(),
        })?;
    let port: u16 = port_str.parse().map_err(|_| RpcError {
        code: RpcErrorCode::InvalidRequest,
        message: format!("invalid upstream port '{port_str}'"),
    })?;
    if port == 0 {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "upstream port must be non-zero".to_owned(),
        });
    }
    Ok(u.to_owned())
}

pub fn render_scoped_site_config(domain: &str, upstream: &str, ssl_enabled: bool) -> String {
    let ssl_block = if ssl_enabled {
        format!(
            "    # Managed by RustOps (existing Certbot certificates preserved)\n    listen 443 ssl;\n    ssl_certificate /etc/letsencrypt/live/{domain}/fullchain.pem;\n    ssl_certificate_key /etc/letsencrypt/live/{domain}/privkey.pem;\n"
        )
    } else {
        String::new()
    };

    format!(
        "# Managed by RustOps (do not hand-edit)\nserver {{\n    listen 80;\n{ssl_block}    server_name {domain};\n\n    location / {{\n        proxy_pass {upstream};\n        proxy_set_header Host $host;\n        proxy_set_header X-Real-IP $remote_addr;\n        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;\n        proxy_set_header X-Forwarded-Proto $scheme;\n    }}\n}}\n"
    )
}

/// Atomically writes a RustOps-scoped Nginx include, validates via `nginx -t`, reloads on pass,
/// and rolls back immediately if validation fails.
pub async fn apply_nginx_site(
    policy: &PolicyEngine,
    domain: &str,
    upstream: &str,
    ssl_enabled: bool,
) -> Result<(String, bool), RpcError> {
    let clean_domain = validate_domain(domain)?;
    let clean_upstream = validate_loopback_upstream(upstream)?;

    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "Nginx site mutation denied in strict-deny fallback mode".to_owned(),
        });
    }

    let _guard = NGINX_MUTEX.get_or_init(|| Mutex::new(())).lock().await;

    let sites_dir = resolve_nginx_include_dir(policy);
    fs::create_dir_all(&sites_dir).map_err(io_err)?;

    let target_path = sites_dir.join(format!("{clean_domain}.conf"));
    let backup_content = fs::read_to_string(&target_path).ok();
    let rendered = render_scoped_site_config(&clean_domain, &clean_upstream, ssl_enabled);

    let tmp_path = sites_dir.join(format!(".{clean_domain}.conf.tmp"));
    fs::write(&tmp_path, &rendered).map_err(io_err)?;
    fs::rename(&tmp_path, &target_path).map_err(io_err)?;

    // Validate with `nginx -t`; rollback immediately if invalid.
    let test_out = Command::new("nginx").arg("-t").output().await;
    match test_out {
        Ok(out) if out.status.success() => {
            let reload = Command::new("nginx")
                .args(["-s", "reload"])
                .status()
                .await
                .map(|s| s.success())
                .unwrap_or(false);
            Ok((target_path.display().to_string(), reload))
        }
        Ok(out) => {
            rollback_site(&target_path, backup_content.as_deref());
            Err(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!(
                    "nginx -t failed (rolled back): {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            })
        }
        Err(err) => {
            rollback_site(&target_path, backup_content.as_deref());
            Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("failed executing nginx -t (rolled back): {err}"),
            })
        }
    }
}

pub async fn check_ssl_renewal() -> (bool, String) {
    match Command::new("certbot")
        .args(["certificates"])
        .output()
        .await
    {
        Ok(out) if out.status.success() => {
            let summary = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| l.contains("Certificate Name:") || l.contains("Expiry Date:"))
                .take(10)
                .collect::<Vec<_>>()
                .join(" | ");
            (
                true,
                if summary.is_empty() {
                    "certbot available; no certificates reported".to_owned()
                } else {
                    summary
                },
            )
        }
        Ok(out) => (
            true,
            format!(
                "certbot returned non-zero: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ),
        Err(_) => (false, "certbot binary not found on host".to_owned()),
    }
}

fn resolve_nginx_include_dir(policy: &PolicyEngine) -> PathBuf {
    policy
        .config()
        .discovery
        .allow_scan_roots
        .iter()
        .find(|p| p.to_string_lossy().contains("nginx"))
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/etc/nginx/rustops-sites"))
}

fn rollback_site(target: &Path, prev: Option<&str>) {
    if let Some(content) = prev {
        let _ = fs::write(target, content);
    } else {
        let _ = fs::remove_file(target);
    }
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
    fn rejects_nginx_injection_in_domain_and_upstream() {
        assert!(validate_domain("app.example.com").is_ok());
        assert!(validate_domain("app.example.com; return 200;").is_err());
        assert!(validate_domain("../etc/nginx.conf").is_err());
        assert!(validate_loopback_upstream("http://127.0.0.1:8000").is_ok());
        assert!(validate_loopback_upstream("http://[::1]:8000").is_ok());
        assert!(validate_loopback_upstream("http://169.254.169.254:80").is_err());
        assert!(validate_loopback_upstream("http://127.0.0.1:8000; add_header X 1").is_err());
    }
}
