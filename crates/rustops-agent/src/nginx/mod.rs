use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use rustops_protocol::{
    CertbotCertInfo, LegacyNginxFile, LegacyNginxSite, NginxSiteSpec, NginxSslMode, RpcError,
    RpcErrorCode,
};
use tokio::process::Command;
use tokio::sync::Mutex;

use crate::policy_engine::PolicyEngine;

static NGINX_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();

const ACME_WEBROOT: &str = "/srv/rustops/acme-webroot";
const WS_MAP_FILENAME: &str = "00-rustops-ws-map.conf";
const WS_MAP_CONTENT: &str = "# Managed by RustOps (collision-free WebSocket upgrade map)\nmap $http_upgrade $rustops_conn_upgrade {\n    default upgrade;\n    '' close;\n}\n";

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

/// Validates an absolute TLS certificate or key path for safe Nginx config emission.
/// Intentionally does not stat paths under `/root` because `rustops-agent` runs with `ProtectHome=yes`,
/// while `nginx -t` validates real file readability and triggers rollback if missing/invalid.
pub fn validate_tls_path(path: &str, label: &str) -> Result<String, RpcError> {
    let p = path.trim();
    if p.len() < 3
        || p.len() > 512
        || !p.starts_with('/')
        || p.contains("..")
        || p.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, ';' | '{' | '}' | '"' | '\'' | '$' | '\\' | '`')
        })
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("invalid {label} path '{path}'"),
        });
    }
    Ok(p.to_owned())
}

pub fn validate_body_size(raw: &str) -> Result<String, RpcError> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 8 {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("invalid client_max_body_size '{raw}'"),
        });
    }
    let digits = match s.chars().last() {
        Some('k' | 'K' | 'm' | 'M' | 'g' | 'G') => &s[..s.len() - 1],
        _ => s,
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!(
                "invalid client_max_body_size '{raw}' (expected e.g. 20m, 100m, 512k)"
            ),
        });
    }
    Ok(s.to_ascii_lowercase())
}

pub fn validate_email(raw: &str) -> Result<String, RpcError> {
    let e = raw.trim();
    if e.len() < 5
        || e.len() > 254
        || !e.contains('@')
        || e.starts_with('-')
        || e.chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | '"' | '\'' | '\\'))
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("invalid certbot email '{raw}'"),
        });
    }
    Ok(e.to_owned())
}

pub fn validate_spec(spec: &NginxSiteSpec) -> Result<NginxSiteSpec, RpcError> {
    let domain = validate_domain(&spec.domain)?;
    let upstream = validate_loopback_upstream(&spec.upstream)?;
    let (ssl_cert_path, ssl_key_path) = match spec.ssl_mode {
        NginxSslMode::Http => (None, None),
        NginxSslMode::Certbot => (
            Some(format!("/etc/letsencrypt/live/{domain}/fullchain.pem")),
            Some(format!("/etc/letsencrypt/live/{domain}/privkey.pem")),
        ),
        NginxSslMode::Custom => {
            let cert = spec
                .ssl_cert_path
                .as_deref()
                .map(|p| validate_tls_path(p, "ssl_cert_path"))
                .transpose()?
                .ok_or_else(|| RpcError {
                    code: RpcErrorCode::InvalidRequest,
                    message: "ssl_cert_path is required when ssl_mode is custom".to_owned(),
                })?;
            let key = spec
                .ssl_key_path
                .as_deref()
                .map(|p| validate_tls_path(p, "ssl_key_path"))
                .transpose()?
                .ok_or_else(|| RpcError {
                    code: RpcErrorCode::InvalidRequest,
                    message: "ssl_key_path is required when ssl_mode is custom".to_owned(),
                })?;
            (Some(cert), Some(key))
        }
    };
    let client_max_body_size = spec
        .client_max_body_size
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_body_size)
        .transpose()?;
    let proxy_read_timeout_secs = spec.proxy_read_timeout_secs.clamp(5, 3600);

    Ok(NginxSiteSpec {
        domain,
        upstream,
        ssl_mode: spec.ssl_mode,
        ssl_cert_path,
        ssl_key_path,
        force_https: spec.force_https,
        websocket: spec.websocket,
        proxy_buffering: spec.proxy_buffering,
        client_max_body_size,
        proxy_read_timeout_secs,
    })
}

fn host_has_ipv6() -> bool {
    Path::new("/proc/net/if_inet6").exists()
}

fn render_proxy_location(spec: &NginxSiteSpec) -> String {
    let mut lines = vec![
        format!("        proxy_pass {};", spec.upstream),
        "        proxy_http_version 1.1;".to_owned(),
        "        proxy_set_header Host $host;".to_owned(),
        "        proxy_set_header X-Real-IP $remote_addr;".to_owned(),
        "        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;".to_owned(),
        "        proxy_set_header X-Forwarded-Proto $scheme;".to_owned(),
    ];
    if spec.websocket {
        lines.push("        proxy_set_header Upgrade $http_upgrade;".to_owned());
        lines.push("        proxy_set_header Connection $rustops_conn_upgrade;".to_owned());
    }
    lines.push(format!(
        "        proxy_read_timeout {}s;",
        spec.proxy_read_timeout_secs
    ));
    if !spec.proxy_buffering {
        lines.push("        proxy_buffering off;".to_owned());
    }
    format!("    location / {{\n{}\n    }}", lines.join("\n"))
}

pub fn render_site_config_with_ipv6(spec: &NginxSiteSpec, ipv6: bool) -> String {
    let domain = &spec.domain;
    let body_size_line = spec
        .client_max_body_size
        .as_deref()
        .map(|s| format!("    client_max_body_size {s};\n"))
        .unwrap_or_default();
    let listen_80_v6 = if ipv6 { "    listen [::]:80;\n" } else { "" };
    let listen_443_v6 = if ipv6 {
        "    listen [::]:443 ssl http2;\n"
    } else {
        ""
    };
    let acme_block = format!(
        "    location ^~ /.well-known/acme-challenge/ {{\n        root {ACME_WEBROOT};\n        default_type \"text/plain\";\n    }}"
    );
    let proxy_block = render_proxy_location(spec);

    match spec.ssl_mode {
        NginxSslMode::Http => format!(
            "# Managed by RustOps (do not hand-edit)\nserver {{\n    listen 80;\n{listen_80_v6}    server_name {domain};\n{body_size_line}\n{acme_block}\n\n{proxy_block}\n}}\n"
        ),
        NginxSslMode::Certbot | NginxSslMode::Custom => {
            let cert = spec
                .ssl_cert_path
                .as_deref()
                .unwrap_or("/etc/letsencrypt/live/invalid/fullchain.pem");
            let key = spec
                .ssl_key_path
                .as_deref()
                .unwrap_or("/etc/letsencrypt/live/invalid/privkey.pem");
            let http_location = if spec.force_https {
                "    location / {\n        return 301 https://$host$request_uri;\n    }".to_owned()
            } else {
                proxy_block.clone()
            };
            format!(
                "# Managed by RustOps (do not hand-edit)\nserver {{\n    listen 80;\n{listen_80_v6}    server_name {domain};\n\n{acme_block}\n\n{http_location}\n}}\n\nserver {{\n    listen 443 ssl http2;\n{listen_443_v6}    server_name {domain};\n{body_size_line}    ssl_certificate {cert};\n    ssl_certificate_key {key};\n    ssl_protocols TLSv1.2 TLSv1.3;\n    ssl_prefer_server_ciphers on;\n    ssl_ciphers HIGH:!aNULL:!MD5;\n\n{proxy_block}\n}}\n"
            )
        }
    }
}

