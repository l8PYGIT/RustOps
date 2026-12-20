pub mod audit;
pub mod auth;
pub mod backup;
pub mod credentials;
pub mod cron;
pub mod deploy;
pub mod deploy_ci;
pub mod discovery;
pub mod events;
pub mod infra;
pub mod jobs;
pub mod manifest;
pub mod observability;
pub mod paas;
pub mod redis_volumes;
pub mod runtime_services;
pub mod services;
pub mod stacks;
pub mod supervisor;
pub mod system;

use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, FromRef, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Json, Router};
use serde_json::json;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::agent_client::AgentClient;
use crate::auth::{AuthState, LoginRateLimiter, PeerInfo};
use crate::config::ServerConfig;
use crate::crypto::SecretsCipher;
use crate::db::{AuditRecord, DbPools};
use crate::events::{EVENT_AUDIT_CREATED, EventBus};
use crate::jobs::JobRunner;
use crate::ui;

#[derive(Clone)]
pub struct AppState {
    pub db: DbPools,
    pub agent: Arc<dyn AgentClient>,
    pub events: Arc<EventBus>,
    pub jobs: JobRunner,
    pub cipher: SecretsCipher,
    pub rate_limiter: Arc<LoginRateLimiter>,
    pub config: ServerConfig,
}

