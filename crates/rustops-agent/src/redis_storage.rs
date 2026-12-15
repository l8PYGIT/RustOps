use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use bollard::Docker;
use bollard::container::ListContainersOptions;
use bollard::volume::{ListVolumesOptions, RemoveVolumeOptions};
use rustops_protocol::{
    DockerVolumeInfo, RedisBackupInfo, RedisConnectionKind, RedisEngine, RedisInstanceStatus,
    RedisMetricsSnapshot, RedisMode, RedisOverviewSnapshot, RedisProvisionRequest,
    RedisProvisionedInfo, RpcError, RpcErrorCode, SHARED_DOCKER_NETWORK, SHARED_REDIS_HOST,
    SHARED_REDIS_PORT, VolumeBackupInfo, VolumeCleanupPreview, parse_redis_info_all,
};
use sha2::{Digest, Sha256};
use tokio::process::Command;

use crate::deploy::validate_compose_security;
use crate::infra::{ensure_shared_network, ensure_stack_network};
use crate::policy_engine::PolicyEngine;

pub fn dedicated_redis_container_name(project_slug: &str) -> String {
    format!("rustops-redis-{}", project_slug.replace('_', "-"))
}

pub fn dedicated_redis_volume_name(project_slug: &str) -> String {
    format!("rustops_redis_{}", project_slug.replace('-', "_"))
}

pub fn unix_redis_socket_volume_name(project_slug: &str) -> String {
    format!("rustops_redis_sock_{}", project_slug.replace('-', "_"))
}

pub fn resolve_redis_backup_dir(policy: &PolicyEngine) -> PathBuf {
    let base = policy
        .config()
        .adopt_boundaries
        .allow_compose_roots
        .first()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/srv/rustops"));
    base.join("backups").join("redis")
}

pub fn resolve_volume_backup_dir(policy: &PolicyEngine) -> PathBuf {
    let base = policy
        .config()
        .adopt_boundaries
        .allow_compose_roots
        .first()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/srv/rustops"));
    base.join("backups").join("volumes")
}

fn validate_safe_ident(val: &str, field: &str) -> Result<(), RpcError> {
    let t = val.trim();
    if t.is_empty()
        || t.len() > 128
        || t.starts_with('-')
        || t.contains("..")
        || !t
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("invalid {field} '{val}'"),
        });
    }
    Ok(())
}