pub fn render_site_config(spec: &NginxSiteSpec) -> String {
    render_site_config_with_ipv6(spec, host_has_ipv6())
}

/// Backward-compatible renderer used by legacy callers.
pub fn render_scoped_site_config(domain: &str, upstream: &str, ssl_enabled: bool) -> String {
    let spec = NginxSiteSpec {
        domain: domain.to_owned(),
        upstream: upstream.to_owned(),
        ssl_mode: if ssl_enabled {
            NginxSslMode::Certbot
        } else {
            NginxSslMode::Http
        },
        ssl_cert_path: ssl_enabled.then(|| format!("/etc/letsencrypt/live/{domain}/fullchain.pem")),
        ssl_key_path: ssl_enabled.then(|| format!("/etc/letsencrypt/live/{domain}/privkey.pem")),
        force_https: true,
        websocket: true,
        proxy_buffering: false,
        client_max_body_size: Some("20m".to_owned()),
        proxy_read_timeout_secs: 120,
    };
    render_site_config(&spec)
}

fn resolve_nginx_root() -> PathBuf {
    std::env::var("RUSTOPS_NGINX_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/etc/nginx"))
}

fn resolve_conf_d_dir(policy: &PolicyEngine) -> PathBuf {
    if let Ok(root) = std::env::var("RUSTOPS_NGINX_ROOT") {
        return PathBuf::from(root).join("conf.d");
    }
    let standard = PathBuf::from("/etc/nginx/conf.d");
    if standard.is_dir() || Path::new("/etc/nginx").is_dir() {
        return standard;
    }
    policy
        .config()
        .discovery
        .allow_scan_roots
        .iter()
        .find(|p| p.to_string_lossy().contains("nginx"))
        .cloned()
        .unwrap_or(standard)
}

fn managed_site_filename(domain: &str) -> String {
    format!("rustops-{domain}.conf")
}

fn ensure_ws_map_file(conf_d: &Path) -> Result<bool, RpcError> {
    let map_path = conf_d.join(WS_MAP_FILENAME);
    if map_path.is_file() {
        return Ok(false);
    }
    let tmp = conf_d.join(format!(".{WS_MAP_FILENAME}.tmp"));
    fs::write(&tmp, WS_MAP_CONTENT).map_err(io_err)?;
    fs::rename(&tmp, &map_path).map_err(io_err)?;
    Ok(true)
}

fn ensure_acme_webroot() -> Result<(), RpcError> {
    let webroot = Path::new(ACME_WEBROOT);
    if let Some(parent) = webroot.parent()
        && parent.exists()
    {
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o755));
    }
    let challenge_dir = webroot.join(".well-known").join("acme-challenge");
    fs::create_dir_all(&challenge_dir).map_err(io_err)?;
    let _ = fs::set_permissions(webroot, fs::Permissions::from_mode(0o755));
    let _ = fs::set_permissions(
        webroot.join(".well-known"),
        fs::Permissions::from_mode(0o755),
    );
    let _ = fs::set_permissions(&challenge_dir, fs::Permissions::from_mode(0o755));
    Ok(())
}

fn resolve_nginx_binary() -> &'static str {
    for candidate in ["/usr/sbin/nginx", "/sbin/nginx", "/usr/bin/nginx"] {
        if Path::new(candidate).is_file() {
            return candidate;
        }
    }
    "nginx"
}

async fn validate_and_reload_nginx() -> Result<bool, RpcError> {
    let nginx_bin = resolve_nginx_binary();
    // On systemd hosts running as root under ProtectSystem=strict, execute `nginx -t`
    // in PID 1's host mount namespace via `systemd-run --pipe --wait --quiet --collect`
    // so nginx can validate `/run/nginx.pid`, custom log paths, and certs under `/root`
    // without weakening rustops-agent's sandboxing or bind-mounting a volatile PID file.
    let use_systemd_run = Path::new("/run/systemd/system").is_dir()
        && unsafe { libc::geteuid() } == 0
        && (Path::new("/usr/bin/systemd-run").is_file() || Path::new("/bin/systemd-run").is_file());

    let test_out = if use_systemd_run {
        Command::new("systemd-run")
            .args(["--pipe", "--wait", "--quiet", "--collect", nginx_bin, "-t"])
            .output()
            .await
    } else {
        Command::new(nginx_bin).arg("-t").output().await
    }
    .map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed executing nginx -t (rolled back): {err}"),
    })?;

    if !test_out.status.success() {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!(
                "nginx -t failed (rolled back): {}",
                String::from_utf8_lossy(&test_out.stderr).trim()
            ),
        });
    }

    let reloaded = if use_systemd_run {
        match Command::new("systemctl")
            .args(["reload", "nginx"])
            .status()
            .await
        {
            Ok(s) if s.success() => true,
            _ => Command::new("systemd-run")
                .args([
                    "--pipe",
                    "--wait",
                    "--quiet",
                    "--collect",
                    nginx_bin,
                    "-s",
                    "reload",
                ])
                .status()
                .await
                .map(|s| s.success())
                .unwrap_or(false),
        }
    } else {
        Command::new(nginx_bin)
            .args(["-s", "reload"])
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false)
    };
    Ok(reloaded)
}