impl FromRef<Arc<AppState>> for AuthState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        Self {
            db: state.db.clone(),
            config: state.config.to_auth_config(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RequestId(pub String);

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub request_id: String,
    pub retry_after_secs: Option<u64>,
}

impl ApiError {
    pub fn new(
        status: StatusCode,
        code: &'static str,
        message: impl Into<String>,
        request_id: impl Into<String>,
    ) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            request_id: request_id.into(),
            retry_after_secs: None,
        }
    }

    pub fn bad_request(request_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", message, request_id)
    }

    pub fn unauthorized(request_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            message,
            request_id,
        )
    }

    pub fn not_found(request_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message, request_id)
    }

    pub fn conflict(request_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", message, request_id)
    }

    pub fn too_many_requests(
        request_id: impl Into<String>,
        message: impl Into<String>,
        retry_after_secs: u64,
    ) -> Self {
        let mut err = Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            message,
            request_id,
        );
        err.retry_after_secs = Some(retry_after_secs.max(1));
        err
    }

    pub fn internal(request_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            message,
            request_id,
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = json!({
            "error": {
                "code": self.code,
                "message": self.message,
                "request_id": self.request_id,
            }
        });
        let mut response = (self.status, Json(body)).into_response();
        if let Some(secs) = self.retry_after_secs
            && let Ok(val) = HeaderValue::from_str(&secs.to_string())
        {
            response.headers_mut().insert("retry-after", val);
        }
        response
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/v1/health", get(system::health))
        .route("/api/v1/auth/login", post(auth::login))
        .route("/api/v1/auth/logout", post(auth::logout))
        .route("/api/v1/auth/me", get(auth::me))
        .route("/api/v1/system/info", get(system::system_info))
        .route("/api/v1/system/check", post(system::system_check))
        .route("/api/v1/system/optimize", post(system::optimize_system))
        .route("/api/v1/system/update/check", get(system::check_update))
        .route("/api/v1/system/update/apply", post(system::apply_update))
        .route("/api/v1/discovery/scan", post(discovery::trigger_scan))
        .route("/api/v1/discovery/results", get(discovery::get_results))
        .route(
            "/api/v1/credentials",
            get(credentials::list_credentials).post(credentials::create_credential),
        )
        .route(
            "/api/v1/credentials/{id}",
            axum::routing::patch(credentials::update_credential)
                .delete(credentials::delete_credential),
        )
        .route(
            "/api/v1/credentials/{id}/reveal",
            post(credentials::reveal_credential),
        )
        .route(
            "/api/v1/credentials/{id}/repos",
            get(credentials::list_credential_repos),
        )
        .route(
            "/api/v1/registry-credentials",
            get(credentials::list_registry_credentials)
                .post(credentials::create_registry_credential),
        )
        .route(
            "/api/v1/registry-credentials/{id}",
            axum::routing::patch(credentials::update_registry_credential)
                .delete(credentials::delete_registry_credential),
        )
        .route(
            "/api/v1/registry-credentials/{id}/reveal",
            post(credentials::reveal_registry_credential),
        )
        .route(
            "/api/v1/projects",
            get(services::list_projects).post(services::create_project),
        )
        .route(
            "/api/v1/projects/{id}",
            get(services::get_project)
                .patch(services::update_project)
                .delete(services::delete_project),
        )
        .route(
            "/api/v1/projects/{id}/webhook-secret",
            post(services::generate_webhook_secret),
        )
        .route("/api/v1/projects/{id}/adopt", post(services::adopt_project))
        .route("/api/v1/projects/{id}/deploy", post(deploy::trigger_deploy))
        .route(
            "/api/v1/projects/{id}/deploy-policy",
            get(deploy_ci::get_project_deploy_policy).put(deploy_ci::update_project_deploy_policy),
        )
        .route(
            "/api/v1/projects/{id}/deploy/dry-run",
            post(deploy_ci::dry_run_project_deploy),
        )
        .route(
            "/api/v1/projects/{id}/deployments/compare",
            get(deploy_ci::compare_project_deployments),
        )
        .route(
            "/api/v1/projects/{id}/ci-runs",
            get(deploy_ci::list_project_ci_runs),
        )
        .route(
            "/api/v1/deployments/{id}/rollback-digest",
            post(deploy_ci::rollback_deployment_with_digests),
        )
        .route("/api/v1/projects/{id}/start", post(stacks::start_project))
        .route("/api/v1/projects/{id}/stop", post(stacks::stop_project))
        .route(
            "/api/v1/projects/{id}/restart",
            post(stacks::restart_project),
        )
        .route(
            "/api/v1/projects/{id}/env-references",
            get(stacks::get_project_env_references),
        )
        .route(
            "/api/v1/projects/{id}/manifest/validate",
            post(manifest::validate_project_manifest),
        )
        .route(
            "/api/v1/projects/{id}/manifest/preview",
            post(manifest::preview_project_effective_config),
        )
        .route(
            "/api/v1/projects/{id}/runtime-services",
            get(runtime_services::get_project_runtime_services),
        )
        .route(
            "/api/v1/projects/{id}/runtime-services/{service}/action",
            post(runtime_services::run_project_service_action),
        )
        .route(
            "/api/v1/projects/{id}/runtime-services/{service}/inspect",
            get(runtime_services::inspect_project_service),
        )
        .route(
            "/api/v1/projects/{id}/runtime-services/{service}/metrics",
            get(runtime_services::get_project_service_metrics),
        )
        .route(
            "/api/v1/projects/{id}/logs",
            get(runtime_services::get_project_logs),
        )
        .route(
            "/api/v1/projects/{id}/logs/stream",
            get(runtime_services::stream_project_logs),
        )
        .route(
            "/api/v1/stacks",
            get(stacks::list_stacks).post(stacks::create_stack),
        )
        .route(
            "/api/v1/stacks/{id}",
            get(stacks::get_stack)
                .patch(stacks::update_stack)
                .delete(stacks::delete_stack),
        )
        .route(
            "/api/v1/stacks/{id}/members",
            axum::routing::put(stacks::set_stack_members),
        )
        .route(
            "/api/v1/stacks/{id}/deploy",
            post(stacks::trigger_stack_deploy),
        )
        .route("/api/v1/stacks/{id}/start", post(stacks::start_stack))
        .route("/api/v1/stacks/{id}/stop", post(stacks::stop_stack))
        .route("/api/v1/stacks/{id}/restart", post(stacks::restart_stack))
        .route(
            "/api/v1/stacks/{id}/secrets",
            get(stacks::list_stack_secrets),
        )
        .route(
            "/api/v1/stacks/{id}/secrets/dotenv",
            get(stacks::get_stack_dotenv),
        )
        .route(
            "/api/v1/stacks/{id}/secrets/bulk",
            post(stacks::bulk_set_stack_secrets),
        )
        .route(
            "/api/v1/stacks/{id}/secrets/{key}",
            delete(stacks::delete_stack_secret),
        )
        .route(
            "/api/v1/projects/{id}/database/apply",
            post(infra::apply_project_database_wizard),
        )
        .route(
            "/api/v1/projects/{id}/database/connection",
            get(infra::get_project_database_connection),
        )
        .route(
            "/api/v1/projects/{id}/database/rotate-password",
            post(infra::rotate_project_database_password),
        )
        .route(
            "/api/v1/projects/{id}/database/migrate-target",
            post(infra::trigger_project_database_migrate),
        )
        .route(
            "/api/v1/projects/{id}/database/upload-sqlite",
            post(infra::upload_project_sqlite)
                .layer(DefaultBodyLimit::max(infra::MAX_DB_UPLOAD_BYTES)),
        )
        .route(
            "/api/v1/projects/{id}/database/upload-postgres",
            post(infra::upload_project_postgres)
                .layer(DefaultBodyLimit::max(infra::MAX_DB_UPLOAD_BYTES)),
        )
        .route(
            "/api/v1/projects/{id}/migrate",
            post(infra::run_project_migration),
        )
        .route("/api/v1/infra/overview", get(infra::get_infra_overview))
        .route(
            "/api/v1/infra/postgres/ensure",
            post(infra::ensure_shared_postgres),
        )
        .route(
            "/api/v1/infra/postgres/backup",
            post(infra::backup_postgres),
        )
        .route(
            "/api/v1/infra/postgres/backups/{filename}",
            get(infra::download_postgres_backup).delete(infra::delete_postgres_backup),
        )
        .route(
            "/api/v1/infra/postgres/restore",
            post(infra::restore_postgres),
        )
        .route(
            "/api/v1/infra/postgres/drop",
            post(infra::drop_postgres_database),
        )
        .route("/api/v1/infra/sqlite/backup", post(infra::backup_sqlite))
        .route(
            "/api/v1/infra/sqlite/backups/{filename}",
            get(infra::download_sqlite_backup).delete(infra::delete_sqlite_backup),
        )
        .route("/api/v1/infra/sqlite/restore", post(infra::restore_sqlite))
        .route(
            "/api/v1/projects/{id}/redis",
            get(redis_volumes::get_project_redis),
        )
        .route(
            "/api/v1/projects/{id}/redis/apply",
            post(redis_volumes::apply_project_redis_wizard),
        )
        .route(
            "/api/v1/projects/{id}/redis/metrics",
            get(redis_volumes::get_project_redis_metrics),
        )
        .route(
            "/api/v1/projects/{id}/redis/test",
            post(redis_volumes::test_project_redis_connection),
        )
        .route(
            "/api/v1/projects/{id}/redis/rotate-password",
            post(redis_volumes::rotate_project_redis_password),
        )
        .route(
            "/api/v1/projects/{id}/redis/backup",
            post(redis_volumes::backup_project_redis),
        )
        .route(
            "/api/v1/projects/{id}/redis/restore",
            post(redis_volumes::restore_project_redis),
        )
        .route(
            "/api/v1/projects/{id}/redis/migrate",
            post(redis_volumes::migrate_project_redis_mode),
        )
        .route(
            "/api/v1/infra/redis/overview",
            get(redis_volumes::get_redis_overview),
        )
        .route(
            "/api/v1/infra/redis/backups/{filename}",
            delete(redis_volumes::delete_redis_backup),
        )
        .route("/api/v1/volumes", get(redis_volumes::list_volumes))
        .route(
            "/api/v1/volumes/cleanup-preview",
            get(redis_volumes::preview_volume_cleanup),
        )
        .route("/api/v1/volumes/prune", post(redis_volumes::prune_volumes))
        .route(
            "/api/v1/volumes/{name}/backup",
            post(redis_volumes::backup_volume),
        )
        .route(
            "/api/v1/volumes/{name}/restore",
            post(redis_volumes::restore_volume),
        )
        .route(
            "/api/v1/volumes/{name}/migrate",
            post(redis_volumes::migrate_volume),
        )
        .route(
            "/api/v1/cron-jobs",
            get(cron::list_cron_jobs).post(cron::create_cron_job),
        )
        .route(
            "/api/v1/cron-jobs/preview",
            post(cron::preview_cron_schedule),
        )
        .route(
            "/api/v1/cron-jobs/{id}",
            get(cron::get_cron_job)
                .patch(cron::update_cron_job)
                .delete(cron::delete_cron_job),
        )
        .route("/api/v1/cron-jobs/{id}/run", post(cron::run_cron_job_now))
        .route("/api/v1/cron-jobs/{id}/runs", get(cron::list_cron_job_runs))
        .route(
            "/api/v1/projects/{id}/secrets",
            get(deploy::list_project_secrets).post(deploy::set_project_secret),
        )
        .route(
            "/api/v1/projects/{id}/secrets/bulk",
            post(deploy::bulk_set_project_secrets),
        )
        .route(
            "/api/v1/projects/{id}/secrets/dotenv",
            get(deploy::get_project_dotenv),
        )
        .route(
            "/api/v1/projects/{id}/secrets/{key}",
            delete(deploy::delete_project_secret),
        )
        .route(
            "/api/v1/projects/{id}/scan-secrets",
            post(deploy::scan_project_secrets),
        )
        .route("/api/v1/deployments", get(deploy::list_deployments))
        .route(
            "/api/v1/deployments/clear-queued",
            post(deploy::clear_queued_deployments),
        )
        .route(
            "/api/v1/deployments/{id}",
            get(deploy::get_deployment).delete(deploy::delete_deployment),
        )
        .route(
            "/api/v1/deployments/{id}/cancel",
            post(deploy::cancel_deployment),
        )
        .route(
            "/api/v1/deployments/{id}/rollback",
            post(deploy::rollback_deployment),
        )
        .route("/api/v1/services", get(services::list_services))
        .route("/api/v1/services/{id}/adopt", post(services::adopt_service))
        .route("/api/v1/services/{id}/start", post(services::start_service))
        .route("/api/v1/services/{id}/stop", post(services::stop_service))
        .route(
            "/api/v1/services/{id}/restart",
            post(services::restart_service),
        )
        .route(
            "/api/v1/services/{id}/logs",
            get(services::get_service_logs),
        )
        .route(
            "/api/v1/services/{id}/metrics",
            get(services::get_service_metrics),
        )
        .route(
            "/api/v1/backups",
            get(backup::list_backups).post(backup::create_backup),
        )
        .route(
            "/api/v1/backups/{id}/verify-restore",
            post(backup::verify_backup_restore),
        )
        .route("/api/v1/cleanup/plans", get(backup::list_cleanup_plans))
        .route("/api/v1/cleanup/plan", post(backup::create_cleanup_plan))
        .route(
            "/api/v1/cleanup/execute",
            post(backup::execute_cleanup_plan),
        )
        .route(
            "/api/v1/domains",
            get(paas::list_domains).post(paas::create_domain),
        )
        .route("/api/v1/domains/{id}", delete(paas::delete_domain))
        .route(
            "/api/v1/domains/{id}/issue-ssl",
            post(paas::issue_domain_ssl),
        )
        .route(
            "/api/v1/nginx/settings",
            get(paas::get_nginx_settings).put(paas::update_nginx_settings),
        )
        .route("/api/v1/nginx/legacy", get(paas::scan_legacy_nginx))
        .route("/api/v1/nginx/migrate", post(paas::migrate_legacy_nginx))
        .route("/api/v1/ssl/status", get(paas::ssl_status))
        .route("/api/v1/webhooks/git/{project}", post(paas::git_webhook))
        .route("/api/v1/supervisor/overview", get(supervisor::get_overview))
        .route(
            "/api/v1/supervisor/instances",
            get(supervisor::list_instances).post(supervisor::create_instance),
        )
        .route(
            "/api/v1/supervisor/instances/test-draft",
            post(supervisor::test_draft_instance),
        )
        .route(
            "/api/v1/supervisor/instances/{id}",
            axum::routing::patch(supervisor::update_instance).delete(supervisor::delete_instance),
        )
        .route(
            "/api/v1/supervisor/instances/{id}/test",
            post(supervisor::test_instance),
        )
        .route(
            "/api/v1/supervisor/instances/{id}/action",
            post(supervisor::instance_action),
        )
        .route(
            "/api/v1/supervisor/bulk-action",
            post(supervisor::bulk_action),
        )
        .route(
            "/api/v1/supervisor/instances/{id}/processes/{name}/logs",
            get(supervisor::get_process_logs),
        )
        .route("/api/v1/supervisor/configs", get(supervisor::list_configs))
        .route(
            "/api/v1/supervisor/configs/{filename}",
            get(supervisor::read_config)
                .put(supervisor::write_config)
                .delete(supervisor::delete_config),
        )
        .route("/api/v1/jobs", get(jobs::list_jobs))
        .route("/api/v1/jobs/{id}", get(jobs::get_job))
        .route("/api/v1/jobs/{id}/cancel", post(jobs::cancel_job))
        .route("/api/v1/audit", get(audit::list_audit))
        .route(
            "/api/v1/projects/{id}/health-policies",
            get(observability::list_project_health_policies),
        )
        .route(
            "/api/v1/projects/{id}/health-policies/{service}",
            axum::routing::put(observability::upsert_service_health_policy),
        )
        .route(
            "/api/v1/projects/{id}/health-policies/{service}/evaluate",
            get(observability::evaluate_project_health_dry_run),
        )
        .route(
            "/api/v1/projects/{id}/runtime-services/{service}/recover",
            post(observability::trigger_manual_recovery),
        )
        .route(
            "/api/v1/metrics/history",
            get(observability::query_historical_metrics),
        )
        .route("/api/v1/topology", get(observability::get_topology_graph))
        .route(
            "/api/v1/topology/connect",
            post(observability::connect_topology_private_link),
        )
        .route(
            "/api/v1/alerts/channels",
            get(observability::list_notification_channels)
                .post(observability::create_notification_channel),
        )
        .route(
            "/api/v1/alerts/channels/{id}",
            delete(observability::delete_notification_channel),
        )
        .route(
            "/api/v1/alerts/dispatch",
            post(observability::dispatch_alert_endpoint),
        )
        .route("/api/v1/events", get(events::events_stream))
        .route("/api", any(api_not_found))
        .route("/api/", any(api_not_found))
        .route("/api/{*rest}", any(api_not_found))
        .fallback(ui::spa_fallback)
        .layer(TraceLayer::new_for_http())
        .layer(axum::middleware::from_fn(request_id_middleware))
        .with_state(state)
}