/// Generates a secure, private-by-default Docker Compose definition for Dedicated, Unix Socket,
/// or Shared Managed Redis / Valkey. Never publishes public host ports.
pub fn build_managed_redis_compose(req: &RedisProvisionRequest) -> String {
    let is_shared = req.mode == RedisMode::Shared;
    let is_unix = req.mode == RedisMode::Unix || req.connection == RedisConnectionKind::Unix;
    let container_name = if is_shared {
        SHARED_REDIS_HOST.to_owned()
    } else {
        dedicated_redis_container_name(&req.project_slug)
    };
    let data_vol = if is_shared {
        "rustops_shared_redis_data".to_owned()
    } else {
        dedicated_redis_volume_name(&req.project_slug)
    };
    let sock_vol = unix_redis_socket_volume_name(&req.project_slug);
    let server_bin = match req.engine {
        RedisEngine::Redis => "redis-server",
        RedisEngine::Valkey => "valkey-server",
    };
    let cli_bin = match req.engine {
        RedisEngine::Redis => "redis-cli",
        RedisEngine::Valkey => "valkey-cli",
    };

    let mut cmd_args: Vec<String> = vec![
        server_bin.to_owned(),
        "--maxmemory".to_owned(),
        req.maxmemory.clone(),
        "--maxmemory-policy".to_owned(),
        req.eviction_policy.clone(),
    ];

    if is_unix && !is_shared {
        let sock_path = req
            .unix_socket_path
            .as_deref()
            .unwrap_or("/run/rustops-redis/redis.sock");
        cmd_args.extend([
            "--port".to_owned(),
            "0".to_owned(),
            "--unixsocket".to_owned(),
            sock_path.to_owned(),
            "--unixsocketperm".to_owned(),
            "770".to_owned(),
        ]);
    } else {
        cmd_args.extend(["--port".to_owned(), SHARED_REDIS_PORT.to_string()]);
        if let Some(pw) = req.password.as_deref().filter(|s| !s.is_empty())
            && !is_shared
        {
            cmd_args.extend(["--requirepass".to_owned(), pw.to_owned()]);
        }
    }

    if req.persistence {
        cmd_args.extend([
            "--appendonly".to_owned(),
            if req.appendonly { "yes" } else { "no" }.to_owned(),
        ]);
        if let Some(rdb) = req
            .rdb_save
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cmd_args.extend(["--save".to_owned(), rdb.to_owned()]);
        } else {
            cmd_args.extend(["--save".to_owned(), "900 1".to_owned()]);
        }
    } else {
        cmd_args.extend([
            "--save".to_owned(),
            String::new(),
            "--appendonly".to_owned(),
            "no".to_owned(),
        ]);
    }

    let cmd_json = serde_json::to_string(&cmd_args).unwrap_or_else(|_| "[]".to_owned());

    let health_cmd = if is_unix && !is_shared {
        let sock_path = req
            .unix_socket_path
            .as_deref()
            .unwrap_or("/run/rustops-redis/redis.sock");
        serde_json::to_string(&vec!["CMD", cli_bin, "-s", sock_path, "ping"])
            .unwrap_or_else(|_| "[]".to_owned())
    } else {
        serde_json::to_string(&vec!["CMD", cli_bin, "ping"]).unwrap_or_else(|_| "[]".to_owned())
    };

    let target_net = if is_shared {
        SHARED_DOCKER_NETWORK
    } else {
        req.stack_network
            .as_deref()
            .unwrap_or(SHARED_DOCKER_NETWORK)
    };

    let mut volumes_block = format!("      - \"{data_vol}:/data\"\n");
    let mut top_volumes = format!("volumes:\n  {data_vol}:\n    name: {data_vol}\n");
    if is_unix && !is_shared {
        let sock_dir = req
            .unix_socket_path
            .as_deref()
            .and_then(|p| p.rsplit_once('/').map(|(d, _)| d))
            .unwrap_or("/run/rustops-redis");
        volumes_block.push_str(&format!("      - \"{sock_vol}:{sock_dir}\"\n"));
        top_volumes.push_str(&format!("  {sock_vol}:\n    name: {sock_vol}\n"));
    }

    format!(
        "services:\n  redis:\n    container_name: {container_name}\n    image: {}\n    restart: unless-stopped\n    command: {cmd_json}\n    volumes:\n{volumes_block}    healthcheck:\n      test: {health_cmd}\n      interval: 10s\n      timeout: 3s\n      retries: 3\n    networks:\n      {target_net}:\n        aliases:\n          - {container_name}\n\n{top_volumes}\nnetworks:\n  {target_net}:\n    external: true\n",
        req.image
    )
}

pub async fn provision_redis(
    policy: &PolicyEngine,
    req: &RedisProvisionRequest,
) -> Result<RedisProvisionedInfo, RpcError> {
    validate_safe_ident(&req.project_slug, "project_slug")?;
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "Redis provisioning denied in strict-deny fallback mode".to_owned(),
        });
    }

    if let Some(stack_net) = req.stack_network.as_deref() {
        ensure_stack_network(stack_net).await?;
    } else {
        ensure_shared_network().await?;
    }

    let compose = build_managed_redis_compose(req);
    validate_compose_security(&compose)?;

    let is_shared = req.mode == RedisMode::Shared;
    let is_unix = req.mode == RedisMode::Unix || req.connection == RedisConnectionKind::Unix;
    let container_name = if is_shared {
        SHARED_REDIS_HOST.to_owned()
    } else {
        dedicated_redis_container_name(&req.project_slug)
    };
    let volume_name = if is_shared {
        "rustops_shared_redis_data".to_owned()
    } else if is_unix {
        unix_redis_socket_volume_name(&req.project_slug)
    } else {
        dedicated_redis_volume_name(&req.project_slug)
    };

    let base_dir = policy
        .config()
        .adopt_boundaries
        .allow_compose_roots
        .first()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/srv/rustops"));
    let infra_dir = base_dir.join("infra").join(&container_name);
    fs::create_dir_all(&infra_dir).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed creating redis infra dir: {err}"),
    })?;
    let compose_path = infra_dir.join("docker-compose.yml");
    fs::write(&compose_path, &compose).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed writing redis compose file: {err}"),
    })?;
    let _ = fs::set_permissions(&compose_path, fs::Permissions::from_mode(0o600));

    let out = Command::new("docker")
        .args([
            "compose",
            "-p",
            &container_name,
            "-f",
            &compose_path.display().to_string(),
            "up",
            "-d",
            "--remove-orphans",
        ])
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed launching managed Redis container: {err}"),
        })?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("managed Redis startup failed: {stderr}"),
        });
    }

    // For Shared Redis, enforce per-project ACL isolation (key prefix + non-dangerous commands)
    if is_shared
        && let (Some(acl_user), Some(pw)) = (req.acl_username.as_deref(), req.password.as_deref())
    {
        let key_pattern = format!("~{}:*", req.project_slug);
        let pass_arg = format!(">{pw}");
        let _ = Command::new("docker")
            .args([
                "exec",
                &container_name,
                "redis-cli",
                "ACL",
                "SETUSER",
                acl_user,
                "on",
                &pass_arg,
                &key_pattern,
                "+@read",
                "+@write",
                "+@connection",
                "+@keyspace",
                "-@dangerous",
            ])
            .output()
            .await;
    }

    Ok(RedisProvisionedInfo {
        container_name: container_name.clone(),
        mode: req.mode,
        engine: req.engine,
        connection: if is_unix && !is_shared {
            RedisConnectionKind::Unix
        } else {
            RedisConnectionKind::Tcp
        },
        host: container_name.clone(),
        port: if is_unix && !is_shared {
            None
        } else {
            Some(SHARED_REDIS_PORT)
        },
        unix_socket_path: if is_unix && !is_shared {
            Some(
                req.unix_socket_path
                    .clone()
                    .unwrap_or_else(|| "/run/rustops-redis/redis.sock".to_owned()),
            )
        } else {
            None
        },
        volume_name,
        acl_username: req.acl_username.clone(),
        database_index: req.database_index,
        detail: format!(
            "Provisioned {} {} ({}) privately without public host ports",
            req.mode.as_str(),
            req.engine.as_str(),
            container_name
        ),
    })
}

