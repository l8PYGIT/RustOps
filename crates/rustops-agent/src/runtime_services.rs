use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bollard::Docker;
use bollard::container::{InspectContainerOptions, ListContainersOptions, StatsOptions};
use futures_util::StreamExt;
use rustops_protocol::{
    CrashTimelineEvent, ExpectedProjectService, PortBindingInfo, ProjectLogEntry,
    ProjectLogsResponse, ProjectManifest, ProjectRuntimeService, ProjectRuntimeSnapshot,
    ProjectServiceActionKind, RegistryAuth, RpcError, RpcErrorCode, RuntimeContainerStats,
    SanitizedServiceInspect, ServiceOrigin, ServiceReconcileState, VolumeMountInfo,
    classify_log_level, parse_compose_file, redact_log_line, sanitize_env_pairs,
};
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::deploy::{
    ScopedDockerConfig, find_active_compose_file, redact_registry_output,
    resolve_writable_docker_home,
};
use crate::policy_engine::PolicyEngine;

const GENERATED_COMPOSE_FILE: &str = "docker-compose.rustops.yml";
const GENERATED_NETWORK_OVERRIDE_FILE: &str = "docker-compose.rustops-network.yml";
const MAX_CONCURRENT_DOCKER_INSPECTS: usize = 4;

