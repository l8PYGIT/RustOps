use std::fmt;

use serde::{Deserialize, Serialize};

use crate::manifest::{RedisConnectionKind, RedisEngine, RedisMode};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedisProvisionRequest {
    pub project_slug: String,
    pub mode: RedisMode,
    pub engine: RedisEngine,
    pub image: String,
    pub connection: RedisConnectionKind,
    pub maxmemory: String,
    pub eviction_policy: String,
    pub persistence: bool,
    pub appendonly: bool,
    #[serde(default)]
    pub rdb_save: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub acl_username: Option<String>,
    #[serde(default)]
    pub database_index: u8,
    #[serde(default)]
    pub unix_socket_path: Option<String>,
    #[serde(default)]
    pub stack_network: Option<String>,
}

impl fmt::Debug for RedisProvisionRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisProvisionRequest")
            .field("project_slug", &self.project_slug)
            .field("mode", &self.mode)
            .field("engine", &self.engine)
            .field("image", &self.image)
            .field("connection", &self.connection)
            .field("maxmemory", &self.maxmemory)
            .field("eviction_policy", &self.eviction_policy)
            .field("persistence", &self.persistence)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedisProvisionedInfo {
    pub container_name: String,
    pub mode: RedisMode,
    pub engine: RedisEngine,
    pub connection: RedisConnectionKind,
    pub host: String,
    pub port: Option<u16>,
    pub unix_socket_path: Option<String>,
    pub volume_name: String,
    pub acl_username: Option<String>,
    pub database_index: u8,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedisInstanceStatus {
    pub container_name: String,
    pub mode: RedisMode,
    pub engine: RedisEngine,
    pub image: Option<String>,
    pub running: bool,
    pub connection: RedisConnectionKind,
    pub host: String,
    pub port: Option<u16>,
    pub unix_socket_path: Option<String>,
    pub volume_name: String,
    pub project_slug: Option<String>,
    pub persistence_enabled: bool,
    pub maxmemory: Option<String>,
    pub eviction_policy: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RedisMetricsSnapshot {
    pub container_name: String,
    pub used_memory_bytes: u64,
    pub peak_memory_bytes: u64,
    pub maxmemory_bytes: u64,
    pub connected_clients: u64,
    pub ops_per_sec: u64,
    pub keyspace_hits: u64,
    pub keyspace_misses: u64,
    pub hit_ratio: f64,
    pub evicted_keys: u64,
    pub expired_keys: u64,
    pub fragmentation_ratio: f64,
    pub uptime_secs: u64,
    pub persistence_status: String,
    pub ping_latency_ms: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedisBackupInfo {
    pub filename: String,
    pub project_slug: String,
    pub container_name: String,
    pub size_bytes: u64,
    pub sha256_hex: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedisOverviewSnapshot {
    pub shared_redis: Option<RedisInstanceStatus>,
    pub dedicated_instances: Vec<RedisInstanceStatus>,
    pub backups: Vec<RedisBackupInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockerVolumeInfo {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
    pub project_slug: Option<String>,
    pub attached_containers: Vec<String>,
    pub mount_paths: Vec<String>,
    pub size_bytes: Option<u64>,
    pub created_at: Option<String>,
    pub backup_count: u32,
    pub last_backup_at: Option<String>,
    pub orphaned: bool,
    pub persistent_protected: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeBackupInfo {
    pub filename: String,
    pub volume_name: String,
    pub project_slug: Option<String>,
    pub size_bytes: u64,
    pub sha256_hex: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeCleanupPreview {
    pub orphaned_volumes: Vec<DockerVolumeInfo>,
    pub reclaimable_bytes: u64,
    pub protected_skipped_count: usize,
}

/// Parses Redis `INFO ALL` output into structured `RedisMetricsSnapshot`.
pub fn parse_redis_info_all(
    container_name: &str,
    raw_info: &str,
    ping_latency_ms: f64,
) -> RedisMetricsSnapshot {
    let mut map = std::collections::HashMap::<&str, &str>::new();
    for line in raw_info.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            map.insert(k.trim(), v.trim());
        }
    }

    let get_u64 = |k: &str| -> u64 { map.get(k).and_then(|v| v.parse().ok()).unwrap_or(0) };
    let get_f64 = |k: &str| -> f64 { map.get(k).and_then(|v| v.parse().ok()).unwrap_or(0.0) };

    let hits = get_u64("keyspace_hits");
    let misses = get_u64("keyspace_misses");
    let total = hits.saturating_add(misses);
    let hit_ratio = if total > 0 {
        ((hits as f64 / total as f64) * 10_000.0).round() / 100.0
    } else {
        0.0
    };

    let aof_enabled = map.get("aof_enabled").copied() == Some("1");
    let rdb_status = map.get("rdb_last_bgsave_status").copied().unwrap_or("ok");
    let rdb_changes = get_u64("rdb_changes_since_last_save");
    let persistence_status = if aof_enabled {
        let aof_st = map
            .get("aof_last_bgrewrite_status")
            .copied()
            .unwrap_or("ok");
        format!("AOF enabled ({aof_st}), RDB ({rdb_status})")
    } else if rdb_changes > 0 || map.contains_key("rdb_last_save_time") {
        format!("RDB ({rdb_status}, {rdb_changes} unsaved)")
    } else {
        "Cache-only (persistence disabled)".to_owned()
    };

    RedisMetricsSnapshot {
        container_name: container_name.to_owned(),
        used_memory_bytes: get_u64("used_memory"),
        peak_memory_bytes: get_u64("used_memory_peak"),
        maxmemory_bytes: get_u64("maxmemory"),
        connected_clients: get_u64("connected_clients"),
        ops_per_sec: get_u64("instantaneous_ops_per_sec"),
        keyspace_hits: hits,
        keyspace_misses: misses,
        hit_ratio,
        evicted_keys: get_u64("evicted_keys"),
        expired_keys: get_u64("expired_keys"),
        fragmentation_ratio: get_f64("mem_fragmentation_ratio"),
        uptime_secs: get_u64("uptime_in_seconds"),
        persistence_status,
        ping_latency_ms: (ping_latency_ms * 100.0).round() / 100.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_redis_info_all_metrics_and_computes_hit_ratio() {
        let sample = r#"# Server
uptime_in_seconds:86400
# Clients
connected_clients:7
# Memory
used_memory:12582912
used_memory_peak:18874368
maxmemory:67108864
mem_fragmentation_ratio:1.18
# Persistence
aof_enabled:0
rdb_changes_since_last_save:0
rdb_last_bgsave_status:ok
# Stats
instantaneous_ops_per_sec:245
keyspace_hits:900
keyspace_misses:100
evicted_keys:4
expired_keys:52
"#;
        let m = parse_redis_info_all("rustops-redis-selfl8", sample, 0.42);
        assert_eq!(m.used_memory_bytes, 12_582_912);
        assert_eq!(m.peak_memory_bytes, 18_874_368);
        assert_eq!(m.maxmemory_bytes, 67_108_864);
        assert_eq!(m.connected_clients, 7);
        assert_eq!(m.ops_per_sec, 245);
        assert_eq!(m.keyspace_hits, 900);
        assert_eq!(m.keyspace_misses, 100);
        assert_eq!(m.hit_ratio, 90.0);
        assert_eq!(m.evicted_keys, 4);
        assert_eq!(m.expired_keys, 52);
        assert_eq!(m.fragmentation_ratio, 1.18);
        assert_eq!(m.uptime_secs, 86400);
        assert_eq!(m.ping_latency_ms, 0.42);
    }
}