pub async fn inspect_redis_overview(
    policy: &PolicyEngine,
) -> Result<RedisOverviewSnapshot, RpcError> {
    let mut shared_redis = None;
    let mut dedicated_instances = Vec::new();

    if let Ok(docker) = Docker::connect_with_local_defaults()
        && let Ok(containers) = docker
            .list_containers(Some(ListContainersOptions::<String> {
                all: true,
                ..Default::default()
            }))
            .await
    {
        for c in containers {
            let cname = c
                .names
                .as_deref()
                .and_then(|n| n.first())
                .map(|s| s.trim_start_matches('/').to_owned())
                .unwrap_or_default();
            if cname != SHARED_REDIS_HOST && !cname.starts_with("rustops-redis-") {
                continue;
            }
            let running = c.state.as_deref() == Some("running");
            let engine = if c
                .image
                .as_deref()
                .is_some_and(|i| i.to_ascii_lowercase().contains("valkey"))
            {
                RedisEngine::Valkey
            } else {
                RedisEngine::Redis
            };
            let is_shared = cname == SHARED_REDIS_HOST;
            let slug = (!is_shared)
                .then(|| cname.strip_prefix("rustops-redis-").map(str::to_owned))
                .flatten();
            let status = RedisInstanceStatus {
                container_name: cname.clone(),
                mode: if is_shared {
                    RedisMode::Shared
                } else {
                    RedisMode::Dedicated
                },
                engine,
                image: c.image,
                running,
                connection: RedisConnectionKind::Tcp,
                host: cname.clone(),
                port: Some(SHARED_REDIS_PORT),
                unix_socket_path: None,
                volume_name: if is_shared {
                    "rustops_shared_redis_data".to_owned()
                } else {
                    dedicated_redis_volume_name(slug.as_deref().unwrap_or("app"))
                },
                project_slug: slug,
                persistence_enabled: false,
                maxmemory: None,
                eviction_policy: None,
            };
            if is_shared {
                shared_redis = Some(status);
            } else {
                dedicated_instances.push(status);
            }
        }
    }

    let backups = list_redis_backups(policy);
    Ok(RedisOverviewSnapshot {
        shared_redis,
        dedicated_instances,
        backups,
    })
}

