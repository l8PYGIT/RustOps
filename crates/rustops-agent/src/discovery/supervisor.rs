use std::path::Path;

use rustops_protocol::{DiscoveredService, Runtime, ServiceStatus};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

const SUPERVISOR_SOCKETS: &[&str] = &["/run/supervisor.sock", "/var/run/supervisor.sock"];

const XMLRPC_LIST_BODY: &str = r#"<?xml version="1.0"?><methodCall><methodName>supervisor.getAllProcessInfo</methodName><params></params></methodCall>"#;

pub async fn discover_supervisor() -> Result<Vec<DiscoveredService>, String> {
    let Some(sock_path) = SUPERVISOR_SOCKETS
        .iter()
        .map(Path::new)
        .find(|p| p.exists())
    else {
        return Ok(Vec::new());
    };

    let mut stream = UnixStream::connect(sock_path)
        .await
        .map_err(|err| format!("cannot connect to {}: {err}", sock_path.display()))?;

    let req = format!(
        "POST /RPC2 HTTP/1.0\r\nHost: localhost\r\nContent-Type: text/xml\r\nContent-Length: {}\r\n\r\n{}",
        XMLRPC_LIST_BODY.len(),
        XMLRPC_LIST_BODY
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|err| format!("failed writing supervisor XML-RPC: {err}"))?;

    let mut buf = Vec::new();
    stream
        .take(512 * 1024)
        .read_to_end(&mut buf)
        .await
        .map_err(|err| format!("failed reading supervisor XML-RPC: {err}"))?;

    let raw = String::from_utf8_lossy(&buf);
    let body = raw.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or(&raw);
    Ok(parse_supervisor_xmlrpc_response(body))
}

/// Minimal zero-dependency parser for `supervisor.getAllProcessInfo` XML-RPC `<struct>` items.
pub fn parse_supervisor_xmlrpc_response(xml: &str) -> Vec<DiscoveredService> {
    let mut out = Vec::new();
    let mut rest = xml;

    while let Some(start) = rest.find("<struct>") {
        let after_start = &rest[start + "<struct>".len()..];
        let Some(end) = after_start.find("</struct>") else {
            break;
        };
        let block = &after_start[..end];
        rest = &after_start[end + "</struct>".len()..];

        let name = extract_member_value(block, "name");
        let group = extract_member_value(block, "group");
        let statename = extract_member_value(block, "statename").unwrap_or_default();
        let pid = extract_member_value(block, "pid")
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&p| p > 0);

        let Some(name) = name.filter(|n| !n.is_empty()) else {
            continue;
        };
        let group = group
            .filter(|g| !g.is_empty())
            .unwrap_or_else(|| name.clone());
        let external_id = format!("supervisor:{group}:{name}");
        let status = match statename.to_ascii_uppercase().as_str() {
            "RUNNING" => ServiceStatus::Running,
            "STOPPED" | "EXITED" => ServiceStatus::Stopped,
            "FATAL" | "BACKOFF" => ServiceStatus::Failed,
            "STARTING" | "STOPPING" => ServiceStatus::Degraded,
            _ => ServiceStatus::Unknown,
        };

        out.push(DiscoveredService {
            external_id,
            runtime: Runtime::Supervisor,
            name: format!("{group}:{name}"),
            status,
            pid,
            working_dir: None,
            ports: Vec::new(),
            project_hint: Some(group.clone()),
            compose_file: None,
            image: None,
            evidence: vec![format!(
                "supervisor XML-RPC process {group}:{name} ({statename})"
            )],
            metadata: json!({
                "group": group,
                "program": name,
                "statename": statename,
            }),
        });
    }

    out
}

fn extract_member_value(block: &str, member_name: &str) -> Option<String> {
    let needle = format!("<name>{member_name}</name>");
    let idx = block.find(&needle)?;
    let after = &block[idx + needle.len()..];
    let val_start = after.find("<value>")? + "<value>".len();
    let val_after = &after[val_start..];
    let val_end = val_after.find("</value>")?;
    let inner = val_after[..val_end].trim();

    for tag in ["string", "int", "i4"] {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        if let Some(s) = inner
            .strip_prefix(&open)
            .and_then(|v| v.strip_suffix(&close))
        {
            return Some(s.trim().to_owned());
        }
    }
    if inner.starts_with('<') {
        None
    } else {
        Some(inner.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_supervisor_get_all_process_info_fixture() {
        let xml = r#"
<methodResponse><params><param><value><array><data>
  <value><struct>
    <member><name>name</name><value><string>ostavpn-bot</string></value></member>
    <member><name>group</name><value><string>ostavpn</string></value></member>
    <member><name>statename</name><value><string>RUNNING</string></value></member>
    <member><name>pid</name><value><int>4321</int></value></member>
  </struct></member>
</data></array></value></param></params></methodResponse>
"#;
        let items = parse_supervisor_xmlrpc_response(xml);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].external_id, "supervisor:ostavpn:ostavpn-bot");
        assert_eq!(items[0].status, ServiceStatus::Running);
        assert_eq!(items[0].pid, Some(4321));
    }
}
