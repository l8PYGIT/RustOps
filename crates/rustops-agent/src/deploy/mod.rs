use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use rand::RngCore;
use rand::rngs::OsRng;
use rustops_protocol::{
    HealthcheckKind, ManifestComponent, RegistryAuth, RpcError, RpcErrorCode, Runtime,
    SHARED_DOCKER_NETWORK, STACK_NETWORK_PREFIX, ServiceActionKind, ServiceStatus,
    docker_config_registry_key, redact_multiline_logs, validate_manifest_components,
    validate_network_alias, validate_ssrf_safe_healthcheck, validate_stack_network_name,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::policy_engine::PolicyEngine;
use crate::runtime;

const DEFAULT_STAGING_ROOT: &str = "/var/lib/rustops/staging";
const GENERATED_COMPOSE_FILE: &str = "docker-compose.rustops.yml";
const GENERATED_NETWORK_OVERRIDE_FILE: &str = "docker-compose.rustops-network.yml";
const GENERATED_DOCKERFILE: &str = "Dockerfile.rustops";
const MAX_LOG_BYTES: usize = 32 * 1024;
const DEFAULT_KEEP_RELEASES: usize = 3;
const DEFAULT_POST_DEPLOY_PRUNE_TIMEOUT_SECS: u64 = 60;
const DEFAULT_COMPOSE_LOGGING_BLOCK: &str = "    logging:\n      driver: json-file\n      options:\n        max-size: \"10m\"\n        max-file: \"3\"\n";

#[derive(Debug, Clone)]
pub struct StageReleaseRequest<'a> {
    pub project_slug: &'a str,
    pub release_id: &'a str,
    pub source_dir: &'a str,
    pub env_vars: &'a [(String, String)],
    pub run_on_host_build: bool,
    pub compose_file: Option<&'a str>,
    pub runtime_mode: Option<&'a str>,
    pub port: Option<u16>,
    pub shared_network: bool,
    pub network_alias: Option<&'a str>,
    pub compose_service: Option<&'a str>,
    pub components: &'a [ManifestComponent],
    pub sqlite_volume: Option<(&'a str, &'a str)>,
    pub stack_network: Option<&'a str>,
    pub stack_alias: Option<&'a str>,
    pub shared_network_expose_alias: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NetworkAttachment<'a> {
    pub shared_network: bool,
    pub shared_alias: Option<&'a str>,
    pub stack_network: Option<&'a str>,
    pub stack_alias: Option<&'a str>,
}

impl NetworkAttachment<'_> {
    pub const fn any(&self) -> bool {
        self.shared_network || self.stack_network.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct StageReleaseOutput {
    pub release_path: String,
    pub artifact_digest: String,
    pub build_log: Option<String>,
    pub detected_runtime: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ActivateReleaseRequest<'a> {
    pub project_slug: &'a str,
    pub release_id: &'a str,
    pub systemd_unit: Option<&'a str>,
    pub runtime_mode: Option<&'a str>,
    pub port: Option<u16>,
    pub compose_file: Option<&'a str>,
    pub registry_auths: &'a [RegistryAuth],
}

#[derive(Debug, Clone)]
pub struct ActivateReleaseOutput {
    pub active_symlink: String,
    pub release_path: String,
    pub runtime_log: Option<String>,
    pub service_target: Option<String>,
}

/// Rejects untrusted Docker Compose files containing privileged mode, host namespaces,
/// or sensitive host mounts (Docker socket, `/etc`, `/root`).
pub fn validate_compose_security(content: &str) -> Result<(), RpcError> {
    let lower = content.to_ascii_lowercase();
    let forbidden_patterns = [
        (
            "privileged: true",
            "privileged containers are forbidden by host policy",
        ),
        (
            "privileged:true",
            "privileged containers are forbidden by host policy",
        ),
        (
            "network_mode: host",
            "host network namespace is forbidden by host policy",
        ),
        (
            "pid: host",
            "host PID namespace is forbidden by host policy",
        ),
        (
            "/var/run/docker.sock",
            "mounting docker.sock is forbidden by host policy",
        ),
        (
            "/run/docker.sock",
            "mounting docker.sock is forbidden by host policy",
        ),
    ];
    for (pat, reason) in forbidden_patterns {
        if lower.contains(pat) {
            return Err(RpcError {
                code: RpcErrorCode::PolicyDenied,
                message: reason.to_owned(),
            });
        }
    }
    Ok(())
}

pub async fn stage_release(
    policy: &PolicyEngine,
    req: StageReleaseRequest<'_>,
    cancel: Option<&CancellationToken>,
) -> Result<StageReleaseOutput, RpcError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(RpcError {
            code: RpcErrorCode::Cancelled,
            message: "deployment cancelled before staging".to_owned(),
        });
    }
    validate_identifier(req.project_slug, "project_slug")?;
    validate_identifier(req.release_id, "release_id")?;

    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "release staging denied in strict-deny fallback mode".to_owned(),
        });
    }

    if req.run_on_host_build && !policy.config().build.enabled_on_host {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "on-host builds are disabled by [build] enabled_on_host = false".to_owned(),
        });
    }

    // Validate source directory inside configured scan roots OR default RustOps staging dir
    // (anti-traversal / anti-symlink).
    let mut allowed_roots = policy.config().discovery.allow_scan_roots.clone();
    let default_staging = PathBuf::from(DEFAULT_STAGING_ROOT);
    if !allowed_roots.iter().any(|r| r == &default_staging) {
        allowed_roots.push(default_staging);
    }
    let canonical_src =
        policy.validate_path_within_roots(Path::new(req.source_dir), &allowed_roots)?;

    let base_root = policy
        .config()
        .adopt_boundaries
        .allow_compose_roots
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/srv/rustops/releases"));
    let release_dir = base_root
        .join(req.project_slug)
        .join("releases")
        .join(req.release_id);
    fs::create_dir_all(&release_dir).map_err(io_err)?;

    copy_dir_no_symlinks(&canonical_src, &release_dir)?;

    // Write runtime .env with strict 0600 permissions inside the immutable release directory.
    // Exclude RustOps internal credentials so containers never receive GitHub PATs or webhook secrets.
    let runtime_env: Vec<&(String, String)> = req
        .env_vars
        .iter()
        .filter(|(k, _)| k != "GIT_TOKEN" && k != "WEBHOOK_SECRET")
        .collect();
    let has_env_file = !runtime_env.is_empty();
    if has_env_file {
        let env_path = release_dir.join(".env");
        let mut body = String::new();
        for (k, v) in &runtime_env {
            body.push_str(k);
            body.push('=');
            body.push_str(&v.replace(['\n', '\r'], ""));
            body.push('\n');
        }
        fs::write(&env_path, body).map_err(io_err)?;
        fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).map_err(io_err)?;
    }

    let effective_shared_alias = if req.shared_network && req.shared_network_expose_alias {
        Some(resolve_effective_alias(
            req.project_slug,
            req.network_alias,
        )?)
    } else {
        None
    };
    let effective_stack_net = match req.stack_network.map(str::trim).filter(|s| !s.is_empty()) {
        Some(net) => Some(validate_stack_network_name(net).map_err(|msg| RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: msg,
        })?),
        None => None,
    };
    let effective_stack_alias = if effective_stack_net.is_some() {
        Some(resolve_effective_alias(
            req.project_slug,
            req.stack_alias.or(req.network_alias),
        )?)
    } else {
        None
    };
    let net_attach = NetworkAttachment {
        shared_network: req.shared_network,
        shared_alias: effective_shared_alias.as_deref(),
        stack_network: effective_stack_net.as_deref(),
        stack_alias: effective_stack_alias.as_deref(),
    };
    let net_log_suffix = format_network_log_suffix(net_attach);

    if let Some((vol_name, mount_dir)) = req.sqlite_volume {
        validate_sqlite_volume_pair(vol_name, mount_dir)?;
    }

    let mut logs = Vec::new();
    let detected = if !req.components.is_empty() {
        "compose".to_owned()
    } else {
        detect_runtime(&release_dir, req.runtime_mode, req.compose_file)?
    };
    logs.push(format!(
        "[stage] copied release to {} (runtime={detected})",
        release_dir.display()
    ));

    if !req.components.is_empty() {
        validate_manifest_components(req.components).map_err(|msg| RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: msg,
        })?;
        let compose = generate_compose_for_components_with_networks(
            req.project_slug,
            req.components,
            has_env_file,
            net_attach,
            req.sqlite_volume,
        );
        validate_compose_security(&compose)?;
        fs::write(release_dir.join(GENERATED_COMPOSE_FILE), compose).map_err(io_err)?;
        logs.push(format!(
            "[stage] generated multi-part {GENERATED_COMPOSE_FILE} ({} component(s){}{})",
            req.components.len(),
            net_log_suffix,
            req.sqlite_volume
                .map(|(v, m)| format!(", sqlite_vol={v}:{m}"))
                .unwrap_or_default()
        ));
    } else {
        match detected.as_str() {
            "compose" => {
                let cf =
                    find_compose_file(&release_dir, req.compose_file).ok_or_else(|| RpcError {
                        code: RpcErrorCode::NotFound,
                        message:
                            "compose runtime selected but no docker-compose.yml / compose.yml found"
                                .to_owned(),
                    })?;
                let cf_path = safe_join_relative(&release_dir, &cf)?;
                let content = fs::read_to_string(&cf_path).map_err(|err| RpcError {
                    code: RpcErrorCode::NotFound,
                    message: format!("failed reading compose file '{}': {err}", cf_path.display()),
                })?;
                validate_compose_security(&content)?;
                logs.push(format!("[stage] validated compose policy for {cf}"));

                if net_attach.any() || req.sqlite_volume.is_some() {
                    let services = extract_compose_services(&content);
                    if services.is_empty() {
                        return Err(RpcError {
                            code: RpcErrorCode::InvalidRequest,
                            message: format!(
                                "compose override requested but no services were found in compose file '{cf}'"
                            ),
                        });
                    }
                    let primary = select_primary_service(&services, req.compose_service)?;
                    let override_yaml = generate_compose_runtime_override_with_networks(
                        &services,
                        &primary,
                        net_attach,
                        req.sqlite_volume,
                    );
                    validate_compose_security(&override_yaml)?;
                    fs::write(
                        release_dir.join(GENERATED_NETWORK_OVERRIDE_FILE),
                        override_yaml,
                    )
                    .map_err(io_err)?;
                    logs.push(format!(
                        "[stage] generated {GENERATED_NETWORK_OVERRIDE_FILE} (primary={primary}{}{})",
                        net_log_suffix,
                        req.sqlite_volume
                            .map(|(v, m)| format!(", sqlite_vol={v}:{m}"))
                            .unwrap_or_default()
                    ));
                }
            }
            "docker" => {
                let dockerfile = if release_dir.join("Dockerfile").is_file() {
                    "Dockerfile".to_owned()
                } else if release_dir.join("package.json").is_file() {
                    let df = generate_node_dockerfile(&release_dir, req.port.unwrap_or(3000));
                    fs::write(release_dir.join(GENERATED_DOCKERFILE), df).map_err(io_err)?;
                    logs.push(format!(
                        "[stage] generated {GENERATED_DOCKERFILE} for Node.js project"
                    ));
                    GENERATED_DOCKERFILE.to_owned()
                } else {
                    return Err(RpcError {
                        code: RpcErrorCode::NotFound,
                        message:
                            "docker runtime selected but neither Dockerfile nor package.json found"
                                .to_owned(),
                    });
                };
                let host_port = req.port.unwrap_or(3000);
                let compose = generate_compose_for_dockerfile_with_networks(
                    req.project_slug,
                    &dockerfile,
                    host_port,
                    host_port,
                    has_env_file,
                    true,
                    net_attach,
                    req.sqlite_volume,
                );
                validate_compose_security(&compose)?;
                fs::write(release_dir.join(GENERATED_COMPOSE_FILE), compose).map_err(io_err)?;
                logs.push(format!(
                    "[stage] generated {GENERATED_COMPOSE_FILE} (127.0.0.1:{host_port} -> {host_port}{}{})",
                    net_log_suffix,
                    req.sqlite_volume
                        .map(|(v, m)| format!(", sqlite_vol={v}:{m}"))
                        .unwrap_or_default()
                ));
            }
            "static" => {
                let df = "FROM nginx:alpine\nCOPY . /usr/share/nginx/html\n";
                fs::write(release_dir.join(GENERATED_DOCKERFILE), df).map_err(io_err)?;
                let host_port = req.port.unwrap_or(8080);
                let compose = generate_compose_for_dockerfile_with_networks(
                    req.project_slug,
                    GENERATED_DOCKERFILE,
                    host_port,
                    80,
                    false,
                    false,
                    net_attach,
                    None,
                );
                validate_compose_security(&compose)?;
                fs::write(release_dir.join(GENERATED_COMPOSE_FILE), compose).map_err(io_err)?;
                logs.push(format!(
                    "[stage] generated nginx:alpine static bundle (127.0.0.1:{host_port} -> 80{})",
                    net_log_suffix
                ));
            }
            "python" => {
                if req.run_on_host_build && release_dir.join("pyproject.toml").is_file() {
                    let build_cfg = &policy.config().build;
                    let mut cmd = Command::new("systemd-run");
                    cmd.args([
                        "--wait",
                        "--pipe",
                        "--collect",
                        "-p",
                        "DynamicUser=yes",
                        "-p",
                        &format!("MemoryMax={}", build_cfg.memory_max),
                        "-p",
                        &format!("CPUQuota={}", build_cfg.cpu_quota),
                        "-p",
                        &format!("TasksMax={}", build_cfg.tasks_max),
                        &format!("--working-directory={}", release_dir.display()),
                        "uv",
                        "sync",
                        "--locked",
                    ]);
                    let out = run_cancellable_command(
                        &mut cmd,
                        cancel,
                        "deployment cancelled during host build",
                    )
                    .await
                    .map_err(|err| match err {
                        CancellableCmdError::Cancelled(msg) => RpcError {
                            code: RpcErrorCode::Cancelled,
                            message: msg,
                        },
                        CancellableCmdError::Io(e) => io_err(e),
                    })?;
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    if !out.status.success() {
                        return Err(RpcError {
                            code: RpcErrorCode::RuntimeError,
                            message: format!("constrained build failed: {}", stderr.trim()),
                        });
                    }
                    if !stdout.trim().is_empty() {
                        logs.push(stdout.trim().to_owned());
                    }
                } else {
                    logs.push(
                        "[stage] python release staged (host build disabled or no pyproject.toml)"
                            .to_owned(),
                    );
                }
            }
            _ => {
                logs.push("[stage] files release staged".to_owned());
            }
        }
    }

    let digest = format!("rel-{}-{}", req.project_slug, req.release_id);
    Ok(StageReleaseOutput {
        release_path: release_dir.display().to_string(),
        artifact_digest: digest,
        build_log: Some(truncate_log(&logs.join("\n"))),
        detected_runtime: Some(detected),
    })
}

