use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use rustops_protocol::{
    AgentOperation, AgentResponse, PROTOCOL_VERSION, ProjectServiceActionKind, RpcRequestEnvelope,
};
use serde::Deserialize;
use serde_json::json;

use crate::api::services::map_rpc_error;
use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{
    AuditRepo, HealthPolicyRepo, MetricSampleRecord, MetricsRepo, NewAuditEntry, NotificationRepo,
    ProjectRepo, RecoveryHistoryRecord, ServiceHealthPolicyRecord, TopologyLinkRepo, new_id,
    now_rfc3339,
};
use crate::observability::{
    ALL_ALERT_EVENTS, build_topology_graph, dispatch_alert_event, evaluate_self_healing_decision,
};

#[derive(Debug, Deserialize)]
pub struct UpsertHealthPolicyRequest {
    #[serde(default = "default_probe_kind")]
    pub probe_kind: String,
    #[serde(default)]
    pub probe_target: String,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub auto_recover: bool,
    #[serde(default = "default_max_restarts")]
    pub max_restarts: u32,
    #[serde(default = "default_backoff")]
    pub backoff_base_secs: u32,
    #[serde(default = "default_cooldown")]
    pub cooldown_secs: u32,
    #[serde(default = "default_crash_loop")]
    pub crash_loop_threshold: u32,
    #[serde(default)]
    pub maintenance_mode: bool,
}

fn default_probe_kind() -> String {
    "docker_native".to_owned()
}
fn default_true() -> bool {
    true
}
fn default_max_restarts() -> u32 {
    3
}
fn default_backoff() -> u32 {
    10
}
fn default_cooldown() -> u32 {
    300
}
fn default_crash_loop() -> u32 {
    5
}

#[derive(Debug, Default, Deserialize)]
pub struct MetricsRangeQuery {
    #[serde(default = "default_scope")]
    pub scope: String,
    #[serde(default = "default_entity")]
    pub entity_id: String,
    #[serde(default = "default_range")]
    pub range: String, // "5m" | "1h" | "6h" | "24h" | "7d" | "30d"
}

fn default_scope() -> String {
    "host".to_owned()
}
fn default_entity() -> String {
    "local".to_owned()
}
fn default_range() -> String {
    "1h".to_owned()
}

#[derive(Debug, Deserialize)]
pub struct CreateNotificationChannelRequest {
    pub name: String,
    pub kind: String, // "telegram" | "discord" | "webhook" | "email"
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_severity")]
    pub min_severity: String,
    #[serde(default = "default_cooldown_i64")]
    pub cooldown_secs: i64,
    #[serde(default)]
    pub events: Vec<String>,
    pub config: serde_json::Value,
}

fn default_severity() -> String {
    "warning".to_owned()
}
fn default_cooldown_i64() -> i64 {
    300
}

#[derive(Debug, Deserialize)]
pub struct DispatchTestAlertRequest {
    #[serde(default = "default_test_event")]
    pub event_type: String,
    #[serde(default = "default_severity")]
    pub severity: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub service_name: Option<String>,
    #[serde(default)]
    pub dedup_key: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

fn default_test_event() -> String {
    "deployment_succeeded".to_owned()
}

#[derive(Debug, Deserialize)]
pub struct ConnectTopologyRequest {
    pub source_project: String,
    pub target_kind: String, // "project" | "postgres" | "redis" | "external"
    pub target_ref: String,
    #[serde(default)]
    pub network_name: Option<String>,
}

// ============================================================
// Health & Self-Healing Endpoints
// ============================================================

pub async fn list_project_health_policies(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, "project not found"))?;

    let policies = HealthPolicyRepo::list_for_project(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    let history = HealthPolicyRepo::list_recovery_history(&state.db.reader, Some(&project.id), 50)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    Ok(Json(json!({
        "project_id": project.id,
        "policies": policies,
        "recovery_history": history,
    })))
}

pub async fn upsert_service_health_policy(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath((id_or_slug, service_name)): AxumPath<(String, String)>,
    Json(req): Json<UpsertHealthPolicyRequest>,
) -> Result<Json<ServiceHealthPolicyRecord>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, "project not found"))?;

    let existing = HealthPolicyRepo::get(&state.db.reader, &project.id, &service_name)
        .await
        .ok()
        .flatten();
    let rec = HealthPolicyRepo::upsert(
        &state.db.writer,
        ServiceHealthPolicyRecord {
            id: existing.as_ref().map(|e| e.id.clone()).unwrap_or_default(),
            project_id: project.id,
            service_name,
            probe_kind: req.probe_kind,
            probe_target: req.probe_target,
            required: req.required,
            auto_recover: req.auto_recover,
            max_restarts: req.max_restarts.clamp(1, 20),
            backoff_base_secs: req.backoff_base_secs.clamp(5, 300),
            cooldown_secs: req.cooldown_secs.clamp(10, 86_400),
            crash_loop_threshold: req.crash_loop_threshold.clamp(2, 50),
            maintenance_mode: req.maintenance_mode,
            intentionally_stopped: existing.is_some_and(|e| e.intentionally_stopped),
            updated_at: now_rfc3339(),
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(rec))
}

