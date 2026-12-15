use std::collections::HashMap;
use std::convert::Infallible;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::Json;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{HeaderValue, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::stream::{self, Stream};
use rustops_protocol::{
    AgentOperation, AgentResponse, ExpectedProjectService, PROTOCOL_VERSION, ProjectLogsResponse,
    ProjectManifest, ProjectServiceActionKind, RegistryAuth, RpcRequestEnvelope,
    SHARED_POSTGRES_HOST, ServiceOrigin, parse_compose_file,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex as AsyncMutex;

use crate::api::services::map_rpc_error;
use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{
    AuditRepo, CredentialRepo, DeploymentRepo, NewAuditEntry, ProjectRecord, ProjectRepo,
    RegistryCredentialRepo, SecretRepo,
};
use crate::events::EVENT_SERVICE_UPDATED;

static RUNTIME_SVC_LOCKS: OnceLock<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>> = OnceLock::new();

fn lock_for_project_service(project_id: &str, service: &str) -> Arc<AsyncMutex<()>> {
    let key = format!("{project_id}::{service}");
    let map = RUNTIME_SVC_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().expect("runtime service locks mutex poisoned");
    Arc::clone(
        guard
            .entry(key)
            .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
    )
}

#[derive(Debug, Default, Deserialize)]
pub struct RuntimeServicesQuery {
    #[serde(default = "default_true")]
    pub include_stats: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct ServiceActionRequest {
    pub action: String,
    #[serde(default)]
    pub container_name: Option<String>,
    #[serde(default)]
    pub stop_timeout_secs: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ServiceInspectQuery {
    pub container_name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ProjectLogsQuery {
    pub service: Option<String>,
    pub level: Option<String>,
    pub search: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    #[serde(default)]
    pub previous: bool,
    pub limit: Option<u32>,
    #[serde(default)]
    pub download: bool,
}

const COMPOSE_FILES: &[&str] = &[
    "docker-compose.yml",
    "docker-compose.yaml",
    "compose.yml",
    "compose.yaml",
];

/// Resolves the best readable directory holding `rustops.toml` or a Compose file.
/// Checks both `working_dir` directly and `<working_dir>/current` (standard active-release symlink).
fn resolve_readable_project_dir(working_dir: &str) -> Option<std::path::PathBuf> {
    let base = Path::new(working_dir);
    let current = base.join("current");
    let has_config = |d: &Path| {
        d.join("rustops.toml").is_file() || COMPOSE_FILES.iter().any(|c| d.join(c).is_file())
    };
    if has_config(base) {
        Some(base.to_path_buf())
    } else if has_config(&current) {
        Some(current)
    } else if base.is_dir() {
        Some(base.to_path_buf())
    } else {
        None
    }
}

/// Builds the expected service inventory for a project from its repository Compose file,
/// `rustops.toml` components, UI-generated `stack_services`, and RustOps-managed DB/Redis infra.
pub fn build_expected_project_services(project: &ProjectRecord) -> Vec<ExpectedProjectService> {
    let mut expected: Vec<ExpectedProjectService> = Vec::new();
    let dir_opt = resolve_readable_project_dir(&project.working_dir);

    let manifest = dir_opt
        .as_deref()
        .and_then(|dir| {
            dir.join("rustops.toml")
                .is_file()
                .then(|| fs::read_to_string(dir.join("rustops.toml")).ok())
                .flatten()
        })
        .and_then(|s| ProjectManifest::from_toml_str(&s).ok());

    let primary_from_manifest = manifest
        .as_ref()
        .and_then(|m| m.compose.service.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // 1. Repository Compose file services
    let compose_candidate = project
        .compose_file
        .as_deref()
        .or_else(|| manifest.as_ref().and_then(|m| m.compose.file.as_deref()));
    let mut compose_yaml: Option<String> = None;
    if let Some(dir) = dir_opt.as_deref() {
        if let Some(rel) = compose_candidate {
            let p = dir.join(rel);
            if p.is_file() {
                compose_yaml = fs::read_to_string(p).ok();
            }
        }
        if compose_yaml.is_none() {
            for cand in COMPOSE_FILES {
                let p = dir.join(cand);
                if p.is_file() {
                    compose_yaml = fs::read_to_string(p).ok();
                    break;
                }
            }
        }
    }

    if let Some(yaml) = compose_yaml {
        let parsed = parse_compose_file(&yaml);
        let fallback_primary = parsed
            .services
            .iter()
            .find(|s| s.detected_redis.is_none())
            .or_else(|| parsed.services.first())
            .map(|s| s.name.clone());
        let primary_name = primary_from_manifest
            .as_deref()
            .filter(|p| parsed.services.iter().any(|s| s.name == *p))
            .map(str::to_owned)
            .or(fallback_primary);

        for svc in parsed.services {
            let is_primary = primary_name.as_deref() == Some(svc.name.as_str());
            let is_redis = svc.detected_redis.is_some();
            expected.push(ExpectedProjectService {
                service_name: svc.name,
                origin: ServiceOrigin::RepositoryManaged,
                expected_image: svc.image,
                depends_on: svc.depends_on,
                is_primary,
                is_redis,
                required: !is_redis,
                managed_container_name: None,
            });
        }
    }

    // 2. UI-generated stack_services or rustops.toml [[components]]
    if !project.stack_services.is_empty() {
        let primary_comp = project
            .stack_services
            .iter()
            .find(|c| c.primary)
            .or_else(|| {
                ["app", "web", "api"].iter().find_map(|pref| {
                    project
                        .stack_services
                        .iter()
                        .find(|c| c.name.trim() == *pref)
                })
            })
            .or_else(|| project.stack_services.first())
            .map(|c| c.name.trim().to_owned());
        let already_has_primary = expected.iter().any(|e| e.is_primary);

        for comp in &project.stack_services {
            if expected.iter().any(|e| e.service_name == comp.name) {
                continue;
            }
            let is_redis =
                rustops_protocol::detect_redis_engine(comp.image.as_deref(), &comp.command)
                    .is_some();
            let is_primary =
                !already_has_primary && primary_comp.as_deref() == Some(comp.name.trim());
            expected.push(ExpectedProjectService {
                service_name: comp.name.clone(),
                origin: ServiceOrigin::UiManaged,
                expected_image: comp.image.clone(),
                depends_on: comp.depends_on.clone(),
                is_primary,
                is_redis,
                required: comp.required,
                managed_container_name: Some(format!("rustops-app-{}-{}", project.slug, comp.name)),
            });
        }
    } else if let Some(m) = &manifest
        && !m.components.is_empty()
    {
        let primary_comp = m
            .components
            .iter()
            .find(|c| c.primary)
            .or_else(|| {
                ["app", "web", "api"]
                    .iter()
                    .find_map(|pref| m.components.iter().find(|c| c.name.trim() == *pref))
            })
            .or_else(|| m.components.first())
            .map(|c| c.name.trim().to_owned());
        let already_has_primary = expected.iter().any(|e| e.is_primary);

        for comp in &m.components {
            if expected.iter().any(|e| e.service_name == comp.name) {
                continue;
            }
            let is_redis =
                rustops_protocol::detect_redis_engine(comp.image.as_deref(), &comp.command)
                    .is_some();
            let is_primary =
                !already_has_primary && primary_comp.as_deref() == Some(comp.name.trim());
            expected.push(ExpectedProjectService {
                service_name: comp.name.clone(),
                origin: ServiceOrigin::RepositoryManaged,
                expected_image: comp.image.clone(),
                depends_on: comp.depends_on.clone(),
                is_primary,
                is_redis,
                required: comp.required,
                managed_container_name: Some(format!("rustops-app-{}-{}", project.slug, comp.name)),
            });
        }
    }

    // Fallback single `app` service ONLY for explicitly single-container runtimes (`docker` / `static`).
    // Never synthesize a phantom `rustops-app-<slug>` for `compose` or unresolved `auto` projects;
    // `rustops-agent` inspects the active release directory (`current/`) with root privileges to
    // discover the authoritative Compose services or generated `docker-compose.rustops.yml`.
    let effective_runtime = manifest
        .as_ref()
        .map(|m| m.project.runtime.as_str())
        .filter(|r| !r.is_empty() && *r != "auto")
        .unwrap_or(project.runtime.as_str());
    let is_explicit_single_container = matches!(effective_runtime, "docker" | "static")
        && project.compose_file.is_none()
        && manifest
            .as_ref()
            .and_then(|m| m.compose.file.as_deref())
            .is_none();

    if expected.is_empty() && is_explicit_single_container {
        expected.push(ExpectedProjectService {
            service_name: "app".to_owned(),
            origin: ServiceOrigin::RustOpsManaged,
            expected_image: None,
            depends_on: Vec::new(),
            is_primary: true,
            is_redis: false,
            required: true,
            managed_container_name: Some(format!("rustops-app-{}", project.slug)),
        });
    }

    // 3. RustOps-managed PostgreSQL infrastructure
    let effective_db_mode = if project.db_mode != "auto" {
        project.db_mode.as_str()
    } else if let Some((mode, _)) = manifest.as_ref().and_then(|m| m.postgres_spec()) {
        match mode {
            rustops_protocol::PostgresMode::Shared => "shared_postgres",
            rustops_protocol::PostgresMode::Dedicated => "dedicated_postgres",
        }
    } else {
        "none"
    };

    match effective_db_mode {
        "shared_postgres" | "postgres_shared" => {
            expected.push(ExpectedProjectService {
                service_name: "postgres (shared)".to_owned(),
                origin: ServiceOrigin::RustOpsManaged,
                expected_image: Some("postgres:16-alpine".to_owned()),
                depends_on: Vec::new(),
                is_primary: false,
                is_redis: false,
                required: true,
                managed_container_name: Some(SHARED_POSTGRES_HOST.to_owned()),
            });
        }
        "dedicated_postgres" | "postgres_dedicated" => {
            let cname = format!("rustops-pg-{}", project.slug.replace('_', "-"));
            expected.push(ExpectedProjectService {
                service_name: "postgres (dedicated)".to_owned(),
                origin: ServiceOrigin::RustOpsManaged,
                expected_image: Some("postgres:16-alpine".to_owned()),
                depends_on: Vec::new(),
                is_primary: false,
                is_redis: false,
                required: true,
                managed_container_name: Some(cname),
            });
        }
        _ => {}
    }

    expected
}

pub async fn get_project_runtime_services(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
    Query(query): Query<RuntimeServicesQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let latest = DeploymentRepo::latest_succeeded(&state.db.reader, &project.id)
        .await
        .ok()
        .flatten();
    let active_release = latest.map(|d| d.release_id);
    let expected_services = build_expected_project_services(&project);

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(25),
            operation: AgentOperation::InspectProjectServices {
                project_slug: project.slug.clone(),
                compose_file: project.compose_file.clone(),
                expected_services,
                active_release,
                include_stats: query.include_stats,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::ProjectRuntimeSnapshot(snap) => Ok(Json(json!(snap))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to InspectProjectServices: {other:?}"),
        )),
    }
}

pub async fn run_project_service_action(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath((id_or_slug, service_name)): AxumPath<(String, String)>,
    Json(req): Json<ServiceActionRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let action = ProjectServiceActionKind::parse(&req.action)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;

    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let lock = lock_for_project_service(&project.id, &service_name);
    let _guard = lock.lock().await;

    let registry_auths = if matches!(
        action,
        ProjectServiceActionKind::Pull
            | ProjectServiceActionKind::Recreate
            | ProjectServiceActionKind::Rebuild
    ) {
        resolve_project_registry_auths(&state, &project).await
    } else {
        Vec::new()
    };

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(300),
            operation: AgentOperation::ProjectServiceAction {
                project_slug: project.slug.clone(),
                service_name: service_name.clone(),
                container_name: req.container_name.clone(),
                compose_file: project.compose_file.clone(),
                action,
                registry_auths,
                stop_timeout_secs: req.stop_timeout_secs,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::ProjectServiceActionResult {
            service_name,
            action,
            status,
            message,
            output,
        } => {
            // Track operator-initiated stops so self-healing NEVER restarts intentionally stopped services
            if action == ProjectServiceActionKind::Stop {
                let _ = crate::db::HealthPolicyRepo::set_intentionally_stopped(
                    &state.db.writer,
                    &project.id,
                    &service_name,
                    true,
                )
                .await;
            } else if matches!(
                action,
                ProjectServiceActionKind::Start
                    | ProjectServiceActionKind::Restart
                    | ProjectServiceActionKind::Recreate
            ) {
                let _ = crate::db::HealthPolicyRepo::set_intentionally_stopped(
                    &state.db.writer,
                    &project.id,
                    &service_name,
                    false,
                )
                .await;
            }
            if let Ok(audit) = AuditRepo::record(
                &state.db.writer,
                NewAuditEntry {
                    actor: actor.audit_actor(),
                    actor_type: actor.actor_type().to_owned(),
                    action: format!("project.service.{}", action.as_str()),
                    target_type: Some("project_service".to_owned()),
                    target_id: Some(format!("{}/{}", project.slug, service_name)),
                    result: "ok".to_owned(),
                    request_id,
                    details_json: json!({
                        "project_id": project.id,
                        "service_name": service_name,
                        "action": action.as_str(),
                        "status": status.as_str(),
                    }),
                },
            )
            .await
            {
                publish_audit_event(&state.events, &audit);
            }
            state.events.publish(
                EVENT_SERVICE_UPDATED,
                json!({
                    "project_id": project.id,
                    "project_slug": project.slug,
                    "service_name": service_name,
                    "action": action.as_str(),
                    "status": status.as_str(),
                }),
            );
            Ok(Json(json!({
                "service_name": service_name,
                "action": action,
                "status": status,
                "message": message,
                "output": output,
            })))
        }
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to ProjectServiceAction: {other:?}"),
        )),
    }
}

pub async fn inspect_project_service(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath((id_or_slug, service_name)): AxumPath<(String, String)>,
    Query(query): Query<ServiceInspectQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let redact_values: Vec<String> =
        SecretRepo::decrypt_all_for_project(&state.db.reader, &state.cipher, &project.id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|(_, v)| v)
            .filter(|v| v.len() >= 4)
            .collect();

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(15),
            operation: AgentOperation::InspectProjectServiceDetail {
                project_slug: project.slug,
                service_name,
                container_name: query.container_name,
                redact_values,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::SanitizedServiceInspect(detail) => Ok(Json(json!(detail))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to InspectProjectServiceDetail: {other:?}"),
        )),
    }
}

pub async fn get_project_service_metrics(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath((id_or_slug, service_name)): AxumPath<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let expected_services = build_expected_project_services(&project);
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(15),
            operation: AgentOperation::InspectProjectServices {
                project_slug: project.slug,
                compose_file: project.compose_file,
                expected_services,
                active_release: None,
                include_stats: true,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::ProjectRuntimeSnapshot(snap) => {
            let svc = snap
                .services
                .into_iter()
                .find(|s| s.service_name == service_name)
                .ok_or_else(|| {
                    ApiError::not_found(
                        &request_id,
                        format!("service '{service_name}' not found in project"),
                    )
                })?;
            Ok(Json(json!({
                "service_name": svc.service_name,
                "state": svc.state,
                "health_status": svc.health_status,
                "uptime_secs": svc.uptime_secs,
                "restart_count": svc.restart_count,
                "oom_killed": svc.oom_killed,
                "stats": svc.stats,
                "collected_at": snap.collected_at,
            })))
        }
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to InspectProjectServices: {other:?}"),
        )),
    }
}