pub async fn inspect_redis_metrics(
    container_name: &str,
    unix_socket_path: Option<&str>,
    password: Option<&str>,
) -> Result<RedisMetricsSnapshot, RpcError> {
    validate_safe_ident(container_name, "container_name")?;
    let t0 = Instant::now();
    let mut ping_cmd = Command::new("docker");
    ping_cmd.args(["exec", container_name, "redis-cli"]);
    if let Some(sock) = unix_socket_path {
        ping_cmd.args(["-s", sock]);
    }
    if let Some(pw) = password.filter(|s| !s.is_empty()) {
        ping_cmd.env("REDISCLI_AUTH", pw);
    }
    ping_cmd.arg("ping");
    let ping_out = ping_cmd.output().await.map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed executing redis-cli ping: {err}"),
    })?;
    let latency_ms = t0.elapsed().as_secs_f64() * 1000.0;
    if !ping_out.status.success() {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "redis ping failed on '{container_name}': {}",
                String::from_utf8_lossy(&ping_out.stderr).trim()
            ),
        });
    }

    let mut info_cmd = Command::new("docker");
    info_cmd.args(["exec", container_name, "redis-cli"]);
    if let Some(sock) = unix_socket_path {
        info_cmd.args(["-s", sock]);
    }
    if let Some(pw) = password.filter(|s| !s.is_empty()) {
        info_cmd.env("REDISCLI_AUTH", pw);
    }
    info_cmd.args(["INFO", "ALL"]);
    let info_out = info_cmd.output().await.map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed executing redis-cli INFO ALL: {err}"),
    })?;
    let raw = String::from_utf8_lossy(&info_out.stdout);
    Ok(parse_redis_info_all(container_name, &raw, latency_ms))
}

pub async fn test_redis_connection(
    target: &str,
    unix_socket_path: Option<&str>,
    password: Option<&str>,
) -> Result<(bool, f64, String), RpcError> {
    let t0 = Instant::now();
    if let Some(container) = target.strip_prefix("container:") {
        validate_safe_ident(container, "container")?;
        let mut cmd = Command::new("docker");
        cmd.args(["exec", container, "redis-cli"]);
        if let Some(sock) = unix_socket_path {
            cmd.args(["-s", sock]);
        }
        if let Some(pw) = password.filter(|s| !s.is_empty()) {
            cmd.env("REDISCLI_AUTH", pw);
        }
        cmd.arg("ping");
        let out = cmd.output().await.map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("redis connection test failed: {err}"),
        })?;
        let ms = (t0.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let ok = out.status.success() && stdout.eq_ignore_ascii_case("PONG");
        return Ok((
            ok,
            ms,
            if ok {
                format!("PONG from {container} in {ms:.2}ms")
            } else {
                format!(
                    "Redis test failed: {} {}",
                    stdout,
                    String::from_utf8_lossy(&out.stderr).trim()
                )
            },
        ));
    }

    // Direct TCP host:port probe
    let clean = target
        .strip_prefix("redis://")
        .or_else(|| target.strip_prefix("rediss://"))
        .unwrap_or(target);
    let host_port = clean
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(clean)
        .split('/')
        .next()
        .unwrap_or(clean);
    match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::net::TcpStream::connect(host_port),
    )
    .await
    {
        Ok(Ok(_)) => {
            let ms = (t0.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
            Ok((true, ms, format!("Connected to {host_port} in {ms:.2}ms")))
        }
        Ok(Err(err)) => Ok((false, 0.0, format!("Connection refused/failed: {err}"))),
        Err(_) => Ok((false, 0.0, "Connection test timed out after 5s".to_owned())),
    }
}

pub async fn rotate_redis_password(
    container_name: &str,
    acl_username: Option<&str>,
    new_password: &str,
    mode: RedisMode,
) -> Result<String, RpcError> {
    validate_safe_ident(container_name, "container_name")?;
    if new_password.len() < 12 {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "new Redis password must be at least 12 characters".to_owned(),
        });
    }
    let user = if mode == RedisMode::Shared {
        acl_username.unwrap_or("default")
    } else {
        "default"
    };
    let pass_arg = format!(">{new_password}");
    let out = Command::new("docker")
        .args([
            "exec",
            container_name,
            "redis-cli",
            "ACL",
            "SETUSER",
            user,
            "resetpass",
            &pass_arg,
            "on",
        ])
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed rotating Redis password: {err}"),
        })?;
    if !out.status.success() {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "ACL password rotation failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        });
    }
    Ok(format!(
        "Rotated Redis credentials for user '{user}' on {container_name}"
    ))
}

