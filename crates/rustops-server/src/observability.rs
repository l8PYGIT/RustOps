use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustops_protocol::{
    AgentOperation, AgentResponse, PROTOCOL_VERSION, ProjectManifest, RpcRequestEnvelope,
    SHARED_DOCKER_NETWORK, parse_compose_file, stack_network_name,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::agent_client::AgentClient;
use crate::crypto::SecretsCipher;
use crate::db::{
    AlertEventRecord, DbPools, MetricSampleRecord, MetricsRepo, NotificationRepo, ProjectRedisRepo,
    ProjectRepo, ServiceHealthPolicyRecord, StackRepo, TopologyLinkRepo, new_id, now_rfc3339,
    parse_utc,
};

pub const ALL_ALERT_EVENTS: &[&str] = &[
    "deployment_succeeded",
    "deployment_failed",
    "rollback_executed",
    "container_stopped_unexpectedly",
    "crash_loop_detected",
    "out_of_memory",
    "disk_space_low",
    "database_unavailable",
    "redis_unavailable",
    "backup_failed",
    "ssl_certificate_expiration",
    "service_recovered",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryDecision {
    Healthy,
    ProjectDegradedOptionalService,
    SuppressedIntentionalStop,
    SuppressedMaintenanceMode,
    SuppressedCrashLoop { restarts: u32 },
    SuppressedMaxRestarts { attempts: u32 },
    RestartWithBackoff { attempt: u32, delay_secs: u64 },
    AlertOnlyAutoRecoverDisabled,
}

/// Pure, deterministic self-healing decision function enforcing:
/// - Never auto-restarts intentionally stopped services or services in maintenance mode
/// - Marks optional dependency failures (e.g. optional Redis) as Degraded without failing main app
/// - Detects OOM & crash loops, applies exponential backoff capped by cooldown_secs, and respects max_restarts
pub fn evaluate_self_healing_decision(
    policy: &ServiceHealthPolicyRecord,
    healthy: bool,
    restart_count: u32,
    recent_recovery_attempts: u32,
) -> RecoveryDecision {
    if healthy {
        return RecoveryDecision::Healthy;
    }
    if policy.intentionally_stopped {
        return RecoveryDecision::SuppressedIntentionalStop;
    }
    if policy.maintenance_mode {
        return RecoveryDecision::SuppressedMaintenanceMode;
    }
    if restart_count >= policy.crash_loop_threshold {
        return RecoveryDecision::SuppressedCrashLoop {
            restarts: restart_count,
        };
    }
    if !policy.auto_recover {
        return if !policy.required {
            RecoveryDecision::ProjectDegradedOptionalService
        } else {
            RecoveryDecision::AlertOnlyAutoRecoverDisabled
        };
    }
    if recent_recovery_attempts >= policy.max_restarts {
        return RecoveryDecision::SuppressedMaxRestarts {
            attempts: recent_recovery_attempts,
        };
    }
    let exp = 1u64
        .checked_shl(recent_recovery_attempts.min(10))
        .unwrap_or(1024);
    let delay_secs = (u64::from(policy.backoff_base_secs).saturating_mul(exp))
        .min(u64::from(policy.cooldown_secs.max(10)));
    RecoveryDecision::RestartWithBackoff {
        attempt: recent_recovery_attempts + 1,
        delay_secs,
    }
}

pub fn severity_rank(sev: &str) -> u8 {
    match sev.trim().to_ascii_lowercase().as_str() {
        "info" => 1,
        "warning" | "warn" => 2,
        "critical" | "error" => 3,
        _ => 2,
    }
}

/// Returns true when running inside automated unit or integration tests so real outbound
/// notifications are never dispatched during test execution.
pub fn is_notification_delivery_suppressed(config_disabled: bool) -> bool {
    if cfg!(test) || config_disabled {
        return true;
    }
    if std::env::var("RUSTOPS_DISABLE_NOTIFICATIONS")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    // Cargo runs integration tests as executables under `target/<profile>/deps/<test>-<hash>`
    // or `target/<profile>/build/.../out/<test>-<hash>`
    if let Ok(exe) = std::env::current_exe() {
        let s = exe.to_string_lossy();
        if s.contains("/target/debug/") || s.contains("/target/release/deps/") {
            let fname = exe.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if fname != "rustops-server" {
                return true;
            }
        }
    }
    false
}

/// Dispatches an alert with deduplication, cooldown suppression, severity filtering, recovery
/// resolution, and strict test-mode suppression (NEVER sends real external notifications in tests).
#[allow(clippy::too_many_arguments)]
pub async fn dispatch_alert_event(
    db: &DbPools,
    cipher: &SecretsCipher,
    config_disabled: bool,
    dedup_key: &str,
    event_type: &str,
    severity: &str,
    project_id: Option<&str>,
    service_name: Option<&str>,
    title: &str,
    message: &str,
) -> Result<AlertEventRecord, String> {
    let now = now_rfc3339();
    let is_recovery = event_type == "service_recovered";

    if is_recovery {
        let resolved = NotificationRepo::resolve_dedup(&db.writer, dedup_key)
            .await
            .unwrap_or(0);
        if resolved == 0 {
            // Nothing was firing for this dedup_key; avoid noisy recovery spam
            let ev = AlertEventRecord {
                id: new_id(),
                dedup_key: dedup_key.to_owned(),
                event_type: event_type.to_owned(),
                severity: "info".to_owned(),
                project_id: project_id.map(str::to_owned),
                service_name: service_name.map(str::to_owned),
                state: "resolved".to_owned(),
                title: title.to_owned(),
                message: message.to_owned(),
                last_sent_at: now.clone(),
                resolved_at: Some(now.clone()),
                delivery_status: "no_active_incident".to_owned(),
                created_at: now,
            };
            return Ok(ev);
        }
    } else if let Ok(Some(prev)) =
        NotificationRepo::latest_firing_for_dedup(&db.reader, dedup_key).await
        && let (Ok(prev_dt), Ok(now_dt)) = (parse_utc(&prev.last_sent_at), parse_utc(&now))
    {
        let elapsed = (now_dt - prev_dt).num_seconds();
        if elapsed < 300 {
            return Ok(AlertEventRecord {
                delivery_status: "deduplicated_cooldown".to_owned(),
                ..prev
            });
        }
    }

    let channels = NotificationRepo::decrypt_matching_channels(&db.reader, cipher, project_id)
        .await
        .map_err(|e| e.to_string())?;

    let suppress_external = is_notification_delivery_suppressed(config_disabled);

    let mut delivered = 0usize;
    let mut suppressed = 0usize;
    let mut failed = 0usize;

    for (ch, cfg) in channels {
        if !ch.events.is_empty() && !ch.events.iter().any(|e| e == event_type) {
            continue;
        }
        if !is_recovery && severity_rank(severity) < severity_rank(&ch.min_severity) {
            continue;
        }
        if suppress_external {
            suppressed += 1;
            continue;
        }
        match send_channel_notification(&ch.kind, &cfg, title, message, severity).await {
            Ok(()) => delivered += 1,
            Err(_) => failed += 1,
        }
    }

    let delivery_status = if suppress_external {
        format!("suppressed_in_test ({suppressed} channel(s) matched)")
    } else if delivered > 0 && failed == 0 {
        format!("delivered ({delivered})")
    } else if delivered > 0 {
        format!("partial ({delivered} ok, {failed} failed)")
    } else if failed > 0 {
        format!("failed ({failed})")
    } else {
        "no_matching_channels".to_owned()
    };

    let record = AlertEventRecord {
        id: new_id(),
        dedup_key: dedup_key.to_owned(),
        event_type: event_type.to_owned(),
        severity: severity.to_owned(),
        project_id: project_id.map(str::to_owned),
        service_name: service_name.map(str::to_owned),
        state: if is_recovery { "resolved" } else { "firing" }.to_owned(),
        title: title.to_owned(),
        message: message.to_owned(),
        last_sent_at: now.clone(),
        resolved_at: is_recovery.then(|| now.clone()),
        delivery_status,
        created_at: now,
    };

    NotificationRepo::record_alert(&db.writer, record)
        .await
        .map_err(|e| e.to_string())
}

async fn send_channel_notification(
    kind: &str,
    cfg: &serde_json::Value,
    title: &str,
    message: &str,
    severity: &str,
) -> Result<(), String> {
    let text = format!("[RustOps {severity}] {title}\n{message}");
    match kind {
        "telegram" => {
            let bot_token = cfg
                .get("bot_token")
                .and_then(|v| v.as_str())
                .ok_or("missing bot_token")?;
            let chat_id = cfg
                .get("chat_id")
                .and_then(|v| v.as_str())
                .ok_or("missing chat_id")?;
            let url = format!("https://api.telegram.org/bot{bot_token}/sendMessage");
            let body = json!({ "chat_id": chat_id, "text": text }).to_string();
            run_curl_json(&url, &body).await
        }
        "discord" => {
            let webhook_url = cfg
                .get("webhook_url")
                .and_then(|v| v.as_str())
                .ok_or("missing webhook_url")?;
            let body = json!({ "content": text }).to_string();
            run_curl_json(webhook_url, &body).await
        }
        "webhook" => {
            let webhook_url = cfg
                .get("url")
                .or_else(|| cfg.get("webhook_url"))
                .and_then(|v| v.as_str())
                .ok_or("missing url")?;
            let body = json!({
                "source": "rustops",
                "severity": severity,
                "title": title,
                "message": message,
            })
            .to_string();
            run_curl_json(webhook_url, &body).await
        }
        "email" => {
            let smtp_url = cfg
                .get("smtp_url")
                .and_then(|v| v.as_str())
                .ok_or("missing smtp_url")?;
            let from = cfg
                .get("from")
                .and_then(|v| v.as_str())
                .ok_or("missing from")?;
            let to = cfg.get("to").and_then(|v| v.as_str()).ok_or("missing to")?;
            let payload = format!(
                "From: {from}\r\nTo: {to}\r\nSubject: [RustOps] {title}\r\n\r\n{message}\r\n"
            );
            let mut child = Command::new("curl")
                .args([
                    "--silent",
                    "--show-error",
                    "--max-time",
                    "10",
                    "--url",
                    smtp_url,
                    "--mail-from",
                    from,
                    "--mail-rcpt",
                    to,
                    "--upload-file",
                    "-",
                ])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
            if let Some(mut stdin) = child.stdin.take() {
                use tokio::io::AsyncWriteExt;
                let _ = stdin.write_all(payload.as_bytes()).await;
            }
            let out = child.wait_with_output().await.map_err(|e| e.to_string())?;
            if out.status.success() {
                Ok(())
            } else {
                Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
            }
        }
        other => Err(format!("unsupported channel kind '{other}'")),
    }
}

async fn run_curl_json(url: &str, json_body: &str) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://127.0.0.1")) {
        return Err("webhook URL must use https://".to_owned());
    }
    let out = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--max-time",
            "10",
            "-H",
            "Content-Type: application/json",
            "-d",
            json_body,
            url,
        ])
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

