use std::fs;
use std::path::Path;

use rustops_protocol::NginxSite;

use crate::policy_engine::PolicyEngine;

/// Scans Nginx config files only within policy-approved `allow_scan_roots` without following symlinks.
pub fn discover_nginx_sites(policy: &PolicyEngine) -> (Vec<NginxSite>, Vec<String>) {
    let mut sites = Vec::new();
    let mut warnings = Vec::new();
    let roots = &policy.config().discovery.allow_scan_roots;
    let max_entries = policy.config().discovery.max_entries;
    let mut scanned = 0usize;

    for root in roots {
        let lower = root.to_string_lossy().to_ascii_lowercase();
        if !lower.contains("nginx") {
            continue;
        }
        let Ok(canonical_root) = policy.validate_path_within_roots(root, roots) else {
            continue;
        };
        let Ok(entries) = fs::read_dir(&canonical_root) else {
            continue;
        };
        for entry in entries.flatten() {
            if scanned >= max_entries {
                warnings.push("nginx scan hit max_entries cap".to_owned());
                break;
            }
            scanned += 1;
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let read_target = if meta.file_type().is_symlink() {
                // Allow standard Debian/Ubuntu sites-enabled symlinks ONLY when their
                // canonical target stays inside `/etc/nginx`.
                let Ok(canon) = fs::canonicalize(&path) else {
                    continue;
                };
                if !canon.starts_with("/etc/nginx") || !canon.is_file() {
                    continue;
                }
                canon
            } else if meta.is_file() {
                path.clone()
            } else {
                continue;
            };
            if fs::metadata(&read_target)
                .map(|m| m.len() > 512 * 1024)
                .unwrap_or(true)
            {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&read_target) {
                sites.extend(parse_nginx_config(&content, &path.display().to_string()));
            }
        }
    }

    (sites, warnings)
}

pub fn parse_nginx_config(content: &str, config_path: &str) -> Vec<NginxSite> {
    let mut sites = Vec::new();
    let mut in_server = false;
    let mut depth: i32 = 0;
    let mut server_depth: i32 = 0;

    let mut server_names = Vec::new();
    let mut listen_ports = Vec::new();
    let mut upstreams = Vec::new();
    let mut ssl = false;

    for raw_line in content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        if !in_server && line.starts_with("server") && line.contains('{') {
            in_server = true;
            server_depth = depth + 1;
            server_names.clear();
            listen_ports.clear();
            upstreams.clear();
            ssl = false;
        }

        let opens = line.chars().filter(|&c| c == '{').count() as i32;
        let closes = line.chars().filter(|&c| c == '}').count() as i32;
        depth += opens - closes;

        if in_server {
            for stmt in line.split(';') {
                let s = stmt.trim().trim_start_matches('{').trim();
                if let Some(rest) = s.strip_prefix("server_name ") {
                    for name in rest.split_whitespace() {
                        if !name.is_empty()
                            && name != "_"
                            && !server_names.contains(&name.to_owned())
                        {
                            server_names.push(name.to_owned());
                        }
                    }
                } else if let Some(rest) = s.strip_prefix("listen ") {
                    if rest.contains("ssl") {
                        ssl = true;
                    }
                    if let Some(port) = extract_listen_port(rest)
                        && !listen_ports.contains(&port)
                    {
                        listen_ports.push(port);
                    }
                } else if let Some(rest) = s.strip_prefix("proxy_pass ") {
                    let target = rest.trim().trim_end_matches(';');
                    if !target.is_empty() && !upstreams.contains(&target.to_owned()) {
                        upstreams.push(target.to_owned());
                    }
                } else if s.starts_with("ssl_certificate ") {
                    ssl = true;
                }
            }

            if depth < server_depth {
                if !server_names.is_empty() || !upstreams.is_empty() {
                    sites.push(NginxSite {
                        server_names: server_names.clone(),
                        listen_ports: listen_ports.clone(),
                        upstreams: upstreams.clone(),
                        config_path: config_path.to_owned(),
                        ssl,
                    });
                }
                in_server = false;
            }
        }
    }

    sites
}

fn extract_listen_port(rest: &str) -> Option<u16> {
    let first = rest.split_whitespace().next()?;
    let port_str = first.rsplit(':').next().unwrap_or(first);
    port_str.parse::<u16>().ok()
}

pub fn discover_nginx_sites_in_dir(dir: &Path) -> Vec<NginxSite> {
    let mut sites = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return sites;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if fs::symlink_metadata(&path)
            .map(|m| m.is_file() && !m.file_type().is_symlink())
            .unwrap_or(false)
            && let Ok(content) = fs::read_to_string(&path)
        {
            sites.extend(parse_nginx_config(&content, &path.display().to_string()));
        }
    }
    sites
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nginx_server_blocks_domains_ssl_and_upstreams() {
        let conf = r#"
server {
    listen 80;
    listen [::]:443 ssl;
    server_name app.example.com api.example.com;
    ssl_certificate /etc/letsencrypt/live/app.example.com/fullchain.pem;
    location / {
        proxy_pass http://127.0.0.1:8000;
    }
}
"#;
        let sites = parse_nginx_config(conf, "/etc/nginx/sites-enabled/app.conf");
        assert_eq!(sites.len(), 1);
        assert_eq!(
            sites[0].server_names,
            vec!["app.example.com", "api.example.com"]
        );
        assert_eq!(sites[0].listen_ports, vec![80, 443]);
        assert_eq!(sites[0].upstreams, vec!["http://127.0.0.1:8000"]);
        assert!(sites[0].ssl);
    }
}