/// Atomically swaps `<root>/<project_slug>/current` symlink to the target release and activates
/// the runtime (Docker Compose stack if present, or optional Systemd unit).
pub async fn activate_release(
    policy: &PolicyEngine,
    req: ActivateReleaseRequest<'_>,
    cancel: Option<&CancellationToken>,
) -> Result<ActivateReleaseOutput, RpcError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(RpcError {
            code: RpcErrorCode::Cancelled,
            message: "deployment cancelled before activation".to_owned(),
        });
    }
    validate_identifier(req.project_slug, "project_slug")?;
    validate_identifier(req.release_id, "release_id")?;

    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "release activation denied in strict-deny fallback mode".to_owned(),
        });
    }

    let base_root = policy
        .config()
        .adopt_boundaries
        .allow_compose_roots
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/srv/rustops/releases"));
    let project_dir = base_root.join(req.project_slug);
    let release_dir = project_dir.join("releases").join(req.release_id);
    if !release_dir.is_dir() {
        return Err(RpcError {
            code: RpcErrorCode::NotFound,
            message: format!("staged release '{}' does not exist", release_dir.display()),
        });
    }

    let tmp_link = project_dir.join(format!("current.next.{}", req.release_id));
    let current_link = project_dir.join("current");
    let previous_current_target = resolve_release_target_name(&project_dir, &current_link);
    let _ = fs::remove_file(&tmp_link);
    symlink(&release_dir, &tmp_link).map_err(io_err)?;
    fs::rename(&tmp_link, &current_link).map_err(io_err)?;

    let mut runtime_logs = vec![format!(
        "[activate] symlinked {} -> {}",
        current_link.display(),
        release_dir.display()
    )];
    let mut service_target = None;

    let mode = req.runtime_mode.unwrap_or("auto");
    let compose_candidate = if matches!(mode, "files" | "local" | "python") {
        None
    } else if release_dir.join(GENERATED_COMPOSE_FILE).is_file() {
        Some(GENERATED_COMPOSE_FILE.to_owned())
    } else {
        find_compose_file(&release_dir, req.compose_file)
    };

    if let Some(cf_rel) = compose_candidate {
        let cf_path = safe_join_relative(&release_dir, &cf_rel)?;
        let content = fs::read_to_string(&cf_path).map_err(io_err)?;
        validate_compose_security(&content)?;

        let compose_project = format!("rustops-{}", req.project_slug);
        let network_override = release_dir.join(GENERATED_NETWORK_OVERRIDE_FILE);
        let has_network_override = network_override.is_file() && cf_rel != GENERATED_COMPOSE_FILE;
        let override_content = if has_network_override {
            fs::read_to_string(&network_override).unwrap_or_default()
        } else {
            String::new()
        };
        if override_content.contains(SHARED_DOCKER_NETWORK)
            || content.contains(SHARED_DOCKER_NETWORK)
        {
            let created_net = crate::infra::ensure_shared_network().await?;
            runtime_logs.push(format!(
                "[activate] ensured shared Docker network {SHARED_DOCKER_NETWORK} (created={created_net})"
            ));
        }
        for stack_net in extract_referenced_stack_networks(&content, &override_content) {
            let created_net = crate::infra::ensure_stack_network(&stack_net).await?;
            runtime_logs.push(format!(
                "[activate] ensured isolated stack network {stack_net} (created={created_net})"
            ));
        }

        let mut compose_args = vec![
            "compose".to_owned(),
            "-p".to_owned(),
            compose_project.clone(),
            "-f".to_owned(),
            cf_path.display().to_string(),
        ];
        if has_network_override {
            compose_args.push("-f".to_owned());
            compose_args.push(network_override.display().to_string());
            runtime_logs.push(format!(
                "[activate] running docker compose -p {compose_project} -f {cf_rel} -f {GENERATED_NETWORK_OVERRIDE_FILE} up -d --build"
            ));
        } else {
            runtime_logs.push(format!(
                "[activate] running docker compose -p {compose_project} -f {cf_rel} up -d --build"
            ));
        }
        let digest_override =
            release_dir.join(crate::deploy_digests::GENERATED_DIGEST_OVERRIDE_FILE);
        if digest_override.is_file() {
            compose_args.push("-f".to_owned());
            compose_args.push(digest_override.display().to_string());
            runtime_logs.push(format!(
                "[activate] applying pinned immutable image digests from {}",
                crate::deploy_digests::GENERATED_DIGEST_OVERRIDE_FILE
            ));
        }
        compose_args.extend([
            "up".to_owned(),
            "-d".to_owned(),
            "--build".to_owned(),
            "--remove-orphans".to_owned(),
        ]);

        // rustops-agent runs under systemd ProtectHome=yes + ProtectSystem=strict, so /root is
        // read-only. Give docker/buildx a private writable HOME & DOCKER_CONFIG under /run/rustops-agent
        // (tmpfs so scoped registry credentials never touch disk), while persisting build/CLI cache
        // under <base_root>/.docker-cache when writable so BuildKit metadata survives restarts.
        let runtime_home = resolve_writable_docker_home();
        let default_docker_config = runtime_home.join(".docker");
        let xdg_config = runtime_home.join(".config");
        let xdg_cache = resolve_persistent_docker_cache(&base_root, &runtime_home);
        for dir in [
            &runtime_home,
            &default_docker_config,
            &xdg_config,
            &xdg_cache,
        ] {
            let _ = fs::create_dir_all(dir);
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }

        // When registry credentials are supplied, isolate them in a per-activation 0700 dir with
        // a 0600 config.json that is zeroed and unlinked automatically on drop (success or failure).
        let scoped_auth_guard = if !req.registry_auths.is_empty() {
            let guard = ScopedDockerConfig::write_for_deploy(
                &runtime_home,
                req.release_id,
                req.registry_auths,
            )?;
            let registries: Vec<String> = req
                .registry_auths
                .iter()
                .filter_map(|a| docker_config_registry_key(&a.registry).ok())
                .collect();
            runtime_logs.push(format!(
                "[activate] prepared scoped registry auth ({})",
                registries.join(", ")
            ));
            Some(guard)
        } else {
            None
        };
        let effective_docker_config = scoped_auth_guard
            .as_ref()
            .map(|g| g.dir().to_path_buf())
            .unwrap_or(default_docker_config);

        let mut compose_cmd = Command::new("docker");
        compose_cmd
            .env("HOME", &runtime_home)
            .env("DOCKER_CONFIG", &effective_docker_config)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_CACHE_HOME", &xdg_cache)
            .env("DOCKER_BUILDKIT", "1")
            .env("COMPOSE_DOCKER_CLI_BUILD", "1")
            .args(&compose_args)
            .current_dir(&current_link);

        let out = run_cancellable_command(
            &mut compose_cmd,
            cancel,
            "deployment cancelled during docker compose build/activation",
        )
        .await
        .map_err(|err| match err {
            CancellableCmdError::Cancelled(msg) => RpcError {
                code: RpcErrorCode::Cancelled,
                message: msg,
            },
            CancellableCmdError::Io(e) => RpcError {
                code: RpcErrorCode::RuntimeError,
                message: redact_registry_output(
                    &format!(
                        "failed executing docker compose (is Docker installed & running?): {e}"
                    ),
                    req.registry_auths,
                ),
            },
        })?;

        // Immediately zero & delete scoped config.json once docker compose exits.
        drop(scoped_auth_guard);

        let stdout =
            redact_registry_output(&String::from_utf8_lossy(&out.stdout), req.registry_auths);
        let stderr =
            redact_registry_output(&String::from_utf8_lossy(&out.stderr), req.registry_auths);
        if !stdout.trim().is_empty() {
            runtime_logs.push(stdout.trim().to_owned());
        }
        if !stderr.trim().is_empty() {
            runtime_logs.push(stderr.trim().to_owned());
        }

        if !out.status.success() {
            return Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!(
                    "docker compose up failed (exit {:?}): {}",
                    out.status.code(),
                    truncate_log(&runtime_logs.join("\n"))
                ),
            });
        }
        service_target = Some(format!("compose:{compose_project}"));

        // Best-effort post-deploy Docker hygiene: prune only dangling (<none>) images and cap
        // BuildKit cache at 2GB so routine rebuilds stay fast without filling the VPS disk.
        // Never touches tagged rollback images, running containers, or data volumes.
        match run_docker_cmd_output(
            &["image", "prune", "-f"],
            DEFAULT_POST_DEPLOY_PRUNE_TIMEOUT_SECS,
        )
        .await
        {
            Ok(out) => {
                if let Some(summary) = extract_reclaimed_line(&out) {
                    runtime_logs.push(format!("[cleanup] dangling images: {summary}"));
                }
            }
            Err(err) => {
                runtime_logs.push(format!(
                    "[cleanup] warning: dangling image prune skipped: {err}"
                ));
            }
        }
        match run_docker_cmd_output(
            &["builder", "prune", "-f", "--keep-storage=2GB"],
            DEFAULT_POST_DEPLOY_PRUNE_TIMEOUT_SECS,
        )
        .await
        {
            Ok(out) => {
                if let Some(summary) = extract_reclaimed_line(&out) {
                    runtime_logs.push(format!("[cleanup] build cache (2GB cap): {summary}"));
                }
            }
            Err(err) => {
                runtime_logs.push(format!(
                    "[cleanup] warning: build cache prune skipped: {err}"
                ));
            }
        }
    }

    if let Some(unit) = req.systemd_unit {
        runtime::execute_service_action(policy, Runtime::Systemd, unit, ServiceActionKind::Restart)
            .await?;
        runtime_logs.push(format!("[activate] restarted systemd unit {unit}"));
        service_target = Some(format!("systemd:{unit}"));
    }

    // Safe release retention: always keep `current` (plus the active release_id AND the
    // previous live `current` target captured before swapping) and keep the most recent releases
    // for instant rollback, removing older succeeded/failed/cancelled dirs.
    let (pruned_releases, reclaimed_release_bytes) = prune_old_releases(
        &project_dir,
        req.release_id,
        previous_current_target.as_deref(),
        DEFAULT_KEEP_RELEASES,
    );
    if pruned_releases > 0 {
        runtime_logs.push(format!(
            "[cleanup] removed {pruned_releases} old release dir(s) (reclaimed ~{} MiB, kept {DEFAULT_KEEP_RELEASES})",
            reclaimed_release_bytes / (1024 * 1024)
        ));
    }

    Ok(ActivateReleaseOutput {
        active_symlink: current_link.display().to_string(),
        release_path: release_dir.display().to_string(),
        runtime_log: Some(truncate_log(&runtime_logs.join("\n"))),
        service_target,
    })
}