pub async fn trigger_manual_recovery(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath((id_or_slug, service_name)): AxumPath<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, "project not found"))?;

    // Clear intentional stop flag because operator explicitly requested recovery
    let _ = HealthPolicyRepo::set_intentionally_stopped(
        &state.db.writer,
        &project.id,
        &service_name,
        false,
    )
    .await;

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(60),
            operation: AgentOperation::ProjectServiceAction {
                project_slug: project.slug.clone(),
                service_name: service_name.clone(),
                container_name: None,
                compose_file: project.compose_file.clone(),
                action: ProjectServiceActionKind::Restart,
                registry_auths: Vec::new(),
                stop_timeout_secs: Some(15),
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    let (succeeded, detail) = match resp {
        AgentResponse::ProjectServiceActionResult { message, .. } => (true, message),
        other => (false, format!("unexpected response: {other:?}")),
    };

    let history = HealthPolicyRepo::record_recovery(
        &state.db.writer,
        RecoveryHistoryRecord {
            id: new_id(),
            project_id: project.id.clone(),
            service_name: service_name.clone(),
            trigger_reason: "manual_operator_recovery".to_owned(),
            action_taken: "restart".to_owned(),
            attempt_number: 1,
            oom_detected: false,
            crash_loop_detected: false,
            succeeded,
            detail: detail.clone(),
            created_at: now_rfc3339(),
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if succeeded {
        let _ = dispatch_alert_event(
            &state.db,
            &state.cipher,
            state.config.disable_external_notifications,
            &format!("svc:{}:{}", project.id, service_name),
            "service_recovered",
            "info",
            Some(&project.id),
            Some(&service_name),
            &format!("Service '{service_name}' recovered"),
            &detail,
        )
        .await;
    }

    Ok(Json(json!({
        "recovered": succeeded,
        "detail": detail,
        "history": history,
    })))
}

pub async fn evaluate_project_health_dry_run(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath((id_or_slug, service_name)): AxumPath<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, "project not found"))?;
    let policy = HealthPolicyRepo::get(&state.db.reader, &project.id, &service_name)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, "health policy not found"))?;

    let decision = evaluate_self_healing_decision(&policy, false, 0, 0);
    Ok(Json(json!({
        "policy": policy,
        "decision_if_unhealthy": decision,
    })))
}

// ============================================================
// Historical Metrics & Observability Endpoints
// ============================================================

pub async fn query_historical_metrics(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Query(query): Query<MetricsRangeQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let now_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    let (window_secs, bucket_secs) = match query.range.trim().to_ascii_lowercase().as_str() {
        "5m" => (5 * 60, 60),
        "1h" => (3600, 60),
        "6h" => (6 * 3600, 300),
        "24h" => (24 * 3600, 600),
        "7d" => (7 * 86_400, 3600),
        "30d" => (30 * 86_400, 14_400),
        _ => (3600, 60),
    };

    // Ensure at least one fresh host point exists if querying host metrics on a fresh instance
    if query.scope == "host"
        && let Ok(AgentResponse::HostInfo(info)) = state
            .agent
            .call(RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: request_id.clone(),
                actor: actor.audit_actor(),
                timeout_secs: Some(5),
                operation: AgentOperation::HostInfo,
            })
            .await
    {
        let mem_used = info
            .mem_total_bytes
            .saturating_sub(info.mem_available_bytes);
        let disk_pct = if info.disk_root_total_bytes > 0 {
            (info.disk_root_used_bytes as f64 / info.disk_root_total_bytes as f64) * 100.0
        } else {
            0.0
        };
        let _ = MetricsRepo::insert(
            &state.db.writer,
            &MetricSampleRecord {
                scope: "host".to_owned(),
                entity_id: query.entity_id.clone(),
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
    }

    let since = now_epoch - window_secs;
    let points = MetricsRepo::query_range(
        &state.db.reader,
        &query.scope,
        &query.entity_id,
        since,
        bucket_secs,
        300,
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    let recovery_history = HealthPolicyRepo::list_recovery_history(&state.db.reader, None, 25)
        .await
        .unwrap_or_default();

    Ok(Json(json!({
        "scope": query.scope,
        "entity_id": query.entity_id,
        "range": query.range,
        "bucket_secs": bucket_secs,
        "points": points,
        "recent_recoveries": recovery_history,
    })))
}

// ============================================================
// Interactive Dependency Graph & Topology Endpoints
// ============================================================

pub async fn get_topology_graph(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let graph = build_topology_graph(&state.db)
        .await
        .map_err(|msg| ApiError::internal(&request_id, msg))?;
    Ok(Json(json!(graph)))
}

pub async fn connect_topology_private_link(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<ConnectTopologyRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &req.source_project)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, "source project not found"))?;

    if !matches!(
        req.target_kind.as_str(),
        "project" | "postgres" | "redis" | "external"
    ) {
        return Err(ApiError::bad_request(
            &request_id,
            "target_kind must be one of: project, postgres, redis, external",
        ));
    }

    let net = req
        .network_name
        .unwrap_or_else(|| rustops_protocol::SHARED_DOCKER_NETWORK.to_owned());
    let link = TopologyLinkRepo::upsert(
        &state.db.writer,
        &project.id,
        &req.target_kind,
        req.target_ref.trim(),
        net.trim(),
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "topology.connect".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "target_kind": link.target_kind,
                "target_ref": link.target_ref,
                "network_name": link.network_name,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "link": link })))
}