fn validate_service_token(val: &str, field: &str) -> Result<(), RpcError> {
    let trimmed = val.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with('-')
        || !trimmed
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

fn resolve_project_current_dir(policy: &PolicyEngine, project_slug: &str) -> PathBuf {
    let base_root = policy
        .config()
        .adopt_boundaries
        .allow_compose_roots
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/srv/rustops/releases"));
    base_root.join(project_slug).join("current")
}

/// Pure helper that constructs isolated `docker compose` CLI arguments targeting a single service.
/// Guarantees `--no-deps` on recreate/rebuild so sibling services are never unintentionally restarted.
pub fn build_isolated_service_compose_args(
    compose_project: &str,
    compose_file: &str,
    network_override: Option<&str>,
    service_name: &str,
    action: ProjectServiceActionKind,
    stop_timeout_secs: Option<u32>,
) -> Vec<String> {
    let mut args = vec![
        "compose".to_owned(),
        "-p".to_owned(),
        compose_project.to_owned(),
        "-f".to_owned(),
        compose_file.to_owned(),
    ];
    if let Some(ov) = network_override {
        args.push("-f".to_owned());
        args.push(ov.to_owned());
    }
    match action {
        ProjectServiceActionKind::Start => {
            args.push("start".to_owned());
            args.push(service_name.to_owned());
        }
        ProjectServiceActionKind::Stop => {
            args.push("stop".to_owned());
            if let Some(t) = stop_timeout_secs {
                args.push("-t".to_owned());
                args.push(t.clamp(1, 600).to_string());
            }
            args.push(service_name.to_owned());
        }
        ProjectServiceActionKind::Restart => {
            args.push("restart".to_owned());
            if let Some(t) = stop_timeout_secs {
                args.push("-t".to_owned());
                args.push(t.clamp(1, 600).to_string());
            }
            args.push(service_name.to_owned());
        }
        ProjectServiceActionKind::Recreate => {
            args.extend([
                "up".to_owned(),
                "-d".to_owned(),
                "--force-recreate".to_owned(),
                "--no-deps".to_owned(),
                service_name.to_owned(),
            ]);
        }
        ProjectServiceActionKind::Pull => {
            args.push("pull".to_owned());
            args.push(service_name.to_owned());
        }
        ProjectServiceActionKind::Rebuild => {
            args.extend([
                "up".to_owned(),
                "-d".to_owned(),
                "--build".to_owned(),
                "--no-deps".to_owned(),
                service_name.to_owned(),
            ]);
        }
    }
    args
}

fn is_synthetic_fallback_app(exp: &ExpectedProjectService, project_slug: &str) -> bool {
    exp.service_name == "app"
        && exp.origin == ServiceOrigin::RustOpsManaged
        && exp.expected_image.is_none()
        && exp.managed_container_name.as_deref() == Some(&format!("rustops-app-{project_slug}"))
}

fn is_managed_infra_service(exp: &ExpectedProjectService) -> bool {
    exp.origin == ServiceOrigin::RustOpsManaged
        && (exp.service_name.starts_with("postgres ")
            || exp.is_redis
            || exp
                .managed_container_name
                .as_deref()
                .is_some_and(|c| c == "rustops-postgres" || c.starts_with("rustops-pg-")))
}

/// Enriches and reconciles `expected_services` against the active release directory (`current/`):
/// - Reads `rustops.toml` (when present) to discover `[compose].service` and `[[components]]` primary flags.
/// - Reads the active Compose file (`docker-compose.rustops.yml` or repo Compose file).
/// - Drops any stale server-synthesized fallback `app` (`rustops-app-<slug>`) when the active
///   Compose file defines services that do not include `app`.
/// - Promotes the exact primary service (`[compose].service`, `[[components]] primary = true`,
///   single-container `app`, or first non-Redis service) to `is_primary = true`.
pub fn merge_active_release_expected_services(
    project_slug: &str,
    current_dir: &Path,
    explicit_compose_file: Option<&str>,
    mut expected_services: Vec<ExpectedProjectService>,
) -> Vec<ExpectedProjectService> {
    if !current_dir.is_dir() {
        return expected_services;
    }

    let manifest = current_dir
        .join("rustops.toml")
        .is_file()
        .then(|| fs::read_to_string(current_dir.join("rustops.toml")).ok())
        .flatten()
        .and_then(|s| ProjectManifest::from_toml_str(&s).ok());

    let compose_rel = explicit_compose_file
        .map(str::trim)
        .filter(|s| !s.is_empty() && current_dir.join(s).is_file())
        .map(str::to_owned)
        .or_else(|| {
            manifest
                .as_ref()
                .and_then(|m| m.compose.file.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty() && current_dir.join(s).is_file())
                .map(str::to_owned)
        })
        .or_else(|| find_active_compose_file(current_dir));

    let Some(rel) = compose_rel else {
        return expected_services;
    };
    let path = current_dir.join(&rel);
    let Ok(yaml) = fs::read_to_string(&path) else {
        return expected_services;
    };

    let parsed = parse_compose_file(&yaml);
    if parsed.services.is_empty() {
        return expected_services;
    }

    let is_generated = rel == GENERATED_COMPOSE_FILE;
    let is_single_generated_app =
        is_generated && parsed.services.len() == 1 && parsed.services[0].name == "app";

    // Remove phantom server-synthesized fallback `app` whenever the active Compose stack does NOT define `app`.
    if !parsed.services.iter().any(|s| s.name == "app") {
        expected_services.retain(|e| !is_synthetic_fallback_app(e, project_slug));
    }

    let manifest_compose_primary = manifest
        .as_ref()
        .and_then(|m| m.compose.service.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let manifest_component_primary = manifest.as_ref().and_then(|m| {
        m.components
            .iter()
            .find(|c| c.primary)
            .or_else(|| {
                ["app", "web", "api"]
                    .iter()
                    .find_map(|pref| m.components.iter().find(|c| c.name.trim() == *pref))
            })
            .map(|c| c.name.trim())
    });

    let existing_non_fallback_primary = expected_services
        .iter()
        .find(|e| {
            e.is_primary
                && !is_synthetic_fallback_app(e, project_slug)
                && parsed.services.iter().any(|s| s.name == e.service_name)
        })
        .map(|e| e.service_name.clone());

    let primary_name: String = manifest_compose_primary
        .filter(|p| parsed.services.iter().any(|s| s.name == *p))
        .map(str::to_owned)
        .or_else(|| {
            manifest_component_primary
                .filter(|p| parsed.services.iter().any(|s| s.name == *p))
                .map(str::to_owned)
        })
        .or(existing_non_fallback_primary)
        .or_else(|| {
            if is_generated {
                ["app", "web", "api"].iter().find_map(|pref| {
                    parsed
                        .services
                        .iter()
                        .find(|s| s.name == *pref)
                        .map(|s| s.name.clone())
                })
            } else {
                None
            }
        })
        .or_else(|| {
            parsed
                .services
                .iter()
                .find(|s| s.detected_redis.is_none())
                .map(|s| s.name.clone())
        })
        .unwrap_or_else(|| parsed.services[0].name.clone());

    // Clear stale primary flags on existing entries before assigning the authoritative primary.
    for exp in &mut expected_services {
        exp.is_primary = exp.service_name == primary_name;
    }

    // Preserve any managed infra entries (e.g. shared/dedicated Postgres) after Compose services
    // so the primary Compose service renders first.
    let mut infra_tail: Vec<ExpectedProjectService> = Vec::new();
    expected_services.retain(|e| {
        if is_managed_infra_service(e) && !parsed.services.iter().any(|s| s.name == e.service_name)
        {
            infra_tail.push(e.clone());
            false
        } else {
            true
        }
    });

    for svc in parsed.services {
        let is_primary = svc.name == primary_name;
        let is_redis = svc.detected_redis.is_some();
        let manifest_comp = manifest
            .as_ref()
            .and_then(|m| m.components.iter().find(|c| c.name.trim() == svc.name));
        let origin = if is_single_generated_app {
            ServiceOrigin::RustOpsManaged
        } else if is_generated {
            if manifest_comp.is_some() {
                ServiceOrigin::RepositoryManaged
            } else {
                ServiceOrigin::UiManaged
            }
        } else {
            ServiceOrigin::RepositoryManaged
        };
        let managed_container_name = if is_single_generated_app {
            Some(format!("rustops-app-{project_slug}"))
        } else if is_generated {
            Some(format!("rustops-app-{project_slug}-{}", svc.name))
        } else {
            None
        };
        let required = manifest_comp.map(|c| c.required).unwrap_or(!is_redis);

        if let Some(existing) = expected_services
            .iter_mut()
            .find(|e| e.service_name == svc.name)
        {
            existing.is_primary = is_primary;
            existing.is_redis = existing.is_redis || is_redis;
            existing.origin = origin;
            if existing.expected_image.is_none() {
                existing.expected_image = svc.image;
            }
            if existing.depends_on.is_empty() {
                existing.depends_on = svc.depends_on;
            }
            if existing.managed_container_name.is_none() {
                existing.managed_container_name = managed_container_name;
            }
        } else {
            expected_services.push(ExpectedProjectService {
                service_name: svc.name,
                origin,
                expected_image: svc.image,
                depends_on: svc.depends_on,
                is_primary,
                is_redis,
                required,
                managed_container_name,
            });
        }
    }

    expected_services.extend(infra_tail);
    expected_services
}

/// Pure reconciliation function matching expected project services against inspected live containers.
/// Produces Running, Stopped, Failed, Degraded, Missing, Orphaned, and Drift states deterministically.
pub fn reconcile_project_services(
    project_slug: &str,
    active_release: Option<String>,
    mut expected: Vec<ExpectedProjectService>,
    live: Vec<ProjectRuntimeService>,
) -> ProjectRuntimeSnapshot {
    let mut live_by_service: HashMap<String, ProjectRuntimeService> = HashMap::new();
    let mut live_by_container: HashMap<String, ProjectRuntimeService> = HashMap::new();
    for svc in live {
        if let Some(cname) = &svc.container_name {
            live_by_container.insert(cname.clone(), svc.clone());
        }
        live_by_service.insert(svc.service_name.clone(), svc);
    }

    // Defense-in-depth: if `expected` has no non-infra services (or ONLY a synthetic fallback `app`
    // that doesn't match any live container), yet live Compose containers for this project exist
    // without an `app` container, do not report a phantom Missing `app` or falsely mark real
    // Compose containers as Orphaned.
    let non_infra_expected: Vec<&ExpectedProjectService> = expected
        .iter()
        .filter(|e| !is_managed_infra_service(e))
        .collect();
    let only_missing_fallback_app = non_infra_expected.len() == 1
        && is_synthetic_fallback_app(non_infra_expected[0], project_slug)
        && !live_by_service.contains_key("app")
        && !live_by_container.contains_key(&format!("rustops-app-{project_slug}"));
    let has_unmatched_live_compose = live_by_service.values().any(|svc| {
        let matches_infra = expected.iter().any(|e| {
            is_managed_infra_service(e)
                && (e.service_name == svc.service_name
                    || e.managed_container_name.as_deref() == svc.container_name.as_deref())
        });
        !matches_infra
    });
    let promote_live_as_expected =
        (non_infra_expected.is_empty() || only_missing_fallback_app) && has_unmatched_live_compose;

    if only_missing_fallback_app && has_unmatched_live_compose {
        expected.retain(|e| !is_synthetic_fallback_app(e, project_slug));
    }

    let mut matched_containers: HashSet<String> = HashSet::new();
    let mut matched_services: HashSet<String> = HashSet::new();
    let mut result_services: Vec<ProjectRuntimeService> = Vec::new();

    for exp in expected {
        let found = exp
            .managed_container_name
            .as_ref()
            .and_then(|cn| live_by_container.get(cn))
            .or_else(|| live_by_service.get(&exp.service_name))
            .cloned();

        if let Some(mut actual) = found {
            matched_services.insert(actual.service_name.clone());
            if let Some(cn) = &actual.container_name {
                matched_containers.insert(cn.clone());
            }
            actual.service_name = exp.service_name;
            actual.origin = exp.origin;
            actual.is_primary = exp.is_primary;
            actual.is_redis = exp.is_redis || actual.is_redis;
            actual.required = exp.required;
            if actual.depends_on.is_empty() {
                actual.depends_on = exp.depends_on;
            }
            if actual.active_release.is_none() {
                actual.active_release = active_release.clone();
            }

            // Detect configuration drift (expected image mismatch when running)
            if let (Some(exp_img), Some(act_img)) = (&exp.expected_image, &actual.image)
                && !exp_img.contains("${")
                && normalize_image_ref(exp_img) != normalize_image_ref(act_img)
            {
                actual.drift_reasons.push(format!(
                    "image drift: expected '{exp_img}', running '{act_img}'"
                ));
                if actual.state == ServiceReconcileState::Running {
                    actual.state = ServiceReconcileState::Drift;
                }
            }
            result_services.push(actual);
        } else {
            // Expected service with no matching container -> Missing (always shown!)
            result_services.push(ProjectRuntimeService {
                service_name: exp.service_name,
                container_name: exp.managed_container_name,
                container_id: None,
                origin: exp.origin,
                state: ServiceReconcileState::Missing,
                drift_reasons: Vec::new(),
                image: exp.expected_image,
                image_digest: None,
                uptime_secs: None,
                health_status: None,
                restart_count: 0,
                last_exit_code: None,
                last_failure_reason: Some("Expected container not found in Docker".to_owned()),
                oom_killed: false,
                stats: RuntimeContainerStats::default(),
                networks: Vec::new(),
                ports: Vec::new(),
                volumes: Vec::new(),
                depends_on: exp.depends_on,
                active_release: active_release.clone(),
                is_primary: exp.is_primary,
                is_redis: exp.is_redis,
                required: exp.required,
            });
        }
    }

    // Any remaining live containers belonging to this project
    let mut unmatched_live: Vec<ProjectRuntimeService> = live_by_service
        .into_values()
        .filter(|svc| {
            let by_name = matched_services.contains(&svc.service_name);
            let by_cont = svc
                .container_name
                .as_ref()
                .is_some_and(|c| matched_containers.contains(c));
            !by_name && !by_cont
        })
        .collect();
    unmatched_live.sort_by(|a, b| a.service_name.cmp(&b.service_name));

    if promote_live_as_expected && !unmatched_live.is_empty() {
        let primary_idx = unmatched_live.iter().position(|s| !s.is_redis).unwrap_or(0);
        let mut promoted: Vec<ProjectRuntimeService> = unmatched_live
            .into_iter()
            .enumerate()
            .map(|(idx, mut svc)| {
                svc.origin = ServiceOrigin::RepositoryManaged;
                svc.is_primary = idx == primary_idx;
                svc.required = !svc.is_redis;
                if svc.active_release.is_none() {
                    svc.active_release = active_release.clone();
                }
                svc
            })
            .collect();
        // Place promoted Compose services before any trailing managed infrastructure cards
        promoted.extend(result_services);
        result_services = promoted;
    } else {
        for mut svc in unmatched_live {
            svc.state = ServiceReconcileState::Orphaned;
            svc.drift_reasons.push(
                "Container is present in compose project but not declared in current config"
                    .to_owned(),
            );
            result_services.push(svc);
        }
    }

    let now_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    ProjectRuntimeSnapshot {
        project_slug: project_slug.to_owned(),
        active_release,
        services: result_services,
        collected_at: now_epoch.to_string(),
    }
}

fn normalize_image_ref(img: &str) -> String {
    let stripped = img.trim().split('@').next().unwrap_or(img.trim());
    stripped
        .strip_prefix("docker.io/library/")
        .or_else(|| stripped.strip_prefix("library/"))
        .unwrap_or(stripped)
        .to_ascii_lowercase()
}

pub async fn inspect_project_services(
    policy: &PolicyEngine,
    project_slug: &str,
    explicit_compose_file: Option<&str>,
    expected_services: Vec<ExpectedProjectService>,
    active_release: Option<String>,
    include_stats: bool,
) -> Result<ProjectRuntimeSnapshot, RpcError> {
    validate_service_token(project_slug, "project_slug")?;

    let current_dir = resolve_project_current_dir(policy, project_slug);
    let compose_project = format!("rustops-{project_slug}");

    // Parse active release Compose file & rustops.toml on disk so expected services and Primary are exact
    let expected_services = merge_active_release_expected_services(
        project_slug,
        &current_dir,
        explicit_compose_file,
        expected_services,
    );

    let managed_containers: HashSet<String> = expected_services
        .iter()
        .filter_map(|e| e.managed_container_name.clone())
        .collect();

    let live = match Docker::connect_with_local_defaults() {
        Ok(docker) => {
            collect_live_project_containers(
                &docker,
                project_slug,
                &compose_project,
                &managed_containers,
                active_release.as_deref(),
                include_stats,
            )
            .await
        }
        Err(_) => Vec::new(),
    };

    Ok(reconcile_project_services(
        project_slug,
        active_release,
        expected_services,
        live,
    ))
}

async fn collect_live_project_containers(
    docker: &Docker,
    project_slug: &str,
    compose_project: &str,
    managed_containers: &HashSet<String>,
    active_release: Option<&str>,
    include_stats: bool,
) -> Vec<ProjectRuntimeService> {
    let Ok(containers) = docker
        .list_containers(Some(ListContainersOptions::<String> {
            all: true,
            ..Default::default()
        }))
        .await
    else {
        return Vec::new();
    };

    let prefix = format!("rustops-app-{project_slug}");
    let matching: Vec<_> = containers
        .into_iter()
        .filter(|c| {
            let cname = c
                .names
                .as_deref()
                .and_then(|n| n.first())
                .map(|s| s.trim_start_matches('/'))
                .unwrap_or("");
            let labels = c.labels.as_ref();
            let in_compose = labels
                .and_then(|l| l.get("com.docker.compose.project"))
                .is_some_and(|p| p == compose_project);
            let is_managed = managed_containers.contains(cname);
            let is_prefix = cname == prefix || cname.starts_with(&format!("{prefix}-"));
            in_compose || is_managed || is_prefix
        })
        .collect();

    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_DOCKER_INSPECTS));
    let mut handles = Vec::with_capacity(matching.len());
    for summary in matching {
        let docker = docker.clone();
        let sem = Arc::clone(&sem);
        let rel = active_release.map(str::to_owned);
        handles.push(tokio::spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return None;
            };
            let id = summary.id.clone()?;
            let cname = summary
                .names
                .as_deref()
                .and_then(|n| n.first())
                .map(|s| s.trim_start_matches('/').to_owned())
                .unwrap_or_else(|| id.chars().take(12).collect());
            let labels = summary.labels.unwrap_or_default();
            let svc_name = labels
                .get("com.docker.compose.service")
                .cloned()
                .unwrap_or_else(|| cname.clone());

            let inspect = tokio::time::timeout(
                Duration::from_secs(3),
                docker.inspect_container(&id, Some(InspectContainerOptions { size: false })),
            )
            .await
            .ok()
            .and_then(Result::ok);

            let stats = if include_stats && summary.state.as_deref() == Some("running") {
                fetch_container_stats_once(&docker, &id).await
            } else {
                RuntimeContainerStats::default()
            };

            let mut image_digest: Option<String> = None;
            let mut restart_count: u32 = 0;
            let mut last_exit_code: Option<i64> = None;
            let mut last_failure_reason: Option<String> = None;
            let mut oom_killed = false;
            let mut health_status: Option<String> = None;
            let mut uptime_secs: Option<u64> = None;
            let mut networks: Vec<String> = Vec::new();
            let mut volumes: Vec<VolumeMountInfo> = Vec::new();

            if let Some(ins) = inspect {
                restart_count = ins.restart_count.unwrap_or(0).max(0) as u32;
                if let Some(img_id) = ins.image
                    && img_id.starts_with("sha256:")
                {
                    image_digest = Some(img_id);
                }
                if let Some(st) = ins.state {
                    last_exit_code = st.exit_code;
                    oom_killed = st.oom_killed.unwrap_or(false);
                    if let Some(err) = st.error.filter(|e| !e.trim().is_empty()) {
                        last_failure_reason = Some(err);
                    } else if oom_killed {
                        last_failure_reason =
                            Some("Container killed by OOM killer (exit 137)".to_owned());
                    }
                    if let Some(h) = st.health {
                        health_status = h.status.map(|s| s.to_string());
                    }
                    if st.running.unwrap_or(false)
                        && let Some(started) = st.started_at
                    {
                        uptime_secs = parse_rfc3339_uptime_secs(&started);
                    }
                }
                if let Some(net_settings) = ins.network_settings
                    && let Some(nets) = net_settings.networks
                {
                    networks = nets.keys().cloned().collect();
                    networks.sort();
                }
                if let Some(mounts) = ins.mounts {
                    for m in mounts {
                        let source = m
                            .name
                            .or(m.source)
                            .unwrap_or_else(|| "anonymous".to_owned());
                        let destination = m.destination.unwrap_or_default();
                        let mount_type = m
                            .typ
                            .map(|t| t.to_string())
                            .unwrap_or_else(|| "volume".to_owned());
                        volumes.push(VolumeMountInfo {
                            source,
                            destination,
                            read_only: !m.rw.unwrap_or(true),
                            mount_type,
                        });
                    }
                }
            }

            let ports: Vec<PortBindingInfo> = summary
                .ports
                .unwrap_or_default()
                .into_iter()
                .map(|p| PortBindingInfo {
                    host_ip: p.ip,
                    host_port: p.public_port,
                    container_port: p.private_port,
                    protocol: p
                        .typ
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| "tcp".to_owned()),
                })
                .collect();

            let raw_state = summary
                .state
                .as_deref()
                .unwrap_or("unknown")
                .to_ascii_lowercase();
            let state = match raw_state.as_str() {
                "running" => {
                    if health_status
                        .as_deref()
                        .is_some_and(|h| h.eq_ignore_ascii_case("unhealthy"))
                    {
                        ServiceReconcileState::Degraded
                    } else if health_status
                        .as_deref()
                        .is_some_and(|h| h.eq_ignore_ascii_case("starting"))
                    {
                        ServiceReconcileState::Starting
                    } else {
                        ServiceReconcileState::Running
                    }
                }
                "restarting" => ServiceReconcileState::Restarting,
                "exited" | "dead" => {
                    if last_exit_code.unwrap_or(0) != 0 || oom_killed {
                        ServiceReconcileState::Failed
                    } else {
                        ServiceReconcileState::Stopped
                    }
                }
                "created" | "paused" => ServiceReconcileState::Stopped,
                _ => ServiceReconcileState::Stopped,
            };

            let is_redis =
                rustops_protocol::detect_redis_engine(summary.image.as_deref(), &[]).is_some();

            Some(ProjectRuntimeService {
                service_name: svc_name,
                container_name: Some(cname),
                container_id: Some(id.chars().take(12).collect()),
                origin: ServiceOrigin::External,
                state,
                drift_reasons: Vec::new(),
                image: summary.image,
                image_digest,
                uptime_secs,
                health_status,
                restart_count,
                last_exit_code,
                last_failure_reason,
                oom_killed,
                stats,
                networks,
                ports,
                volumes,
                depends_on: Vec::new(),
                active_release: rel,
                is_primary: false,
                is_redis,
                required: true,
            })
        }));
    }

    let mut out = Vec::new();
    for h in handles {
        if let Ok(Some(item)) = h.await {
            out.push(item);
        }
    }
    out
}