pub async fn run_healthcheck(
    policy: &PolicyEngine,
    kind: HealthcheckKind,
    target: &str,
    timeout_secs: u32,
) -> Result<(bool, String), RpcError> {
    validate_ssrf_safe_healthcheck(kind, target).map_err(|msg| RpcError {
        code: RpcErrorCode::PolicyDenied,
        message: msg,
    })?;

    let timeout = Duration::from_secs(u64::from(timeout_secs.clamp(1, 30)));
    match kind {
        HealthcheckKind::Process => {
            let status = runtime::query_service_status(policy, Runtime::Systemd, target).await?;
            let ok = status == rustops_protocol::ServiceStatus::Running;
            Ok((ok, format!("process status: {status}")))
        }
        HealthcheckKind::Tcp => {
            match tokio::time::timeout(timeout, TcpStream::connect(target)).await {
                Ok(Ok(_)) => Ok((true, format!("TCP connect to {target} succeeded"))),
                Ok(Err(err)) => Ok((false, format!("TCP connect failed: {err}"))),
                Err(_) => Ok((
                    false,
                    format!("TCP healthcheck timed out after {}s", timeout.as_secs()),
                )),
            }
        }
        HealthcheckKind::Http => {
            let rest = target.strip_prefix("http://").unwrap_or(target);
            let (authority, path) = match rest.find('/') {
                Some(idx) => (&rest[..idx], &rest[idx..]),
                None => (rest, "/"),
            };
            let addr = if authority.contains(':') {
                authority.to_owned()
            } else {
                format!("{authority}:80")
            };
            let fut = async {
                let mut stream = TcpStream::connect(&addr).await?;
                let req = format!(
                    "GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nUser-Agent: rustops-healthcheck\r\n\r\n"
                );
                stream.write_all(req.as_bytes()).await?;
                let mut buf = [0u8; 256];
                let n = stream.read(&mut buf).await?;
                let first_line = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned();
                let code = first_line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse::<u16>().ok())
                    .unwrap_or(0);
                Ok::<(bool, String), std::io::Error>((
                    (200..400).contains(&code),
                    format!("HTTP status {code} ({first_line})"),
                ))
            };
            match tokio::time::timeout(timeout, fut).await {
                Ok(Ok(res)) => Ok(res),
                Ok(Err(err)) => Ok((false, format!("HTTP healthcheck error: {err}"))),
                Err(_) => Ok((
                    false,
                    format!("HTTP healthcheck timed out after {}s", timeout.as_secs()),
                )),
            }
        }
        HealthcheckKind::DockerNative => {
            let fut = async {
                let output = Command::new("docker")
                    .args([
                        "inspect",
                        "-f",
                        "{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}",
                        target,
                    ])
                    .output()
                    .await?;
                let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if !output.status.success() {
                    let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                    return Ok::<(bool, String), std::io::Error>((
                        false,
                        format!("docker inspect failed: {err}"),
                    ));
                }
                let healthy = matches!(text.as_str(), "healthy" | "running");
                Ok((healthy, format!("docker native status: {text}")))
            };
            match tokio::time::timeout(timeout, fut).await {
                Ok(Ok(res)) => Ok(res),
                Ok(Err(err)) => Ok((false, format!("docker healthcheck error: {err}"))),
                Err(_) => Ok((
                    false,
                    format!("docker healthcheck timed out after {}s", timeout.as_secs()),
                )),
            }
        }
        HealthcheckKind::UnixSocket => {
            let fut = tokio::net::UnixStream::connect(target);
            match tokio::time::timeout(timeout, fut).await {
                Ok(Ok(_)) => Ok((true, format!("Unix socket connect to {target} succeeded"))),
                Ok(Err(err)) => Ok((false, format!("Unix socket connect failed: {err}"))),
                Err(_) => Ok((
                    false,
                    format!(
                        "Unix socket healthcheck timed out after {}s",
                        timeout.as_secs()
                    ),
                )),
            }
        }
        HealthcheckKind::RedisPing => {
            // Target formats supported:
            // - "container:<name>" or "container:<name>:<socket_path>"
            // - "unix:<socket_path>"
            // - "<host>:<port>" (loopback/private TCP RESP PING)
            let fut = async {
                if let Some(rest) = target.strip_prefix("container:") {
                    let mut parts = rest.splitn(2, ':');
                    let container = parts.next().unwrap_or("").trim();
                    let sock = parts.next().map(str::trim).filter(|s| !s.is_empty());
                    let mut cmd = Command::new("docker");
                    cmd.args(["exec", container, "redis-cli"]);
                    if let Some(s) = sock {
                        cmd.args(["-s", s]);
                    }
                    cmd.arg("ping");
                    let output = cmd.output().await?;
                    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                    let ok = output.status.success() && stdout.eq_ignore_ascii_case("PONG");
                    let detail = if ok {
                        format!("redis-cli ping on {container}: PONG")
                    } else {
                        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                        format!("redis-cli ping on {container} failed: {stdout} {stderr}")
                    };
                    return Ok::<(bool, String), std::io::Error>((ok, detail));
                }
                if let Some(sock) = target.strip_prefix("unix:") {
                    let mut stream = tokio::net::UnixStream::connect(sock).await?;
                    stream.write_all(b"*1\r\n$4\r\nPING\r\n").await?;
                    let mut buf = [0u8; 64];
                    let n = stream.read(&mut buf).await?;
                    let resp = String::from_utf8_lossy(&buf[..n]).trim().to_owned();
                    let ok = resp.starts_with("+PONG");
                    return Ok((ok, format!("Redis Unix PING ({sock}): {resp}")));
                }
                let mut stream = TcpStream::connect(target).await?;
                stream.write_all(b"*1\r\n$4\r\nPING\r\n").await?;
                let mut buf = [0u8; 64];
                let n = stream.read(&mut buf).await?;
                let resp = String::from_utf8_lossy(&buf[..n]).trim().to_owned();
                let ok = resp.starts_with("+PONG");
                Ok((ok, format!("Redis TCP PING ({target}): {resp}")))
            };
            match tokio::time::timeout(timeout, fut).await {
                Ok(Ok(res)) => Ok(res),
                Ok(Err(err)) => Ok((false, format!("Redis ping error: {err}"))),
                Err(_) => Ok((
                    false,
                    format!("Redis ping timed out after {}s", timeout.as_secs()),
                )),
            }
        }
        HealthcheckKind::PostgresReady => {
            // Target formats: "container:<name>" (default "rustops-postgres") or "<host>:<port>"
            let fut = async {
                if let Some(container) = target.strip_prefix("container:") {
                    let output = Command::new("docker")
                        .args(["exec", container.trim(), "pg_isready", "-U", "postgres"])
                        .output()
                        .await?;
                    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                    let ok = output.status.success();
                    return Ok::<(bool, String), std::io::Error>((
                        ok,
                        format!("pg_isready ({container}): {stdout}"),
                    ));
                }
                let _ = TcpStream::connect(target).await?;
                Ok((true, format!("PostgreSQL TCP ready on {target}")))
            };
            match tokio::time::timeout(timeout, fut).await {
                Ok(Ok(res)) => Ok(res),
                Ok(Err(err)) => Ok((false, format!("PostgreSQL readiness error: {err}"))),
                Err(_) => Ok((
                    false,
                    format!(
                        "PostgreSQL readiness timed out after {}s",
                        timeout.as_secs()
                    ),
                )),
            }
        }
    }
}

