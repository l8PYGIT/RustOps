use std::collections::HashMap;

use rustops_protocol::{Confidence, DiscoveredService, DiscoverySnapshot, Runtime};
use serde_json::json;

use crate::db::{UpsertDependency, UpsertDiscoveryItem};

#[derive(Debug, Default)]
pub struct CorrelatedDiscovery {
    pub items: Vec<UpsertDiscoveryItem>,
    pub dependencies: Vec<UpsertDependency>,
}

/// Normalizes and correlates a raw `DiscoverySnapshot` into deterministic inventory items
/// and evidenced dependency edges. Never auto-merges unrelated items by name similarity alone.
pub fn correlate_snapshot(snapshot: &DiscoverySnapshot) -> CorrelatedDiscovery {
    let mut out = CorrelatedDiscovery::default();
    let mut by_external_id: HashMap<String, UpsertDiscoveryItem> = HashMap::new();

    let all_services = snapshot
        .systemd
        .iter()
        .chain(snapshot.docker.iter())
        .chain(snapshot.supervisor.iter());

    let dir_by_path: HashMap<&str, &rustops_protocol::ProjectDirSummary> = snapshot
        .directories
        .iter()
        .map(|d| (d.path.as_str(), d))
        .collect();

    let mut port_to_services: HashMap<u16, Vec<String>> = HashMap::new();

    for svc in all_services {
        let mut evidence = svc.evidence.clone();
        let mut confidence = initial_confidence(svc);
        let mut metadata = svc.metadata.clone();

        if let Some(wd) = svc.working_dir.as_deref()
            && let Some(dir_summary) = dir_by_path.get(wd)
        {
            if dir_summary.has_git {
                evidence.push(format!(
                    "working_dir matches git repo ({})",
                    dir_summary.git_branch.as_deref().unwrap_or("detached")
                ));
            }
            if dir_summary.has_pyproject || dir_summary.has_requirements {
                evidence.push("working_dir contains Python project manifest".to_owned());
            }
            if confidence == Confidence::Low {
                confidence = Confidence::Medium;
            }
            if let Some(obj) = metadata.as_object_mut() {
                obj.insert("directory".to_owned(), json!(dir_summary));
            }
        }

        for &p in &svc.ports {
            port_to_services
                .entry(p)
                .or_default()
                .push(svc.external_id.clone());
        }

        by_external_id.insert(
            svc.external_id.clone(),
            UpsertDiscoveryItem {
                external_id: svc.external_id.clone(),
                runtime: svc.runtime,
                name: svc.name.clone(),
                status: svc.status,
                working_dir: svc.working_dir.clone(),
                ports: svc.ports.clone(),
                evidence,
                confidence,
                metadata_json: metadata,
            },
        );
    }

    // Correlate Nginx server blocks -> loopback upstream ports -> discovered services.
    for site in &snapshot.nginx {
        let domain_label = site
            .server_names
            .first()
            .cloned()
            .unwrap_or_else(|| site.config_path.clone());
        let port_label =
            site.listen_ports
                .first()
                .copied()
                .unwrap_or(if site.ssl { 443 } else { 80 });
        let nginx_id = format!("nginx:{domain_label}:{port_label}");

        for upstream in &site.upstreams {
            if let Some(up_port) = extract_loopback_port(upstream)
                && let Some(targets) = port_to_services.get(&up_port)
            {
                for target_ext_id in targets {
                    out.dependencies.push(UpsertDependency {
                        source_type: "nginx".to_owned(),
                        source_id: nginx_id.clone(),
                        target_type: "service".to_owned(),
                        target_id: target_ext_id.clone(),
                        relation: "proxies_to".to_owned(),
                        evidence: vec![
                            format!("nginx {} proxy_pass {upstream}", site.config_path),
                            format!("service exposes port {up_port}"),
                        ],
                        confidence: Confidence::High,
                    });
                }
            }
        }
    }

    // Correlate services sharing the exact same canonical working_dir (Medium confidence).
    let mut by_wd: HashMap<String, Vec<String>> = HashMap::new();
    for item in by_external_id.values() {
        if let Some(wd) = &item.working_dir
            && !wd.is_empty()
            && wd != "/"
        {
            by_wd
                .entry(wd.clone())
                .or_default()
                .push(item.external_id.clone());
        }
    }
    for (wd, mut ids) in by_wd {
        if ids.len() >= 2 {
            ids.sort();
            for pair in ids.windows(2) {
                out.dependencies.push(UpsertDependency {
                    source_type: "service".to_owned(),
                    source_id: pair[0].clone(),
                    target_type: "service".to_owned(),
                    target_id: pair[1].clone(),
                    relation: "shared_working_dir".to_owned(),
                    evidence: vec![format!("shared canonical working_dir {wd}")],
                    confidence: Confidence::Medium,
                });
            }
        }
    }

    let mut items: Vec<UpsertDiscoveryItem> = by_external_id.into_values().collect();
    items.sort_by(|a, b| a.external_id.cmp(&b.external_id));
    out.items = items;
    out
}

