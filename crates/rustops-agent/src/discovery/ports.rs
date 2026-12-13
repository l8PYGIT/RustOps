use std::collections::HashSet;
use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr};

use rustops_protocol::ListeningPort;

/// Reads Linux `/proc/net/tcp` and `/proc/net/tcp6` to collect LISTEN sockets without spawning subprocesses.
pub fn discover_listening_ports() -> Vec<ListeningPort> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(v4) = fs::read_to_string("/proc/net/tcp") {
        for item in parse_proc_net_tcp(&v4, false) {
            if seen.insert((item.protocol.clone(), item.bind_addr.clone(), item.port)) {
                out.push(item);
            }
        }
    }
    if let Ok(v6) = fs::read_to_string("/proc/net/tcp6") {
        for item in parse_proc_net_tcp(&v6, true) {
            if seen.insert((item.protocol.clone(), item.bind_addr.clone(), item.port)) {
                out.push(item);
            }
        }
    }

    out.sort_by(|a, b| {
        a.port
            .cmp(&b.port)
            .then_with(|| a.bind_addr.cmp(&b.bind_addr))
    });
    out
}

pub fn parse_proc_net_tcp(contents: &str, ipv6: bool) -> Vec<ListeningPort> {
    let mut out = Vec::new();
    for line in contents.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        // State 0A == TCP_LISTEN
        if !cols[3].eq_ignore_ascii_case("0A") {
            continue;
        }
        let Some((addr_hex, port_hex)) = cols[1].split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        let bind_addr = if ipv6 {
            decode_proc_ipv6(addr_hex)
        } else {
            decode_proc_ipv4(addr_hex)
        };
        if let Some(bind_addr) = bind_addr {
            out.push(ListeningPort {
                protocol: if ipv6 { "tcp6" } else { "tcp" }.to_owned(),
                bind_addr,
                port,
                pid: None,
                process_name: None,
            });
        }
    }
    out
}

fn decode_proc_ipv4(hex: &str) -> Option<String> {
    if hex.len() != 8 {
        return None;
    }
    let raw = u32::from_str_radix(hex, 16).ok()?;
    let bytes = raw.to_ne_bytes();
    Some(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]).to_string())
}

fn decode_proc_ipv6(hex: &str) -> Option<String> {
    if hex.len() != 32 {
        return None;
    }
    let mut bytes = [0u8; 16];
    let (chunks, _) = hex.as_bytes().as_chunks::<8>();
    for (i, chunk) in chunks.iter().enumerate() {
        let chunk_str = std::str::from_utf8(chunk).ok()?;
        let word = u32::from_str_radix(chunk_str, 16).ok()?;
        let native = word.to_ne_bytes();
        bytes[i * 4..i * 4 + 4].copy_from_slice(&native);
    }
    Some(Ipv6Addr::from(bytes).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_net_tcp_listen_entries_only() {
        let fixture = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12345
   1: 00000000:0050 00000000:0000 0A 00000000:00000000 00:00000000     0        0 12346
   2: 0100007F:9999 0100007F:1F90 01 00000000:00000000 00:00000000 00000000  1000        0 12347
";
        let ports = parse_proc_net_tcp(fixture, false);
        assert_eq!(ports.len(), 2);
        assert_eq!(ports[0].bind_addr, "127.0.0.1");
        assert_eq!(ports[0].port, 8080);
        assert_eq!(ports[1].bind_addr, "0.0.0.0");
        assert_eq!(ports[1].port, 80);
    }
}
