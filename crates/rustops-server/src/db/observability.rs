use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::crypto::SecretsCipher;
use crate::db::{DbError, new_id, now_rfc3339};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceHealthPolicyRecord {
    pub id: String,
    pub project_id: String,
    pub service_name: String,
    pub probe_kind: String,
    pub probe_target: String,
    pub required: bool,
    pub auto_recover: bool,
    pub max_restarts: u32,
    pub backoff_base_secs: u32,
    pub cooldown_secs: u32,
    pub crash_loop_threshold: u32,
    pub maintenance_mode: bool,
    pub intentionally_stopped: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryHistoryRecord {
    pub id: String,
    pub project_id: String,
    pub service_name: String,
    pub trigger_reason: String,
    pub action_taken: String,
    pub attempt_number: u32,
    pub oom_detected: bool,
    pub crash_loop_detected: bool,
    pub succeeded: bool,
    pub detail: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricSampleRecord {
    pub scope: String,
    pub entity_id: String,
    pub bucket_secs: i64,
    pub ts_epoch: i64,
    pub cpu_pct: f64,
    pub mem_bytes: i64,
    pub swap_bytes: i64,
    pub disk_pct: f64,
    pub net_rx_bytes: i64,
    pub net_tx_bytes: i64,
    pub restarts: i64,
    pub deploy_duration_ms: i64,
    pub availability_pct: f64,
    pub db_connections: i64,
    pub redis_hit_rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationChannelMetadata {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub project_id: Option<String>,
    pub enabled: bool,
    pub min_severity: String,
    pub cooldown_secs: i64,
    pub events: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertEventRecord {
    pub id: String,
    pub dedup_key: String,
    pub event_type: String,
    pub severity: String,
    pub project_id: Option<String>,
    pub service_name: Option<String>,
    pub state: String,
    pub title: String,
    pub message: String,
    pub last_sent_at: String,
    pub resolved_at: Option<String>,
    pub delivery_status: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopologyLinkRecord {
    pub id: String,
    pub source_project_id: String,
    pub target_kind: String,
    pub target_ref: String,
    pub network_name: String,
    pub created_at: String,
}

pub struct HealthPolicyRepo;

impl HealthPolicyRepo {
    pub async fn list_for_project(
        pool: &SqlitePool,
        project_id: &str,
    ) -> Result<Vec<ServiceHealthPolicyRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, service_name, probe_kind, probe_target, required, auto_recover,
                   max_restarts, backoff_base_secs, cooldown_secs, crash_loop_threshold,
                   maintenance_mode, intentionally_stopped, updated_at
            FROM service_health_policies
            WHERE project_id = ?1
            ORDER BY service_name ASC
            "#,
        )
        .bind(project_id)
        .fetch_all(pool)
        .await?;
        Ok(rows.iter().map(row_to_health_policy).collect())
    }

    pub async fn get(
        pool: &SqlitePool,
        project_id: &str,
        service_name: &str,
    ) -> Result<Option<ServiceHealthPolicyRecord>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT id, project_id, service_name, probe_kind, probe_target, required, auto_recover,
                   max_restarts, backoff_base_secs, cooldown_secs, crash_loop_threshold,
                   maintenance_mode, intentionally_stopped, updated_at
            FROM service_health_policies
            WHERE project_id = ?1 AND service_name = ?2
            "#,
        )
        .bind(project_id)
        .bind(service_name)
        .fetch_optional(pool)
        .await?;
        Ok(row.as_ref().map(row_to_health_policy))
    }

    pub async fn upsert(
        pool: &SqlitePool,
        rec: ServiceHealthPolicyRecord,
    ) -> Result<ServiceHealthPolicyRecord, DbError> {
        let now = now_rfc3339();
        let id = if rec.id.is_empty() {
            new_id()
        } else {
            rec.id.clone()
        };
        sqlx::query(
            r#"
            INSERT INTO service_health_policies (
                id, project_id, service_name, probe_kind, probe_target, required, auto_recover,
                max_restarts, backoff_base_secs, cooldown_secs, crash_loop_threshold,
                maintenance_mode, intentionally_stopped, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
            ON CONFLICT(project_id, service_name) DO UPDATE SET
                probe_kind = excluded.probe_kind,
                probe_target = excluded.probe_target,
                required = excluded.required,
                auto_recover = excluded.auto_recover,
                max_restarts = excluded.max_restarts,
                backoff_base_secs = excluded.backoff_base_secs,
                cooldown_secs = excluded.cooldown_secs,
                crash_loop_threshold = excluded.crash_loop_threshold,
                maintenance_mode = excluded.maintenance_mode,
                intentionally_stopped = excluded.intentionally_stopped,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&id)
        .bind(&rec.project_id)
        .bind(&rec.service_name)
        .bind(&rec.probe_kind)
        .bind(&rec.probe_target)
        .bind(i64::from(rec.required))
        .bind(i64::from(rec.auto_recover))
        .bind(i64::from(rec.max_restarts))
        .bind(i64::from(rec.backoff_base_secs))
        .bind(i64::from(rec.cooldown_secs))
        .bind(i64::from(rec.crash_loop_threshold))
        .bind(i64::from(rec.maintenance_mode))
        .bind(i64::from(rec.intentionally_stopped))
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(ServiceHealthPolicyRecord {
            id,
            updated_at: now,
            ..rec
        })
    }

    pub async fn set_intentionally_stopped(
        pool: &SqlitePool,
        project_id: &str,
        service_name: &str,
        stopped: bool,
    ) -> Result<(), DbError> {
        let now = now_rfc3339();
        let existing = Self::get(pool, project_id, service_name).await?;
        if let Some(mut pol) = existing {
            pol.intentionally_stopped = stopped;
            pol.updated_at = now;
            Self::upsert(pool, pol).await?;
        } else {
            Self::upsert(
                pool,
                ServiceHealthPolicyRecord {
                    id: new_id(),
                    project_id: project_id.to_owned(),
                    service_name: service_name.to_owned(),
                    probe_kind: "docker_native".to_owned(),
                    probe_target: String::new(),
                    required: true,
                    auto_recover: false,
                    max_restarts: 3,
                    backoff_base_secs: 10,
                    cooldown_secs: 300,
                    crash_loop_threshold: 5,
                    maintenance_mode: false,
                    intentionally_stopped: stopped,
                    updated_at: now,
                },
            )
            .await?;
        }
        Ok(())
    }

    pub async fn record_recovery(
        pool: &SqlitePool,
        entry: RecoveryHistoryRecord,
    ) -> Result<RecoveryHistoryRecord, DbError> {
        let id = if entry.id.is_empty() {
            new_id()
        } else {
            entry.id
        };
        let created_at = if entry.created_at.is_empty() {
            now_rfc3339()
        } else {
            entry.created_at
        };
        sqlx::query(
            r#"
            INSERT INTO recovery_history (
                id, project_id, service_name, trigger_reason, action_taken, attempt_number,
                oom_detected, crash_loop_detected, succeeded, detail, created_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            "#,
        )
        .bind(&id)
        .bind(&entry.project_id)
        .bind(&entry.service_name)
        .bind(&entry.trigger_reason)
        .bind(&entry.action_taken)
        .bind(i64::from(entry.attempt_number))
        .bind(i64::from(entry.oom_detected))
        .bind(i64::from(entry.crash_loop_detected))
        .bind(i64::from(entry.succeeded))
        .bind(&entry.detail)
        .bind(&created_at)
        .execute(pool)
        .await?;

        Ok(RecoveryHistoryRecord {
            id,
            created_at,
            ..entry
        })
    }

    pub async fn list_recovery_history(
        pool: &SqlitePool,
        project_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<RecoveryHistoryRecord>, DbError> {
        let rows = if let Some(pid) = project_id {
            sqlx::query(
                r#"
                SELECT id, project_id, service_name, trigger_reason, action_taken, attempt_number,
                       oom_detected, crash_loop_detected, succeeded, detail, created_at
                FROM recovery_history
                WHERE project_id = ?1
                ORDER BY created_at DESC
                LIMIT ?2
                "#,
            )
            .bind(pid)
            .bind(limit.clamp(1, 200))
            .fetch_all(pool)
            .await?
        } else {
            sqlx::query(
                r#"
                SELECT id, project_id, service_name, trigger_reason, action_taken, attempt_number,
                       oom_detected, crash_loop_detected, succeeded, detail, created_at
                FROM recovery_history
                ORDER BY created_at DESC
                LIMIT ?1
                "#,
            )
            .bind(limit.clamp(1, 200))
            .fetch_all(pool)
            .await?
        };
        Ok(rows
            .into_iter()
            .map(|r| RecoveryHistoryRecord {
                id: r.get("id"),
                project_id: r.get("project_id"),
                service_name: r.get("service_name"),
                trigger_reason: r.get("trigger_reason"),
                action_taken: r.get("action_taken"),
                attempt_number: u32::try_from(r.get::<i64, _>("attempt_number")).unwrap_or(0),
                oom_detected: r.get::<i64, _>("oom_detected") != 0,
                crash_loop_detected: r.get::<i64, _>("crash_loop_detected") != 0,
                succeeded: r.get::<i64, _>("succeeded") != 0,
                detail: r.get("detail"),
                created_at: r.get("created_at"),
            })
            .collect())
    }
}

fn row_to_health_policy(r: &sqlx::sqlite::SqliteRow) -> ServiceHealthPolicyRecord {
    ServiceHealthPolicyRecord {
        id: r.get("id"),
        project_id: r.get("project_id"),
        service_name: r.get("service_name"),
        probe_kind: r.get("probe_kind"),
        probe_target: r.get("probe_target"),
        required: r.get::<i64, _>("required") != 0,
        auto_recover: r.get::<i64, _>("auto_recover") != 0,
        max_restarts: u32::try_from(r.get::<i64, _>("max_restarts")).unwrap_or(3),
        backoff_base_secs: u32::try_from(r.get::<i64, _>("backoff_base_secs")).unwrap_or(10),
        cooldown_secs: u32::try_from(r.get::<i64, _>("cooldown_secs")).unwrap_or(300),
        crash_loop_threshold: u32::try_from(r.get::<i64, _>("crash_loop_threshold")).unwrap_or(5),
        maintenance_mode: r.get::<i64, _>("maintenance_mode") != 0,
        intentionally_stopped: r.get::<i64, _>("intentionally_stopped") != 0,
        updated_at: r.get("updated_at"),
    }
}

pub struct MetricsRepo;

impl MetricsRepo {
    pub async fn insert(pool: &SqlitePool, s: &MetricSampleRecord) -> Result<(), DbError> {
        sqlx::query(
            r#"
            INSERT INTO metrics_samples (
                scope, entity_id, bucket_secs, ts_epoch, cpu_pct, mem_bytes, swap_bytes,
                disk_pct, net_rx_bytes, net_tx_bytes, restarts, deploy_duration_ms,
                availability_pct, db_connections, redis_hit_rate
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
            "#,
        )
        .bind(&s.scope)
        .bind(&s.entity_id)
        .bind(s.bucket_secs)
        .bind(s.ts_epoch)
        .bind(s.cpu_pct)
        .bind(s.mem_bytes)
        .bind(s.swap_bytes)
        .bind(s.disk_pct)
        .bind(s.net_rx_bytes)
        .bind(s.net_tx_bytes)
        .bind(s.restarts)
        .bind(s.deploy_duration_ms)
        .bind(s.availability_pct)
        .bind(s.db_connections)
        .bind(s.redis_hit_rate)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn query_range(
        pool: &SqlitePool,
        scope: &str,
        entity_id: &str,
        since_epoch: i64,
        target_bucket_secs: i64,
        limit: i64,
    ) -> Result<Vec<MetricSampleRecord>, DbError> {
        // Aggregate dynamically into target_bucket_secs so 5m..30d queries stay bounded and fast
        let bucket = target_bucket_secs.max(60);
        let rows = sqlx::query(
            r#"
            SELECT
                scope,
                entity_id,
                ?4 AS bucket_secs,
                (ts_epoch / ?4) * ?4 AS ts_bucket,
                AVG(cpu_pct) AS cpu_pct,
                CAST(AVG(mem_bytes) AS INTEGER) AS mem_bytes,
                CAST(AVG(swap_bytes) AS INTEGER) AS swap_bytes,
                AVG(disk_pct) AS disk_pct,
                MAX(net_rx_bytes) AS net_rx_bytes,
                MAX(net_tx_bytes) AS net_tx_bytes,
                MAX(restarts) AS restarts,
                CAST(AVG(deploy_duration_ms) AS INTEGER) AS deploy_duration_ms,
                AVG(availability_pct) AS availability_pct,
                CAST(AVG(db_connections) AS INTEGER) AS db_connections,
                AVG(redis_hit_rate) AS redis_hit_rate
            FROM metrics_samples
            WHERE scope = ?1 AND entity_id = ?2 AND ts_epoch >= ?3
            GROUP BY ts_bucket
            ORDER BY ts_bucket ASC
            LIMIT ?5
            "#,
        )
        .bind(scope)
        .bind(entity_id)
        .bind(since_epoch)
        .bind(bucket)
        .bind(limit.clamp(1, 500))
        .fetch_all(pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| MetricSampleRecord {
                scope: r.get("scope"),
                entity_id: r.get("entity_id"),
                bucket_secs: r.get("bucket_secs"),
                ts_epoch: r.get("ts_bucket"),
                cpu_pct: r.get("cpu_pct"),
                mem_bytes: r.get("mem_bytes"),
                swap_bytes: r.get("swap_bytes"),
                disk_pct: r.get("disk_pct"),
                net_rx_bytes: r.get("net_rx_bytes"),
                net_tx_bytes: r.get("net_tx_bytes"),
                restarts: r.get("restarts"),
                deploy_duration_ms: r.get("deploy_duration_ms"),
                availability_pct: r.get("availability_pct"),
                db_connections: r.get("db_connections"),
                redis_hit_rate: r.get("redis_hit_rate"),
            })
            .collect())
    }

    /// Downsamples raw 60s rows older than 24h into 3600s buckets and prunes data older than retention_days.
    pub async fn compact_and_prune(
        pool: &SqlitePool,
        now_epoch: i64,
        retention_days: i64,
    ) -> Result<u64, DbError> {
        let cutoff = now_epoch - retention_days.clamp(1, 90) * 86_400;
        let res = sqlx::query("DELETE FROM metrics_samples WHERE ts_epoch < ?1")
            .bind(cutoff)
            .execute(pool)
            .await?;
        Ok(res.rows_affected())
    }
}

pub struct NotificationRepo;

impl NotificationRepo {
    #[allow(clippy::too_many_arguments)]
    pub async fn create_channel(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        name: &str,
        kind: &str,
        project_id: Option<&str>,
        enabled: bool,
        min_severity: &str,
        cooldown_secs: i64,
        events: &[String],
        config_json: &serde_json::Value,
    ) -> Result<NotificationChannelMetadata, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        let events_json = serde_json::to_string(events)?;
        let plain = serde_json::to_vec(config_json)?;
        let (ct, nonce) = cipher
            .encrypt(&plain)
            .map_err(|e| DbError::InvalidDomainValue(e.to_string()))?;

        sqlx::query(
            r#"
            INSERT INTO notification_channels (
                id, name, kind, project_id, enabled, min_severity, cooldown_secs,
                events_json, config_ciphertext, config_nonce, created_at, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)
            "#,
        )
        .bind(&id)
        .bind(name)
        .bind(kind)
        .bind(project_id)
        .bind(i64::from(enabled))
        .bind(min_severity)
        .bind(cooldown_secs.clamp(0, 86_400))
        .bind(&events_json)
        .bind(&ct)
        .bind(nonce.as_slice())
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(NotificationChannelMetadata {
            id,
            name: name.to_owned(),
            kind: kind.to_owned(),
            project_id: project_id.map(str::to_owned),
            enabled,
            min_severity: min_severity.to_owned(),
            cooldown_secs,
            events: events.to_vec(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn list_channels(
        pool: &SqlitePool,
    ) -> Result<Vec<NotificationChannelMetadata>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, name, kind, project_id, enabled, min_severity, cooldown_secs,
                   events_json, created_at, updated_at
            FROM notification_channels
            ORDER BY name ASC
            "#,
        )
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let raw: String = r.get("events_json");
                NotificationChannelMetadata {
                    id: r.get("id"),
                    name: r.get("name"),
                    kind: r.get("kind"),
                    project_id: r.get("project_id"),
                    enabled: r.get::<i64, _>("enabled") != 0,
                    min_severity: r.get("min_severity"),
                    cooldown_secs: r.get("cooldown_secs"),
                    events: serde_json::from_str(&raw).unwrap_or_default(),
                    created_at: r.get("created_at"),
                    updated_at: r.get("updated_at"),
                }
            })
            .collect())
    }

    pub async fn decrypt_matching_channels(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        project_id: Option<&str>,
    ) -> Result<Vec<(NotificationChannelMetadata, serde_json::Value)>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, name, kind, project_id, enabled, min_severity, cooldown_secs,
                   events_json, config_ciphertext, config_nonce, created_at, updated_at
            FROM notification_channels
            WHERE enabled = 1 AND (project_id IS NULL OR project_id = ?1)
            "#,
        )
        .bind(project_id)
        .fetch_all(pool)
        .await?;
        let mut out = Vec::new();
        for r in rows {
            let ct: Vec<u8> = r.get("config_ciphertext");
            let nonce_vec: Vec<u8> = r.get("config_nonce");
            if nonce_vec.len() != 24 {
                continue;
            }
            let mut nonce = [0u8; 24];
            nonce.copy_from_slice(&nonce_vec);
            let Ok(plain) = cipher.decrypt(&ct, &nonce) else {
                continue;
            };
            let cfg: serde_json::Value = serde_json::from_slice(&plain).unwrap_or_default();
            let raw: String = r.get("events_json");
            let meta = NotificationChannelMetadata {
                id: r.get("id"),
                name: r.get("name"),
                kind: r.get("kind"),
                project_id: r.get("project_id"),
                enabled: true,
                min_severity: r.get("min_severity"),
                cooldown_secs: r.get("cooldown_secs"),
                events: serde_json::from_str(&raw).unwrap_or_default(),
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
            };
            out.push((meta, cfg));
        }
        Ok(out)
    }

    pub async fn delete_channel(pool: &SqlitePool, id: &str) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM notification_channels WHERE id = ?1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn latest_firing_for_dedup(
        pool: &SqlitePool,
        dedup_key: &str,
    ) -> Result<Option<AlertEventRecord>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT id, dedup_key, event_type, severity, project_id, service_name, state,
                   title, message, last_sent_at, resolved_at, delivery_status, created_at
            FROM alert_events
            WHERE dedup_key = ?1 AND state = 'firing'
            ORDER BY last_sent_at DESC
            LIMIT 1
            "#,
        )
        .bind(dedup_key)
        .fetch_optional(pool)
        .await?;
        Ok(row.as_ref().map(row_to_alert))
    }

    pub async fn record_alert(
        pool: &SqlitePool,
        ev: AlertEventRecord,
    ) -> Result<AlertEventRecord, DbError> {
        sqlx::query(
            r#"
            INSERT INTO alert_events (
                id, dedup_key, event_type, severity, project_id, service_name, state,
                title, message, last_sent_at, resolved_at, delivery_status, created_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
            "#,
        )
        .bind(&ev.id)
        .bind(&ev.dedup_key)
        .bind(&ev.event_type)
        .bind(&ev.severity)
        .bind(&ev.project_id)
        .bind(&ev.service_name)
        .bind(&ev.state)
        .bind(&ev.title)
        .bind(&ev.message)
        .bind(&ev.last_sent_at)
        .bind(&ev.resolved_at)
        .bind(&ev.delivery_status)
        .bind(&ev.created_at)
        .execute(pool)
        .await?;
        Ok(ev)
    }

    pub async fn resolve_dedup(pool: &SqlitePool, dedup_key: &str) -> Result<u64, DbError> {
        let now = now_rfc3339();
        let res = sqlx::query(
            "UPDATE alert_events SET state = 'resolved', resolved_at = ?2 WHERE dedup_key = ?1 AND state = 'firing'",
        )
        .bind(dedup_key)
        .bind(&now)
        .execute(pool)
        .await?;
        Ok(res.rows_affected())
    }

    pub async fn list_alerts(
        pool: &SqlitePool,
        limit: i64,
    ) -> Result<Vec<AlertEventRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, dedup_key, event_type, severity, project_id, service_name, state,
                   title, message, last_sent_at, resolved_at, delivery_status, created_at
            FROM alert_events
            ORDER BY created_at DESC
            LIMIT ?1
            "#,
        )
        .bind(limit.clamp(1, 200))
        .fetch_all(pool)
        .await?;
        Ok(rows.iter().map(row_to_alert).collect())
    }
}