/// Atomically writes a RustOps-scoped Nginx config in `/etc/nginx/conf.d/rustops-<domain>.conf`,
/// validates via `nginx -t`, reloads on pass, and rolls back immediately if validation fails.
pub async fn apply_nginx_site(
    policy: &PolicyEngine,
    domain: &str,
    upstream: &str,
    ssl_enabled: bool,
    spec_opt: Option<NginxSiteSpec>,
) -> Result<(String, bool), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "Nginx site mutation denied in strict-deny fallback mode".to_owned(),
        });
    }

    let raw_spec = spec_opt.unwrap_or_else(|| NginxSiteSpec {
        domain: domain.to_owned(),
        upstream: upstream.to_owned(),
        ssl_mode: if ssl_enabled {
            NginxSslMode::Certbot
        } else {
            NginxSslMode::Http
        },
        ssl_cert_path: None,
        ssl_key_path: None,
        force_https: true,
        websocket: true,
        proxy_buffering: false,
        client_max_body_size: Some("20m".to_owned()),
        proxy_read_timeout_secs: 120,
    });
    let spec = validate_spec(&raw_spec)?;

    let _guard = NGINX_MUTEX.get_or_init(|| Mutex::new(())).lock().await;

    let conf_d = resolve_conf_d_dir(policy);
    fs::create_dir_all(&conf_d).map_err(io_err)?;
    let _ = ensure_acme_webroot();
    let created_map = if spec.websocket {
        ensure_ws_map_file(&conf_d)?
    } else {
        false
    };

    let target_path = conf_d.join(managed_site_filename(&spec.domain));
    let backup_content = fs::read_to_string(&target_path).ok();
    let rendered = render_site_config(&spec);

    let tmp_path = conf_d.join(format!(".rustops-{}.conf.tmp", spec.domain));
    fs::write(&tmp_path, &rendered).map_err(io_err)?;
    fs::rename(&tmp_path, &target_path).map_err(io_err)?;

    match validate_and_reload_nginx().await {
        Ok(reloaded) => Ok((target_path.display().to_string(), reloaded)),
        Err(err) => {
            rollback_site(&target_path, backup_content.as_deref());
            if created_map {
                let _ = fs::remove_file(conf_d.join(WS_MAP_FILENAME));
            }
            Err(err)
        }
    }
}

/// Safely deletes a RustOps-managed Nginx site config, tests via `nginx -t`, and reloads.
pub async fn delete_nginx_site(
    policy: &PolicyEngine,
    domain: &str,
    config_path_hint: Option<&str>,
) -> Result<(String, bool), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "Nginx site deletion denied in strict-deny fallback mode".to_owned(),
        });
    }
    let clean_domain = validate_domain(domain)?;
    let _guard = NGINX_MUTEX.get_or_init(|| Mutex::new(())).lock().await;

    let conf_d = resolve_conf_d_dir(policy);
    let mut candidates = vec![
        conf_d.join(managed_site_filename(&clean_domain)),
        resolve_nginx_root()
            .join("rustops-sites")
            .join(format!("{clean_domain}.conf")),
    ];
    if let Some(hint) = config_path_hint {
        let hp = PathBuf::from(hint);
        if let Some(fname) = hp.file_name().and_then(|n| n.to_str())
            && (fname == managed_site_filename(&clean_domain)
                || fname == format!("{clean_domain}.conf"))
            && hp.starts_with(resolve_nginx_root())
            && !candidates.contains(&hp)
        {
            candidates.push(hp);
        }
    }

    let Some(target) = candidates.into_iter().find(|p| p.is_file()) else {
        return Ok((
            conf_d
                .join(managed_site_filename(&clean_domain))
                .display()
                .to_string(),
            false,
        ));
    };

    let backup = fs::read_to_string(&target).map_err(io_err)?;
    fs::remove_file(&target).map_err(io_err)?;

    match validate_and_reload_nginx().await {
        Ok(reloaded) => Ok((target.display().to_string(), reloaded)),
        Err(err) => {
            let _ = fs::write(&target, backup);
            Err(err)
        }
    }
}

/// Issues or renews a Let's Encrypt certificate via `certbot certonly --webroot`.
/// Ensures an HTTP-01 ACME location is active first if no config exists for `domain`.
pub async fn issue_certbot_cert(
    policy: &PolicyEngine,
    domain: &str,
    email: Option<&str>,
) -> Result<(String, String, String), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "Certbot issuance denied in strict-deny fallback mode".to_owned(),
        });
    }
    let clean_domain = validate_domain(domain)?;
    let clean_email = email
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_email)
        .transpose()?;

    let _guard = NGINX_MUTEX.get_or_init(|| Mutex::new(())).lock().await;

    ensure_acme_webroot()?;
    let conf_d = resolve_conf_d_dir(policy);
    fs::create_dir_all(&conf_d).map_err(io_err)?;
    let target_path = conf_d.join(managed_site_filename(&clean_domain));
    let mut created_temp_acme = false;

    if !target_path.is_file() {
        let listen_v6 = if host_has_ipv6() {
            "    listen [::]:80;\n"
        } else {
            ""
        };
        let temp_conf = format!(
            "# Managed by RustOps (temporary ACME challenge)\nserver {{\n    listen 80;\n{listen_v6}    server_name {clean_domain};\n    location ^~ /.well-known/acme-challenge/ {{\n        root {ACME_WEBROOT};\n        default_type \"text/plain\";\n    }}\n    location / {{ return 404; }}\n}}\n"
        );
        fs::write(&target_path, temp_conf).map_err(io_err)?;
        created_temp_acme = true;
        if let Err(err) = validate_and_reload_nginx().await {
            let _ = fs::remove_file(&target_path);
            return Err(err);
        }
    }

    let mut args = vec![
        "certonly".to_owned(),
        "--webroot".to_owned(),
        "-w".to_owned(),
        ACME_WEBROOT.to_owned(),
        "-d".to_owned(),
        clean_domain.clone(),
        "--non-interactive".to_owned(),
        "--agree-tos".to_owned(),
        "--keep-until-expiring".to_owned(),
    ];
    if let Some(em) = clean_email {
        args.push("--email".to_owned());
        args.push(em);
    } else {
        args.push("--register-unsafely-without-email".to_owned());
    }

    let out = Command::new("certbot")
        .args(&args)
        .output()
        .await
        .map_err(|err| {
            if created_temp_acme {
                let _ = fs::remove_file(&target_path);
            }
            RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("failed executing certbot: {err}"),
            }
        })?;

    if !out.status.success() {
        if created_temp_acme {
            let _ = fs::remove_file(&target_path);
            let _ = validate_and_reload_nginx().await;
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let detail = if stderr.is_empty() { stdout } else { stderr };
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("certbot failed for {clean_domain}: {detail}"),
        });
    }

    let cert_path = format!("/etc/letsencrypt/live/{clean_domain}/fullchain.pem");
    let key_path = format!("/etc/letsencrypt/live/{clean_domain}/privkey.pem");
    let detail = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Ok((cert_path, key_path, detail))
}