pub async fn backup_redis(
    policy: &PolicyEngine,
    project_slug: &str,
    container_name: &str,
    volume_name: &str,
    password: Option<&str>,
) -> Result<RedisBackupInfo, RpcError> {
    validate_safe_ident(project_slug, "project_slug")?;
    validate_safe_ident(container_name, "container_name")?;
    validate_safe_ident(volume_name, "volume_name")?;

    // Trigger BGSAVE best-effort before archiving volume
    let mut bgsave = Command::new("docker");
    bgsave.args(["exec", container_name, "redis-cli"]);
    if let Some(pw) = password.filter(|s| !s.is_empty()) {
        bgsave.env("REDISCLI_AUTH", pw);
    }
    bgsave.arg("SAVE");
    let _ = bgsave.output().await;

    let backup_dir = resolve_redis_backup_dir(policy);
    fs::create_dir_all(&backup_dir).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed creating redis backup dir: {err}"),
    })?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let filename = format!("{project_slug}__{container_name}__{ts}.tar.gz");
    let dest = backup_dir.join(&filename);
    let (size_bytes, sha256_hex) = archive_volume_to_file(volume_name, &dest).await?;

    Ok(RedisBackupInfo {
        filename,
        project_slug: project_slug.to_owned(),
        container_name: container_name.to_owned(),
        size_bytes,
        sha256_hex,
        created_at: ts.to_string(),
    })
}

pub async fn restore_redis(
    policy: &PolicyEngine,
    container_name: &str,
    volume_name: &str,
    backup_filename: &str,
) -> Result<String, RpcError> {
    validate_safe_ident(container_name, "container_name")?;
    validate_safe_ident(volume_name, "volume_name")?;
    validate_safe_ident(backup_filename, "backup_filename")?;

    let src = resolve_redis_backup_dir(policy).join(backup_filename);
    if !src.is_file() {
        return Err(RpcError {
            code: RpcErrorCode::NotFound,
            message: format!("Redis backup '{backup_filename}' not found"),
        });
    }
    let _ = Command::new("docker")
        .args(["stop", container_name])
        .output()
        .await;
    restore_volume_from_file(volume_name, &src).await?;
    let _ = Command::new("docker")
        .args(["start", container_name])
        .output()
        .await;

    Ok(format!(
        "Restored Redis backup '{backup_filename}' into {volume_name} and restarted {container_name}"
    ))
}

pub fn delete_redis_backup(policy: &PolicyEngine, filename: &str) -> Result<(), RpcError> {
    validate_safe_ident(filename, "filename")?;
    let path = resolve_redis_backup_dir(policy).join(filename);
    if !path.is_file() {
        return Err(RpcError {
            code: RpcErrorCode::NotFound,
            message: format!("Redis backup '{filename}' not found"),
        });
    }
    fs::remove_file(&path).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed deleting Redis backup: {err}"),
    })
}

fn list_redis_backups(policy: &PolicyEngine) -> Vec<RedisBackupInfo> {
    let dir = resolve_redis_backup_dir(policy);
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let parts: Vec<&str> = fname.split("__").collect();
        if parts.len() < 3 {
            continue;
        }
        let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let ts = parts[2].trim_end_matches(".tar.gz").to_owned();
        out.push(RedisBackupInfo {
            filename: fname.to_owned(),
            project_slug: parts[0].to_owned(),
            container_name: parts[1].to_owned(),
            size_bytes,
            sha256_hex: String::new(),
            created_at: ts,
        });
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    out
}