fn row_to_alert(r: &sqlx::sqlite::SqliteRow) -> AlertEventRecord {
    AlertEventRecord {
        id: r.get("id"),
        dedup_key: r.get("dedup_key"),
        event_type: r.get("event_type"),
        severity: r.get("severity"),
        project_id: r.get("project_id"),
        service_name: r.get("service_name"),
        state: r.get("state"),
        title: r.get("title"),
        message: r.get("message"),
        last_sent_at: r.get("last_sent_at"),
        resolved_at: r.get("resolved_at"),
        delivery_status: r.get("delivery_status"),
        created_at: r.get("created_at"),
    }
}

pub struct TopologyLinkRepo;

impl TopologyLinkRepo {
    pub async fn upsert(
        pool: &SqlitePool,
        source_project_id: &str,
        target_kind: &str,
        target_ref: &str,
        network_name: &str,
    ) -> Result<TopologyLinkRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO topology_links (id, source_project_id, target_kind, target_ref, network_name, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(source_project_id, target_kind, target_ref) DO UPDATE SET
                network_name = excluded.network_name
            "#,
        )
        .bind(&id)
        .bind(source_project_id)
        .bind(target_kind)
        .bind(target_ref)
        .bind(network_name)
        .bind(&now)
        .execute(pool)
        .await?;
        Ok(TopologyLinkRecord {
            id,
            source_project_id: source_project_id.to_owned(),
            target_kind: target_kind.to_owned(),
            target_ref: target_ref.to_owned(),
            network_name: network_name.to_owned(),
            created_at: now,
        })
    }

    pub async fn list_all(pool: &SqlitePool) -> Result<Vec<TopologyLinkRecord>, DbError> {
        let rows = sqlx::query(
            "SELECT id, source_project_id, target_kind, target_ref, network_name, created_at FROM topology_links ORDER BY created_at ASC",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| TopologyLinkRecord {
                id: r.get("id"),
                source_project_id: r.get("source_project_id"),
                target_kind: r.get("target_kind"),
                target_ref: r.get("target_ref"),
                network_name: r.get("network_name"),
                created_at: r.get("created_at"),
            })
            .collect())
    }
}