pub async fn check_ssl_renewal() -> (bool, String) {
    match Command::new("certbot")
        .args(["certificates"])
        .output()
        .await
    {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let certs = parse_certbot_certificates(&stdout);
            if certs.is_empty() {
                (
                    true,
                    "certbot available; no certificates reported".to_owned(),
                )
            } else {
                let expired = certs.iter().filter(|c| c.expired).count();
                let valid = certs.len() - expired;
                let summary = format!(
                    "{} certificate(s): {} valid, {} expired",
                    certs.len(),
                    valid,
                    expired
                );
                (true, summary)
            }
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

pub async fn list_certbot_certs() -> Vec<CertbotCertInfo> {
    match Command::new("certbot")
        .args(["certificates"])
        .output()
        .await
    {
        Ok(out) if out.status.success() => {
            parse_certbot_certificates(&String::from_utf8_lossy(&out.stdout))
        }
        _ => Vec::new(),
    }
}

pub fn parse_certbot_certificates(stdout: &str) -> Vec<CertbotCertInfo> {
    let mut certs = Vec::new();
    let mut current: Option<CertbotCertInfo> = None;

    for raw in stdout.lines() {
        let line = raw.trim();
        if let Some(name) = line.strip_prefix("Certificate Name:") {
            if let Some(c) = current.take() {
                certs.push(c);
            }
            current = Some(CertbotCertInfo {
                name: name.trim().to_owned(),
                domains: Vec::new(),
                expiry: None,
                expired: false,
                cert_path: None,
                key_path: None,
            });
        } else if let Some(c) = current.as_mut() {
            if let Some(domains) = line.strip_prefix("Domains:") {
                c.domains = domains.split_whitespace().map(str::to_owned).collect();
            } else if let Some(expiry) = line.strip_prefix("Expiry Date:") {
                let val = expiry.trim();
                c.expired = val.contains("EXPIRED") || val.contains("INVALID");
                c.expiry = Some(val.to_owned());
            } else if let Some(cp) = line.strip_prefix("Certificate Path:") {
                c.cert_path = Some(cp.trim().to_owned());
            } else if let Some(kp) = line.strip_prefix("Private Key Path:") {
                c.key_path = Some(kp.trim().to_owned());
            }
        }
    }
    if let Some(c) = current.take() {
        certs.push(c);
    }
    certs
}

/// Scans `/etc/nginx/sites-enabled` and `/etc/nginx/conf.d` (safely resolving symlinks that stay
/// inside `/etc/nginx`), parses `map $host` blocks and `server {}` blocks, and cross-references
/// Certbot certificate expiry status.
pub async fn scan_legacy_nginx(
    policy: &PolicyEngine,
) -> (bool, String, Vec<LegacyNginxFile>, Vec<CertbotCertInfo>) {
    let nginx_available = Command::new("nginx")
        .arg("-v")
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false);
    let certbot_certs = list_certbot_certs().await;
    let nginx_root = resolve_nginx_root();
    let conf_d = resolve_conf_d_dir(policy);
    let files = scan_legacy_nginx_in_root(&nginx_root, &certbot_certs);
    (
        nginx_available,
        conf_d.display().to_string(),
        files,
        certbot_certs,
    )
}

pub fn scan_legacy_nginx_in_root(
    nginx_root: &Path,
    certbot_certs: &[CertbotCertInfo],
) -> Vec<LegacyNginxFile> {
    let mut results = Vec::new();
    let Ok(canonical_root) = fs::canonicalize(nginx_root) else {
        return results;
    };

    for subdir in ["sites-enabled", "conf.d"] {
        let dir = nginx_root.join(subdir);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();

        for path in paths {
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let is_symlink = meta.file_type().is_symlink();
            let Ok(canonical) = fs::canonicalize(&path) else {
                continue;
            };
            // Only follow symlinks whose canonical target stays strictly inside `/etc/nginx`.
            if !canonical.starts_with(&canonical_root) || !canonical.is_file() {
                continue;
            }
            if fs::metadata(&canonical)
                .map(|m| m.len() > 512 * 1024)
                .unwrap_or(true)
            {
                continue;
            }
            let Ok(content) = fs::read_to_string(&canonical) else {
                continue;
            };
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if file_name == WS_MAP_FILENAME {
                continue;
            }
            let parsed = parse_legacy_nginx_file(
                &path.display().to_string(),
                &canonical.display().to_string(),
                is_symlink,
                &content,
                certbot_certs,
            );
            results.push(parsed);
        }
    }

    results
}

#[derive(Debug, Default)]
struct ParsedHostMap {
    default_val: Option<String>,
    entries: HashMap<String, String>,
}

#[derive(Debug, Default)]
struct RawServerBlock {
    server_names: Vec<String>,
    listen_ports: Vec<u16>,
    ssl_cert_path: Option<String>,
    ssl_key_path: Option<String>,
    proxy_pass: Option<String>,
    client_max_body_size: Option<String>,
    proxy_buffering: Option<bool>,
    proxy_read_timeout_secs: Option<u32>,
    websocket: bool,
    is_redirect_only: bool,
    has_stub_status: bool,
    has_unsupported: bool,
}

pub fn parse_legacy_nginx_file(
    display_path: &str,
    canonical_path: &str,
    is_symlink: bool,
    content: &str,
    certbot_certs: &[CertbotCertInfo],
) -> LegacyNginxFile {
    let fname = Path::new(display_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let is_rustops_managed =
        fname.starts_with("rustops-") || content.trim_start().starts_with("# Managed by RustOps");

    let mut host_maps: HashMap<String, ParsedHostMap> = HashMap::new();
    let mut blocks: Vec<RawServerBlock> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut has_stream_or_unsupported = false;

    let mut depth: i32 = 0;
    let mut in_map_var: Option<String> = None;
    let mut map_depth: i32 = 0;
    let mut in_server = false;
    let mut server_depth: i32 = 0;
    let mut current = RawServerBlock::default();

    for raw_line in content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        if !in_server && in_map_var.is_none() {
            if line.starts_with("stream") && line.contains('{') {
                has_stream_or_unsupported = true;
                warnings.push("contains stream {} block (keep external)".to_owned());
            } else if let Some(var_name) = parse_map_host_header(line) {
                in_map_var = Some(var_name);
                map_depth = depth + 1;
            } else if line.starts_with("server") && line.contains('{') {
                in_server = true;
                server_depth = depth + 1;
                current = RawServerBlock::default();
            }
        }

        let opens = line.chars().filter(|&c| c == '{').count() as i32;
        let closes = line.chars().filter(|&c| c == '}').count() as i32;
        depth += opens - closes;

        if let Some(var_name) = in_map_var.clone() {
            for stmt in line.split(';') {
                let s = stmt.trim().trim_start_matches('{').trim();
                if s.is_empty() || s.starts_with("map ") || s == "}" {
                    continue;
                }
                let mut parts = s.split_whitespace();
                if let (Some(k), Some(v)) = (parts.next(), parts.next()) {
                    let entry = host_maps.entry(var_name.clone()).or_default();
                    if k == "default" {
                        entry.default_val = Some(v.to_owned());
                    } else {
                        entry.entries.insert(k.to_ascii_lowercase(), v.to_owned());
                    }
                }
            }
            if depth < map_depth {
                in_map_var = None;
            }
            continue;
        }

        if in_server {
            for stmt in line.split(';') {
                let s = stmt.trim().trim_start_matches('{').trim();
                if s.is_empty() {
                    continue;
                }
                if let Some(rest) = s.strip_prefix("server_name ") {
                    for name in rest.split_whitespace() {
                        let clean = name.trim().to_ascii_lowercase();
                        if !clean.is_empty() && !current.server_names.contains(&clean) {
                            current.server_names.push(clean);
                        }
                    }
                } else if let Some(rest) = s.strip_prefix("listen ") {
                    if let Some(port) = extract_listen_port(rest)
                        && !current.listen_ports.contains(&port)
                    {
                        current.listen_ports.push(port);
                    }
                } else if let Some(rest) = s.strip_prefix("ssl_certificate ") {
                    current.ssl_cert_path = Some(rest.trim().to_owned());
                } else if let Some(rest) = s.strip_prefix("ssl_certificate_key ") {
                    current.ssl_key_path = Some(rest.trim().to_owned());
                } else if let Some(rest) = s.strip_prefix("proxy_pass ") {
                    current.proxy_pass = Some(rest.trim().to_owned());
                } else if let Some(rest) = s.strip_prefix("client_max_body_size ") {
                    current.client_max_body_size = Some(rest.trim().to_owned());
                } else if let Some(rest) = s.strip_prefix("proxy_buffering ") {
                    current.proxy_buffering = Some(rest.trim().eq_ignore_ascii_case("on"));
                } else if let Some(rest) = s.strip_prefix("proxy_read_timeout ") {
                    if let Some(secs) = parse_nginx_timeout_secs(rest.trim()) {
                        current.proxy_read_timeout_secs = Some(secs);
                    }
                } else if s.starts_with("proxy_set_header Upgrade") {
                    current.websocket = true;
                } else if s.starts_with("return 301 https://")
                    || s.starts_with("return 308 https://")
                {
                    current.is_redirect_only = true;
                } else if s == "stub_status" || s.starts_with("stub_status ") {
                    current.has_stub_status = true;
                } else if s.starts_with("grpc_pass ")
                    || s.starts_with("fastcgi_pass ")
                    || s.starts_with("uwsgi_pass ")
                {
                    current.has_unsupported = true;
                    has_stream_or_unsupported = true;
                }
            }

            if depth < server_depth {
                blocks.push(current);
                current = RawServerBlock::default();
                in_server = false;
            }
        }
    }

    // Index certbot expiry info by domain & cert path for instant expiry warnings.
    let mut expired_by_domain: HashMap<String, bool> = HashMap::new();
    let mut expired_by_cert_path: HashMap<String, bool> = HashMap::new();
    for cert in certbot_certs {
        for d in &cert.domains {
            expired_by_domain.insert(d.to_ascii_lowercase(), cert.expired);
        }
        if let Some(cp) = &cert.cert_path {
            expired_by_cert_path.insert(cp.clone(), cert.expired);
        }
    }

    let mut merged: BTreeMap<String, LegacyNginxSite> = BTreeMap::new();

    for block in blocks {
        if block.has_stub_status {
            warnings.push("contains nginx stub_status monitoring block".to_owned());
            continue;
        }
        let valid_names: Vec<String> = block
            .server_names
            .iter()
            .filter(|n| validate_domain(n).is_ok())
            .cloned()
            .collect();
        if valid_names.is_empty() {
            continue;
        }

        // Pure HTTP->HTTPS redirect blocks only contribute listen_ports if the domain has a proxy block.
        let is_pure_redirect = block.is_redirect_only && block.proxy_pass.is_none();

        for domain in valid_names {
            let resolved_upstream = block
                .proxy_pass
                .as_deref()
                .map(|raw| resolve_mapped_upstream(raw, &domain, &host_maps));

            let entry = merged
                .entry(domain.clone())
                .or_insert_with(|| LegacyNginxSite {
                    domain: domain.clone(),
                    upstream: None,
                    listen_ports: Vec::new(),
                    ssl_mode: NginxSslMode::Http,
                    ssl_cert_path: None,
                    ssl_key_path: None,
                    client_max_body_size: None,
                    proxy_buffering: false,
                    websocket: false,
                    proxy_read_timeout_secs: 120,
                    cert_expired: None,
                    notes: Vec::new(),
                });

            for p in &block.listen_ports {
                if !entry.listen_ports.contains(p) {
                    entry.listen_ports.push(*p);
                }
            }

            if is_pure_redirect {
                continue;
            }

            if let Some(up) = resolved_upstream {
                entry.upstream = Some(up);
            }
            if let Some(cert) = &block.ssl_cert_path {
                entry.ssl_cert_path = Some(cert.clone());
                entry.ssl_key_path = block.ssl_key_path.clone();
                if cert.starts_with("/etc/letsencrypt/live/") {
                    entry.ssl_mode = NginxSslMode::Certbot;
                } else {
                    entry.ssl_mode = NginxSslMode::Custom;
                }
                if let Some(&exp) = expired_by_cert_path
                    .get(cert)
                    .or_else(|| expired_by_domain.get(&domain))
                {
                    entry.cert_expired = Some(exp);
                    if exp {
                        entry.notes.push(
                            "Let's Encrypt cert is EXPIRED (renew or switch to wildcard cert)"
                                .to_owned(),
                        );
                    }
                }
                if cert.starts_with("/root/") {
                    entry.notes.push(
                        "Cert path is under /root (preserved via nginx -t; consider moving to /etc/ssl or Certbot)".to_owned(),
                    );
                }
            }
            if let Some(sz) = &block.client_max_body_size {
                entry.client_max_body_size = Some(sz.clone());
            }
            if let Some(buf) = block.proxy_buffering {
                entry.proxy_buffering = buf;
            }
            if let Some(to) = block.proxy_read_timeout_secs {
                entry.proxy_read_timeout_secs = to;
            }
            if block.websocket {
                entry.websocket = true;
            }
            if block.has_unsupported {
                entry
                    .notes
                    .push("Uses grpc_pass/fastcgi_pass (review before migrating)".to_owned());
            }
        }
    }

    // Filter out domains that only appeared in a port-80 redirect list with no backend server block.
    let mut orphan_redirects = Vec::new();
    let sites: Vec<LegacyNginxSite> = merged
        .into_values()
        .filter(|s| {
            if s.upstream.is_none() && s.ssl_cert_path.is_none() {
                orphan_redirects.push(s.domain.clone());
                false
            } else {
                true
            }
        })
        .collect();
    if !orphan_redirects.is_empty() {
        warnings.push(format!(
            "redirect-only domain(s) with no server block skipped: {}",
            orphan_redirects.join(", ")
        ));
    }

    LegacyNginxFile {
        path: display_path.to_owned(),
        canonical_path: canonical_path.to_owned(),
        is_symlink,
        is_rustops_managed,
        has_stream_or_unsupported,
        sites,
        warnings,
    }
}

fn parse_map_host_header(line: &str) -> Option<String> {
    let rest = line.strip_prefix("map ")?;
    let parts: Vec<&str> = rest
        .split('{')
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect();
    if parts.len() >= 2 && parts[0] == "$host" && parts[1].starts_with('$') {
        Some(parts[1].to_owned())
    } else {
        None
    }
}

fn resolve_mapped_upstream(
    raw: &str,
    domain: &str,
    host_maps: &HashMap<String, ParsedHostMap>,
) -> String {
    let mut resolved = raw.trim().to_owned();
    for (var, map) in host_maps {
        if resolved.contains(var.as_str()) {
            let val = map
                .entries
                .get(domain)
                .or(map.default_val.as_ref())
                .cloned()
                .unwrap_or_default();
            if !val.is_empty() {
                resolved = resolved.replace(var.as_str(), &val);
            }
        }
    }
    resolved
}

fn extract_listen_port(rest: &str) -> Option<u16> {
    let first = rest.split_whitespace().next()?;
    let port_str = first.rsplit(':').next().unwrap_or(first);
    port_str.parse::<u16>().ok()
}

fn parse_nginx_timeout_secs(raw: &str) -> Option<u32> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(m) = s.strip_suffix('m') {
        m.parse::<u32>().ok().map(|v| v.saturating_mul(60))
    } else if let Some(sec) = s.strip_suffix('s') {
        sec.parse::<u32>().ok()
    } else {
        s.parse::<u32>().ok()
    }
}

