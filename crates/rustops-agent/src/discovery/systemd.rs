use std::fs;
use std::path::Path;

use rustops_protocol::{DiscoveredService, Runtime, ServiceStatus};
use serde_json::json;
use zbus::{Connection, proxy};

use crate::policy_engine::PolicyEngine;

#[proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1"
)]
trait SystemdManager {
    fn list_units(
        &self,
    ) -> zbus::Result<
        Vec<(
            String,
            String,
            String,
            String,
            String,
            String,
            zbus::zvariant::OwnedObjectPath,
            u32,
            String,
            zbus::zvariant::OwnedObjectPath,
        )>,
    >;
}

pub async fn discover_systemd(policy: &PolicyEngine) -> Result<Vec<DiscoveredService>, String> {
    let conn = Connection::system()
        .await
        .map_err(|err| format!("failed to connect to system D-Bus: {err}"))?;
    let proxy = SystemdManagerProxy::new(&conn)
        .await
        .map_err(|err| format!("failed to create systemd1 proxy: {err}"))?;
    let units = proxy
        .list_units()
        .await
        .map_err(|err| format!("failed to list systemd units: {err}"))?;

    let roots = &policy.config().discovery.allow_scan_roots;
    let mut out = Vec::new();
    for (name, description, load_state, active_state, sub_state, ..) in units {
        if !name.ends_with(".service") || load_state == "not-found" {
            continue;
        }
        let status = match active_state.as_str() {
            "active" => ServiceStatus::Running,
            "inactive" => ServiceStatus::Stopped,
            "failed" => ServiceStatus::Failed,
            "activating" | "deactivating" | "reloading" => ServiceStatus::Degraded,
            _ => ServiceStatus::Unknown,
        };

        // Read optional WorkingDirectory only if unit file sits in an allowed scan root (never reads Environment=).
        let unit_file_path = Path::new("/etc/systemd/system").join(&name);
        let working_dir = if policy
            .validate_path_within_roots(&unit_file_path, roots)
            .is_ok()
        {
            fs::read_to_string(&unit_file_path)
                .ok()
                .and_then(|c| parse_unit_working_dir(&c))
        } else {
            None
        };

        out.push(DiscoveredService {
            external_id: format!("systemd:{name}"),
            runtime: Runtime::Systemd,
            name: name.clone(),
            status,
            pid: None,
            working_dir,
            ports: Vec::new(),
            project_hint: Some(name.trim_end_matches(".service").to_owned()),
            compose_file: None,
            image: None,
            evidence: vec![format!(
                "systemd D-Bus unit {name} ({active_state}/{sub_state})"
            )],
            metadata: json!({
                "unit": name,
                "description": description,
                "load_state": load_state,
                "active_state": active_state,
                "sub_state": sub_state,
            }),
        });
    }

    Ok(out)
}

/// Extracts ONLY `WorkingDirectory=` from a unit file; intentionally ignores `Environment=` / `EnvironmentFile=`.
pub fn parse_unit_working_dir(contents: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("WorkingDirectory=") {
            let val = rest.trim();
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}