async fn fetch_container_stats_once(docker: &Docker, container_id: &str) -> RuntimeContainerStats {
    let opts = Some(StatsOptions {
        stream: false,
        one_shot: true,
    });
    let mut stream = docker.stats(container_id, opts);
    let Ok(Some(Ok(st))) = tokio::time::timeout(Duration::from_secs(3), stream.next()).await else {
        return RuntimeContainerStats::default();
    };

    let cpu_delta = st
        .cpu_stats
        .cpu_usage
        .total_usage
        .saturating_sub(st.precpu_stats.cpu_usage.total_usage);
    let system_delta = st
        .cpu_stats
        .system_cpu_usage
        .unwrap_or(0)
        .saturating_sub(st.precpu_stats.system_cpu_usage.unwrap_or(0));
    let online_cpus = st
        .cpu_stats
        .online_cpus
        .map(|c| c as f64)
        .or_else(|| {
            st.cpu_stats
                .cpu_usage
                .percpu_usage
                .as_ref()
                .map(|v| v.len() as f64)
        })
        .unwrap_or(1.0)
        .max(1.0);
    let cpu_percent = if system_delta > 0 && cpu_delta > 0 {
        Some(
            ((cpu_delta as f64 / system_delta as f64) * online_cpus * 100.0 * 100.0).round()
                / 100.0,
        )
    } else {
        Some(0.0)
    };

    let (net_rx, net_tx) = st.networks.as_ref().map_or((0, 0), |nets| {
        nets.values().fold((0u64, 0u64), |(rx, tx), n| {
            (rx + n.rx_bytes, tx + n.tx_bytes)
        })
    });

    let (mut blk_r, mut blk_w) = (0u64, 0u64);
    if let Some(entries) = st.blkio_stats.io_service_bytes_recursive {
        for e in entries {
            match e.op.to_ascii_lowercase().as_str() {
                "read" => blk_r += e.value,
                "write" => blk_w += e.value,
                _ => {}
            }
        }
    }

    RuntimeContainerStats {
        cpu_percent,
        memory_bytes: st.memory_stats.usage,
        memory_limit_bytes: st.memory_stats.limit,
        net_rx_bytes: Some(net_rx),
        net_tx_bytes: Some(net_tx),
        block_read_bytes: Some(blk_r),
        block_write_bytes: Some(blk_w),
        pids: st.pids_stats.current,
    }
}