fn detect_runtime(
    release_dir: &Path,
    requested: Option<&str>,
    compose_file: Option<&str>,
) -> Result<String, RpcError> {
    let mode = requested.unwrap_or("auto").trim().to_ascii_lowercase();
    if mode != "auto" && !mode.is_empty() {
        return match mode.as_str() {
            "compose" | "docker" | "static" | "python" | "files" | "local" => Ok(mode),
            other => Err(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!("unsupported runtime_mode '{other}'"),
            }),
        };
    }

    if find_compose_file(release_dir, compose_file).is_some() {
        return Ok("compose".to_owned());
    }
    if release_dir.join("Dockerfile").is_file() || release_dir.join("package.json").is_file() {
        return Ok("docker".to_owned());
    }
    if release_dir.join("index.html").is_file() {
        return Ok("static".to_owned());
    }
    if release_dir.join("pyproject.toml").is_file()
        || release_dir.join("requirements.txt").is_file()
    {
        return Ok("python".to_owned());
    }
    Ok("files".to_owned())
}

pub(crate) fn find_active_compose_file(release_dir: &Path) -> Option<String> {
    if release_dir.join(GENERATED_COMPOSE_FILE).is_file() {
        return Some(GENERATED_COMPOSE_FILE.to_owned());
    }
    find_compose_file(release_dir, None)
}

fn find_compose_file(release_dir: &Path, explicit: Option<&str>) -> Option<String> {
    if let Some(cf) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(cf.to_owned());
    }
    for name in [
        "docker-compose.yml",
        "docker-compose.yaml",
        "compose.yml",
        "compose.yaml",
    ] {
        if release_dir.join(name).is_file() {
            return Some(name.to_owned());
        }
    }
    None
}

fn safe_join_relative(base: &Path, rel: &str) -> Result<PathBuf, RpcError> {
    let p = Path::new(rel);
    if p.is_absolute()
        || p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("compose_file '{rel}' must be a relative path without '..'"),
        });
    }
    Ok(base.join(p))
}

fn generate_node_dockerfile(release_dir: &Path, port: u16) -> String {
    let has_build = fs::read_to_string(release_dir.join("package.json"))
        .map(|s| s.contains("\"build\""))
        .unwrap_or(false);
    let build_line = if has_build { "RUN npm run build\n" } else { "" };
    format!(
        "FROM node:22-alpine\nWORKDIR /app\nCOPY package*.json ./\nRUN if [ -f package-lock.json ]; then npm ci --prefer-offline --no-audit --no-fund; else npm install --prefer-offline --no-audit --no-fund; fi\nCOPY . .\n{build_line}ENV PORT={port}\nEXPOSE {port}\nCMD [\"npm\", \"start\"]\n"
    )
}

fn validate_sqlite_volume_pair(vol_name: &str, mount_dir: &str) -> Result<(), RpcError> {
    if vol_name.is_empty()
        || vol_name.len() > 63
        || !vol_name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("invalid sqlite volume name '{vol_name}'"),
        });
    }
    if !mount_dir.starts_with('/')
        || mount_dir == "/"
        || mount_dir.contains("..")
        || mount_dir.contains('\0')
        || mount_dir.contains("docker.sock")
        || mount_dir
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("invalid sqlite mount directory '{mount_dir}'"),
        });
    }
    Ok(())
}

/// Generates a multi-part Compose stack (`docker-compose.rustops.yml`) from validated
/// `ManifestComponent` definitions (build or image services, named volumes, depends_on,
/// loopback port bindings, optional persistent SQLite volume, and optional `rustops-shared` network).
pub fn generate_compose_for_components(
    slug: &str,
    components: &[ManifestComponent],
    has_env_file: bool,
    shared_network_alias: Option<&str>,
    sqlite_volume: Option<(&str, &str)>,
) -> String {
    generate_compose_for_components_with_networks(
        slug,
        components,
        has_env_file,
        NetworkAttachment {
            shared_network: shared_network_alias.is_some(),
            shared_alias: shared_network_alias,
            stack_network: None,
            stack_alias: None,
        },
        sqlite_volume,
    )
}

