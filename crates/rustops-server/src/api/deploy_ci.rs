use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use rustops_protocol::{
    AgentOperation, AgentResponse, DependencyReadinessItem, DeployDryRunReport, DeployTriggerMode,
    DeploymentComparison, DeploymentPhase, MaskedEnvDiffItem, PROTOCOL_VERSION, ProjectManifest,
    ResolvedImageDigest, RpcRequestEnvelope, diff_image_digests, parse_compose_file,
};
use serde::Deserialize;
use serde_json::json;

use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{
    AuditRepo, CiWebhookRunRepo, DeploymentMetadataRecord, DeploymentMetadataRepo, DeploymentRepo,
    NewAuditEntry, NewDeployment, NewJob, ProjectDeployPolicyRecord, ProjectDeployPolicyRepo,
    ProjectRecord, ProjectRedisRepo, ProjectRepo, SecretRepo, new_id, now_rfc3339,
};

#[derive(Debug, Deserialize)]
pub struct UpdateDeployPolicyRequest {
    pub trigger_mode: String,
    #[serde(default)]
    pub ci_workflow_name: Option<String>,
    #[serde(default)]
    pub ci_branch: Option<String>,
    #[serde(default)]
    pub image_tag_strategy: Option<String>,
    #[serde(default = "default_true")]
    pub polling_bot_guard: bool,
    #[serde(default)]
    pub zero_downtime_enabled: bool,
    #[serde(default = "default_grace")]
    pub graceful_shutdown_secs: u32,
}

fn default_true() -> bool {
    true
}

fn default_grace() -> u32 {
    20
}

#[derive(Debug, Deserialize)]
pub struct CompareDeploymentsQuery {
    pub from: String,
    pub to: String,
}

pub async fn get_project_deploy_policy(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
) -> Result<Json<ProjectDeployPolicyRecord>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let policy = ProjectDeployPolicyRepo::get(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(policy))
}

pub async fn update_project_deploy_policy(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
    Json(req): Json<UpdateDeployPolicyRequest>,
) -> Result<Json<ProjectDeployPolicyRecord>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let trig = DeployTriggerMode::parse(&req.trigger_mode)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let strategy = req
        .image_tag_strategy
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("latest")
        .to_ascii_lowercase();
    if !matches!(strategy.as_str(), "latest" | "commit_sha" | "digest") {
        return Err(ApiError::bad_request(
            &request_id,
            "image_tag_strategy must be one of: latest, commit_sha, digest",
        ));
    }
    if !(1..=600).contains(&req.graceful_shutdown_secs) {
        return Err(ApiError::bad_request(
            &request_id,
            "graceful_shutdown_secs must be between 1 and 600",
        ));
    }

    let rec = ProjectDeployPolicyRepo::upsert(
        &state.db.writer,
        ProjectDeployPolicyRecord {
            project_id: project.id.clone(),
            trigger_mode: trig.as_str().to_owned(),
            ci_workflow_name: req
                .ci_workflow_name
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            ci_branch: req
                .ci_branch
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            image_tag_strategy: strategy,
            polling_bot_guard: req.polling_bot_guard,
            zero_downtime_enabled: req.zero_downtime_enabled,
            graceful_shutdown_secs: req.graceful_shutdown_secs,
            updated_at: now_rfc3339(),
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "project.deploy_policy.update".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "trigger_mode": rec.trigger_mode,
                "ci_workflow_name": rec.ci_workflow_name,
                "polling_bot_guard": rec.polling_bot_guard,
                "zero_downtime_enabled": rec.zero_downtime_enabled,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(rec))
}

pub async fn list_project_ci_runs(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let runs = CiWebhookRunRepo::list_for_project(&state.db.reader, &project.id, 50)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({ "runs": runs })))
}

