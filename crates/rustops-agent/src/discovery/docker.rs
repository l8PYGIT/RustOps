use std::collections::HashMap;
use std::path::Path;

use bollard::Docker;
use bollard::container::ListContainersOptions;
use bollard::secret::ContainerSummary;
use rustops_protocol::{DiscoveredService, Runtime, ServiceStatus};
use serde_json::json;

pub async fn discover_docker() -> Result<Vec<DiscoveredService>, String> {
    let docker = Docker::connect_with_local_defaults()
        .map_err(|err| format!("failed to connect to local Docker daemon: {err}"))?;

    let containers = docker
        .list_containers(Some(ListContainersOptions::<String> {
            all: true,
            ..Default::default()
        }))
        .await
        .map_err(|err| format!("failed to list Docker containers: {err}"))?;

    Ok(containers
        .into_iter()
        .filter_map(container_summary_to_discovered)
        .collect())
}

pub fn container_summary_to_discovered(c: ContainerSummary) -> Option<DiscoveredService> {
    let labels = c.labels.unwrap_or_default();
    let raw_name = c
        .names
        .as_deref()
        .and_then(|n| n.first())
        .map(|s| s.trim_start_matches('/').to_owned())
        .or_else(|| c.id.as_deref().map(|id| id.chars().take(12).collect()))?;

    let compose_project = labels.get("com.docker.compose.project").cloned();
    let compose_service = labels.get("com.docker.compose.service").cloned();
    let compose_dir = labels
        .get("com.docker.compose.project.working_dir")
        .cloned();
    let compose_file = labels
        .get("com.docker.compose.project.config_files")
        .cloned();

    let (runtime, external_id, name, evidence) =
        if let (Some(project), Some(service)) = (&compose_project, &compose_service) {
            let canonical_dir = compose_dir
                .as_deref()
                .map(|d| {
                    std::fs::canonicalize(Path::new(d))
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|_| d.to_owned())
                })
                .unwrap_or_else(|| "unknown".to_owned());
            (
                Runtime::Compose,
                format!("compose:{canonical_dir}:{project}:{service}"),
                format!("{project}/{service}"),
                vec![
                    format!("docker compose label project={project} service={service}"),
                    format!("container name={raw_name}"),
                ],
            )
        } else {
            (
                Runtime::Docker,
                format!("docker:{raw_name}"),
                raw_name.clone(),
                vec![format!("docker container name={raw_name}")],
            )
        };

    let status = match c
        .state
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "running" => ServiceStatus::Running,
        "exited" | "created" | "paused" => ServiceStatus::Stopped,
        "dead" | "restarting" => ServiceStatus::Failed,
        _ => ServiceStatus::Unknown,
    };

    let mut ports: Vec<u16> = c
        .ports
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.public_port.or(Some(p.private_port)))
        .collect();
    ports.sort_unstable();
    ports.dedup();

    // Strip any potentially sensitive custom labels; keep only non-sensitive compose/oci metadata.
    let safe_labels: HashMap<&str, &str> = labels
        .iter()
        .filter(|(k, _)| {
            k.starts_with("com.docker.compose.") || k.starts_with("org.opencontainers.image.")
        })
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    Some(DiscoveredService {
        external_id,
        runtime,
        name,
        status,
        pid: None,
        working_dir: compose_dir,
        ports,
        project_hint: compose_project,
        compose_file,
        image: c.image.clone(),
        evidence,
        metadata: json!({
            "container_name": raw_name,
            "container_id": c.id,
            "image": c.image,
            "state": c.state,
            "status_text": c.status,
            "labels": safe_labels,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_deterministic_compose_and_docker_external_ids() {
        let mut labels = HashMap::new();
        labels.insert("com.docker.compose.project".into(), "pasarguard".into());
        labels.insert("com.docker.compose.service".into(), "panel".into());
        labels.insert(
            "com.docker.compose.project.working_dir".into(),
            "/opt/pasarguard".into(),
        );
        labels.insert("secret.token".into(), "must-not-leak".into());

        let compose_summary = ContainerSummary {
            id: Some("abcdef1234567890".into()),
            names: Some(vec!["/pasarguard-panel-1".into()]),
            image: Some("pasarguard/panel:latest".into()),
            state: Some("running".into()),
            labels: Some(labels),
            ..Default::default()
        };

        let item = container_summary_to_discovered(compose_summary).unwrap();
        assert_eq!(item.runtime, Runtime::Compose);
        assert_eq!(item.external_id, "compose:/opt/pasarguard:pasarguard:panel");
        assert_eq!(item.status, ServiceStatus::Running);
        assert!(!item.metadata.to_string().contains("must-not-leak"));

        let standalone = ContainerSummary {
            id: Some("111122223333".into()),
            names: Some(vec!["/redis-cache".into()]),
            state: Some("exited".into()),
            ..Default::default()
        };
        let item2 = container_summary_to_discovered(standalone).unwrap();
        assert_eq!(item2.runtime, Runtime::Docker);
        assert_eq!(item2.external_id, "docker:redis-cache");
        assert_eq!(item2.status, ServiceStatus::Stopped);
    }
}
