use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::manifest::{RedisConnectionKind, RedisEngine};

/// Structured representation of a Docker Compose YAML file parsed without external YAML crates,
/// covering services, images, commands, ports, volumes, networks, dependencies, healthchecks,
/// and automatic Redis/Valkey detection regardless of service name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedComposeFile {
    pub services: Vec<ParsedComposeService>,
    pub volumes: Vec<String>,
    pub networks: Vec<String>,
}

impl ParsedComposeFile {
    /// Returns all services in this Compose file detected as Redis or Valkey instances.
    pub fn detected_redis_services(&self) -> Vec<&DetectedRedisService> {
        self.services
            .iter()
            .filter_map(|s| s.detected_redis.as_ref())
            .collect()
    }

    pub fn service_names(&self) -> Vec<String> {
        self.services.iter().map(|s| s.name.clone()).collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedComposeService {
    pub name: String,
    pub image: Option<String>,
    pub build_context: Option<String>,
    pub pull_policy: Option<String>,
    pub restart: Option<String>,
    pub command: Vec<String>,
    pub ports: Vec<String>,
    pub volumes: Vec<String>,
    pub networks: Vec<String>,
    pub depends_on: Vec<String>,
    pub environment: BTreeMap<String, Option<String>>,
    pub healthcheck_test: Vec<String>,
    pub detected_redis: Option<DetectedRedisService>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedRedisService {
    pub service_name: String,
    pub engine: RedisEngine,
    pub image: Option<String>,
    pub connection: RedisConnectionKind,
    pub unix_socket_path: Option<String>,
    pub tcp_disabled: bool,
    pub maxmemory: Option<String>,
    pub eviction_policy: Option<String>,
    pub persistence_enabled: bool,
    pub appendonly: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopSection {
    None,
    Services,
    Volumes,
    Networks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceField {
    None,
    Command,
    Ports,
    Volumes,
    Networks,
    DependsOn,
    Environment,
    Healthcheck,
    Build,
}

/// Parses a Docker Compose YAML file into structured service, network, and volume metadata.
/// Preserves safe deterministic behavior for 2-space and 4-space indented Compose files.
pub fn parse_compose_file(yaml: &str) -> ParsedComposeFile {
    let mut result = ParsedComposeFile::default();
    let mut top = TopSection::None;
    let mut service_indent: Option<usize> = None;
    let mut field_indent: Option<usize> = None;
    let mut active_field = ServiceField::None;
    let mut current_service: Option<ParsedComposeService> = None;
    let mut pending_bracket_field: Option<ServiceField> = None;
    let mut bracket_buf = String::new();

    for raw_line in yaml.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = strip_inline_comment(line).trim();
        if trimmed.is_empty() || line.starts_with('\t') {
            continue;
        }

        // Handle multi-line JSON/YAML flow array continuations (e.g., command: ["redis-server", ... \n ...])
        if let Some(bf) = pending_bracket_field {
            bracket_buf.push(' ');
            bracket_buf.push_str(trimmed);
            if trimmed.contains(']') {
                if let Some(svc) = current_service.as_mut() {
                    let parsed = parse_flow_list(&bracket_buf);
                    match bf {
                        ServiceField::Command => svc.command = parsed,
                        ServiceField::Healthcheck => svc.healthcheck_test = parsed,
                        ServiceField::DependsOn => svc.depends_on = parsed,
                        ServiceField::Networks => svc.networks = parsed,
                        _ => {}
                    }
                }
                pending_bracket_field = None;
                bracket_buf.clear();
            }
            continue;
        }

        let indent = line.bytes().take_while(|&b| b == b' ').count();

        if indent == 0 {
            if let Some(svc) = current_service.take() {
                result.services.push(finalize_service(svc));
            }
            service_indent = None;
            field_indent = None;
            active_field = ServiceField::None;

            let key = trimmed.split(':').next().unwrap_or("").trim();
            top = match key {
                "services" => TopSection::Services,
                "volumes" => TopSection::Volumes,
                "networks" => TopSection::Networks,
                _ => TopSection::None,
            };
            continue;
        }

        match top {
            TopSection::Volumes => {
                if let Some((raw_k, _)) = line[indent..].split_once(':') {
                    let k = clean_yaml_scalar(raw_k);
                    if !k.is_empty()
                        && is_valid_compose_ident(&k)
                        && indent <= 4
                        && !result.volumes.contains(&k)
                    {
                        result.volumes.push(k);
                    }
                }
                continue;
            }
            TopSection::Networks => {
                if let Some((raw_k, _)) = line[indent..].split_once(':') {
                    let k = clean_yaml_scalar(raw_k);
                    if !k.is_empty()
                        && is_valid_compose_ident(&k)
                        && indent <= 4
                        && !result.networks.contains(&k)
                    {
                        result.networks.push(k);
                    }
                }
                continue;
            }
            TopSection::None => continue,
            TopSection::Services => {}
        }

        let svc_ind = *service_indent.get_or_insert(indent);
        if indent == svc_ind {
            if let Some(svc) = current_service.take() {
                result.services.push(finalize_service(svc));
            }
            field_indent = None;
            active_field = ServiceField::None;

            let content = &line[indent..];
            if let Some((raw_key, _)) = content.split_once(':') {
                let name = clean_yaml_scalar(raw_key);
                if !name.is_empty() && is_valid_compose_ident(&name) {
                    current_service = Some(ParsedComposeService {
                        name,
                        ..Default::default()
                    });
                }
            }
            continue;
        }

        let Some(svc) = current_service.as_mut() else {
            continue;
        };

        let fld_ind = *field_indent.get_or_insert(indent);
        if indent == fld_ind {
            let content = strip_inline_comment(&line[indent..]).trim();
            active_field = ServiceField::None;
            if let Some((raw_key, raw_val)) = content.split_once(':') {
                let key = clean_yaml_scalar(raw_key);
                let val = raw_val.trim();
                match key.as_str() {
                    "image" => {
                        let cleaned = clean_yaml_scalar(val);
                        if !cleaned.is_empty() {
                            svc.image = Some(cleaned);
                        }
                    }
                    "build" => {
                        if !val.is_empty() {
                            svc.build_context = Some(clean_yaml_scalar(val));
                        } else {
                            active_field = ServiceField::Build;
                        }
                    }
                    "pull_policy" => {
                        let cleaned = clean_yaml_scalar(val);
                        if !cleaned.is_empty() {
                            svc.pull_policy = Some(cleaned);
                        }
                    }
                    "restart" => {
                        let cleaned = clean_yaml_scalar(val);
                        if !cleaned.is_empty() {
                            svc.restart = Some(cleaned);
                        }
                    }
                    "command" => {
                        if val.starts_with('[') {
                            if val.contains(']') {
                                svc.command = parse_flow_list(val);
                            } else {
                                pending_bracket_field = Some(ServiceField::Command);
                                bracket_buf = val.to_owned();
                            }
                        } else if !val.is_empty() {
                            svc.command = split_shell_like_tokens(&clean_yaml_scalar(val));
                        } else {
                            active_field = ServiceField::Command;
                        }
                    }
                    "ports" => active_field = ServiceField::Ports,
                    "volumes" => active_field = ServiceField::Volumes,
                    "networks" => {
                        if val.starts_with('[') {
                            if val.contains(']') {
                                svc.networks = parse_flow_list(val);
                            } else {
                                pending_bracket_field = Some(ServiceField::Networks);
                                bracket_buf = val.to_owned();
                            }
                        } else {
                            active_field = ServiceField::Networks;
                        }
                    }
                    "depends_on" => {
                        if val.starts_with('[') {
                            if val.contains(']') {
                                svc.depends_on = parse_flow_list(val);
                            } else {
                                pending_bracket_field = Some(ServiceField::DependsOn);
                                bracket_buf = val.to_owned();
                            }
                        } else {
                            active_field = ServiceField::DependsOn;
                        }
                    }
                    "environment" => active_field = ServiceField::Environment,
                    "healthcheck" => active_field = ServiceField::Healthcheck,
                    _ => {}
                }
            }
            continue;
        }

        if indent > fld_ind {
            let content = strip_inline_comment(&line[indent..]).trim();
            match active_field {
                ServiceField::Build => {
                    if let Some((k, v)) = content.split_once(':')
                        && clean_yaml_scalar(k) == "context"
                    {
                        let cleaned = clean_yaml_scalar(v);
                        if !cleaned.is_empty() {
                            svc.build_context = Some(cleaned);
                        }
                    }
                }
                ServiceField::Command => {
                    if let Some(item) = content.strip_prefix('-') {
                        let cleaned = clean_yaml_scalar(item);
                        if !cleaned.is_empty() {
                            svc.command.push(cleaned);
                        }
                    }
                }
                ServiceField::Ports => {
                    if let Some(item) = content.strip_prefix('-') {
                        let cleaned = clean_yaml_scalar(item);
                        if !cleaned.is_empty() {
                            svc.ports.push(cleaned);
                        }
                    }
                }
                ServiceField::Volumes => {
                    if let Some(item) = content.strip_prefix('-') {
                        let cleaned = clean_yaml_scalar(item);
                        if !cleaned.is_empty() {
                            svc.volumes.push(cleaned);
                        }
                    }
                }
                ServiceField::Networks => {
                    if let Some(item) = content.strip_prefix('-') {
                        let cleaned = clean_yaml_scalar(item);
                        if !cleaned.is_empty() && !svc.networks.contains(&cleaned) {
                            svc.networks.push(cleaned);
                        }
                    } else if indent == fld_ind + 2
                        && let Some((raw_k, _)) = content.split_once(':')
                    {
                        let cleaned = clean_yaml_scalar(raw_k);
                        if !cleaned.is_empty()
                            && is_valid_compose_ident(&cleaned)
                            && !svc.networks.contains(&cleaned)
                        {
                            svc.networks.push(cleaned);
                        }
                    }
                }
                ServiceField::DependsOn => {
                    if let Some(item) = content.strip_prefix('-') {
                        let cleaned = clean_yaml_scalar(item);
                        if !cleaned.is_empty() && !svc.depends_on.contains(&cleaned) {
                            svc.depends_on.push(cleaned);
                        }
                    } else if indent == fld_ind + 2
                        && let Some((raw_k, _)) = content.split_once(':')
                    {
                        let cleaned = clean_yaml_scalar(raw_k);
                        if !cleaned.is_empty()
                            && is_valid_compose_ident(&cleaned)
                            && !svc.depends_on.contains(&cleaned)
                        {
                            svc.depends_on.push(cleaned);
                        }
                    }
                }
                ServiceField::Environment => {
                    if let Some(item) = content.strip_prefix('-') {
                        let cleaned = clean_yaml_scalar(item);
                        if let Some((k, v)) = cleaned.split_once('=') {
                            svc.environment
                                .insert(k.trim().to_owned(), Some(v.trim().to_owned()));
                        } else if !cleaned.is_empty() {
                            svc.environment.insert(cleaned, None);
                        }
                    } else if let Some((raw_k, raw_v)) = content.split_once(':') {
                        let k = clean_yaml_scalar(raw_k);
                        let v = clean_yaml_scalar(raw_v);
                        if !k.is_empty() {
                            svc.environment
                                .insert(k, if v.is_empty() { None } else { Some(v) });
                        }
                    }
                }
                ServiceField::Healthcheck => {
                    if let Some((raw_k, raw_v)) = content.split_once(':')
                        && clean_yaml_scalar(raw_k) == "test"
                    {
                        let val = raw_v.trim();
                        if val.starts_with('[') {
                            if val.contains(']') {
                                svc.healthcheck_test = parse_flow_list(val);
                            } else {
                                pending_bracket_field = Some(ServiceField::Healthcheck);
                                bracket_buf = val.to_owned();
                            }
                        } else if !val.is_empty() {
                            svc.healthcheck_test = split_shell_like_tokens(&clean_yaml_scalar(val));
                        }
                    }
                }
                ServiceField::None => {}
            }
        }
    }

    if let Some(svc) = current_service.take() {
        result.services.push(finalize_service(svc));
    }

    result
}

fn finalize_service(mut svc: ParsedComposeService) -> ParsedComposeService {
    svc.detected_redis = detect_redis_service(&svc);
    svc
}

/// Detects whether a Compose service is Redis or Valkey regardless of its service name
/// (`cache`, `redis`, `queue`, `session-store`, etc.) using image metadata and command flags.
pub fn detect_redis_service(svc: &ParsedComposeService) -> Option<DetectedRedisService> {
    let engine = detect_redis_engine(svc.image.as_deref(), &svc.command)?;

    let mut tcp_disabled = false;
    let mut unix_socket_path: Option<String> = None;
    let mut maxmemory: Option<String> = None;
    let mut eviction_policy: Option<String> = None;
    let mut appendonly = false;
    let mut save_disabled = false;
    let mut save_configured = false;

    let mut idx = 0;
    while idx < svc.command.len() {
        let arg = svc.command[idx].as_str();
        let next = svc.command.get(idx + 1).map(String::as_str);
        match arg {
            "--port" => {
                if next == Some("0") {
                    tcp_disabled = true;
                }
                idx += 2;
                continue;
            }
            "--unixsocket" => {
                if let Some(path) = next {
                    unix_socket_path = Some(path.to_owned());
                }
                idx += 2;
                continue;
            }
            "--maxmemory" => {
                if let Some(m) = next {
                    maxmemory = Some(m.to_owned());
                }
                idx += 2;
                continue;
            }
            "--maxmemory-policy" => {
                if let Some(p) = next {
                    eviction_policy = Some(p.to_owned());
                }
                idx += 2;
                continue;
            }
            "--appendonly" => {
                if let Some(v) = next {
                    appendonly = v.eq_ignore_ascii_case("yes") || v == "1" || v == "true";
                }
                idx += 2;
                continue;
            }
            "--save" => {
                if let Some(v) = next {
                    if v.is_empty() {
                        save_disabled = true;
                    } else {
                        save_configured = true;
                    }
                }
                idx += 2;
                continue;
            }
            _ => {}
        }
        idx += 1;
    }

    let connection = if unix_socket_path.is_some() {
        RedisConnectionKind::Unix
    } else {
        RedisConnectionKind::Tcp
    };

    let persistence_enabled = appendonly || (save_configured && !save_disabled);

    Some(DetectedRedisService {
        service_name: svc.name.clone(),
        engine,
        image: svc.image.clone(),
        connection,
        unix_socket_path,
        tcp_disabled,
        maxmemory,
        eviction_policy,
        persistence_enabled,
        appendonly,
    })
}

/// Identifies a Redis or Valkey engine from an image reference or command arguments.
pub fn detect_redis_engine(image: Option<&str>, command: &[String]) -> Option<RedisEngine> {
    if let Some(img) = image {
        let lower = img.trim().to_ascii_lowercase();
        // Strip digest (@sha256:...) and tag (:7.4-alpine)
        let without_digest = lower.split('@').next().unwrap_or(&lower);
        let repo = without_digest.split(':').next().unwrap_or(without_digest);
        let leaf = repo.rsplit('/').next().unwrap_or(repo);
        if leaf == "valkey" || repo.contains("/valkey") || leaf.starts_with("valkey-") {
            return Some(RedisEngine::Valkey);
        }
        if leaf == "redis"
            || leaf == "redis-stack"
            || leaf == "redis-stack-server"
            || leaf.starts_with("redis-")
        {
            return Some(RedisEngine::Redis);
        }
    }
    if let Some(first) = command.first() {
        let bin = first.rsplit('/').next().unwrap_or(first);
        if bin.eq_ignore_ascii_case("valkey-server") {
            return Some(RedisEngine::Valkey);
        }
        if bin.eq_ignore_ascii_case("redis-server") {
            return Some(RedisEngine::Redis);
        }
    }
    None
}

fn is_valid_compose_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn clean_yaml_scalar(raw: &str) -> String {
    let t = raw.trim();
    if (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
    {
        t[1..t.len() - 1].to_owned()
    } else {
        t.to_owned()
    }
}

fn strip_inline_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double && (i == 0 || bytes[i - 1].is_ascii_whitespace()) => {
                return &line[..i];
            }
            _ => {}
        }
    }
    line
}

fn parse_flow_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .unwrap_or(trimmed)
        .rsplit_once(']')
        .map(|(head, _)| head)
        .unwrap_or(trimmed);

    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut had_quotes = false;

    for ch in inner.chars() {
        match ch {
            '\'' if !in_double => {
                in_single = !in_single;
                had_quotes = true;
            }
            '"' if !in_single => {
                in_double = !in_double;
                had_quotes = true;
            }
            ',' if !in_single && !in_double => {
                let item = if had_quotes {
                    cur.clone()
                } else {
                    cur.trim().to_owned()
                };
                if had_quotes || !item.is_empty() {
                    out.push(item);
                }
                cur.clear();
                had_quotes = false;
            }
            _ => {
                if in_single || in_double || !ch.is_whitespace() || !cur.is_empty() {
                    cur.push(ch);
                }
            }
        }
    }
    let last = if had_quotes {
        cur
    } else {
        cur.trim().to_owned()
    };
    if had_quotes || !last.is_empty() {
        out.push(last);
    }
    out
}

fn split_shell_like_tokens(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut had_quotes = false;

    for ch in raw.chars() {
        match ch {
            '\'' if !in_double => {
                in_single = !in_single;
                had_quotes = true;
            }
            '"' if !in_single => {
                in_double = !in_double;
                had_quotes = true;
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if had_quotes || !cur.is_empty() {
                    out.push(cur.clone());
                    cur.clear();
                    had_quotes = false;
                }
            }
            _ => cur.push(ch),
        }
    }
    if had_quotes || !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_selfl8py_cache_redis_unix_socket_and_parses_all_fields() {
        let compose = r#"services:
  selfl8-server:
    image: ${SELFL8_IMAGE:-ghcr.io/l8pygit/selfl8py-userbot:latest}
    pull_policy: always
    restart: unless-stopped
    env_file:
      - .env
    environment:
      REDIS_URL: redis+unix:///run/selfl8-cache/redis.sock
      BIND_ADDR: 0.0.0.0:8051
    volumes:
      - plugins_storage:/app/plugins_storage
      - app_data:/data
      - cache_socket:/run/selfl8-cache:ro
    ports:
      - "127.0.0.1:${PORT:-8051}:8051"

  cache:
    image: redis:7.4-alpine
    restart: unless-stopped
    command: ["redis-server", "--port", "0", "--unixsocket", "/data/redis.sock",
              "--unixsocketperm", "777", "--save", "", "--appendonly", "no",
              "--maxmemory", "64mb", "--maxmemory-policy", "allkeys-lru"]
    volumes:
      - cache_socket:/data
    healthcheck:
      test: ["CMD", "redis-cli", "-s", "/data/redis.sock", "ping"]
      interval: 10s

volumes:
  cache_socket:
  plugins_storage:
  app_data:
"#;

        let parsed = parse_compose_file(compose);
        assert_eq!(parsed.service_names(), vec!["selfl8-server", "cache"]);
        assert_eq!(
            parsed.volumes,
            vec!["cache_socket", "plugins_storage", "app_data"]
        );

        let app = &parsed.services[0];
        assert_eq!(app.pull_policy.as_deref(), Some("always"));
        assert_eq!(app.volumes.len(), 3);
        assert!(app.detected_redis.is_none());

        let cache = &parsed.services[1];
        let redis = cache
            .detected_redis
            .as_ref()
            .expect("cache service must be detected as Redis");
        assert_eq!(redis.service_name, "cache");
        assert_eq!(redis.engine, RedisEngine::Redis);
        assert_eq!(redis.connection, RedisConnectionKind::Unix);
        assert!(redis.tcp_disabled);
        assert_eq!(redis.unix_socket_path.as_deref(), Some("/data/redis.sock"));
        assert_eq!(redis.maxmemory.as_deref(), Some("64mb"));
        assert_eq!(redis.eviction_policy.as_deref(), Some("allkeys-lru"));
        assert!(!redis.persistence_enabled);
        assert!(!redis.appendonly);
        assert_eq!(
            cache.healthcheck_test,
            vec!["CMD", "redis-cli", "-s", "/data/redis.sock", "ping"]
        );
    }

    #[test]
    fn detects_valkey_and_arbitrary_service_names() {
        let compose = r#"services:
  session-store:
    image: valkey/valkey:8-alpine
    command: valkey-server --appendonly yes --maxmemory 128mb --maxmemory-policy volatile-lru
  queue:
    image: bitnami/redis:7.2
"#;
        let parsed = parse_compose_file(compose);
        let detected = parsed.detected_redis_services();
        assert_eq!(detected.len(), 2);
        assert_eq!(detected[0].service_name, "session-store");
        assert_eq!(detected[0].engine, RedisEngine::Valkey);
        assert!(detected[0].persistence_enabled);
        assert!(detected[0].appendonly);
        assert_eq!(detected[1].service_name, "queue");
        assert_eq!(detected[1].engine, RedisEngine::Redis);
        assert_eq!(detected[1].connection, RedisConnectionKind::Tcp);
    }
}