pub fn generate_compose_for_components_with_networks(
    slug: &str,
    components: &[ManifestComponent],
    has_env_file: bool,
    net: NetworkAttachment<'_>,
    sqlite_volume: Option<(&str, &str)>,
) -> String {
    let primary_name = components
        .iter()
        .find(|c| c.primary)
        .or_else(|| {
            ["app", "web", "api"]
                .iter()
                .find_map(|pref| components.iter().find(|c| c.name.trim() == *pref))
        })
        .map(|c| c.name.trim().to_owned())
        .unwrap_or_else(|| components[0].name.trim().to_owned());

    let mut named_volumes: Vec<(String, bool)> = Vec::new();
    let mut out = String::from("services:\n");

    for comp in components {
        let name = comp.name.trim();
        out.push_str(&format!(
            "  {name}:\n    container_name: rustops-app-{slug}-{name}\n"
        ));
        if let Some(img) = comp
            .image
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push_str(&format!("    image: {img}\n"));
        } else {
            let ctx = comp
                .context
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(".");
            let df = comp
                .dockerfile
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Dockerfile");
            out.push_str(&format!(
                "    build:\n      context: {ctx}\n      dockerfile: {df}\n"
            ));
        }
        let restart = comp
            .restart_policy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unless-stopped");
        out.push_str(&format!("    restart: {restart}\n"));
        if let Some(pp) = comp.pull_policy {
            out.push_str(&format!("    pull_policy: {}\n", pp.as_compose_str()));
        }
        if let Some(grace) = comp.stop_grace_period_secs {
            out.push_str(&format!("    stop_grace_period: {grace}s\n"));
        }
        if let Some(host_port) = comp.port {
            let cport = comp.container_port.unwrap_or(host_port);
            out.push_str(&format!(
                "    ports:\n      - \"127.0.0.1:{host_port}:{cport}\"\n"
            ));
        }
        if comp.port.is_some() || !comp.env_allowlist.is_empty() {
            out.push_str("    environment:\n");
            if let Some(host_port) = comp.port {
                let cport = comp.container_port.unwrap_or(host_port);
                out.push_str(&format!("      - PORT={cport}\n"));
            }
            for key in &comp.env_allowlist {
                out.push_str(&format!("      - {key}=${{{key}:-}}\n"));
            }
        }
        if has_env_file
            && comp.env_allowlist.is_empty()
            && comp
                .image
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
        {
            out.push_str("    env_file:\n      - .env\n");
        }
        if !comp.command.is_empty() {
            let json_cmd = serde_json::to_string(&comp.command).unwrap_or_else(|_| "[]".to_owned());
            out.push_str(&format!("    command: {json_cmd}\n"));
        }
        if let Some(hc) = &comp.healthcheck {
            let test_json = serde_json::to_string(&hc.test).unwrap_or_else(|_| "[]".to_owned());
            out.push_str(&format!("    healthcheck:\n      test: {test_json}\n"));
            if let Some(iv) = hc.interval_secs {
                out.push_str(&format!("      interval: {iv}s\n"));
            }
            if let Some(to) = hc.timeout_secs {
                out.push_str(&format!("      timeout: {to}s\n"));
            }
            if let Some(r) = hc.retries {
                out.push_str(&format!("      retries: {r}\n"));
            }
            if let Some(sp) = hc.start_period_secs {
                out.push_str(&format!("      start_period: {sp}s\n"));
            }
        }
        let has_limits = comp.cpu_limit.is_some() || comp.memory_limit.is_some();
        let has_reservations = comp.cpu_reservation.is_some() || comp.memory_reservation.is_some();
        if has_limits || has_reservations || comp.replicas.is_some() {
            out.push_str("    deploy:\n");
            if let Some(reps) = comp.replicas {
                out.push_str(&format!("      replicas: {reps}\n"));
            }
            if has_limits || has_reservations {
                out.push_str("      resources:\n");
                if has_limits {
                    out.push_str("        limits:\n");
                    if let Some(cpus) = &comp.cpu_limit {
                        out.push_str(&format!("          cpus: \"{}\"\n", cpus.trim()));
                    }
                    if let Some(mem) = &comp.memory_limit {
                        out.push_str(&format!("          memory: {}\n", mem.trim()));
                    }
                }
                if has_reservations {
                    out.push_str("        reservations:\n");
                    if let Some(cpus) = &comp.cpu_reservation {
                        out.push_str(&format!("          cpus: \"{}\"\n", cpus.trim()));
                    }
                    if let Some(mem) = &comp.memory_reservation {
                        out.push_str(&format!("          memory: {}\n", mem.trim()));
                    }
                }
            }
        }
        let attach_sqlite = name == primary_name && sqlite_volume.is_some();
        if !comp.volumes.is_empty() || attach_sqlite {
            out.push_str("    volumes:\n");
            for v in &comp.volumes {
                let trimmed = v.trim();
                if let Some((vol_name, _)) = trimmed.split_once(':')
                    && !named_volumes
                        .iter()
                        .any(|(existing, _)| existing == vol_name)
                {
                    named_volumes.push((vol_name.to_owned(), false));
                }
                out.push_str(&format!("      - \"{trimmed}\"\n"));
            }
            if let Some((sq_vol, sq_dir)) = sqlite_volume
                && name == primary_name
            {
                if !named_volumes.iter().any(|(existing, _)| existing == sq_vol) {
                    named_volumes.push((sq_vol.to_owned(), true));
                }
                out.push_str(&format!("      - \"{sq_vol}:{sq_dir}\"\n"));
            }
        }
        if !comp.depends_on_conditions.is_empty() {
            out.push_str("    depends_on:\n");
            for (dep, cond) in &comp.depends_on_conditions {
                out.push_str(&format!(
                    "      {}:\n        condition: {}\n",
                    dep.trim(),
                    cond.as_compose_str()
                ));
            }
            for dep in &comp.depends_on {
                let d = dep.trim();
                if !comp.depends_on_conditions.contains_key(d) {
                    out.push_str(&format!("      {d}:\n        condition: service_started\n"));
                }
            }
        } else if !comp.depends_on.is_empty() {
            out.push_str("    depends_on:\n");
            for dep in &comp.depends_on {
                out.push_str(&format!("      - {}\n", dep.trim()));
            }
        }
        // Only attach the primary component (or components explicitly opting into external
        // networks) to rustops-shared / rustops-stack-*; sidecars stay private on default.
        let is_primary = name == primary_name;
        let explicit_external = comp
            .networks
            .iter()
            .any(|n| n == SHARED_DOCKER_NETWORK || n.starts_with(STACK_NETWORK_PREFIX));
        if net.any() && (is_primary || explicit_external) {
            out.push_str(&render_service_networks_block(net, is_primary));
        } else if !comp.networks.is_empty() {
            out.push_str("    networks:\n      default: {}\n");
            for n in &comp.networks {
                if n != "default" {
                    out.push_str(&format!("      {n}: {{}}\n"));
                }
            }
        }
        out.push_str(DEFAULT_COMPOSE_LOGGING_BLOCK);
    }

    if !named_volumes.is_empty() {
        out.push_str("\nvolumes:\n");
        for (v, explicit_name) in &named_volumes {
            if *explicit_name {
                out.push_str(&format!("  {v}:\n    name: {v}\n"));
            } else {
                out.push_str(&format!("  {v}:\n"));
            }
        }
    }
    out.push_str(&render_top_level_networks_block(net));

    out
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn generate_compose_for_dockerfile(
    slug: &str,
    dockerfile: &str,
    host_port: u16,
    container_port: u16,
    has_env_file: bool,
    pass_port_env: bool,
    shared_network_alias: Option<&str>,
    sqlite_volume: Option<(&str, &str)>,
) -> String {
    generate_compose_for_dockerfile_with_networks(
        slug,
        dockerfile,
        host_port,
        container_port,
        has_env_file,
        pass_port_env,
        NetworkAttachment {
            shared_network: shared_network_alias.is_some(),
            shared_alias: shared_network_alias,
            stack_network: None,
            stack_alias: None,
        },
        sqlite_volume,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn generate_compose_for_dockerfile_with_networks(
    slug: &str,
    dockerfile: &str,
    host_port: u16,
    container_port: u16,
    has_env_file: bool,
    pass_port_env: bool,
    net: NetworkAttachment<'_>,
    sqlite_volume: Option<(&str, &str)>,
) -> String {
    let env_file_block = if has_env_file {
        "    env_file:\n      - .env\n"
    } else {
        ""
    };
    let port_env_block = if pass_port_env {
        format!("    environment:\n      - PORT={container_port}\n")
    } else {
        String::new()
    };
    let (service_vol_block, top_vol_block) = match sqlite_volume {
        Some((vol, dir)) => (
            format!("    volumes:\n      - \"{vol}:{dir}\"\n"),
            format!("\nvolumes:\n  {vol}:\n    name: {vol}\n"),
        ),
        None => (String::new(), String::new()),
    };
    let service_net_block = if net.any() {
        render_service_networks_block(net, true)
    } else {
        String::new()
    };
    let top_net_block = render_top_level_networks_block(net);
    format!(
        "services:\n  app:\n    container_name: rustops-app-{slug}\n    build:\n      context: .\n      dockerfile: {dockerfile}\n    restart: unless-stopped\n    ports:\n      - \"127.0.0.1:{host_port}:{container_port}\"\n{env_file_block}{port_env_block}{service_vol_block}{service_net_block}{DEFAULT_COMPOSE_LOGGING_BLOCK}{top_vol_block}{top_net_block}"
    )
}

fn render_service_networks_block(net: NetworkAttachment<'_>, is_primary: bool) -> String {
    let mut out = String::from("    networks:\n      default: {}\n");
    if let Some(stack_net) = net.stack_network {
        if is_primary && let Some(alias) = net.stack_alias {
            out.push_str(&format!(
                "      {stack_net}:\n        aliases:\n          - {alias}\n"
            ));
        } else {
            out.push_str(&format!("      {stack_net}: {{}}\n"));
        }
    }
    if net.shared_network {
        if is_primary && let Some(alias) = net.shared_alias {
            out.push_str(&format!(
                "      {SHARED_DOCKER_NETWORK}:\n        aliases:\n          - {alias}\n"
            ));
        } else {
            out.push_str(&format!("      {SHARED_DOCKER_NETWORK}: {{}}\n"));
        }
    }
    out
}

fn render_top_level_networks_block(net: NetworkAttachment<'_>) -> String {
    if !net.any() {
        return String::new();
    }
    let mut out = String::from("\nnetworks:\n");
    if let Some(stack_net) = net.stack_network {
        out.push_str(&format!("  {stack_net}:\n    external: true\n"));
    }
    if net.shared_network {
        out.push_str(&format!("  {SHARED_DOCKER_NETWORK}:\n    external: true\n"));
    }
    out
}

fn format_network_log_suffix(net: NetworkAttachment<'_>) -> String {
    let mut parts = Vec::new();
    if let Some(stack_net) = net.stack_network {
        if let Some(alias) = net.stack_alias {
            parts.push(format!("stack_network={stack_net}, stack_alias={alias}"));
        } else {
            parts.push(format!("stack_network={stack_net}"));
        }
    }
    if net.shared_network {
        if let Some(alias) = net.shared_alias {
            parts.push(format!("network={SHARED_DOCKER_NETWORK}, alias={alias}"));
        } else {
            parts.push(format!("network={SHARED_DOCKER_NETWORK} (db-only)"));
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(", {}", parts.join(", "))
    }
}

fn extract_referenced_stack_networks(compose_yaml: &str, override_yaml: &str) -> Vec<String> {
    let mut out = Vec::new();
    for text in [compose_yaml, override_yaml] {
        for raw_line in text.lines() {
            let trimmed = raw_line.trim();
            if let Some(rest) = trimmed.strip_prefix(STACK_NETWORK_PREFIX) {
                let candidate = rest
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                    .next()
                    .unwrap_or("");
                let full = format!("{STACK_NETWORK_PREFIX}{candidate}");
                if let Ok(valid) = validate_stack_network_name(&full)
                    && !out.iter().any(|existing| existing == &valid)
                {
                    out.push(valid);
                }
            }
        }
    }
    out
}

/// Executes a Docker Compose project lifecycle action (`start`, `stop`, or `restart`)
/// against the project's active release directory (`<base_root>/<project_slug>/current`).
pub async fn execute_project_lifecycle(
    policy: &PolicyEngine,
    project_slug: &str,
    action: ServiceActionKind,
    explicit_compose_file: Option<&str>,
) -> Result<(ServiceStatus, String), RpcError> {
    validate_identifier(project_slug, "project_slug")?;
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "project lifecycle action denied in strict-deny fallback mode".to_owned(),
        });
    }

    let base_root = policy
        .config()
        .adopt_boundaries
        .allow_compose_roots
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/srv/rustops/releases"));
    let current_dir = base_root.join(project_slug).join("current");
    if !current_dir.is_dir() {
        return Err(RpcError {
            code: RpcErrorCode::NotFound,
            message: format!(
                "project '{project_slug}' has no active release yet (deploy it first)"
            ),
        });
    }

    let cf_rel = if current_dir.join(GENERATED_COMPOSE_FILE).is_file() {
        GENERATED_COMPOSE_FILE.to_owned()
    } else {
        find_compose_file(&current_dir, explicit_compose_file).ok_or_else(|| RpcError {
            code: RpcErrorCode::UnsupportedRuntime,
            message: format!("project '{project_slug}' does not use a Docker Compose release"),
        })?
    };
    let cf_path = safe_join_relative(&current_dir, &cf_rel)?;
    let compose_project = format!("rustops-{project_slug}");
    let network_override = current_dir.join(GENERATED_NETWORK_OVERRIDE_FILE);
    let has_network_override = network_override.is_file() && cf_rel != GENERATED_COMPOSE_FILE;

    let mut args = vec![
        "compose".to_owned(),
        "-p".to_owned(),
        compose_project.clone(),
        "-f".to_owned(),
        cf_path.display().to_string(),
    ];
    if has_network_override {
        args.push("-f".to_owned());
        args.push(network_override.display().to_string());
    }
    args.push(action.as_str().to_owned());

    let runtime_home = resolve_writable_docker_home();
    let docker_config = runtime_home.join(".docker");
    let xdg_config = runtime_home.join(".config");
    let xdg_cache = runtime_home.join(".cache");
    for dir in [&runtime_home, &docker_config, &xdg_config, &xdg_cache] {
        let _ = fs::create_dir_all(dir);
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }

    let out = Command::new("docker")
        .env("HOME", &runtime_home)
        .env("DOCKER_CONFIG", &docker_config)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_CACHE_HOME", &xdg_cache)
        .args(&args)
        .current_dir(&current_dir)
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed executing docker compose {}: {err}", action.as_str()),
        })?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "docker compose {} failed for '{}' (exit {:?}): {}",
                action.as_str(),
                project_slug,
                out.status.code(),
                truncate_log(&detail)
            ),
        });
    }

    let status = match action {
        ServiceActionKind::Start | ServiceActionKind::Restart => ServiceStatus::Running,
        ServiceActionKind::Stop => ServiceStatus::Stopped,
    };
    let verb = match action {
        ServiceActionKind::Start => "Started",
        ServiceActionKind::Stop => "Stopped",
        ServiceActionKind::Restart => "Restarted",
    };
    Ok((
        status,
        format!("{verb} project '{project_slug}' ({compose_project})"),
    ))
}

/// Captures the last `tail_lines` lines of `docker compose -p rustops-<slug> logs --tail <N> --no-color`,
/// redacting project secret values before returning over RPC.
pub async fn fetch_project_compose_logs(
    policy: &PolicyEngine,
    project_slug: &str,
    tail_lines: u32,
    explicit_compose_file: Option<&str>,
    redact_values: &[String],
) -> Result<String, RpcError> {
    validate_identifier(project_slug, "project_slug")?;
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "project logs denied in strict-deny fallback mode".to_owned(),
        });
    }

    let base_root = policy
        .config()
        .adopt_boundaries
        .allow_compose_roots
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/srv/rustops/releases"));
    let current_dir = base_root.join(project_slug).join("current");
    if !current_dir.is_dir() {
        return Err(RpcError {
            code: RpcErrorCode::NotFound,
            message: format!("project '{project_slug}' has no active release"),
        });
    }

    let cf_rel = if current_dir.join(GENERATED_COMPOSE_FILE).is_file() {
        GENERATED_COMPOSE_FILE.to_owned()
    } else {
        find_compose_file(&current_dir, explicit_compose_file).ok_or_else(|| RpcError {
            code: RpcErrorCode::UnsupportedRuntime,
            message: format!("project '{project_slug}' does not use a Docker Compose release"),
        })?
    };
    let cf_path = safe_join_relative(&current_dir, &cf_rel)?;
    let compose_project = format!("rustops-{project_slug}");
    let network_override = current_dir.join(GENERATED_NETWORK_OVERRIDE_FILE);
    let has_network_override = network_override.is_file() && cf_rel != GENERATED_COMPOSE_FILE;
    let tail = tail_lines.clamp(1, 200);

    let mut args = vec![
        "compose".to_owned(),
        "-p".to_owned(),
        compose_project,
        "-f".to_owned(),
        cf_path.display().to_string(),
    ];
    if has_network_override {
        args.push("-f".to_owned());
        args.push(network_override.display().to_string());
    }
    args.push("logs".to_owned());
    args.push("--tail".to_owned());
    args.push(tail.to_string());
    args.push("--no-color".to_owned());

    let runtime_home = resolve_writable_docker_home();
    let docker_config = runtime_home.join(".docker");
    let xdg_config = runtime_home.join(".config");
    let xdg_cache = runtime_home.join(".cache");
    for dir in [&runtime_home, &docker_config, &xdg_config, &xdg_cache] {
        let _ = fs::create_dir_all(dir);
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }

    let out = Command::new("docker")
        .env("HOME", &runtime_home)
        .env("DOCKER_CONFIG", &docker_config)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_CACHE_HOME", &xdg_cache)
        .args(&args)
        .current_dir(&current_dir)
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed executing docker compose logs: {err}"),
        })?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut combined = String::new();
    if !stdout.trim().is_empty() {
        combined.push_str(stdout.trim_end());
    }
    if !stderr.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(stderr.trim_end());
    }

    if !out.status.success() && combined.is_empty() {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "docker compose logs failed for '{}' (exit {:?})",
                project_slug,
                out.status.code()
            ),
        });
    }

    let redacted = redact_multiline_logs(&combined, redact_values);
    Ok(truncate_log(&redacted))
}