async fn api_not_found(Extension(RequestId(request_id)): Extension<RequestId>) -> ApiError {
    ApiError::not_found(request_id, "API endpoint not found")
}

async fn request_id_middleware(mut req: Request, next: Next) -> Response {
    let request_id = req
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| is_valid_request_id(s))
        .map(str::to_owned)
        .unwrap_or_else(|| Uuid::now_v7().to_string());

    if let Ok(val) = HeaderValue::from_str(&request_id) {
        req.headers_mut().insert("x-request-id", val);
    }
    req.extensions_mut().insert(RequestId(request_id.clone()));

    let mut response = next.run(req).await;
    if let Ok(val) = HeaderValue::from_str(&request_id) {
        response.headers_mut().insert("x-request-id", val);
    }
    response
}

fn is_valid_request_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub struct ClientPeer(pub IpAddr);

impl<S: Send + Sync> FromRequestParts<S> for ClientPeer {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let ip = match parts.extensions.get::<PeerInfo>().copied() {
            Some(PeerInfo::Tcp(addr)) => addr.ip(),
            Some(PeerInfo::UnixCli { .. }) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            None => parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ci| ci.0.ip())
                .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        };
        Ok(Self(ip))
    }
}

pub(crate) fn publish_audit_event(events: &EventBus, record: &AuditRecord) {
    if let Ok(payload) = serde_json::to_value(record) {
        events.publish(EVENT_AUDIT_CREATED, payload);
    }
}