fn parse_rfc3339_uptime_secs(raw: &str) -> Option<u64> {
    // Minimal zero-dep RFC3339 UTC timestamp delta via `date -u -d` fallback avoided:
    // parse YYYY-MM-DDTHH:MM:SS accurately via civil-to-days formula.
    let s = raw.trim();
    if s.len() < 19 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    let hh: i64 = s.get(11..13)?.parse().ok()?;
    let mm: i64 = s.get(14..16)?.parse().ok()?;
    let ss: i64 = s.get(17..19)?.parse().ok()?;
    if y < 1970 {
        return None;
    }
    let days = days_from_civil(y, m, d);
    let started_epoch = days * 86_400 + hh * 3_600 + mm * 60 + ss;
    let now_epoch = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    Some(now_epoch.saturating_sub(started_epoch).max(0) as u64)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_project_service_action(
    policy: &PolicyEngine,
    project_slug: &str,
    service_name: &str,
    container_name: Option<&str>,
    explicit_compose_file: Option<&str>,
    action: ProjectServiceActionKind,
    registry_auths: &[RegistryAuth],
    stop_timeout_secs: Option<u32>,
) -> Result<(ServiceReconcileState, String, Option<String>), RpcError> {
    validate_service_token(project_slug, "project_slug")?;
    validate_service_token(service_name, "service_name")?;
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "project service action denied in strict-deny fallback mode".to_owned(),
        });
    }

    // RustOps-managed standalone infra containers (dedicated/shared Postgres or Redis)
    if let Some(cn) = container_name
        && (cn.starts_with("rustops-pg-")
            || cn.starts_with("rustops-redis-")
            || cn == "rustops-postgres")
    {
        validate_service_token(cn, "container_name")?;
        let docker_sub = match action {
            ProjectServiceActionKind::Start => "start",
            ProjectServiceActionKind::Stop => "stop",
            ProjectServiceActionKind::Restart => "restart",
            _ => {
                return Err(RpcError {
                    code: RpcErrorCode::InvalidRequest,
                    message: format!(
                        "action '{}' is not supported directly on managed infrastructure container '{cn}'",
                        action.as_str()
                    ),
                });
            }
        };
        let out = Command::new("docker")
            .args([docker_sub, cn])
            .output()
            .await
            .map_err(|err| RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("failed executing docker {docker_sub} {cn}: {err}"),
            })?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("docker {docker_sub} {cn} failed: {err}"),
            });
        }
        let next_state = match action {
            ProjectServiceActionKind::Stop => ServiceReconcileState::Stopped,
            _ => ServiceReconcileState::Running,
        };
        return Ok((
            next_state,
            format!(
                "Executed {} on managed service '{}' ({cn})",
                action.as_str(),
                service_name
            ),
            None,
        ));
    }

    let current_dir = resolve_project_current_dir(policy, project_slug);
    if !current_dir.is_dir() {
        return Err(RpcError {
            code: RpcErrorCode::NotFound,
            message: format!("project '{project_slug}' has no active release directory"),
        });
    }

    let cf_rel = if current_dir.join(GENERATED_COMPOSE_FILE).is_file() {
        GENERATED_COMPOSE_FILE.to_owned()
    } else if let Some(explicit) = explicit_compose_file {
        explicit.to_owned()
    } else {
        find_active_compose_file(&current_dir).ok_or_else(|| RpcError {
            code: RpcErrorCode::UnsupportedRuntime,
            message: format!("project '{project_slug}' has no Compose file in active release"),
        })?
    };

    let cf_path = current_dir.join(&cf_rel);
    let network_override = current_dir.join(GENERATED_NETWORK_OVERRIDE_FILE);
    let net_ov_str = (network_override.is_file() && cf_rel != GENERATED_COMPOSE_FILE)
        .then(|| network_override.display().to_string());
    let compose_project = format!("rustops-{project_slug}");

    let args = build_isolated_service_compose_args(
        &compose_project,
        &cf_path.display().to_string(),
        net_ov_str.as_deref(),
        service_name,
        action,
        stop_timeout_secs,
    );

    let runtime_home = resolve_writable_docker_home();
    let default_docker_config = runtime_home.join(".docker");
    let xdg_config = runtime_home.join(".config");
    let xdg_cache = runtime_home.join(".cache");
    for d in [
        &runtime_home,
        &default_docker_config,
        &xdg_config,
        &xdg_cache,
    ] {
        let _ = fs::create_dir_all(d);
        let _ = fs::set_permissions(d, fs::Permissions::from_mode(0o700));
    }

    let scoped_auth = if !registry_auths.is_empty()
        && matches!(
            action,
            ProjectServiceActionKind::Pull
                | ProjectServiceActionKind::Recreate
                | ProjectServiceActionKind::Rebuild
        ) {
        Some(ScopedDockerConfig::write_for_deploy(
            &runtime_home,
            &format!("svc-{project_slug}-{service_name}"),
            registry_auths,
        )?)
    } else {
        None
    };

    let docker_config_dir = scoped_auth
        .as_ref()
        .map(ScopedDockerConfig::dir)
        .unwrap_or(default_docker_config.as_path());

    let out = Command::new("docker")
        .env("HOME", &runtime_home)
        .env("DOCKER_CONFIG", docker_config_dir)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_CACHE_HOME", &xdg_cache)
        .env("DOCKER_BUILDKIT", "1")
        .env("COMPOSE_DOCKER_CLI_BUILD", "1")
        .args(&args)
        .current_dir(&current_dir)
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed running docker compose {}: {err}", action.as_str()),
        })?;

    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let redacted = redact_registry_output(combined.trim(), registry_auths);

    if !out.status.success() {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "docker compose {} for service '{}' failed (exit {:?}): {}",
                action.as_str(),
                service_name,
                out.status.code(),
                redacted.chars().take(1500).collect::<String>()
            ),
        });
    }

    let next_state = match action {
        ProjectServiceActionKind::Stop => ServiceReconcileState::Stopped,
        _ => ServiceReconcileState::Running,
    };

    Ok((
        next_state,
        format!(
            "Service '{}' {} completed without affecting sibling services",
            service_name,
            action.as_str()
        ),
        (!redacted.is_empty()).then_some(redacted.chars().take(4096).collect()),
    ))
}