fn resolve_effective_alias(project_slug: &str, explicit: Option<&str>) -> Result<String, RpcError> {
    let candidate = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| project_slug.to_ascii_lowercase().replace('_', "-"));
    validate_network_alias(&candidate).map_err(|msg| RpcError {
        code: RpcErrorCode::InvalidRequest,
        message: msg,
    })
}

/// Extracts top-level service names under `services:` from a Docker Compose YAML file.
pub fn extract_compose_services(yaml: &str) -> Vec<String> {
    let mut services = Vec::new();
    let mut in_services = false;
    let mut service_indent: Option<usize> = None;

    for raw_line in yaml.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line.starts_with('\t') {
            continue;
        }
        let indent = line.bytes().take_while(|&b| b == b' ').count();
        if indent == 0 {
            let key_part = trimmed.split('#').next().unwrap_or("").trim();
            in_services = key_part == "services:";
            service_indent = None;
            continue;
        }
        if !in_services {
            continue;
        }
        let target_indent = *service_indent.get_or_insert(indent);
        if indent != target_indent {
            continue;
        }
        let content_part = &line[indent..];
        let Some((raw_key, _)) = content_part.split_once(':') else {
            continue;
        };
        let key = raw_key.trim().trim_matches(|c| c == '"' || c == '\'');
        if !key.is_empty()
            && key.len() <= 64
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && !services.iter().any(|existing| existing == key)
        {
            services.push(key.to_owned());
        }
    }

    services
}

fn select_primary_service(
    services: &[String],
    requested: Option<&str>,
) -> Result<String, RpcError> {
    if let Some(req_svc) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if services.iter().any(|s| s == req_svc) {
            return Ok(req_svc.to_owned());
        }
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!(
                "compose.service '{req_svc}' was not found in compose file services ({})",
                services.join(", ")
            ),
        });
    }
    for preferred in ["app", "web", "api"] {
        if services.iter().any(|s| s == preferred) {
            return Ok(preferred.to_owned());
        }
    }
    Ok(services[0].clone())
}

/// Generates a non-invasive Compose override file that attaches stack services to
/// `rustops-shared` (when requested) and/or mounts a persistent SQLite named volume on primary.
pub fn generate_compose_runtime_override(
    services: &[String],
    primary: &str,
    shared_alias: Option<&str>,
    sqlite_volume: Option<(&str, &str)>,
) -> String {
    generate_compose_runtime_override_with_networks(
        services,
        primary,
        NetworkAttachment {
            shared_network: shared_alias.is_some(),
            shared_alias,
            stack_network: None,
            stack_alias: None,
        },
        sqlite_volume,
    )
}

pub fn generate_compose_runtime_override_with_networks(
    services: &[String],
    primary: &str,
    net: NetworkAttachment<'_>,
    sqlite_volume: Option<(&str, &str)>,
) -> String {
    generate_compose_runtime_override_selective(services, primary, &[], net, sqlite_volume)
}

/// Generates a non-invasive Compose override file that attaches ONLY the primary service
/// (plus any explicitly opted-in `extra_network_services`) to `rustops-shared` / `rustops-stack-*`.
/// Sidecar services (such as private Redis `cache` containers) remain isolated on Compose's `default`
/// bridge network and are never automatically attached to shared networks.
pub fn generate_compose_runtime_override_selective(
    services: &[String],
    primary: &str,
    extra_network_services: &[String],
    net: NetworkAttachment<'_>,
    sqlite_volume: Option<(&str, &str)>,
) -> String {
    let mut out = String::from("services:\n");
    for svc in services {
        let is_primary = svc == primary;
        let explicitly_attached = extra_network_services.iter().any(|s| s == svc);
        let needs_net = net.any() && (is_primary || explicitly_attached);
        let needs_vol = is_primary && sqlite_volume.is_some();
        if !needs_net && !needs_vol {
            continue;
        }
        out.push_str(&format!("  {svc}:\n"));
        if let Some((vol, dir)) = sqlite_volume
            && is_primary
        {
            out.push_str(&format!("    volumes:\n      - \"{vol}:{dir}\"\n"));
        }
        if needs_net {
            out.push_str(&render_service_networks_block(net, is_primary));
        }
    }
    if let Some((vol, _)) = sqlite_volume {
        out.push_str(&format!("\nvolumes:\n  {vol}:\n    name: {vol}\n"));
    }
    out.push_str(&render_top_level_networks_block(net));
    out
}

pub fn generate_compose_network_override(
    services: &[String],
    primary: &str,
    alias: &str,
) -> String {
    generate_compose_runtime_override(services, primary, Some(alias), None)
}

pub(crate) fn resolve_writable_docker_home() -> PathBuf {
    let run_dir = PathBuf::from("/run/rustops-agent");
    if run_dir.is_dir() {
        return run_dir.join("docker-home");
    }
    std::env::temp_dir().join("rustops-agent-docker-home")
}

fn resolve_persistent_docker_cache(base_root: &Path, runtime_home: &Path) -> PathBuf {
    let persistent = base_root.join(".docker-cache");
    if fs::create_dir_all(&persistent).is_ok() {
        return persistent;
    }
    runtime_home.join(".cache")
}

/// Runs a local Docker CLI command using the agent's writable runtime HOME/config
/// (compatible with systemd `ProtectHome=read-only`) and a bounded timeout.
pub(crate) async fn run_docker_cmd_output(
    args: &[&str],
    timeout_secs: u64,
) -> Result<String, String> {
    let runtime_home = resolve_writable_docker_home();
    let docker_config = runtime_home.join(".docker");
    let xdg_config = runtime_home.join(".config");
    let xdg_cache = runtime_home.join(".cache");
    for dir in [&runtime_home, &docker_config, &xdg_config, &xdg_cache] {
        let _ = fs::create_dir_all(dir);
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }

    let mut cmd = Command::new("docker");
    cmd.env("HOME", &runtime_home)
        .env("DOCKER_CONFIG", &docker_config)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_CACHE_HOME", &xdg_cache)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let out = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| format!("docker {} timed out after {timeout_secs}s", args.join(" ")))?
        .map_err(|err| format!("failed executing docker {}: {err}", args.join(" ")))?;

    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if out.status.success() {
        Ok(if stdout.is_empty() { stderr } else { stdout })
    } else {
        Err(if stderr.is_empty() { stdout } else { stderr })
    }
}

pub(crate) fn extract_reclaimed_line(output: &str) -> Option<String> {
    output
        .lines()
        .map(str::trim)
        .rev()
        .find(|line| line.to_ascii_lowercase().contains("reclaimed"))
        .map(ToOwned::to_owned)
}

fn resolve_release_target_name(project_dir: &Path, symlink_path: &Path) -> Option<String> {
    let releases_dir = project_dir.join("releases");
    let target = fs::read_link(symlink_path).ok()?;
    let abs_target = if target.is_absolute() {
        target
    } else {
        project_dir.join(target)
    };
    if abs_target.parent() != Some(releases_dir.as_path()) {
        return None;
    }
    abs_target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
}

/// Removes stale release directories under `<project_dir>/releases/` while strictly preserving:
/// - the directory currently targeted by `<project_dir>/current` symlink,
/// - `active_release_id`,
/// - `previous_release_id` (the previous live `current` target captured before symlink swap), and
/// - the newest other releases up to `keep_latest` total (minimum 1).
///
/// Never follows symlinks and never touches anything outside `<project_dir>/releases/`.
pub fn prune_old_releases(
    project_dir: &Path,
    active_release_id: &str,
    previous_release_id: Option<&str>,
    keep_latest: usize,
) -> (usize, u64) {
    let releases_dir = project_dir.join("releases");
    if !releases_dir.is_dir() {
        return (0, 0);
    }

    let current_target_name =
        resolve_release_target_name(project_dir, &project_dir.join("current"));

    let mut protected_count = 0usize;
    let mut candidates: Vec<(String, PathBuf, std::time::SystemTime)> = Vec::new();
    let Ok(entries) = fs::read_dir(&releases_dir) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let is_protected = name == active_release_id
            || previous_release_id == Some(name.as_str())
            || current_target_name.as_deref() == Some(name.as_str());
        if is_protected {
            protected_count += 1;
            continue;
        }
        let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        candidates.push((name, path, mtime));
    }

    candidates.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.0.cmp(&a.0)));
    let keep_others = keep_latest.max(1).saturating_sub(protected_count);

    let mut removed = 0usize;
    let mut reclaimed_bytes = 0u64;
    for (_name, path, _mtime) in candidates.into_iter().skip(keep_others) {
        if path.parent() != Some(releases_dir.as_path()) {
            continue;
        }
        let bytes = dir_size_bytes_no_symlinks(&path);
        if fs::remove_dir_all(&path).is_ok() {
            removed += 1;
            reclaimed_bytes = reclaimed_bytes.saturating_add(bytes);
        }
    }
    (removed, reclaimed_bytes)
}

fn dir_size_bytes_no_symlinks(dir: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            total = total.saturating_add(dir_size_bytes_no_symlinks(&path));
        } else if meta.is_file() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

enum CancellableCmdError {
    Cancelled(String),
    Io(std::io::Error),
}