#[derive(Debug)]
enum DisabledSourceBackup {
    Symlink { path: PathBuf, target: PathBuf },
    File { path: PathBuf, content: Vec<u8> },
}

/// Atomically migrates a legacy Nginx config file into individual RustOps-managed configs:
/// 1. Validates all requested site specs and verifies `source_path` is strictly inside `/etc/nginx/{sites-enabled,conf.d}`.
/// 2. Copies original file to `/etc/nginx/rustops-backups/<ts>-<name>.bak`.
/// 3. Writes `00-rustops-ws-map.conf` and each `conf.d/rustops-<domain>.conf`.
/// 4. Optionally disables `source_path` (removes symlink or file from active include dir).
/// 5. Validates via `nginx -t`; on ANY failure, atomically rolls back every written file AND restores `source_path`!
/// 6. Reloads Nginx on pass.
pub async fn migrate_legacy_nginx_file(
    policy: &PolicyEngine,
    source_path: &str,
    sites: &[NginxSiteSpec],
    disable_source: bool,
) -> Result<(String, bool, Vec<(String, String)>, bool), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "Legacy Nginx migration denied in strict-deny fallback mode".to_owned(),
        });
    }
    let nginx_root = resolve_nginx_root();
    let conf_d = resolve_conf_d_dir(policy);
    let _guard = NGINX_MUTEX.get_or_init(|| Mutex::new(())).lock().await;

    migrate_legacy_with_validator(
        &nginx_root,
        &conf_d,
        source_path,
        sites,
        disable_source,
        || async { validate_and_reload_nginx().await },
    )
    .await
}