pub async fn inspect_project_service_detail(
    policy: &PolicyEngine,
    project_slug: &str,
    service_name: &str,
    container_name: Option<&str>,
    redact_values: &[String],
) -> Result<SanitizedServiceInspect, RpcError> {
    let _ = policy;
    validate_service_token(project_slug, "project_slug")?;
    validate_service_token(service_name, "service_name")?;

    let docker = Docker::connect_with_local_defaults().map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("docker unavailable: {err}"),
    })?;

    let compose_project = format!("rustops-{project_slug}");
    let target_id = if let Some(cn) = container_name {
        cn.to_owned()
    } else {
        let containers = docker
            .list_containers(Some(ListContainersOptions::<String> {
                all: true,
                ..Default::default()
            }))
            .await
            .map_err(|err| RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("failed listing containers: {err}"),
            })?;
        containers
            .into_iter()
            .find(|c| {
                let labels = c.labels.as_ref();
                labels
                    .and_then(|l| l.get("com.docker.compose.project"))
                    .is_some_and(|p| p == &compose_project)
                    && labels
                        .and_then(|l| l.get("com.docker.compose.service"))
                        .is_some_and(|s| s == service_name)
            })
            .and_then(|c| c.id)
            .ok_or_else(|| RpcError {
                code: RpcErrorCode::NotFound,
                message: format!("no container found for '{project_slug}/{service_name}'"),
            })?
    };

    let ins = docker
        .inspect_container(&target_id, Some(InspectContainerOptions { size: false }))
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::NotFound,
            message: format!("container inspect failed: {err}"),
        })?;

    let cfg = ins.config.unwrap_or_default();
    let st = ins.state.unwrap_or_default();
    let env_redacted = sanitize_env_pairs(&cfg.env.unwrap_or_default(), redact_values);

    let safe_labels: BTreeMap<String, String> = cfg
        .labels
        .unwrap_or_default()
        .into_iter()
        .filter(|(k, _)| {
            k.starts_with("com.docker.compose.") || k.starts_with("org.opencontainers.image.")
        })
        .collect();

    let mut networks: Vec<String> = ins
        .network_settings
        .and_then(|n| n.networks)
        .map(|m| m.into_keys().collect())
        .unwrap_or_default();
    networks.sort();

    let volumes: Vec<VolumeMountInfo> = ins
        .mounts
        .unwrap_or_default()
        .into_iter()
        .map(|m| VolumeMountInfo {
            source: m
                .name
                .or(m.source)
                .unwrap_or_else(|| "anonymous".to_owned()),
            destination: m.destination.unwrap_or_default(),
            read_only: !m.rw.unwrap_or(true),
            mount_type: m
                .typ
                .map(|t| t.to_string())
                .unwrap_or_else(|| "volume".to_owned()),
        })
        .collect();

    Ok(SanitizedServiceInspect {
        service_name: service_name.to_owned(),
        container_name: ins
            .name
            .unwrap_or_else(|| target_id.clone())
            .trim_start_matches('/')
            .to_owned(),
        container_id: ins.id.unwrap_or(target_id),
        image: cfg.image.unwrap_or_default(),
        image_digest: ins.image.filter(|s| s.starts_with("sha256:")),
        state: st
            .status
            .map(|s| s.to_string())
            .unwrap_or_else(|| "unknown".to_owned()),
        health_status: st.health.and_then(|h| h.status).map(|s| s.to_string()),
        restart_count: ins.restart_count.unwrap_or(0).max(0) as u32,
        last_exit_code: st.exit_code,
        oom_killed: st.oom_killed.unwrap_or(false),
        started_at: st.started_at,
        finished_at: st.finished_at,
        command: cfg.cmd.unwrap_or_default(),
        entrypoint: cfg.entrypoint.unwrap_or_default(),
        working_dir: cfg.working_dir,
        networks,
        ports: Vec::new(),
        volumes,
        env_redacted,
        labels: safe_labels,
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn query_project_logs(
    policy: &PolicyEngine,
    project_slug: &str,
    service_name: Option<&str>,
    explicit_compose_file: Option<&str>,
    tail_lines: u32,
    since: Option<&str>,
    until: Option<&str>,
    previous: bool,
    redact_values: &[String],
) -> Result<ProjectLogsResponse, RpcError> {
    validate_service_token(project_slug, "project_slug")?;
    if let Some(svc) = service_name {
        validate_service_token(svc, "service_name")?;
    }
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "project logs denied in strict-deny fallback mode".to_owned(),
        });
    }

    let current_dir = resolve_project_current_dir(policy, project_slug);
    let compose_project = format!("rustops-{project_slug}");
    let tail = tail_lines.clamp(1, 1000);
    let mut entries = Vec::new();
    let mut services_seen: Vec<String> = Vec::new();
    let mut crash_timeline = Vec::new();

    // Collect crash timeline from Docker state when available
    if let Ok(docker) = Docker::connect_with_local_defaults()
        && let Ok(list) = docker
            .list_containers(Some(ListContainersOptions::<String> {
                all: true,
                ..Default::default()
            }))
            .await
    {
        for c in list {
            let labels = c.labels.as_ref();
            if labels
                .and_then(|l| l.get("com.docker.compose.project"))
                .is_none_or(|p| p != &compose_project)
            {
                continue;
            }
            let svc = labels
                .and_then(|l| l.get("com.docker.compose.service"))
                .cloned()
                .unwrap_or_else(|| "app".to_owned());
            if !services_seen.contains(&svc) {
                services_seen.push(svc.clone());
            }
            if let Some(id) = c.id.as_deref()
                && let Ok(Ok(ins)) = tokio::time::timeout(
                    Duration::from_secs(2),
                    docker.inspect_container(id, Some(InspectContainerOptions { size: false })),
                )
                .await
                && let Some(st) = ins.state
            {
                let restarts = ins.restart_count.unwrap_or(0);
                let exit_code = st.exit_code.unwrap_or(0);
                let oom = st.oom_killed.unwrap_or(false);
                if restarts > 0 || exit_code != 0 || oom {
                    let ts = st
                        .finished_at
                        .filter(|t| !t.starts_with("0001-"))
                        .or(st.started_at)
                        .unwrap_or_default();
                    let reason = if oom {
                        "OOMKilled (exit 137)".to_owned()
                    } else if let Some(e) = st.error.filter(|e| !e.trim().is_empty()) {
                        e
                    } else {
                        format!("Exited with code {exit_code} (restarts: {restarts})")
                    };
                    crash_timeline.push(CrashTimelineEvent {
                        timestamp: ts,
                        service: svc,
                        exit_code: Some(exit_code),
                        oom_killed: oom,
                        reason,
                    });
                }
            }
        }
    }

    if !current_dir.is_dir() {
        return Ok(ProjectLogsResponse {
            project_slug: project_slug.to_owned(),
            entries,
            services: services_seen,
            truncated: false,
            crash_timeline,
        });
    }

    let cf_rel = if current_dir.join(GENERATED_COMPOSE_FILE).is_file() {
        GENERATED_COMPOSE_FILE.to_owned()
    } else if let Some(exp) = explicit_compose_file {
        exp.to_owned()
    } else if let Some(found) = find_active_compose_file(&current_dir) {
        found
    } else {
        return Ok(ProjectLogsResponse {
            project_slug: project_slug.to_owned(),
            entries,
            services: services_seen,
            truncated: false,
            crash_timeline,
        });
    };

    let cf_path = current_dir.join(&cf_rel);
    let mut args = vec![
        "compose".to_owned(),
        "-p".to_owned(),
        compose_project.clone(),
        "-f".to_owned(),
        cf_path.display().to_string(),
        "logs".to_owned(),
        "--no-color".to_owned(),
        "--timestamps".to_owned(),
        "--tail".to_owned(),
        tail.to_string(),
    ];
    if let Some(s) = since.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--since".to_owned());
        args.push(s.to_owned());
    }
    if let Some(u) = until.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--until".to_owned());
        args.push(u.to_owned());
    }
    if let Some(svc) = service_name {
        args.push(svc.to_owned());
    }

    let out = Command::new("docker")
        .args(&args)
        .current_dir(&current_dir)
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed fetching project logs: {err}"),
        })?;

    let raw_out = String::from_utf8_lossy(&out.stdout);
    for raw_line in raw_out.lines() {
        let parsed = parse_compose_log_line(raw_line, service_name, previous, redact_values);
        if !services_seen.contains(&parsed.service) {
            services_seen.push(parsed.service.clone());
        }
        entries.push(parsed);
    }

    let truncated = entries.len() >= tail as usize;
    services_seen.sort();

    Ok(ProjectLogsResponse {
        project_slug: project_slug.to_owned(),
        entries,
        services: services_seen,
        truncated,
        crash_timeline,
    })
}

