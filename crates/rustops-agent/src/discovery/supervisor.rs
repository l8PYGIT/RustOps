use rustops_protocol::supervisor::{parse_all_process_info, parse_xmlrpc_response};
use rustops_protocol::{DiscoveredService, Runtime, SupervisorProcessInfo};
use serde_json::json;

use crate::supervisor::fetch_snapshot;

pub async fn discover_supervisor() -> Result<Vec<DiscoveredService>, String> {
    let snap = fetch_snapshot(None).await;
    if !snap.daemon.available {
        return Ok(Vec::new());
    }
    Ok(snap
        .processes
        .into_iter()
        .map(process_to_discovered_service)
        .collect())
}

/// Parses a `supervisor.getAllProcessInfo` XML-RPC response into discovered services.
pub fn parse_supervisor_xmlrpc_response(xml: &str) -> Vec<DiscoveredService> {
    let Ok(val) = parse_xmlrpc_response(xml) else {
        return Vec::new();
    };
    parse_all_process_info(&val)
        .into_iter()
        .map(process_to_discovered_service)
        .collect()
}

fn process_to_discovered_service(p: SupervisorProcessInfo) -> DiscoveredService {
    let status = p.to_service_status();
    let external_id = format!("supervisor:{}", p.full_name);
    let pid = (p.pid > 0).then_some(p.pid);

    DiscoveredService {
        external_id,
        runtime: Runtime::Supervisor,
        name: p.full_name.clone(),
        status,
        pid,
        working_dir: None,
        ports: Vec::new(),
        project_hint: Some(p.group.clone()),
        compose_file: None,
        image: None,
        evidence: vec![format!(
            "supervisor XML-RPC process {} ({})",
            p.full_name, p.statename
        )],
        metadata: json!({
            "group": p.group,
            "program": p.name,
            "statename": p.statename,
            "state": p.state,
            "description": p.description,
            "uptime_secs": p.uptime_secs,
            "exitstatus": p.exitstatus,
            "spawnerr": p.spawnerr,
            "stdout_logfile": p.stdout_logfile,
            "stderr_logfile": p.stderr_logfile,
            "memory_bytes": p.memory_bytes,
            "threads": p.threads,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustops_protocol::ServiceStatus;

    #[test]
    fn parses_supervisor_get_all_process_info_fixture() {
        let xml = r#"
<methodResponse><params><param><value><array><data>
  <value><struct>
    <member><name>name</name><value><string>ostavpn-bot</string></value></member>
    <member><name>group</name><value><string>ostavpn</string></value></member>
    <member><name>statename</name><value><string>RUNNING</string></value></member>
    <member><name>pid</name><value><int>4321</int></value></member>
  </struct></value>
</data></array></value></param></params></methodResponse>
"#;
        let items = parse_supervisor_xmlrpc_response(xml);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].external_id, "supervisor:ostavpn:ostavpn-bot");
        assert_eq!(items[0].status, ServiceStatus::Running);
        assert_eq!(items[0].pid, Some(4321));
    }
}