// ============================================================
// Interactive Dependency Graph & Topology Builder
// ============================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopologyNode {
    pub id: String,
    pub label: String,
    pub kind: String, // "project" | "compose_service" | "postgres" | "redis" | "volume" | "network" | "external"
    pub health: String, // "healthy" | "degraded" | "missing" | "unknown"
    pub project_slug: Option<String>,
    pub stack_slug: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopologyEdge {
    pub from: String,
    pub to: String,
    pub relation: String, // "depends_on" | "database" | "cache" | "mounts" | "network" | "private_link"
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopologyDiagnostic {
    pub severity: String,
    pub code: String,
    pub message: String,
    pub node_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopologyGraph {
    pub nodes: Vec<TopologyNode>,
    pub edges: Vec<TopologyEdge>,
    pub diagnostics: Vec<TopologyDiagnostic>,
}

pub async fn build_topology_graph(db: &DbPools) -> Result<TopologyGraph, String> {
    let projects = ProjectRepo::list(&db.reader)
        .await
        .map_err(|e| e.to_string())?;
    let stacks = StackRepo::list(&db.reader).await.unwrap_or_default();
    let redis_cfgs = ProjectRedisRepo::list_all(&db.reader)
        .await
        .unwrap_or_default();
    let custom_links = TopologyLinkRepo::list_all(&db.reader)
        .await
        .unwrap_or_default();

    let mut nodes: Vec<TopologyNode> = Vec::new();
    let mut node_ids: HashSet<String> = HashSet::new();
    let mut edges: Vec<TopologyEdge> = Vec::new();
    let mut diagnostics: Vec<TopologyDiagnostic> = Vec::new();

    let mut push_node = |n: TopologyNode| {
        if node_ids.insert(n.id.clone()) {
            nodes.push(n);
        }
    };

    for p in &projects {
        let stack = p
            .stack_id
            .as_deref()
            .and_then(|sid| stacks.iter().find(|s| s.id == sid));
        let pnode_id = format!("project:{}", p.slug);
        let p_health = if p
            .active_env_fingerprint
            .as_deref()
            .is_some_and(|f| f.starts_with("stale:"))
        {
            diagnostics.push(TopologyDiagnostic {
                severity: "warning".to_owned(),
                code: "network_drift".to_owned(),
                message: format!(
                    "Project '{}' has pending network/environment configuration drift (redeploy recommended)",
                    p.name
                ),
                node_id: Some(pnode_id.clone()),
            });
            "degraded"
        } else {
            "healthy"
        };
        push_node(TopologyNode {
            id: pnode_id.clone(),
            label: p.name.clone(),
            kind: "project".to_owned(),
            health: p_health.to_owned(),
            project_slug: Some(p.slug.clone()),
            stack_slug: stack.map(|s| s.slug.clone()),
            detail: p.port.map(|pt| format!("port {pt}")),
        });

        // Attach stack / shared network node
        if let Some(st) = stack {
            let net_name = if st.network_mode == "isolated" {
                stack_network_name(&st.slug).unwrap_or_else(|_| SHARED_DOCKER_NETWORK.to_owned())
            } else {
                SHARED_DOCKER_NETWORK.to_owned()
            };
            let net_id = format!("network:{net_name}");
            push_node(TopologyNode {
                id: net_id.clone(),
                label: net_name,
                kind: "network".to_owned(),
                health: "healthy".to_owned(),
                project_slug: None,
                stack_slug: Some(st.slug.clone()),
                detail: Some(format!("Stack {} ({})", st.name, st.network_mode)),
            });
            edges.push(TopologyEdge {
                from: pnode_id.clone(),
                to: net_id,
                relation: "network".to_owned(),
                required: true,
            });
        }

        // Parse repo rustops.toml & docker-compose.yml for services, Redis, Postgres, volumes
        let base_dir = Path::new(&p.working_dir);
        let current_dir = base_dir.join("current");
        let dir = if base_dir.join("rustops.toml").is_file()
            || base_dir.join("docker-compose.yml").is_file()
            || base_dir.join("compose.yml").is_file()
        {
            base_dir
        } else if current_dir.is_dir() {
            &current_dir
        } else {
            base_dir
        };
        let manifest = dir
            .join("rustops.toml")
            .is_file()
            .then(|| fs::read_to_string(dir.join("rustops.toml")).ok())
            .flatten()
            .and_then(|s| ProjectManifest::from_toml_str(&s).ok());

        let uses_managed_pg = matches!(
            p.db_mode.as_str(),
            "shared_postgres" | "dedicated_postgres" | "postgres_shared" | "postgres_dedicated"
        ) || manifest.as_ref().and_then(|m| m.postgres_spec()).is_some();
        let is_dedicated_pg = matches!(
            p.db_mode.as_str(),
            "dedicated_postgres" | "postgres_dedicated"
        );

        if uses_managed_pg {
            let pg_id = if is_dedicated_pg {
                format!("postgres:rustops-pg-{}", p.slug)
            } else {
                "postgres:rustops-postgres".to_owned()
            };
            push_node(TopologyNode {
                id: pg_id.clone(),
                label: if is_dedicated_pg {
                    format!("PostgreSQL ({})", p.slug)
                } else {
                    "PostgreSQL (Shared)".to_owned()
                },
                kind: "postgres".to_owned(),
                health: "healthy".to_owned(),
                project_slug: Some(p.slug.clone()),
                stack_slug: stack.map(|s| s.slug.clone()),
                detail: Some("Private bridge only".to_owned()),
            });
            edges.push(TopologyEdge {
                from: pnode_id.clone(),
                to: pg_id,
                relation: "database".to_owned(),
                required: true,
            });
        }

        for cand in [
            p.compose_file.as_deref().unwrap_or("docker-compose.yml"),
            "docker-compose.yaml",
            "compose.yml",
            "compose.yaml",
        ] {
            let cf = dir.join(cand);
            if cf.is_file()
                && let Ok(text) = fs::read_to_string(cf)
            {
                let parsed = parse_compose_file(&text);
                for svc in &parsed.services {
                    let kind = if svc.detected_redis.is_some() {
                        "redis"
                    } else {
                        "compose_service"
                    };
                    let sid = format!("{kind}:{}:{}", p.slug, svc.name);
                    push_node(TopologyNode {
                        id: sid.clone(),
                        label: if svc.detected_redis.is_some() {
                            format!("Redis ({})", svc.name)
                        } else {
                            svc.name.clone()
                        },
                        kind: kind.to_owned(),
                        health: "healthy".to_owned(),
                        project_slug: Some(p.slug.clone()),
                        stack_slug: stack.map(|s| s.slug.clone()),
                        detail: svc.image.clone(),
                    });
                    edges.push(TopologyEdge {
                        from: pnode_id.clone(),
                        to: sid.clone(),
                        relation: if svc.detected_redis.is_some() {
                            "cache".to_owned()
                        } else {
                            "depends_on".to_owned()
                        },
                        required: svc.detected_redis.is_none(),
                    });
                    for v in &svc.volumes {
                        if let Some((vol_name, _)) = v.split_once(':')
                            && !vol_name.starts_with('.')
                            && !vol_name.starts_with('/')
                        {
                            let vid = format!("volume:{}:{vol_name}", p.slug);
                            push_node(TopologyNode {
                                id: vid.clone(),
                                label: vol_name.to_owned(),
                                kind: "volume".to_owned(),
                                health: "healthy".to_owned(),
                                project_slug: Some(p.slug.clone()),
                                stack_slug: None,
                                detail: Some(v.clone()),
                            });
                            edges.push(TopologyEdge {
                                from: sid.clone(),
                                to: vid,
                                relation: "mounts".to_owned(),
                                required: true,
                            });
                        }
                    }
                }
                break;
            }
        }

        // Managed Redis config
        if let Some(rcfg) = redis_cfgs
            .iter()
            .find(|r| r.project_id == p.id && r.enabled)
            && rcfg.mode != "existing"
        {
            let rid = format!("redis:{}:{}", rcfg.mode, p.slug);
            push_node(TopologyNode {
                id: rid.clone(),
                label: format!("{} ({})", rcfg.engine, rcfg.mode),
                kind: "redis".to_owned(),
                health: "healthy".to_owned(),
                project_slug: Some(p.slug.clone()),
                stack_slug: stack.map(|s| s.slug.clone()),
                detail: Some(format!("maxmemory={}", rcfg.maxmemory)),
            });
            edges.push(TopologyEdge {
                from: pnode_id.clone(),
                to: rid,
                relation: "cache".to_owned(),
                required: rcfg.required,
            });
        }
    }

    // Selective private links configured by operator (without auto-attaching sidecars)
    for link in custom_links {
        if let Some(src) = projects.iter().find(|p| p.id == link.source_project_id) {
            let from_id = format!("project:{}", src.slug);
            let to_id = format!("{}:{}", link.target_kind, link.target_ref);
            if !node_ids.contains(&to_id) {
                diagnostics.push(TopologyDiagnostic {
                    severity: "warning".to_owned(),
                    code: "missing_dependency".to_owned(),
                    message: format!(
                        "Project '{}' references private target '{}' which is not currently present",
                        src.name, to_id
                    ),
                    node_id: Some(from_id.clone()),
                });
            }
            edges.push(TopologyEdge {
                from: from_id,
                to: to_id,
                relation: "private_link".to_owned(),
                required: false,
            });
        }
    }

    Ok(TopologyGraph {
        nodes,
        edges,
        diagnostics,
    })
}

/// Spawns a single bounded background observability supervisor (60s tick, 100% cancellable)
/// that collects host metrics into SQLite, compacts/prunes old buckets, and checks low disk space.
pub fn spawn_observability_supervisor(
    db: DbPools,
    agent: Arc<dyn AgentClient>,
    cipher: SecretsCipher,
    disable_external_notifications: bool,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick_count: u64 = 0;
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => {
                    tick_count += 1;
                    let now_epoch = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs() as i64;

                    if let Ok(AgentResponse::HostInfo(info)) = agent
                        .call(RpcRequestEnvelope {
                            version: PROTOCOL_VERSION,
                            request_id: format!("obs-{now_epoch}"),
                            actor: "system".to_owned(),
                            timeout_secs: Some(10),
                            operation: AgentOperation::HostInfo,
                        })
                        .await
                    {
                        let mem_used = info
                            .mem_total_bytes
                            .saturating_sub(info.mem_available_bytes);
                        let disk_pct = if info.disk_root_total_bytes > 0 {
                            (info.disk_root_used_bytes as f64 / info.disk_root_total_bytes as f64)
                                * 100.0
                        } else {
                            0.0
                        };
                        let _ = MetricsRepo::insert(
                            &db.writer,
                            &MetricSampleRecord {
                                scope: "host".to_owned(),
                                entity_id: "local".to_owned(),
                                bucket_secs: 60,
                                ts_epoch: now_epoch,
                                cpu_pct: 0.0,
                                mem_bytes: mem_used as i64,
                                swap_bytes: info.swap_used_bytes as i64,
                                disk_pct: (disk_pct * 10.0).round() / 10.0,
                                net_rx_bytes: 0,
                                net_tx_bytes: 0,
                                restarts: 0,
                                deploy_duration_ms: 0,
                                availability_pct: 100.0,
                                db_connections: 0,
                                redis_hit_rate: 0.0,
                            },
                        )
                        .await;

                        if disk_pct >= 90.0 {
                            let _ = dispatch_alert_event(
                                &db,
                                &cipher,
                                disable_external_notifications,
                                "host:disk_space_low",
                                "disk_space_low",
                                "critical",
                                None,
                                None,
                                "Host disk space critically low",
                                &format!("Root filesystem usage is at {disk_pct:.1}%"),
                            )
                            .await;
                        }
                    }

                    // Hourly retention compaction (30-day default retention)
                    if tick_count.is_multiple_of(60) {
                        let _ = MetricsRepo::compact_and_prune(&db.writer, now_epoch, 30).await;
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_policy(required: bool, auto_recover: bool) -> ServiceHealthPolicyRecord {
        ServiceHealthPolicyRecord {
            id: "p1".to_owned(),
            project_id: "proj1".to_owned(),
            service_name: "cache".to_owned(),
            probe_kind: "redis_ping".to_owned(),
            probe_target: "container:rustops-selfl8-cache-1".to_owned(),
            required,
            auto_recover,
            max_restarts: 3,
            backoff_base_secs: 10,
            cooldown_secs: 300,
            crash_loop_threshold: 5,
            maintenance_mode: false,
            intentionally_stopped: false,
            updated_at: now_rfc3339(),
        }
    }

    #[test]
    fn self_healing_never_restarts_intentionally_stopped_or_maintenance_and_degrades_optional() {
        let mut pol = sample_policy(false, true);
        pol.intentionally_stopped = true;
        assert_eq!(
            evaluate_self_healing_decision(&pol, false, 0, 0),
            RecoveryDecision::SuppressedIntentionalStop
        );

        pol.intentionally_stopped = false;
        pol.maintenance_mode = true;
        assert_eq!(
            evaluate_self_healing_decision(&pol, false, 0, 0),
            RecoveryDecision::SuppressedMaintenanceMode
        );

        pol.maintenance_mode = false;
        assert_eq!(
            evaluate_self_healing_decision(&pol, false, 0, 0),
            RecoveryDecision::RestartWithBackoff {
                attempt: 1,
                delay_secs: 10
            }
        );
        assert_eq!(
            evaluate_self_healing_decision(&pol, false, 1, 2),
            RecoveryDecision::RestartWithBackoff {
                attempt: 3,
                delay_secs: 40
            }
        );
        assert_eq!(
            evaluate_self_healing_decision(&pol, false, 1, 3),
            RecoveryDecision::SuppressedMaxRestarts { attempts: 3 }
        );
        assert_eq!(
            evaluate_self_healing_decision(&pol, false, 5, 0),
            RecoveryDecision::SuppressedCrashLoop { restarts: 5 }
        );

        let optional_no_auto = sample_policy(false, false);
        assert_eq!(
            evaluate_self_healing_decision(&optional_no_auto, false, 0, 0),
            RecoveryDecision::ProjectDegradedOptionalService
        );
    }
}