/// Returns true if a Docker volume holds persistent database/application state and must NEVER
/// be auto-deleted during redeployment or careless pruning.
pub fn is_persistent_protected_volume(name: &str, attached: &[String]) -> bool {
    if !attached.is_empty() {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.starts_with("rustops_pg_")
        || lower.starts_with("rustops_shared_pg")
        || lower.starts_with("rustops_sqlite_")
        || lower.starts_with("rustops_redis_")
        || lower.starts_with("rustops_shared_redis")
        || lower.ends_with("_data")
        || lower.ends_with("_pgdata")
        || lower.ends_with("_storage")
        || lower.contains("postgres")
        || lower.contains("sqlite")
}

pub async fn list_volumes(
    policy: &PolicyEngine,
    known_project_slugs: &[String],
) -> Result<(Vec<DockerVolumeInfo>, Vec<VolumeBackupInfo>), RpcError> {
    let backups = list_volume_backups(policy);
    let mut backup_stats: HashMap<String, (u32, String)> = HashMap::new();
    for b in &backups {
        let entry = backup_stats
            .entry(b.volume_name.clone())
            .or_insert_with(|| (0, b.created_at.clone()));
        entry.0 += 1;
        if b.created_at > entry.1 {
            entry.1 = b.created_at.clone();
        }
    }

    let Ok(docker) = Docker::connect_with_local_defaults() else {
        return Ok((Vec::new(), backups));
    };

    // Map volume_name -> (attached_containers, mount_paths, inferred_slug)
    type VolumeMountTuple = (Vec<String>, Vec<String>, Option<String>);
    let mut vol_mounts: HashMap<String, VolumeMountTuple> = HashMap::new();
    if let Ok(containers) = docker
        .list_containers(Some(ListContainersOptions::<String> {
            all: true,
            ..Default::default()
        }))
        .await
    {
        for c in containers {
            let cname = c
                .names
                .as_deref()
                .and_then(|n| n.first())
                .map(|s| s.trim_start_matches('/').to_owned())
                .unwrap_or_default();
            let comp_proj = c
                .labels
                .as_ref()
                .and_then(|l| l.get("com.docker.compose.project"))
                .and_then(|p| p.strip_prefix("rustops-"))
                .map(str::to_owned);
            for m in c.mounts.unwrap_or_default() {
                if let Some(vname) = m.name {
                    let e = vol_mounts
                        .entry(vname)
                        .or_insert_with(|| (Vec::new(), Vec::new(), None));
                    if !cname.is_empty() && !e.0.contains(&cname) {
                        e.0.push(cname.clone());
                    }
                    if let Some(dest) = m.destination
                        && !e.1.contains(&dest)
                    {
                        e.1.push(dest);
                    }
                    if e.2.is_none() && comp_proj.is_some() {
                        e.2 = comp_proj.clone();
                    }
                }
            }
        }
    }

    let vol_resp = docker
        .list_volumes(Some(ListVolumesOptions::<String>::default()))
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed listing docker volumes: {err}"),
        })?;

    let mut volumes = Vec::new();
    for v in vol_resp.volumes.unwrap_or_default() {
        let name = v.name;
        let (attached, mounts, mut slug) = vol_mounts
            .remove(&name)
            .unwrap_or_else(|| (Vec::new(), Vec::new(), None));
        if slug.is_none() {
            slug = infer_volume_project_slug(&name, known_project_slugs);
        }
        let (backup_count, last_backup_at) = backup_stats
            .get(&name)
            .map(|(c, ts)| (*c, Some(ts.clone())))
            .unwrap_or((0, None));
        let size_bytes = v
            .usage_data
            .and_then(|u| (u.size >= 0).then_some(u.size as u64));
        let orphaned = attached.is_empty();
        let persistent_protected = is_persistent_protected_volume(&name, &attached);

        volumes.push(DockerVolumeInfo {
            name,
            driver: v.driver,
            mountpoint: v.mountpoint,
            project_slug: slug,
            attached_containers: attached,
            mount_paths: mounts,
            size_bytes,
            created_at: v.created_at,
            backup_count,
            last_backup_at,
            orphaned,
            persistent_protected,
        });
    }
    volumes.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((volumes, backups))
}

fn infer_volume_project_slug(volume_name: &str, known_slugs: &[String]) -> Option<String> {
    for prefix in [
        "rustops_pg_",
        "rustops_sqlite_",
        "rustops_redis_sock_",
        "rustops_redis_",
        "rustops-",
    ] {
        if let Some(rest) = volume_name.strip_prefix(prefix) {
            for slug in known_slugs {
                if rest == slug
                    || rest == slug.replace('-', "_")
                    || rest.starts_with(&format!("{slug}_"))
                    || rest.starts_with(&format!("{}_", slug.replace('-', "_")))
                {
                    return Some(slug.clone());
                }
            }
        }
    }
    None
}

pub async fn preview_volume_cleanup(
    policy: &PolicyEngine,
    known_project_slugs: &[String],
) -> Result<VolumeCleanupPreview, RpcError> {
    let (all, _) = list_volumes(policy, known_project_slugs).await?;
    let mut orphaned_volumes = Vec::new();
    let mut reclaimable_bytes = 0u64;
    let mut protected_skipped_count = 0usize;

    for v in all {
        if v.orphaned {
            if v.persistent_protected {
                protected_skipped_count += 1;
            } else {
                reclaimable_bytes = reclaimable_bytes.saturating_add(v.size_bytes.unwrap_or(0));
                orphaned_volumes.push(v);
            }
        }
    }

    Ok(VolumeCleanupPreview {
        orphaned_volumes,
        reclaimable_bytes,
        protected_skipped_count,
    })
}