/// Runs a non-mutating deployment dry-run: inspects image digests, diffs against last succeeded
/// deployment, previews masked environment keys, checks dependencies, estimates CPU/RAM, and
/// validates polling-bot / zero-downtime safety.
pub async fn dry_run_project_deploy(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
) -> Result<Json<DeployDryRunReport>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let policy = ProjectDeployPolicyRepo::get(&state.db.reader, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    let previous_digests =
        DeploymentMetadataRepo::latest_digests_for_project(&state.db.reader, &project.id)
            .await
            .unwrap_or_default();

    let (manifest, images, is_polling_bot_candidate) = inspect_project_deploy_sources(&project);

    let next_digests: Vec<ResolvedImageDigest> = if !images.is_empty() {
        match state
            .agent
            .call(RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: request_id.clone(),
                actor: actor.audit_actor(),
                timeout_secs: Some(30),
                operation: AgentOperation::ResolveImageDigests {
                    project_slug: project.slug.clone(),
                    images,
                    registry_auths: Vec::new(),
                },
            })
            .await
        {
            Ok(AgentResponse::ImageDigestsResolved(d)) => d,
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };

    let image_changes = diff_image_digests(&previous_digests, &next_digests);
    let image_changed_despite_same_git = image_changes.iter().any(|c| c.changed);

    // Masked env diff against manifest [env].required
    let stored_secrets = SecretRepo::list_metadata(&state.db.reader, &project.id)
        .await
        .unwrap_or_default();
    let stored_keys: HashSet<String> = stored_secrets.iter().map(|s| s.key.clone()).collect();
    let mut masked_env_diff = Vec::new();
    let mut missing_required = Vec::new();
    if let Some(m) = &manifest {
        for req_key in &m.env.required {
            let present = stored_keys.contains(req_key)
                || (req_key == "DATABASE_URL" && m.postgres_spec().is_some());
            if !present {
                missing_required.push(req_key.clone());
            }
            masked_env_diff.push(MaskedEnvDiffItem {
                key: req_key.clone(),
                status: if present {
                    "present".to_owned()
                } else {
                    "missing_required".to_owned()
                },
                masked_preview: if present {
                    "••••••••".to_owned()
                } else {
                    "(missing)".to_owned()
                },
            });
        }
    }
    for s in &stored_secrets {
        if !masked_env_diff.iter().any(|item| item.key == s.key) {
            masked_env_diff.push(MaskedEnvDiffItem {
                key: s.key.clone(),
                status: "present".to_owned(),
                masked_preview: "••••••••".to_owned(),
            });
        }
    }

    // Dependency readiness & resource estimation
    let mut dependency_checks = Vec::new();
    let mut est_mem_mb: u64 = 128;
    let mut est_cpu: f64 = 0.25;

    if project.db_mode.starts_with("postgres")
        || manifest.as_ref().and_then(|m| m.postgres_spec()).is_some()
    {
        dependency_checks.push(DependencyReadinessItem {
            name: "PostgreSQL".to_owned(),
            kind: "postgres".to_owned(),
            required: true,
            ready: true,
            detail: "Managed PostgreSQL configured".to_owned(),
        });
        est_mem_mb += 64;
    }

    if let Ok(Some(rcfg)) = ProjectRedisRepo::get(&state.db.reader, &project.id).await
        && rcfg.enabled
    {
        dependency_checks.push(DependencyReadinessItem {
            name: format!("Redis ({})", rcfg.mode),
            kind: "redis".to_owned(),
            required: rcfg.required,
            ready: true,
            detail: format!("maxmemory={}, engine={}", rcfg.maxmemory, rcfg.engine),
        });
        est_mem_mb += 64;
    }

    // Polling bot safety guard: never run overlapping polling instances!
    let polling_guard_active = policy.polling_bot_guard
        || manifest
            .as_ref()
            .and_then(|m| m.deployment.polling_bot_guard)
            .unwrap_or(false)
        || is_polling_bot_candidate;
    let zero_downtime_effective = policy.zero_downtime_enabled && !polling_guard_active;

    let mut consistency_warnings = Vec::new();
    if policy.zero_downtime_enabled && polling_guard_active {
        consistency_warnings.push(
            "Polling bot guard active: zero-downtime overlapping rollout disabled to prevent competing Telegram/bot polling instances."
                .to_owned(),
        );
    }
    if !missing_required.is_empty() {
        consistency_warnings.push(format!(
            "Missing required environment keys: {}",
            missing_required.join(", ")
        ));
    }
    if project.stack_services.len() > 1 {
        est_cpu += (project.stack_services.len() as f64 - 1.0) * 0.25;
        est_mem_mb += (project.stack_services.len() as u64 - 1) * 96;
    }

    Ok(Json(DeployDryRunReport {
        project_slug: project.slug,
        trigger_mode: policy.trigger_mode,
        image_tag_strategy: policy.image_tag_strategy,
        polling_bot_guard: polling_guard_active,
        zero_downtime_effective,
        graceful_shutdown_secs: policy.graceful_shutdown_secs,
        image_changes,
        image_changed_despite_same_git,
        masked_env_diff,
        dependency_checks,
        estimated_cpu_cores: (est_cpu * 100.0).round() / 100.0,
        estimated_memory_mb: est_mem_mb,
        ready_to_deploy: missing_required.is_empty(),
        consistency_warnings,
    }))
}