/// Parses a `docker compose logs --no-color --timestamps` line (`<svc-1>  | <rfc3339> <msg>`)
/// into a structured, redacted `ProjectLogEntry`.
pub fn parse_compose_log_line(
    raw_line: &str,
    default_service: Option<&str>,
    previous: bool,
    redact_values: &[String],
) -> ProjectLogEntry {
    let (svc_raw, remainder) = match raw_line.split_once(" | ") {
        Some((prefix, rest)) => (prefix.trim(), rest.trim_start()),
        None => (default_service.unwrap_or("app"), raw_line.trim_start()),
    };

    // Strip compose replica suffix (e.g. `selfl8-server-1` -> `selfl8-server`, `rustops-app-foo-cache-1` -> `cache`)
    let service = default_service
        .map(str::to_owned)
        .unwrap_or_else(|| normalize_compose_log_service(svc_raw));

    let (timestamp, msg) = split_leading_rfc3339(remainder);
    let redacted = redact_log_line(msg, redact_values);
    let level = classify_log_level(&redacted).to_owned();

    ProjectLogEntry {
        timestamp,
        service,
        stream: if level == "error" {
            "stderr".to_owned()
        } else {
            "stdout".to_owned()
        },
        level,
        line: redacted,
        previous,
        deployment_id: None,
    }
}