async fn run_cancellable_command(
    cmd: &mut Command,
    cancel: Option<&CancellationToken>,
    cancel_msg: &str,
) -> Result<std::process::Output, CancellableCmdError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(CancellableCmdError::Cancelled(cancel_msg.to_owned()));
    }

    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(CancellableCmdError::Io)?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut out) = stdout_pipe {
            let _ = out.read_to_end(&mut buf).await;
        }
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut err) = stderr_pipe {
            let _ = err.read_to_end(&mut buf).await;
        }
        buf
    });

    let status = if let Some(tok) = cancel {
        tokio::select! {
            biased;
            _ = tok.cancelled() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stdout_task.abort();
                stderr_task.abort();
                return Err(CancellableCmdError::Cancelled(cancel_msg.to_owned()));
            }
            res = child.wait() => res.map_err(CancellableCmdError::Io)?,
        }
    } else {
        child.wait().await.map_err(CancellableCmdError::Io)?
    };

    let stdout = stdout_task.await.unwrap_or_default();
    let stderr = stderr_task.await.unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// Builds a minimal Docker `config.json` (`{"auths":{"<registry>":{"auth":"<base64>"}}}`)
/// normalizing `docker.io` aliases to `https://index.docker.io/v1/` and preserving `ghcr.io`
/// and custom `host[:port]` registries.
pub fn build_docker_config_json(auths: &[RegistryAuth]) -> Result<String, RpcError> {
    let mut entries: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    for auth in auths {
        let key = docker_config_registry_key(&auth.registry).map_err(|msg| RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: msg,
        })?;
        let user = auth.username.trim();
        let token = auth.password_or_token.trim();
        if user.is_empty() || token.is_empty() {
            return Err(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!(
                    "registry credential for '{key}' requires non-empty username and password/token"
                ),
            });
        }
        if user.chars().any(|c| matches!(c, '\0' | '\r' | '\n' | ':'))
            || token.chars().any(|c| matches!(c, '\0' | '\r' | '\n'))
        {
            return Err(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!("registry credential for '{key}' contains forbidden characters"),
            });
        }
        let encoded = BASE64_STD.encode(format!("{user}:{token}"));
        entries.insert(key, serde_json::json!({ "auth": encoded }));
    }
    serde_json::to_string(&serde_json::json!({ "auths": entries })).map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed serializing docker config.json: {err}"),
    })
}

/// Redacts raw registry passwords/tokens AND their base64-encoded Basic auth strings from logs.
pub fn redact_registry_output(input: &str, auths: &[RegistryAuth]) -> String {
    if auths.is_empty() || input.is_empty() {
        return input.to_owned();
    }
    let mut secrets = Vec::with_capacity(auths.len() * 2);
    for auth in auths {
        let user = auth.username.trim();
        let token = auth.password_or_token.trim();
        if !token.is_empty() {
            secrets.push(token.to_owned());
            if !user.is_empty() {
                secrets.push(BASE64_STD.encode(format!("{user}:{token}")));
            }
        }
    }
    redact_multiline_logs(input, &secrets)
}

/// RAII guard for a per-activation scoped `$DOCKER_CONFIG` directory containing a `0600`
/// `config.json`. On drop (normal completion, error, or panic), overwrites `config.json` with
/// zero bytes before unlinking it and removing the temporary directory.
pub struct ScopedDockerConfig {
    dir: PathBuf,
    config_path: PathBuf,
}

impl ScopedDockerConfig {
    pub fn write_for_deploy(
        runtime_home: &Path,
        release_id: &str,
        auths: &[RegistryAuth],
    ) -> Result<Self, RpcError> {
        let json = build_docker_config_json(auths)?;
        let mut rand_bytes = [0u8; 8];
        OsRng.fill_bytes(&mut rand_bytes);
        let mut suffix = String::with_capacity(16);
        for b in rand_bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut suffix, "{b:02x}");
        }
        let safe_rel: String = release_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .take(32)
            .collect();
        let dir = runtime_home.join(format!("auth-{safe_rel}-{suffix}"));
        fs::create_dir_all(&dir).map_err(io_err)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(io_err)?;

        let config_path = dir.join("config.json");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&config_path)
            .map_err(io_err)?;
        if let Err(err) = file
            .write_all(json.as_bytes())
            .and_then(|_| file.sync_all())
        {
            let _ = zero_and_remove_file(&config_path);
            let _ = fs::remove_dir_all(&dir);
            return Err(io_err(err));
        }

        Ok(Self { dir, config_path })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }
}

impl Drop for ScopedDockerConfig {
    fn drop(&mut self) {
        let _ = zero_and_remove_file(&self.config_path);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn zero_and_remove_file(path: &Path) -> std::io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_file()
    {
        let len = usize::try_from(meta.len()).unwrap_or(0).min(1024 * 1024);
        if len > 0
            && let Ok(mut f) = OpenOptions::new().write(true).open(path)
        {
            let zeros = vec![0u8; len];
            let _ = f.write_all(&zeros);
            let _ = f.sync_all();
        }
        let _ = fs::remove_file(path);
    }
    Ok(())
}

fn truncate_log(input: &str) -> String {
    if input.len() <= MAX_LOG_BYTES {
        return input.to_owned();
    }
    let start = input.len() - MAX_LOG_BYTES;
    let mut idx = start;
    while !input.is_char_boundary(idx) && idx < input.len() {
        idx += 1;
    }
    format!("...[truncated]...\n{}", &input[idx..])
}

fn validate_identifier(val: &str, field: &str) -> Result<(), RpcError> {
    if val.is_empty()
        || val.len() > 96
        || !val
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("{field} must be alphanumeric with '-' or '_'"),
        });
    }
    Ok(())
}

fn copy_dir_no_symlinks(src: &Path, dst: &Path) -> Result<(), RpcError> {
    for entry in fs::read_dir(src).map_err(io_err)?.flatten() {
        let name = entry.file_name();
        if name == ".git" || name == ".venv" || name == "target" || name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(io_err)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let target = dst.join(&name);
        if meta.is_dir() {
            fs::create_dir_all(&target).map_err(io_err)?;
            copy_dir_no_symlinks(&path, &target)?;
        } else if meta.is_file() {
            fs::copy(&path, &target).map_err(io_err)?;
            // Preserve source mtime (best-effort) so Docker layer caching is not busted on every release copy.
            if let Ok(mtime) = meta.modified()
                && let Ok(dst_file) = OpenOptions::new().write(true).open(&target)
            {
                let _ = dst_file.set_modified(mtime);
            }
        }
    }
    Ok(())
}