pub async fn compare_project_deployments(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
    Query(query): Query<CompareDeploymentsQuery>,
) -> Result<Json<DeploymentComparison>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let from_dep = DeploymentRepo::get_by_id(&state.db.reader, &query.from)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .filter(|d| d.project_id == project.id)
        .ok_or_else(|| ApiError::not_found(&request_id, "source deployment not found"))?;
    let to_dep = DeploymentRepo::get_by_id(&state.db.reader, &query.to)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .filter(|d| d.project_id == project.id)
        .ok_or_else(|| ApiError::not_found(&request_id, "target deployment not found"))?;

    let from_meta = DeploymentMetadataRepo::get(&state.db.reader, &from_dep.id)
        .await
        .ok()
        .flatten();
    let to_meta = DeploymentMetadataRepo::get(&state.db.reader, &to_dep.id)
        .await
        .ok()
        .flatten();

    let from_digests = from_meta
        .as_ref()
        .map(|m| m.resolved_image_digests.clone())
        .unwrap_or_default();
    let to_digests = to_meta
        .as_ref()
        .map(|m| m.resolved_image_digests.clone())
        .unwrap_or_default();
    let digest_changes = diff_image_digests(&from_digests, &to_digests);

    let duration_delta_ms = match (
        from_meta.as_ref().and_then(|m| m.duration_ms),
        to_meta.as_ref().and_then(|m| m.duration_ms),
    ) {
        (Some(a), Some(b)) => Some(b - a),
        _ => None,
    };

    Ok(Json(DeploymentComparison {
        from_deployment_id: from_dep.id,
        to_deployment_id: to_dep.id,
        from_release_id: from_dep.release_id,
        to_release_id: to_dep.release_id,
        commit_changed: from_dep.commit_sha != to_dep.commit_sha,
        from_commit: from_dep.commit_sha,
        to_commit: to_dep.commit_sha,
        env_fingerprint_changed: from_meta
            .as_ref()
            .and_then(|m| m.env_fingerprint.as_deref())
            != to_meta.as_ref().and_then(|m| m.env_fingerprint.as_deref()),
        from_phase: from_meta
            .as_ref()
            .map(|m| m.phase.clone())
            .unwrap_or(from_dep.state),
        to_phase: to_meta
            .as_ref()
            .map(|m| m.phase.clone())
            .unwrap_or(to_dep.state),
        digest_changes,
        duration_delta_ms,
    }))
}