fn initial_confidence(svc: &DiscoveredService) -> Confidence {
    match svc.runtime {
        Runtime::Compose | Runtime::Systemd | Runtime::Supervisor => Confidence::High,
        Runtime::Docker => {
            if !svc.ports.is_empty() || svc.working_dir.is_some() {
                Confidence::High
            } else {
                Confidence::Medium
            }
        }
        Runtime::Python | Runtime::Native => Confidence::Medium,
    }
}

fn extract_loopback_port(upstream: &str) -> Option<u16> {
    let stripped = upstream
        .strip_prefix("http://")
        .or_else(|| upstream.strip_prefix("https://"))
        .unwrap_or(upstream);
    let host_port = stripped.split('/').next()?;
    let (host, port_str) = host_port.rsplit_once(':')?;
    if matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        port_str.parse::<u16>().ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustops_protocol::{NginxSite, ProjectDirSummary, ServiceStatus};

    #[test]
    fn correlates_nginx_loopback_proxy_and_project_dir() {
        let snapshot = DiscoverySnapshot {
            docker: vec![DiscoveredService {
                external_id: "compose:/srv/app:ostavpn:api".into(),
                runtime: Runtime::Compose,
                name: "ostavpn/api".into(),
                status: ServiceStatus::Running,
                pid: None,
                working_dir: Some("/srv/app".into()),
                ports: vec![8000],
                project_hint: Some("ostavpn".into()),
                compose_file: Some("/srv/app/compose.yml".into()),
                image: Some("ostavpn:latest".into()),
                evidence: vec!["compose label".into()],
                metadata: json!({}),
            }],
            nginx: vec![NginxSite {
                server_names: vec!["api.example.com".into()],
                listen_ports: vec![443],
                upstreams: vec!["http://127.0.0.1:8000".into()],
                config_path: "/etc/nginx/sites-enabled/api.conf".into(),
                ssl: true,
            }],
            directories: vec![ProjectDirSummary {
                path: "/srv/app".into(),
                has_git: true,
                git_branch: Some("main".into()),
                git_commit: Some("deadbeef".into()),
                has_pyproject: true,
                has_requirements: false,
                has_venv: true,
                compose_files: vec!["compose.yml".into()],
            }],
            ..Default::default()
        };

        let correlated = correlate_snapshot(&snapshot);
        assert_eq!(correlated.items.len(), 1);
        assert_eq!(correlated.items[0].confidence, Confidence::High);
        assert!(
            correlated.items[0]
                .evidence
                .iter()
                .any(|e| e.contains("git repo"))
        );
        assert_eq!(correlated.dependencies.len(), 1);
        assert_eq!(correlated.dependencies[0].relation, "proxies_to");
        assert_eq!(correlated.dependencies[0].confidence, Confidence::High);
    }
}