pub async fn get_project_logs(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
    Query(query): Query<ProjectLogsQuery>,
) -> Result<Response, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let mut page =
        fetch_filtered_project_logs(&state, &actor, &request_id, &project, &query).await?;

    // Correlate log entries with deployments by timestamp
    if let Ok(deps) = DeploymentRepo::list_for_project(&state.db.reader, &project.id, 20).await
        && !deps.is_empty()
    {
        for entry in &mut page.entries {
            if let Some(ts) = entry.timestamp.as_deref() {
                for dep in &deps {
                    if ts >= dep.created_at.as_str() {
                        entry.deployment_id = Some(dep.id.clone());
                        break;
                    }
                }
            }
        }
    }

    if query.download {
        let mut text = String::new();
        for e in &page.entries {
            let ts = e.timestamp.as_deref().unwrap_or("-");
            text.push_str(&format!(
                "{ts} [{}] [{}] {}\n",
                e.service,
                e.level.to_ascii_uppercase(),
                e.line
            ));
        }
        let mut resp = text.into_response();
        let filename = format!(
            "attachment; filename=\"{}-logs.txt\"",
            project.slug.replace('"', "")
        );
        if let Ok(v) = HeaderValue::from_str(&filename) {
            resp.headers_mut().insert(header::CONTENT_DISPOSITION, v);
        }
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        return Ok(resp);
    }

    Ok(Json(page).into_response())
}