pub async fn prune_orphaned_volumes(
    policy: &PolicyEngine,
    volume_names: &[String],
) -> Result<(Vec<String>, Vec<String>, u64), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "volume pruning denied in strict-deny fallback mode".to_owned(),
        });
    }
    let (all, _) = list_volumes(policy, &[]).await?;
    let requested: HashSet<&str> = volume_names.iter().map(String::as_str).collect();
    let docker = Docker::connect_with_local_defaults().map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("docker unavailable: {err}"),
    })?;

    let mut removed = Vec::new();
    let mut skipped_protected = Vec::new();
    let mut reclaimed = 0u64;

    for v in all {
        if !requested.contains(v.name.as_str()) {
            continue;
        }
        if !v.orphaned || v.persistent_protected {
            skipped_protected.push(v.name);
            continue;
        }
        if docker
            .remove_volume(&v.name, Some(RemoveVolumeOptions { force: false }))
            .await
            .is_ok()
        {
            reclaimed = reclaimed.saturating_add(v.size_bytes.unwrap_or(0));
            removed.push(v.name);
        }
    }

    Ok((removed, skipped_protected, reclaimed))
}

pub async fn backup_volume(
    policy: &PolicyEngine,
    volume_name: &str,
    project_slug: Option<&str>,
) -> Result<VolumeBackupInfo, RpcError> {
    validate_safe_ident(volume_name, "volume_name")?;
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "volume backup denied in strict-deny fallback mode".to_owned(),
        });
    }
    let dir = resolve_volume_backup_dir(policy);
    fs::create_dir_all(&dir).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed creating volume backup dir: {err}"),
    })?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let slug_part = project_slug.unwrap_or("unassigned");
    let filename = format!("{slug_part}__{volume_name}__{ts}.tar.gz");
    let dest = dir.join(&filename);
    let (size_bytes, sha256_hex) = archive_volume_to_file(volume_name, &dest).await?;

    Ok(VolumeBackupInfo {
        filename,
        volume_name: volume_name.to_owned(),
        project_slug: project_slug.map(str::to_owned),
        size_bytes,
        sha256_hex,
        created_at: ts.to_string(),
    })
}

pub async fn restore_volume(
    policy: &PolicyEngine,
    volume_name: &str,
    backup_filename: &str,
) -> Result<String, RpcError> {
    validate_safe_ident(volume_name, "volume_name")?;
    validate_safe_ident(backup_filename, "backup_filename")?;
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "volume restore denied in strict-deny fallback mode".to_owned(),
        });
    }
    let src = resolve_volume_backup_dir(policy).join(backup_filename);
    if !src.is_file() {
        return Err(RpcError {
            code: RpcErrorCode::NotFound,
            message: format!("volume backup '{backup_filename}' not found"),
        });
    }
    restore_volume_from_file(volume_name, &src).await?;
    Ok(format!(
        "Restored backup '{backup_filename}' into volume '{volume_name}'"
    ))
}

pub async fn migrate_volume(
    policy: &PolicyEngine,
    source_volume: &str,
    target_volume: &str,
) -> Result<String, RpcError> {
    validate_safe_ident(source_volume, "source_volume")?;
    validate_safe_ident(target_volume, "target_volume")?;
    if source_volume == target_volume {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "source and target volume must be different".to_owned(),
        });
    }
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "volume migration denied in strict-deny fallback mode".to_owned(),
        });
    }
    let _ = Command::new("docker")
        .args(["volume", "create", target_volume])
        .output()
        .await;
    let out = Command::new("docker")
        .args([
            "run",
            "--rm",
            "-v",
            &format!("{source_volume}:/src:ro"),
            "-v",
            &format!("{target_volume}:/dst:rw"),
            "alpine:3",
            "sh",
            "-c",
            "cp -a /src/. /dst/",
        ])
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed migrating volume: {err}"),
        })?;
    if !out.status.success() {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "volume migration failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        });
    }
    Ok(format!(
        "Copied volume data from '{source_volume}' to '{target_volume}' (source preserved)"
    ))
}

async fn archive_volume_to_file(volume_name: &str, dest: &Path) -> Result<(u64, String), RpcError> {
    let out = Command::new("docker")
        .args([
            "run",
            "--rm",
            "-v",
            &format!("{volume_name}:/src:ro"),
            "alpine:3",
            "tar",
            "-czf",
            "-",
            "-C",
            "/src",
            ".",
        ])
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed archiving volume '{volume_name}': {err}"),
        })?;
    if !out.status.success() {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "volume archive failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        });
    }
    fs::write(dest, &out.stdout).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed writing backup archive: {err}"),
    })?;
    let _ = fs::set_permissions(dest, fs::Permissions::from_mode(0o600));
    let mut hasher = Sha256::new();
    hasher.update(&out.stdout);
    let sha = format!("{:x}", hasher.finalize());
    Ok((out.stdout.len() as u64, sha))
}