fn normalize_compose_log_service(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((head, tail)) = trimmed.rsplit_once('-')
        && !head.is_empty()
        && tail.chars().all(|c| c.is_ascii_digit())
    {
        return head.to_owned();
    }
    trimmed.to_owned()
}

fn split_leading_rfc3339(s: &str) -> (Option<String>, &str) {
    if let Some((first, rest)) = s.split_once(' ')
        && first.len() >= 20
        && first.as_bytes().get(4) == Some(&b'-')
        && first.as_bytes().get(10) == Some(&b'T')
    {
        return (Some(first.to_owned()), rest);
    }
    (None, s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_service_action_always_uses_no_deps_and_targets_only_named_service() {
        let restart_args = build_isolated_service_compose_args(
            "rustops-selfl8",
            "/srv/rustops/releases/selfl8/current/docker-compose.yml",
            Some("/srv/rustops/releases/selfl8/current/docker-compose.rustops-network.yml"),
            "cache",
            ProjectServiceActionKind::Restart,
            Some(10),
        );
        assert!(restart_args.contains(&"restart".to_owned()));
        assert!(restart_args.contains(&"cache".to_owned()));
        assert!(!restart_args.contains(&"selfl8-server".to_owned()));

        let recreate_args = build_isolated_service_compose_args(
            "rustops-selfl8",
            "docker-compose.yml",
            None,
            "cache",
            ProjectServiceActionKind::Recreate,
            None,
        );
        assert!(recreate_args.contains(&"--force-recreate".to_owned()));
        assert!(recreate_args.contains(&"--no-deps".to_owned()));
        assert_eq!(recreate_args.last().map(String::as_str), Some("cache"));
    }

    #[test]
    fn reconciles_running_missing_orphaned_and_drift_services() {
        let expected = vec![
            ExpectedProjectService {
                service_name: "selfl8-server".to_owned(),
                origin: ServiceOrigin::RepositoryManaged,
                expected_image: Some("ghcr.io/l8pygit/selfl8py-userbot:v2".to_owned()),
                depends_on: vec!["cache".to_owned()],
                is_primary: true,
                is_redis: false,
                required: true,
                managed_container_name: None,
            },
            ExpectedProjectService {
                service_name: "cache".to_owned(),
                origin: ServiceOrigin::RepositoryManaged,
                expected_image: Some("redis:7.4-alpine".to_owned()),
                depends_on: Vec::new(),
                is_primary: false,
                is_redis: true,
                required: false,
                managed_container_name: None,
            },
            ExpectedProjectService {
                service_name: "worker".to_owned(),
                origin: ServiceOrigin::UiManaged,
                expected_image: Some("worker:1".to_owned()),
                depends_on: Vec::new(),
                is_primary: false,
                is_redis: false,
                required: false,
                managed_container_name: None,
            },
        ];

        let live = vec![
            ProjectRuntimeService {
                service_name: "selfl8-server".to_owned(),
                container_name: Some("rustops-selfl8-selfl8-server-1".to_owned()),
                container_id: Some("aaa111".to_owned()),
                origin: ServiceOrigin::External,
                state: ServiceReconcileState::Running,
                drift_reasons: Vec::new(),
                image: Some("ghcr.io/l8pygit/selfl8py-userbot:v1".to_owned()),
                image_digest: Some("sha256:1234".to_owned()),
                uptime_secs: Some(300),
                health_status: Some("healthy".to_owned()),
                restart_count: 0,
                last_exit_code: Some(0),
                last_failure_reason: None,
                oom_killed: false,
                stats: RuntimeContainerStats::default(),
                networks: vec!["default".to_owned()],
                ports: Vec::new(),
                volumes: Vec::new(),
                depends_on: Vec::new(),
                active_release: None,
                is_primary: false,
                is_redis: false,
                required: true,
            },
            ProjectRuntimeService {
                service_name: "cache".to_owned(),
                container_name: Some("rustops-selfl8-cache-1".to_owned()),
                container_id: Some("bbb222".to_owned()),
                origin: ServiceOrigin::External,
                state: ServiceReconcileState::Running,
                drift_reasons: Vec::new(),
                image: Some("redis:7.4-alpine".to_owned()),
                image_digest: Some("sha256:5678".to_owned()),
                uptime_secs: Some(300),
                health_status: Some("healthy".to_owned()),
                restart_count: 0,
                last_exit_code: Some(0),
                last_failure_reason: None,
                oom_killed: false,
                stats: RuntimeContainerStats::default(),
                networks: vec!["default".to_owned()],
                ports: Vec::new(),
                volumes: Vec::new(),
                depends_on: Vec::new(),
                active_release: None,
                is_primary: false,
                is_redis: true,
                required: false,
            },
            ProjectRuntimeService {
                service_name: "old-sidecar".to_owned(),
                container_name: Some("rustops-selfl8-old-sidecar-1".to_owned()),
                container_id: Some("ccc333".to_owned()),
                origin: ServiceOrigin::External,
                state: ServiceReconcileState::Running,
                drift_reasons: Vec::new(),
                image: Some("busybox:latest".to_owned()),
                image_digest: None,
                uptime_secs: Some(100),
                health_status: None,
                restart_count: 0,
                last_exit_code: None,
                last_failure_reason: None,
                oom_killed: false,
                stats: RuntimeContainerStats::default(),
                networks: Vec::new(),
                ports: Vec::new(),
                volumes: Vec::new(),
                depends_on: Vec::new(),
                active_release: None,
                is_primary: false,
                is_redis: false,
                required: true,
            },
        ];

        let snap = reconcile_project_services("selfl8", Some("rel-1".to_owned()), expected, live);
        assert_eq!(snap.services.len(), 4);
        assert_eq!(snap.services[0].state, ServiceReconcileState::Drift);
        assert_eq!(snap.services[1].state, ServiceReconcileState::Running);
        assert_eq!(snap.services[2].state, ServiceReconcileState::Missing);
        assert_eq!(snap.services[3].state, ServiceReconcileState::Orphaned);
    }

    #[test]
    fn compose_project_reconciles_without_phantom_app_and_promotes_primary() {
        let dir = tempfile::TempDir::new().unwrap();
        let current = dir.path();
        fs::write(
            current.join("docker-compose.yml"),
            r#"services:
  cache:
    image: redis:7.4-alpine
    command: ["redis-server", "--port", "0", "--unixsocket", "/data/redis.sock"]
  selfl8-server:
    image: ghcr.io/l8pygit/selfl8py-userbot:latest
    ports:
      - "127.0.0.1:8051:8051"
"#,
        )
        .unwrap();
        fs::write(
            current.join("rustops.toml"),
            r#"schema_version = 1
[project]
name = "selfl8-server"
runtime = "compose"
[compose]
file = "docker-compose.yml"
service = "selfl8-server"
"#,
        )
        .unwrap();

        // Even if an older server sends a synthetic fallback `app` entry, agent MUST strip it
        // and promote `selfl8-server` to Primary.
        let stale_server_fallback = vec![ExpectedProjectService {
            service_name: "app".to_owned(),
            origin: ServiceOrigin::RustOpsManaged,
            expected_image: None,
            depends_on: Vec::new(),
            is_primary: true,
            is_redis: false,
            required: true,
            managed_container_name: Some("rustops-app-selfl8py-userbot".to_owned()),
        }];

        let expected = merge_active_release_expected_services(
            "selfl8py-userbot",
            current,
            Some("docker-compose.yml"),
            stale_server_fallback,
        );
        assert_eq!(expected.len(), 2, "got {expected:?}");
        assert!(
            !expected.iter().any(|e| e.service_name == "app"),
            "phantom app must be removed"
        );
        let primary = expected
            .iter()
            .find(|e| e.service_name == "selfl8-server")
            .unwrap();
        assert!(primary.is_primary);
        assert_eq!(primary.origin, ServiceOrigin::RepositoryManaged);
        let cache = expected.iter().find(|e| e.service_name == "cache").unwrap();
        assert!(!cache.is_primary);
        assert!(cache.is_redis);
        assert!(!cache.required);

        let live = vec![
            ProjectRuntimeService {
                service_name: "selfl8-server".to_owned(),
                container_name: Some("rustops-selfl8py-userbot-selfl8-server-1".to_owned()),
                container_id: Some("111aaa".to_owned()),
                origin: ServiceOrigin::External,
                state: ServiceReconcileState::Running,
                drift_reasons: Vec::new(),
                image: Some("ghcr.io/l8pygit/selfl8py-userbot:latest".to_owned()),
                image_digest: None,
                uptime_secs: Some(600),
                health_status: Some("healthy".to_owned()),
                restart_count: 0,
                last_exit_code: Some(0),
                last_failure_reason: None,
                oom_killed: false,
                stats: RuntimeContainerStats::default(),
                networks: vec!["default".to_owned()],
                ports: Vec::new(),
                volumes: Vec::new(),
                depends_on: Vec::new(),
                active_release: Some("rel-01a2790e3609".to_owned()),
                is_primary: false,
                is_redis: false,
                required: true,
            },
            ProjectRuntimeService {
                service_name: "cache".to_owned(),
                container_name: Some("rustops-selfl8py-userbot-cache-1".to_owned()),
                container_id: Some("222bbb".to_owned()),
                origin: ServiceOrigin::External,
                state: ServiceReconcileState::Running,
                drift_reasons: Vec::new(),
                image: Some("redis:7.4-alpine".to_owned()),
                image_digest: None,
                uptime_secs: Some(600),
                health_status: Some("healthy".to_owned()),
                restart_count: 0,
                last_exit_code: Some(0),
                last_failure_reason: None,
                oom_killed: false,
                stats: RuntimeContainerStats::default(),
                networks: vec!["default".to_owned()],
                ports: Vec::new(),
                volumes: Vec::new(),
                depends_on: Vec::new(),
                active_release: Some("rel-01a2790e3609".to_owned()),
                is_primary: false,
                is_redis: true,
                required: false,
            },
        ];

        let snap = reconcile_project_services(
            "selfl8py-userbot",
            Some("rel-01a2790e3609".to_owned()),
            expected,
            live,
        );
        assert_eq!(snap.services.len(), 2);
        assert!(
            snap.services
                .iter()
                .all(|s| s.state == ServiceReconcileState::Running)
        );
        assert!(
            snap.services
                .iter()
                .find(|s| s.service_name == "selfl8-server")
                .unwrap()
                .is_primary
        );
        assert!(
            !snap
                .services
                .iter()
                .find(|s| s.service_name == "cache")
                .unwrap()
                .is_primary
        );
    }

    #[test]
    fn compose_without_explicit_service_promotes_first_non_redis_service() {
        let dir = tempfile::TempDir::new().unwrap();
        let current = dir.path();
        fs::write(
            current.join("compose.yml"),
            r#"services:
  cache:
    image: redis:7.4-alpine
  web:
    image: nginx:alpine
"#,
        )
        .unwrap();

        let expected =
            merge_active_release_expected_services("demo-compose", current, None, Vec::new());
        assert_eq!(expected.len(), 2);
        assert!(!expected.iter().any(|e| e.service_name == "app"));
        assert!(
            expected
                .iter()
                .find(|e| e.service_name == "web")
                .unwrap()
                .is_primary
        );
        assert!(
            !expected
                .iter()
                .find(|e| e.service_name == "cache")
                .unwrap()
                .is_primary
        );
    }

    #[test]
    fn components_and_single_dockerfile_keep_exact_container_names_and_primary() {
        // 1. [[components]] with primary = true
        let comp_dir = tempfile::TempDir::new().unwrap();
        fs::write(
            comp_dir.path().join("rustops.toml"),
            r#"schema_version = 1
[project]
name = "multi"
[[components]]
name = "worker"
image = "python:3.12-alpine"
[[components]]
name = "api"
build = "."
port = 8080
primary = true
"#,
        )
        .unwrap();
        fs::write(
            comp_dir.path().join(GENERATED_COMPOSE_FILE),
            r#"services:
  worker:
    container_name: rustops-app-multi-worker
    image: python:3.12-alpine
  api:
    container_name: rustops-app-multi-api
    build:
      context: .
      dockerfile: Dockerfile
"#,
        )
        .unwrap();

        let comp_expected =
            merge_active_release_expected_services("multi", comp_dir.path(), None, Vec::new());
        assert_eq!(comp_expected.len(), 2);
        assert!(!comp_expected.iter().any(|e| e.service_name == "app"));
        let api = comp_expected
            .iter()
            .find(|e| e.service_name == "api")
            .unwrap();
        assert!(api.is_primary);
        assert_eq!(
            api.managed_container_name.as_deref(),
            Some("rustops-app-multi-api")
        );

        // 2. Single-Dockerfile generated compose keeps `app` Primary with `rustops-app-<slug>`
        let single_dir = tempfile::TempDir::new().unwrap();
        fs::write(
            single_dir.path().join(GENERATED_COMPOSE_FILE),
            r#"services:
  app:
    container_name: rustops-app-simple
    build:
      context: .
      dockerfile: Dockerfile
"#,
        )
        .unwrap();
        let single_expected =
            merge_active_release_expected_services("simple", single_dir.path(), None, Vec::new());
        assert_eq!(single_expected.len(), 1);
        assert_eq!(single_expected[0].service_name, "app");
        assert!(single_expected[0].is_primary);
        assert_eq!(
            single_expected[0].managed_container_name.as_deref(),
            Some("rustops-app-simple")
        );
    }

    #[test]
    fn parses_compose_log_line_with_service_timestamp_level_and_redaction() {
        let entry = parse_compose_log_line(
            "cache-1  | 2026-12-15T10:00:00.123456Z ERROR failed auth with token supersecret999",
            None,
            false,
            &["supersecret999".to_owned()],
        );
        assert_eq!(entry.service, "cache");
        assert_eq!(
            entry.timestamp.as_deref(),
            Some("2026-12-15T10:00:00.123456Z")
        );
        assert_eq!(entry.level, "error");
        assert!(!entry.line.contains("supersecret999"));
        assert!(entry.line.contains("[REDACTED]"));
    }
}