async fn migrate_legacy_with_validator<F, Fut>(
    nginx_root: &Path,
    conf_d: &Path,
    source_path: &str,
    sites: &[NginxSiteSpec],
    disable_source: bool,
    validator: F,
) -> Result<(String, bool, Vec<(String, String)>, bool), RpcError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<bool, RpcError>>,
{
    if sites.is_empty() {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "at least one site must be selected for migration".to_owned(),
        });
    }

    let validated_specs: Vec<NginxSiteSpec> = sites
        .iter()
        .map(validate_spec)
        .collect::<Result<Vec<_>, _>>()?;

    let src = PathBuf::from(source_path.trim());
    let allowed_parents = [nginx_root.join("sites-enabled"), nginx_root.join("conf.d")];
    let Some(parent) = src.parent() else {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "invalid legacy config path".to_owned(),
        });
    };
    if !allowed_parents.iter().any(|p| p == parent) {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: format!(
                "source_path '{}' must be inside {}/sites-enabled or {}/conf.d",
                src.display(),
                nginx_root.display(),
                nginx_root.display()
            ),
        });
    }
    let fname = src
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "invalid legacy filename".to_owned(),
        })?;
    if fname == "default"
        || fname == "nginx.conf"
        || fname == WS_MAP_FILENAME
        || fname.starts_with("rustops-")
    {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: format!("refusing to migrate protected or already-managed file '{fname}'"),
        });
    }

    let meta = fs::symlink_metadata(&src).map_err(|_| RpcError {
        code: RpcErrorCode::NotFound,
        message: format!("legacy nginx file '{}' not found", src.display()),
    })?;
    let canonical_root = fs::canonicalize(nginx_root).map_err(io_err)?;
    let canonical_src = fs::canonicalize(&src).map_err(io_err)?;
    if !canonical_src.starts_with(&canonical_root) || !canonical_src.is_file() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "legacy nginx symlink escapes /etc/nginx".to_owned(),
        });
    }

    // 1. Write timestamped backup outside Nginx include dirs.
    let backup_dir = nginx_root.join("rustops-backups");
    fs::create_dir_all(&backup_dir).map_err(io_err)?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let backup_path = backup_dir.join(format!("{ts}-{fname}.bak"));
    let original_bytes = fs::read(&canonical_src).map_err(io_err)?;
    fs::write(&backup_path, &original_bytes).map_err(io_err)?;

    // 2. Write WS map + individual managed configs (recording previous content for rollback).
    fs::create_dir_all(conf_d).map_err(io_err)?;
    let _ = ensure_acme_webroot();
    let created_map = if validated_specs.iter().any(|s| s.websocket) {
        ensure_ws_map_file(conf_d)?
    } else {
        false
    };

    let mut written: Vec<(PathBuf, Option<String>)> = Vec::new();
    let mut applied_configs: Vec<(String, String)> = Vec::new();

    for spec in &validated_specs {
        let target = conf_d.join(managed_site_filename(&spec.domain));
        let prev = fs::read_to_string(&target).ok();
        let rendered = render_site_config(spec);
        let tmp = conf_d.join(format!(".rustops-{}.conf.tmp", spec.domain));
        if let Err(err) = fs::write(&tmp, &rendered).and_then(|()| fs::rename(&tmp, &target)) {
            rollback_migration(
                &written,
                created_map.then(|| conf_d.join(WS_MAP_FILENAME)),
                None,
            );
            return Err(io_err(err));
        }
        applied_configs.push((spec.domain.clone(), target.display().to_string()));
        written.push((target, prev));
    }

    // 3. Optionally disable original file in active include dir (backup already saved!).
    let mut disabled_backup: Option<DisabledSourceBackup> = None;
    let mut source_disabled = false;
    if disable_source {
        if meta.file_type().is_symlink() {
            let link_target = fs::read_link(&src).map_err(io_err)?;
            fs::remove_file(&src).map_err(|err| {
                rollback_migration(
                    &written,
                    created_map.then(|| conf_d.join(WS_MAP_FILENAME)),
                    None,
                );
                io_err(err)
            })?;
            disabled_backup = Some(DisabledSourceBackup::Symlink {
                path: src.clone(),
                target: link_target,
            });
            source_disabled = true;
        } else {
            fs::remove_file(&src).map_err(|err| {
                rollback_migration(
                    &written,
                    created_map.then(|| conf_d.join(WS_MAP_FILENAME)),
                    None,
                );
                io_err(err)
            })?;
            disabled_backup = Some(DisabledSourceBackup::File {
                path: src.clone(),
                content: original_bytes,
            });
            source_disabled = true;
        }
    }

    // 4. Validate via `nginx -t` and reload — rollback everything on failure!
    match validator().await {
        Ok(reloaded) => Ok((
            backup_path.display().to_string(),
            source_disabled,
            applied_configs,
            reloaded,
        )),
        Err(err) => {
            rollback_migration(
                &written,
                created_map.then(|| conf_d.join(WS_MAP_FILENAME)),
                disabled_backup,
            );
            Err(err)
        }
    }
}