/// Rolls back a deployment while pinning the exact previous immutable image digests
/// (preventing floating `:latest` drift) and preserving database migration compatibility.
pub async fn rollback_deployment_with_digests(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(deployment_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let dep = DeploymentRepo::get_by_id(&state.db.reader, &deployment_id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(
                &request_id,
                format!("deployment '{deployment_id}' not found"),
            )
        })?;
    let target_release = dep.previous_release_id.clone().ok_or_else(|| {
        ApiError::bad_request(
            &request_id,
            "deployment has no previous_release_id to roll back to",
        )
    })?;
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &dep.project_id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, "project not found"))?;

    let meta = DeploymentMetadataRepo::get(&state.db.reader, &dep.id)
        .await
        .ok()
        .flatten();
    let prev_digests = meta
        .as_ref()
        .map(|m| m.previous_image_digests.clone())
        .unwrap_or_default();

    let mut pinned_override: Option<String> = None;
    if !prev_digests.is_empty()
        && let Ok(AgentResponse::ReleaseDigestsPinned { override_path }) = state
            .agent
            .call(RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: request_id.clone(),
                actor: actor.audit_actor(),
                timeout_secs: Some(15),
                operation: AgentOperation::PinReleaseDigests {
                    project_slug: project.slug.clone(),
                    release_id: target_release.clone(),
                    digests: prev_digests.clone(),
                },
            })
            .await
    {
        pinned_override = Some(override_path);
    }

    let rollback_dep = DeploymentRepo::create(
        &state.db.writer,
        NewDeployment {
            project_id: project.id.clone(),
            release_id: target_release.clone(),
            commit_sha: dep.commit_sha.clone(),
            previous_release_id: Some(dep.release_id.clone()),
            created_by: actor.audit_actor(),
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    let _ = DeploymentMetadataRepo::upsert(
        &state.db.writer,
        DeploymentMetadataRecord {
            deployment_id: rollback_dep.id.clone(),
            phase: DeploymentPhase::RollingBack.as_str().to_owned(),
            resolved_image_digests: prev_digests.clone(),
            previous_image_digests: meta.map(|m| m.resolved_image_digests).unwrap_or_default(),
            trigger_source: "rollback".to_owned(),
            ci_run_id: None,
            ci_workflow: None,
            env_fingerprint: project.active_env_fingerprint.clone(),
            duration_ms: None,
            updated_at: now_rfc3339(),
        },
    )
    .await;

    let job = state
        .jobs
        .enqueue_and_wake(NewJob {
            kind: "project.rollback".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            idempotency_key: Some(format!("rollback-digest:{}:{}", dep.id, new_id())),
            payload_json: json!({
                "deployment_id": rollback_dep.id,
                "project_id": project.id,
                "target_release_id": target_release,
                "compose_file": project.compose_file,
                "systemd_unit": null,
                "preserve_database_migrations": true,
            }),
            max_attempts: 1,
            created_by: actor.audit_actor(),
        })
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("job error: {err}")))?;

    Ok(Json(json!({
        "deployment": rollback_dep,
        "job": job,
        "pinned_digests": prev_digests,
        "pinned_override": pinned_override,
        "database_migrations_preserved": true,
    })))
}

fn inspect_project_deploy_sources(
    project: &ProjectRecord,
) -> (Option<ProjectManifest>, Vec<(String, String)>, bool) {
    let dir = Path::new(&project.working_dir);
    let manifest = dir
        .join("rustops.toml")
        .is_file()
        .then(|| fs::read_to_string(dir.join("rustops.toml")).ok())
        .flatten()
        .and_then(|s| ProjectManifest::from_toml_str(&s).ok());

    let mut images = Vec::new();
    let mut polling_bot_hint =
        project.port.is_none() && manifest.as_ref().and_then(|m| m.network.port).is_none();

    if let Some(m) = &manifest
        && m.env
            .required
            .iter()
            .any(|k| k.contains("BOT_TOKEN") || k.contains("TELEGRAM"))
    {
        polling_bot_hint = true;
    }

    for cand in [
        project
            .compose_file
            .as_deref()
            .unwrap_or("docker-compose.yml"),
        "docker-compose.yaml",
        "compose.yml",
        "compose.yaml",
    ] {
        let p = dir.join(cand);
        if p.is_file()
            && let Ok(text) = fs::read_to_string(p)
        {
            let parsed = parse_compose_file(&text);
            for svc in parsed.services {
                if let Some(img) = svc.image {
                    // Expand simple `${VAR:-default}` default value for dry-run digest lookup
                    let resolved_img = expand_compose_default(&img);
                    images.push((svc.name, resolved_img));
                }
            }
            break;
        }
    }

    (manifest, images, polling_bot_hint)
}

fn expand_compose_default(raw: &str) -> String {
    if let Some(start) = raw.find("${")
        && let Some(end) = raw[start..].find('}')
    {
        let inner = &raw[start + 2..start + end];
        if let Some((_, default_val)) = inner.split_once(":-") {
            return format!(
                "{}{}{}",
                &raw[..start],
                default_val,
                &raw[start + end + 1..]
            );
        }
    }
    raw.to_owned()
}