pub async fn stream_project_logs(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
    Query(query): Query<ProjectLogsQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let shutdown = state.events.shutdown_token();
    let initial = (
        state,
        actor,
        request_id,
        project,
        query.service,
        query.level,
        query.search,
        query.since,
        query.until,
        query.previous,
        query.limit.unwrap_or(200).min(500),
        shutdown,
        true,
    );

    let stream = stream::unfold(initial, |mut ctx| async move {
        if !ctx.12 {
            tokio::select! {
                biased;
                _ = ctx.11.cancelled() => return None,
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
        } else {
            ctx.12 = false;
        }
        if ctx.11.is_cancelled() {
            return None;
        }
        let poll_query = ProjectLogsQuery {
            service: ctx.4.clone(),
            level: ctx.5.clone(),
            search: ctx.6.clone(),
            since: ctx.7.clone(),
            until: ctx.8.clone(),
            previous: ctx.9,
            limit: Some(ctx.10),
            download: false,
        };
        let event = match fetch_filtered_project_logs(&ctx.0, &ctx.1, &ctx.2, &ctx.3, &poll_query)
            .await
        {
            Ok(page) => {
                if let Some(newest) = page.entries.iter().rev().find_map(|e| e.timestamp.clone()) {
                    ctx.7 = Some(newest);
                }
                let payload = serde_json::to_string(&page).unwrap_or_else(|_| "{}".to_owned());
                Event::default().event("log.batch").data(payload)
            }
            Err(err) => {
                let payload = json!({ "error": err.message }).to_string();
                Event::default().event("log.error").data(payload)
            }
        };
        Some((Ok::<Event, Infallible>(event), ctx))
    });

    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

async fn fetch_filtered_project_logs(
    state: &Arc<AppState>,
    actor: &Actor,
    request_id: &str,
    project: &ProjectRecord,
    query: &ProjectLogsQuery,
) -> Result<ProjectLogsResponse, ApiError> {
    let redact_values: Vec<String> =
        SecretRepo::decrypt_all_for_project(&state.db.reader, &state.cipher, &project.id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|(_, v)| v)
            .filter(|v| v.len() >= 4)
            .collect();

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.to_owned(),
            actor: actor.audit_actor(),
            timeout_secs: Some(20),
            operation: AgentOperation::QueryProjectLogs {
                project_slug: project.slug.clone(),
                service_name: query
                    .service
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != "all")
                    .map(str::to_owned),
                compose_file: project.compose_file.clone(),
                tail_lines: query.limit.unwrap_or(250).clamp(1, 1000),
                since: query.since.clone(),
                until: query.until.clone(),
                previous: query.previous,
                redact_values,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, request_id))?;

    let mut page = match resp {
        AgentResponse::ProjectLogsPage(p) => p,
        other => {
            return Err(ApiError::internal(
                request_id,
                format!("unexpected response to QueryProjectLogs: {other:?}"),
            ));
        }
    };

    if let Some(level_filter) = query
        .level
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
    {
        let target = level_filter.to_ascii_lowercase();
        page.entries
            .retain(|e| e.level.eq_ignore_ascii_case(&target));
    }

    if let Some(search) = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let needle = search.to_ascii_lowercase();
        page.entries.retain(|e| {
            e.line.to_ascii_lowercase().contains(&needle)
                || e.service.to_ascii_lowercase().contains(&needle)
        });
    }

    Ok(page)
}

async fn resolve_project_registry_auths(
    state: &Arc<AppState>,
    project: &ProjectRecord,
) -> Vec<RegistryAuth> {
    let mut by_registry: HashMap<String, RegistryAuth> = HashMap::new();
    if let Ok(defaults) =
        RegistryCredentialRepo::decrypt_defaults(&state.db.reader, &state.cipher).await
    {
        for auth in defaults {
            by_registry.insert(auth.registry.clone(), auth);
        }
    }
    if project.reuse_git_credential_for_ghcr
        && let Some(cid) = project.credential_id.as_deref()
        && let Ok(Some((provider, username, token))) =
            CredentialRepo::decrypt_provider_auth(&state.db.reader, &state.cipher, cid).await
        && provider == "github"
    {
        by_registry.insert(
            "ghcr.io".to_owned(),
            RegistryAuth {
                registry: "ghcr.io".to_owned(),
                username,
                password_or_token: token,
            },
        );
    }
    if let Some(rcid) = project.registry_credential_id.as_deref()
        && let Ok(Some(auth)) =
            RegistryCredentialRepo::decrypt_by_id(&state.db.reader, &state.cipher, rcid).await
    {
        by_registry.insert(auth.registry.clone(), auth);
    }
    by_registry.into_values().collect()
}