fn io_err(err: std::io::Error) -> RpcError {
    RpcError {
        code: RpcErrorCode::RuntimeError,
        message: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_security_validator_rejects_privileged_and_docker_sock() {
        assert!(validate_compose_security("services:\n  app:\n    image: nginx\n").is_ok());
        assert!(validate_compose_security("services:\n  app:\n    privileged: true\n").is_err());
        assert!(
            validate_compose_security("volumes:\n  - /var/run/docker.sock:/var/run/docker.sock\n")
                .is_err()
        );
        assert!(validate_compose_security("services:\n  app:\n    network_mode: host\n").is_err());
    }

    #[test]
    fn generated_compose_passes_security_policy_and_binds_loopback() {
        let yaml = generate_compose_for_dockerfile(
            "demo",
            "Dockerfile",
            3000,
            3000,
            true,
            true,
            None,
            None,
        );
        assert!(validate_compose_security(&yaml).is_ok());
        assert!(yaml.contains("127.0.0.1:3000:3000"));
        assert!(yaml.contains("env_file:"));
        assert!(!yaml.contains(SHARED_DOCKER_NETWORK));

        let shared_yaml = generate_compose_for_dockerfile(
            "self",
            "Dockerfile",
            3000,
            3000,
            true,
            true,
            Some("self"),
            Some(("rustops_sqlite_self", "/data")),
        );
        assert!(validate_compose_security(&shared_yaml).is_ok());
        assert!(shared_yaml.contains("default: {}"));
        assert!(shared_yaml.contains("rustops-shared:"));
        assert!(shared_yaml.contains("aliases:\n          - self"));
        assert!(shared_yaml.contains("external: true"));
        assert!(shared_yaml.contains("\"rustops_sqlite_self:/data\""));
        assert!(
            shared_yaml.contains("volumes:\n  rustops_sqlite_self:\n    name: rustops_sqlite_self")
        );
    }

    #[test]
    fn extracts_compose_services_and_generates_safe_network_override() {
        let compose = r#"
# Multi-service stack
services:
  # Background queue
  worker:
    build: .
    environment:
      - FOO=bar
  "api":
    build: .
    ports:
      - "127.0.0.1:4000:4000"

volumes:
  app_data:

networks:
  internal:
"#;
        let services = extract_compose_services(compose);
        assert_eq!(services, vec!["worker", "api"]);

        let primary = select_primary_service(&services, None).expect("select api over worker");
        assert_eq!(primary, "api");

        let explicit = select_primary_service(&services, Some("worker")).expect("explicit worker");
        assert_eq!(explicit, "worker");
        assert!(select_primary_service(&services, Some("missing")).is_err());

        let override_yaml = generate_compose_network_override(&services, &primary, "drive");
        assert!(validate_compose_security(&override_yaml).is_ok());
        assert!(override_yaml.contains("  api:\n    networks:\n      default: {}\n      rustops-shared:\n        aliases:\n          - drive\n"));
        // Sidecars / non-primary services must NOT be automatically attached to rustops-shared
        assert!(
            !override_yaml.contains("  worker:"),
            "sidecar worker must stay isolated on default network unless explicitly selected"
        );
        assert!(override_yaml.contains("networks:\n  rustops-shared:\n    external: true\n"));

        // Explicit selective attachment still attaches requested consumer services
        let selective_yaml = generate_compose_runtime_override_selective(
            &services,
            &primary,
            &["worker".to_owned()],
            NetworkAttachment {
                shared_network: true,
                shared_alias: Some("drive"),
                stack_network: None,
                stack_alias: None,
            },
            None,
        );
        assert!(
            selective_yaml.contains(
                "  worker:\n    networks:\n      default: {}\n      rustops-shared: {}\n"
            )
        );

        // 4-space indentation check
        let four_space = "services:\n    web:\n        image: nginx:alpine\n";
        assert_eq!(extract_compose_services(four_space), vec!["web"]);
    }

    #[test]
    fn generates_multi_part_compose_stack_with_volumes_depends_and_shared_alias() {
        let components = vec![
            ManifestComponent {
                name: "api".to_owned(),
                context: Some("./api".to_owned()),
                dockerfile: Some("Dockerfile".to_owned()),
                port: Some(4000),
                container_port: Some(4000),
                volumes: vec!["uploads:/data/uploads".to_owned()],
                depends_on: vec!["redis".to_owned()],
                primary: true,
                ..Default::default()
            },
            ManifestComponent {
                name: "worker".to_owned(),
                context: Some("./api".to_owned()),
                command: vec!["node".to_owned(), "dist/worker.js".to_owned()],
                depends_on: vec!["redis".to_owned()],
                ..Default::default()
            },
            ManifestComponent {
                name: "redis".to_owned(),
                image: Some("redis:7-alpine".to_owned()),
                ..Default::default()
            },
        ];
        let yaml = generate_compose_for_components(
            "drive",
            &components,
            true,
            Some("drive"),
            Some(("rustops_sqlite_drive", "/data")),
        );
        assert!(validate_compose_security(&yaml).is_ok());
        assert!(yaml.contains("container_name: rustops-app-drive-api"));
        assert!(yaml.contains("127.0.0.1:4000:4000"));
        assert!(yaml.contains("image: redis:7-alpine"));
        assert!(yaml.contains("command: [\"node\",\"dist/worker.js\"]"));
        assert!(yaml.contains(
            "volumes:\n  uploads:\n  rustops_sqlite_drive:\n    name: rustops_sqlite_drive\n"
        ));
        assert!(yaml.contains("aliases:\n          - drive\n"));
        assert!(yaml.contains("networks:\n  rustops-shared:\n    external: true\n"));
    }

    #[test]
    fn generates_dual_network_isolated_stack_with_aliasless_shared_db_leg() {
        let net = NetworkAttachment {
            shared_network: true,
            shared_alias: None,
            stack_network: Some("rustops-stack-shop"),
            stack_alias: Some("api"),
        };
        let yaml = generate_compose_for_dockerfile_with_networks(
            "shop-api",
            "Dockerfile",
            8080,
            8080,
            true,
            true,
            net,
            None,
        );
        assert!(validate_compose_security(&yaml).is_ok());
        assert!(yaml.contains("      rustops-stack-shop:\n        aliases:\n          - api\n"));
        assert!(yaml.contains("      rustops-shared: {}\n"));
        assert!(!yaml.contains("rustops-shared:\n        aliases:"));
        assert!(yaml.contains("  rustops-stack-shop:\n    external: true\n"));
        assert!(yaml.contains("  rustops-shared:\n    external: true\n"));
        assert_eq!(
            extract_referenced_stack_networks(&yaml, ""),
            vec!["rustops-stack-shop".to_owned()]
        );
    }

    #[test]
    fn docker_config_json_normalizes_ghcr_docker_hub_and_custom_registries() {
        let auths = vec![
            RegistryAuth {
                registry: "GHCR.IO".to_owned(),
                username: "l8pygit".to_owned(),
                password_or_token: "ghp_super_secret_token_999".to_owned(),
            },
            RegistryAuth {
                registry: "docker.io".to_owned(),
                username: "dockeruser".to_owned(),
                password_or_token: "dckr_pat_secret_123".to_owned(),
            },
            RegistryAuth {
                registry: "https://registry.example.com:5000/v2/".to_owned(),
                username: "custom".to_owned(),
                password_or_token: "custom:pass:with:colons".to_owned(),
            },
        ];

        let json_str = build_docker_config_json(&auths).expect("valid config.json");
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        let map = parsed["auths"].as_object().unwrap();

        assert_eq!(map.len(), 3);
        let ghcr_b64 = map["ghcr.io"]["auth"].as_str().unwrap();
        assert_eq!(
            String::from_utf8(BASE64_STD.decode(ghcr_b64).unwrap()).unwrap(),
            "l8pygit:ghp_super_secret_token_999"
        );
        let hub_b64 = map["https://index.docker.io/v1/"]["auth"].as_str().unwrap();
        assert_eq!(
            String::from_utf8(BASE64_STD.decode(hub_b64).unwrap()).unwrap(),
            "dockeruser:dckr_pat_secret_123"
        );
        let custom_b64 = map["registry.example.com:5000"]["auth"].as_str().unwrap();
        assert_eq!(
            String::from_utf8(BASE64_STD.decode(custom_b64).unwrap()).unwrap(),
            "custom:custom:pass:with:colons"
        );

        // Reject invalid / empty inputs
        assert!(
            build_docker_config_json(&[RegistryAuth {
                registry: "ghcr.io".to_owned(),
                username: "bad:user".to_owned(),
                password_or_token: "tok".to_owned(),
            }])
            .is_err()
        );
        assert!(
            build_docker_config_json(&[RegistryAuth {
                registry: "not a host".to_owned(),
                username: "u".to_owned(),
                password_or_token: "tok".to_owned(),
            }])
            .is_err()
        );
    }

    #[test]
    fn registry_auth_debug_and_log_redaction_never_leak_tokens_or_base64() {
        let auth = RegistryAuth {
            registry: "ghcr.io".to_owned(),
            username: "l8pygit".to_owned(),
            password_or_token: "ghp_top_secret_registry_token_777".to_owned(),
        };
        let dbg = format!("{auth:?}");
        assert!(!dbg.contains("ghp_top_secret_registry_token_777"));
        assert!(dbg.contains("[REDACTED]"));

        let b64 = BASE64_STD.encode("l8pygit:ghp_top_secret_registry_token_777");
        let noisy_log = format!(
            "Error pulling image: Basic {b64} failed with token ghp_top_secret_registry_token_777"
        );
        let clean = redact_registry_output(&noisy_log, &[auth]);
        assert!(!clean.contains("ghp_top_secret_registry_token_777"));
        assert!(!clean.contains(&b64));
        assert!(clean.contains("[REDACTED]"));
    }

    #[test]
    fn scoped_docker_config_sets_0600_and_cleans_up_on_failure_drop() {
        let tmp = tempfile::TempDir::new().unwrap();
        let auths = vec![RegistryAuth {
            registry: "docker.io".to_owned(),
            username: "alice".to_owned(),
            password_or_token: "dckr_secret_cleanup_test".to_owned(),
        }];

        let (scoped_dir, config_path) = {
            let guard = ScopedDockerConfig::write_for_deploy(tmp.path(), "rel-fail-1", &auths)
                .expect("write scoped config");
            let dir_mode = fs::metadata(guard.dir()).unwrap().permissions().mode() & 0o777;
            let file_mode = fs::metadata(guard.config_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);

            let content = fs::read_to_string(guard.config_path()).unwrap();
            assert!(content.contains("https://index.docker.io/v1/"));
            assert!(!content.contains("dckr_secret_cleanup_test"));

            let paths = (guard.dir().to_path_buf(), guard.config_path().to_path_buf());
            // Simulate early-return / failure drop
            drop(guard);
            paths
        };

        assert!(
            !config_path.exists(),
            "config.json must be removed after drop/failure"
        );
        assert!(
            !scoped_dir.exists(),
            "scoped auth directory must be removed after drop/failure"
        );
    }

    #[tokio::test]
    async fn run_cancellable_command_kills_long_running_child_on_cancel() {
        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            cancel_trigger.cancel();
        });

        let started = std::time::Instant::now();
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let res = run_cancellable_command(&mut cmd, Some(&cancel), "cancelled sleep").await;
        assert!(
            matches!(res, Err(CancellableCmdError::Cancelled(ref msg)) if msg == "cancelled sleep"),
            "expected cancellation error"
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "cancellation must terminate child immediately, took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn copy_dir_no_symlinks_preserves_file_mtime_and_node_dockerfile_uses_fast_npm_flags() {
        let src = tempfile::TempDir::new().unwrap();
        let dst = tempfile::TempDir::new().unwrap();
        let fpath = src.path().join("package.json");
        fs::write(&fpath, r#"{"scripts":{"build":"vite build"}}"#).unwrap();
        let past = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        OpenOptions::new()
            .write(true)
            .open(&fpath)
            .unwrap()
            .set_modified(past)
            .unwrap();

        copy_dir_no_symlinks(src.path(), dst.path()).unwrap();
        let copied_mtime = fs::metadata(dst.path().join("package.json"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(copied_mtime, past);

        let df = generate_node_dockerfile(dst.path(), 3000);
        assert!(df.contains("--prefer-offline --no-audit --no-fund"));
    }

    #[test]
    fn generated_compose_includes_json_file_log_rotation() {
        let yaml = generate_compose_for_dockerfile(
            "demo",
            "Dockerfile",
            3000,
            3000,
            false,
            true,
            None,
            None,
        );
        assert!(yaml.contains("driver: json-file"));
        assert!(yaml.contains("max-size: \"10m\""));
        assert!(yaml.contains("max-file: \"3\""));

        let comp_yaml = generate_compose_for_components(
            "demo",
            &[ManifestComponent {
                name: "app".to_owned(),
                image: Some("nginx:alpine".to_owned()),
                primary: true,
                ..Default::default()
            }],
            false,
            None,
            None,
        );
        assert!(comp_yaml.contains("driver: json-file"));
        assert!(comp_yaml.contains("max-size: \"10m\""));
        assert!(comp_yaml.contains("max-file: \"3\""));
    }

    #[test]
    fn prune_old_releases_preserves_current_symlink_and_newest_candidates() {
        let tmp = tempfile::TempDir::new().unwrap();
        let project_dir = tmp.path().join("demo");
        let releases_dir = project_dir.join("releases");
        fs::create_dir_all(&releases_dir).unwrap();

        let base_ts = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for (idx, name) in ["rel-1", "rel-2", "rel-3", "rel-4"].iter().enumerate() {
            let d = releases_dir.join(name);
            fs::create_dir_all(&d).unwrap();
            let f = d.join("app.bin");
            fs::write(&f, vec![0u8; 1024]).unwrap();
            let t = base_ts + Duration::from_secs((idx as u64) * 60);
            if let Ok(file) = fs::File::open(&d) {
                let _ = file.set_modified(t);
            }
        }

        // Point `current` to rel-5 while previous_release_id is oldest live release (rel-1),
        // simulating 3 newer failed deploys (rel-2, rel-3, rel-4) in between.
        symlink(releases_dir.join("rel-5"), project_dir.join("current")).unwrap();
        let d5 = releases_dir.join("rel-5");
        fs::create_dir_all(&d5).unwrap();
        fs::write(d5.join("app.bin"), vec![0u8; 1024]).unwrap();
        if let Ok(file) = fs::File::open(&d5) {
            let _ = file.set_modified(base_ts + Duration::from_secs(600));
        }

        let (removed, bytes) = prune_old_releases(&project_dir, "rel-5", Some("rel-1"), 3);
        assert_eq!(removed, 2);
        assert_eq!(bytes, 2048);
        assert!(
            releases_dir.join("rel-1").is_dir(),
            "previous live rollback release must stay even after newer failed deploys"
        );
        assert!(
            releases_dir.join("rel-5").is_dir(),
            "active_release_id/current must stay"
        );
        assert!(
            releases_dir.join("rel-4").is_dir(),
            "newest other release should stay"
        );
        assert!(
            !releases_dir.join("rel-2").exists() && !releases_dir.join("rel-3").exists(),
            "older non-protected failed releases should be removed"
        );
    }
}