// ============================================================
// Alerts & Notifications Endpoints
// ============================================================

pub async fn list_notification_channels(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let channels = NotificationRepo::list_channels(&state.db.reader)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    let alerts = NotificationRepo::list_alerts(&state.db.reader, 100)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    Ok(Json(json!({
        "channels": channels,
        "alerts": alerts,
        "supported_events": ALL_ALERT_EVENTS,
    })))
}

pub async fn create_notification_channel(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<CreateNotificationChannelRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let kind = req.kind.trim().to_ascii_lowercase();
    if !matches!(kind.as_str(), "telegram" | "discord" | "webhook" | "email") {
        return Err(ApiError::bad_request(
            &request_id,
            "channel kind must be one of: telegram, discord, webhook, email",
        ));
    }
    let min_sev = req.min_severity.trim().to_ascii_lowercase();
    if !matches!(min_sev.as_str(), "info" | "warning" | "critical") {
        return Err(ApiError::bad_request(
            &request_id,
            "min_severity must be one of: info, warning, critical",
        ));
    }
    if req.name.trim().is_empty() {
        return Err(ApiError::bad_request(
            &request_id,
            "channel name is required",
        ));
    }

    let events = if req.events.is_empty() {
        ALL_ALERT_EVENTS.iter().map(|s| (*s).to_owned()).collect()
    } else {
        req.events
    };

    let ch = NotificationRepo::create_channel(
        &state.db.writer,
        &state.cipher,
        req.name.trim(),
        &kind,
        req.project_id.as_deref(),
        req.enabled,
        &min_sev,
        req.cooldown_secs,
        &events,
        &req.config,
    )
    .await
    .map_err(|err| ApiError::conflict(&request_id, format!("failed creating channel: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "alerts.channel.create".to_owned(),
            target_type: Some("notification_channel".to_owned()),
            target_id: Some(ch.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({ "name": ch.name, "kind": ch.kind }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "channel": ch })))
}

pub async fn delete_notification_channel(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let deleted = NotificationRepo::delete_channel(&state.db.writer, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    if !deleted {
        return Err(ApiError::not_found(&request_id, "channel not found"));
    }
    Ok(Json(json!({ "deleted": true, "id": id })))
}

pub async fn dispatch_alert_endpoint(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<DispatchTestAlertRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let dedup_key = req
        .dedup_key
        .unwrap_or_else(|| format!("manual:{}:{}", req.event_type, new_id()));
    let title = req
        .title
        .unwrap_or_else(|| format!("Alert: {}", req.event_type));
    let message = req
        .message
        .unwrap_or_else(|| "Notification triggered from RustOps".to_owned());

    let ev = dispatch_alert_event(
        &state.db,
        &state.cipher,
        state.config.disable_external_notifications,
        &dedup_key,
        &req.event_type,
        &req.severity,
        req.project_id.as_deref(),
        req.service_name.as_deref(),
        &title,
        &message,
    )
    .await
    .map_err(|msg| ApiError::internal(&request_id, msg))?;

    Ok(Json(json!({ "alert": ev })))
}