async fn restore_volume_from_file(volume_name: &str, src: &Path) -> Result<(), RpcError> {
    use tokio::io::AsyncWriteExt;
    let bytes = fs::read(src).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed reading backup archive: {err}"),
    })?;
    let mut child = Command::new("docker")
        .args([
            "run",
            "--rm",
            "-i",
            "-v",
            &format!("{volume_name}:/dst:rw"),
            "alpine:3",
            "tar",
            "-xzf",
            "-",
            "-C",
            "/dst",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed spawning volume restore container: {err}"),
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&bytes).await.map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed streaming backup archive: {err}"),
        })?;
    }
    let out = child.wait_with_output().await.map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed waiting for volume restore: {err}"),
    })?;
    if !out.status.success() {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "volume restore failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        });
    }
    Ok(())
}

fn list_volume_backups(policy: &PolicyEngine) -> Vec<VolumeBackupInfo> {
    let dir = resolve_volume_backup_dir(policy);
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let parts: Vec<&str> = fname.split("__").collect();
        if parts.len() < 3 {
            continue;
        }
        let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let ts = parts[2].trim_end_matches(".tar.gz").to_owned();
        out.push(VolumeBackupInfo {
            filename: fname.to_owned(),
            volume_name: parts[1].to_owned(),
            project_slug: (parts[0] != "unassigned").then(|| parts[0].to_owned()),
            size_bytes,
            sha256_hex: String::new(),
            created_at: ts,
        });
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_redis_compose_is_private_and_supports_unix_valkey_and_dedicated_tcp() {
        let unix_req = RedisProvisionRequest {
            project_slug: "selfl8".to_owned(),
            mode: RedisMode::Unix,
            engine: RedisEngine::Redis,
            image: "redis:7.4-alpine".to_owned(),
            connection: RedisConnectionKind::Unix,
            maxmemory: "64mb".to_owned(),
            eviction_policy: "allkeys-lru".to_owned(),
            persistence: false,
            appendonly: false,
            rdb_save: None,
            password: None,
            acl_username: None,
            database_index: 0,
            unix_socket_path: Some("/run/rustops-redis/redis.sock".to_owned()),
            stack_network: Some("rustops-stack-loopy".to_owned()),
        };
        let yaml = build_managed_redis_compose(&unix_req);
        assert!(validate_compose_security(&yaml).is_ok());
        assert!(
            !yaml.contains("ports:"),
            "Redis must NEVER expose public host ports by default"
        );
        assert!(yaml.contains("\"--port\",\"0\""));
        assert!(yaml.contains("\"--unixsocket\",\"/run/rustops-redis/redis.sock\""));
        assert!(yaml.contains("\"--maxmemory\",\"64mb\""));
        assert!(yaml.contains("rustops_redis_sock_selfl8"));

        let valkey_req = RedisProvisionRequest {
            project_slug: "shop".to_owned(),
            mode: RedisMode::Dedicated,
            engine: RedisEngine::Valkey,
            image: "valkey/valkey:8-alpine".to_owned(),
            connection: RedisConnectionKind::Tcp,
            maxmemory: "128mb".to_owned(),
            eviction_policy: "volatile-lru".to_owned(),
            persistence: true,
            appendonly: true,
            rdb_save: Some("300 10".to_owned()),
            password: Some("strongpassword123".to_owned()),
            acl_username: None,
            database_index: 0,
            unix_socket_path: None,
            stack_network: None,
        };
        let vyaml = build_managed_redis_compose(&valkey_req);
        assert!(validate_compose_security(&vyaml).is_ok());
        assert!(vyaml.contains("valkey-server"));
        assert!(vyaml.contains("valkey-cli"));
        assert!(vyaml.contains("\"--appendonly\",\"yes\""));
        assert!(!vyaml.contains("ports:"));
    }

    #[test]
    fn protects_persistent_database_and_app_volumes_from_pruning() {
        assert!(is_persistent_protected_volume("rustops_pg_selfl8", &[]));
        assert!(is_persistent_protected_volume("rustops_sqlite_bot", &[]));
        assert!(is_persistent_protected_volume(
            "selfl8_plugins_storage",
            &[]
        ));
        assert!(is_persistent_protected_volume("selfl8_app_data", &[]));
        assert!(is_persistent_protected_volume(
            "ephemeral_tmp",
            &["app-1".to_owned()]
        ));
        assert!(!is_persistent_protected_volume(
            "unused_build_cache_xyz",
            &[]
        ));
    }
}