fn rollback_migration(
    written: &[(PathBuf, Option<String>)],
    created_map: Option<PathBuf>,
    disabled_backup: Option<DisabledSourceBackup>,
) {
    for (path, prev) in written {
        rollback_site(path, prev.as_deref());
    }
    if let Some(map_path) = created_map {
        let _ = fs::remove_file(map_path);
    }
    if let Some(src_backup) = disabled_backup {
        match src_backup {
            DisabledSourceBackup::Symlink { path, target } => {
                let _ = std::os::unix::fs::symlink(target, path);
            }
            DisabledSourceBackup::File { path, content } => {
                let _ = fs::write(path, content);
            }
        }
    }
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
    fn rejects_nginx_injection_in_domain_upstream_and_tls_paths() {
        assert!(validate_domain("app.example.com").is_ok());
        assert!(validate_domain("app.example.com; return 200;").is_err());
        assert!(validate_domain("../etc/nginx.conf").is_err());
        assert!(validate_loopback_upstream("http://127.0.0.1:8000").is_ok());
        assert!(validate_loopback_upstream("http://[::1]:8000").is_ok());
        assert!(validate_loopback_upstream("http://169.254.169.254:80").is_err());
        assert!(validate_loopback_upstream("http://127.0.0.1:8000; add_header X 1").is_err());
        assert!(validate_tls_path("/etc/ssl/certs/l8py.crt", "cert").is_ok());
        assert!(validate_tls_path("/root/.acme.sh/site_ecc/fullchain.cer", "cert").is_ok());
        assert!(validate_tls_path("/etc/ssl/certs/a.crt; return 200", "cert").is_err());
        assert!(validate_tls_path("../etc/shadow", "cert").is_err());
        assert_eq!(validate_body_size("20M").unwrap(), "20m");
        assert!(validate_body_size("20m; return 200").is_err());
    }

    #[test]
    fn renders_wildcard_https_config_with_acme_exception_and_websocket() {
        let spec = validate_spec(&NginxSiteSpec {
            domain: "balepay.l8py.com".to_owned(),
            upstream: "http://127.0.0.1:8065".to_owned(),
            ssl_mode: NginxSslMode::Custom,
            ssl_cert_path: Some("/etc/ssl/certs/l8py.crt".to_owned()),
            ssl_key_path: Some("/etc/ssl/private/l8py.key".to_owned()),
            force_https: true,
            websocket: true,
            proxy_buffering: false,
            client_max_body_size: Some("20m".to_owned()),
            proxy_read_timeout_secs: 120,
        })
        .unwrap();

        let conf = render_site_config_with_ipv6(&spec, true);
        assert!(conf.contains("location ^~ /.well-known/acme-challenge/"));
        assert!(conf.contains("return 301 https://$host$request_uri;"));
        assert!(conf.contains("listen 443 ssl http2;"));
        assert!(conf.contains("ssl_certificate /etc/ssl/certs/l8py.crt;"));
        assert!(conf.contains("ssl_certificate_key /etc/ssl/private/l8py.key;"));
        assert!(conf.contains("proxy_pass http://127.0.0.1:8065;"));
        assert!(conf.contains("proxy_set_header Connection $rustops_conn_upgrade;"));
        assert!(conf.contains("proxy_buffering off;"));
        assert!(conf.contains("client_max_body_size 20m;"));
    }

    #[test]
    fn parses_combined_map_based_legacy_config_with_certbot_expiry() {
        let sample = r#"
map $host $backend_port {
    default 8081;
    ostapanel.btli.ir 8000;
    rp01.l1t.ir 8081;
    rp01.l8py.com 8081;
    panel01.l8py.com 8081;
    backup.l8py.tr 8081;
    ostapanel.l8py.com 8000;
    balepay.l8py.com 8065;
}
server {
    listen 80;
    listen [::]:80;
    server_name ostapanel.btli.ir rp01.l1t.ir rp01.l8py.com rp01cloud.l1t.ir backup.l8py.tr ostapanel.l8py.com balepay.l8py.com;
    return 301 https://$host$request_uri;
}
server {
    listen 443 ssl http2;
    server_name ostapanel.btli.ir;
    client_max_body_size 20m;
    ssl_certificate /root/.acme.sh/ostapanel.btli.ir_ecc/fullchain.cer;
    ssl_certificate_key /root/.acme.sh/ostapanel.btli.ir_ecc/ostapanel.btli.ir.key;
    location / {
        proxy_pass http://127.0.0.1:$backend_port;
        proxy_set_header Upgrade $http_upgrade;
        proxy_read_timeout 120s;
        proxy_buffering off;
    }
}
server {
    listen 443 ssl http2;
    server_name rp01.l8py.com;
    ssl_certificate /etc/letsencrypt/live/rp01.l8py.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/rp01.l8py.com/privkey.pem;
    location / {
        proxy_pass http://127.0.0.1:$backend_port;
        proxy_set_header Upgrade $http_upgrade;
    }
}
server {
    listen 443 ssl http2;
    server_name balepay.l8py.com;
    ssl_certificate /etc/ssl/certs/l8py.crt;
    ssl_certificate_key /etc/ssl/private/l8py.key;
    location / {
        proxy_pass http://127.0.0.1:$backend_port;
        proxy_set_header Upgrade $http_upgrade;
        proxy_buffering off;
    }
}
"#;
        let certbot_out = r#"
Found the following certs:
  Certificate Name: rp01.l8py.com
    Domains: rp01.l8py.com
    Expiry Date: 2026-10-09 07:53:07+00:00 (INVALID: EXPIRED)
    Certificate Path: /etc/letsencrypt/live/rp01.l8py.com/fullchain.pem
    Private Key Path: /etc/letsencrypt/live/rp01.l8py.com/privkey.pem
"#;
        let certs = parse_certbot_certificates(certbot_out);
        assert_eq!(certs.len(), 1);
        assert!(certs[0].expired);

        let parsed = parse_legacy_nginx_file(
            "/etc/nginx/sites-enabled/ostapanel.btli.ir",
            "/etc/nginx/sites-available/ostapanel.btli.ir",
            true,
            sample,
            &certs,
        );
        assert!(!parsed.is_rustops_managed);
        assert!(!parsed.has_stream_or_unsupported);
        assert_eq!(parsed.sites.len(), 3);

        let balepay = parsed
            .sites
            .iter()
            .find(|s| s.domain == "balepay.l8py.com")
            .unwrap();
        assert_eq!(balepay.upstream.as_deref(), Some("http://127.0.0.1:8065"));
        assert_eq!(balepay.ssl_mode, NginxSslMode::Custom);
        assert_eq!(
            balepay.ssl_cert_path.as_deref(),
            Some("/etc/ssl/certs/l8py.crt")
        );
        assert!(balepay.websocket);
        assert!(!balepay.proxy_buffering);

        let osta = parsed
            .sites
            .iter()
            .find(|s| s.domain == "ostapanel.btli.ir")
            .unwrap();
        assert_eq!(osta.upstream.as_deref(), Some("http://127.0.0.1:8000"));
        assert_eq!(osta.client_max_body_size.as_deref(), Some("20m"));

        let rp01 = parsed
            .sites
            .iter()
            .find(|s| s.domain == "rp01.l8py.com")
            .unwrap();
        assert_eq!(rp01.upstream.as_deref(), Some("http://127.0.0.1:8081"));
        assert_eq!(rp01.ssl_mode, NginxSslMode::Certbot);
        assert_eq!(rp01.cert_expired, Some(true));
    }

    #[tokio::test]
    async fn migration_rolls_back_atomically_when_nginx_test_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let nginx_root = tmp.path();
        let sites_avail = nginx_root.join("sites-available");
        let sites_enabled = nginx_root.join("sites-enabled");
        let conf_d = nginx_root.join("conf.d");
        fs::create_dir_all(&sites_avail).unwrap();
        fs::create_dir_all(&sites_enabled).unwrap();
        fs::create_dir_all(&conf_d).unwrap();

        let orig = sites_avail.join("legacy.conf");
        fs::write(&orig, "server { listen 80; server_name a.example.com; }\n").unwrap();
        let link = sites_enabled.join("legacy.conf");
        std::os::unix::fs::symlink(&orig, &link).unwrap();

        let spec = NginxSiteSpec {
            domain: "a.example.com".to_owned(),
            upstream: "http://127.0.0.1:8080".to_owned(),
            ssl_mode: NginxSslMode::Http,
            ssl_cert_path: None,
            ssl_key_path: None,
            force_https: false,
            websocket: true,
            proxy_buffering: false,
            client_max_body_size: None,
            proxy_read_timeout_secs: 120,
        };

        // Failure case: symlink must be restored and written rustops files removed!
        let err = migrate_legacy_with_validator(
            nginx_root,
            &conf_d,
            &link.display().to_string(),
            std::slice::from_ref(&spec),
            true,
            || async {
                Err(RpcError {
                    code: RpcErrorCode::InvalidRequest,
                    message: "simulated nginx -t failure".to_owned(),
                })
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::InvalidRequest);
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!conf_d.join("rustops-a.example.com.conf").exists());
        assert!(!conf_d.join(WS_MAP_FILENAME).exists());

        // Success case: backup created, symlink removed, rustops config persisted.
        let (backup, disabled, applied, reloaded) = migrate_legacy_with_validator(
            nginx_root,
            &conf_d,
            &link.display().to_string(),
            &[spec],
            true,
            || async { Ok(true) },
        )
        .await
        .unwrap();
        assert!(Path::new(&backup).is_file());
        assert!(disabled);
        assert!(reloaded);
        assert_eq!(applied.len(), 1);
        assert!(!link.exists());
        assert!(orig.is_file()); // sites-available original stays intact!
        assert!(conf_d.join("rustops-a.example.com.conf").is_file());
        assert!(conf_d.join(WS_MAP_FILENAME).is_file());
    }
}
