use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use rand::RngCore;
use rand::rngs::OsRng;
use rustops_protocol::{
    AgentOperation, AgentResponse, HealthcheckKind, NginxSiteSpec, NginxSslMode, PROTOCOL_VERSION,
    PostgresMode, ProjectManifest, RegistryAuth, RpcError, RpcErrorCode, RpcRequestEnvelope,
    SHARED_POSTGRES_HOST, SHARED_POSTGRES_PORT, SqliteUrlFormat, normalize_registry_host,
    stack_network_name, validate_network_alias, validate_sqlite_container_path,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::agent_client::AgentClient;
use crate::crypto::SecretsCipher;
use crate::db::{
    AuditRepo, CredentialRepo, DbPools, DeploymentProgress, DeploymentRepo, DomainRepo, JobRecord,
    NewAuditEntry, NginxSettingsRepo, ProjectRecord, ProjectRepo, RegistryCredentialRepo,
    SecretRepo, UpsertDomain, new_id,
};
use crate::deploy::{
    GitCloneError, clone_repository_cancellable, compute_env_fingerprint,
    resolve_project_environment_from_db, scan_directory_for_secrets,
};
use crate::events::{EVENT_AUDIT_CREATED, EVENT_DEPLOYMENT_UPDATED, EventBus};
use crate::jobs::JobRunnerError;
use crate::redact::{redact_log_line, redact_multiline_logs};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeployJobPayload {
    pub deployment_id: String,
    pub project_id: String,
    pub release_id: String,
    pub previous_release_id: Option<String>,
    #[serde(default)]
    pub run_on_host_build: bool,
    pub compose_file: Option<String>,
    pub systemd_unit: Option<String>,
    pub healthcheck_kind: Option<HealthcheckKind>,
    pub healthcheck_target: Option<String>,
    #[serde(default)]
    pub fallback_tcp_healthcheck: bool,
    #[serde(default = "default_rollback")]
    pub rollback_on_failure: bool,
}

fn default_rollback() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct RollbackJobPayload {
    pub deployment_id: String,
    pub project_id: String,
    pub target_release_id: String,
    pub systemd_unit: Option<String>,
}

struct StagingCleanupGuard(Option<PathBuf>);

impl Drop for StagingCleanupGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

pub async fn execute_deploy(
    db: &DbPools,
    agent: &dyn AgentClient,
    events: &EventBus,
    cipher: &SecretsCipher,
    staging_root: &Path,
    job: &JobRecord,
    cancel: &CancellationToken,
) -> Result<serde_json::Value, JobRunnerError> {
    let payload: DeployJobPayload =
        serde_json::from_value(job.payload_json.clone()).map_err(|err| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!("invalid deploy job payload: {err}"),
            })
        })?;
    execute_deploy_payload(
        db,
        agent,
        events,
        cipher,
        staging_root,
        &job.id,
        &job.created_by,
        payload,
        cancel,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_deploy_payload(
    db: &DbPools,
    agent: &dyn AgentClient,
    events: &EventBus,
    cipher: &SecretsCipher,
    staging_root: &Path,
    job_id: &str,
    actor: &str,
    payload: DeployJobPayload,
    cancel: &CancellationToken,
) -> Result<serde_json::Value, JobRunnerError> {
    if cancel.is_cancelled() {
        return cancel_deploy(db, events, &payload.deployment_id, None).await;
    }

    let project = ProjectRepo::get_by_id_or_slug(&db.reader, &payload.project_id)
        .await?
        .ok_or_else(|| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::NotFound,
                message: format!("project '{}' not found", payload.project_id),
            })
        })?;

    // Decrypt raw project secrets first so Git auth can use GIT_TOKEN before stack env expansion.
    let raw_project_secrets =
        SecretRepo::decrypt_all_for_project(&db.reader, cipher, &project.id).await?;
    let mut secret_values: Vec<String> =
        raw_project_secrets.iter().map(|(_, v)| v.clone()).collect();

    // Resolve Git auth: reusable saved Credential takes priority, fallback to per-project GIT_TOKEN.
    let resolved_git_auth: Option<(String, String)> = match project.credential_id.as_deref() {
        Some(cid) => {
            if let Some((user, secret)) =
                CredentialRepo::decrypt_git_auth(&db.reader, cipher, cid).await?
            {
                secret_values.push(secret.clone());
                Some((user, secret))
            } else {
                None
            }
        }
        None => raw_project_secrets
            .iter()
            .find(|(k, _)| k == "GIT_TOKEN")
            .map(|(_, v)| ("x-access-token".to_owned(), v.clone())),
    };

    let mut combined_logs: Vec<String> = Vec::new();

    // Resolve merged Stack Shared Env + `${{alias.PROP}}` references in unprivileged rustops-server.
    let (stack_opt, mut env_vars) =
        match resolve_project_environment_from_db(&db.reader, cipher, &project).await {
            Ok((stack_opt, resolved, _peers)) => {
                secret_values.extend(resolved.secret_values_for_redaction);
                if let Some(st) = stack_opt.as_ref() {
                    combined_logs.push(format!(
                    "[stack] member of '{}' (network_mode={}, inherited_env={}, overridden_env={})",
                    st.slug,
                    st.network_mode,
                    resolved.inherited_keys.len(),
                    resolved.overridden_keys.len()
                ));
                }
                (stack_opt, resolved.env_vars)
            }
            Err(msg) => {
                combined_logs.push(format!("[env] ERROR: {msg}"));
                let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
                return fail_deploy(db, events, &payload.deployment_id, msg, Some(&safe_log)).await;
            }
        };
    let mut resolved_commit: Option<String> = None;
    let mut _cleanup_guard = StagingCleanupGuard(None);

    // 1. Real Git clone into staging dir when project has a repository_url; otherwise use working_dir.
    let effective_source_dir = if let Some(repo_url) = project
        .repository_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let branch = project
            .branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("main");

        let _ = DeploymentRepo::update_progress(
            &db.writer,
            &payload.deployment_id,
            DeploymentProgress {
                state: "cloning",
                ..Default::default()
            },
        )
        .await;
        publish_deployment(db, events, &payload.deployment_id).await;

        let staging_dir = staging_root.join(&project.slug).join(&payload.release_id);
        _cleanup_guard = StagingCleanupGuard(Some(staging_dir.clone()));

        let git_auth_ref = resolved_git_auth
            .as_ref()
            .map(|(u, t)| (u.as_str(), t.as_str()));
        match clone_repository_cancellable(
            repo_url,
            branch,
            git_auth_ref,
            &staging_dir,
            Some(cancel),
        )
        .await
        {
            Ok(cloned) => {
                resolved_commit = Some(cloned.commit_sha.clone());
                combined_logs.push(cloned.log);
                let log_snapshot = redact_log_line(&combined_logs.join("\n"), &secret_values);
                let _ = DeploymentRepo::update_progress(
                    &db.writer,
                    &payload.deployment_id,
                    DeploymentProgress {
                        state: "staging",
                        commit_sha: Some(&cloned.commit_sha),
                        build_log: Some(&log_snapshot),
                        ..Default::default()
                    },
                )
                .await;
                publish_deployment(db, events, &payload.deployment_id).await;
                staging_dir.display().to_string()
            }
            Err(GitCloneError::Cancelled) => {
                combined_logs.push("[git] CANCELLED by operator".to_owned());
                let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
                return cancel_deploy(db, events, &payload.deployment_id, Some(&safe_log)).await;
            }
            Err(GitCloneError::Failed(err)) => {
                let safe_err = redact_log_line(&err, &secret_values);
                combined_logs.push(format!("[git] ERROR: {safe_err}"));
                return fail_deploy(
                    db,
                    events,
                    &payload.deployment_id,
                    safe_err,
                    Some(&combined_logs.join("\n")),
                )
                .await;
            }
        }
    } else {
        project.working_dir.clone()
    };

    // 2. Secret scan on staging tree before handing off to privileged agent (zero secret leakage).
    let findings = scan_directory_for_secrets(Path::new(&effective_source_dir));
    if !findings.is_empty() {
        let msg = format!(
            "deployment blocked: {} potential secret finding(s) in staging tree",
            findings.len()
        );
        combined_logs.push(format!("[scan] BLOCKED: {msg}"));
        let log_snapshot = redact_log_line(&combined_logs.join("\n"), &secret_values);
        let _ = DeploymentRepo::update_progress(
            &db.writer,
            &payload.deployment_id,
            DeploymentProgress {
                state: "failed",
                commit_sha: resolved_commit.as_deref(),
                error_message: Some(&msg),
                build_log: Some(&log_snapshot),
                finished: true,
                ..Default::default()
            },
        )
        .await;
        publish_deployment(db, events, &payload.deployment_id).await;
        return Err(JobRunnerError::Agent(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: msg,
        }));
    }

    if cancel.is_cancelled() {
        combined_logs.push("[deploy] CANCELLED by operator".to_owned());
        let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
        return cancel_deploy(db, events, &payload.deployment_id, Some(&safe_log)).await;
    }

    // 2b. Load & validate optional repository `rustops.toml` manifest (untrusted repo input;
    // never overrides host policy, enforces required env vars & safe healthcheck/port defaults).
    let manifest_path = Path::new(&effective_source_dir).join("rustops.toml");
    let loaded_manifest: Option<ProjectManifest> = match fs::symlink_metadata(&manifest_path) {
        Ok(meta) if meta.file_type().is_file() => {
            let raw = match fs::read_to_string(&manifest_path) {
                Ok(text) => text,
                Err(err) => {
                    let msg = format!("failed reading rustops.toml: {err}");
                    combined_logs.push(format!("[manifest] ERROR: {msg}"));
                    return fail_deploy(
                        db,
                        events,
                        &payload.deployment_id,
                        msg,
                        Some(&combined_logs.join("\n")),
                    )
                    .await;
                }
            };
            match ProjectManifest::from_toml_str(&raw) {
                Ok(m) => {
                    combined_logs.push(format!(
                        "[manifest] loaded rustops.toml (name={}, runtime={}, port={:?}, shared_network={}, postgres={}, components={}, required_env={})",
                        m.project.name,
                        m.project.runtime,
                        m.network.port,
                        m.uses_shared_network(),
                        m.postgres_env_key().is_some(),
                        m.components.len(),
                        m.env.required.len()
                    ));
                    Some(m)
                }
                Err(err) => {
                    let msg = format!("invalid rustops.toml: {err}");
                    combined_logs.push(format!("[manifest] ERROR: {msg}"));
                    return fail_deploy(
                        db,
                        events,
                        &payload.deployment_id,
                        msg,
                        Some(&combined_logs.join("\n")),
                    )
                    .await;
                }
            }
        }
        _ => None,
    };

    // 2c. Resolve effective managed PostgreSQL configuration (Project UI Database Wizard overrides
    // rustops.toml unless db_mode == "auto") and provision BEFORE checking [env].required.
    let desired_pg: Option<(PostgresMode, String)> = match project.db_mode.as_str() {
        "shared_postgres" => Some((
            PostgresMode::Shared,
            project
                .db_env_key
                .as_deref()
                .unwrap_or("DATABASE_URL")
                .to_owned(),
        )),
        "dedicated_postgres" => Some((
            PostgresMode::Dedicated,
            project
                .db_env_key
                .as_deref()
                .unwrap_or("DATABASE_URL")
                .to_owned(),
        )),
        "none" | "external" | "sqlite" => None,
        _ => loaded_manifest
            .as_ref()
            .and_then(ProjectManifest::postgres_spec)
            .map(|(mode, key)| {
                let effective_key = project
                    .db_env_key
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(key)
                    .to_owned();
                (mode, effective_key)
            }),
    };

    if let Some((pg_mode, env_key)) = desired_pg.as_ref() {
        let force_managed = matches!(
            project.db_mode.as_str(),
            "shared_postgres" | "dedicated_postgres"
        );
        match provision_managed_postgres_for_project(
            db,
            agent,
            cipher,
            &project,
            *pg_mode,
            env_key,
            job_id,
            actor,
            &mut env_vars,
            &mut secret_values,
            force_managed,
        )
        .await
        {
            Ok(Some(prov)) => {
                combined_logs.push(format!("[services] {} -> {env_key} ready", prov.detail));
            }
            Ok(None) => {
                combined_logs.push(format!(
                    "[services] keeping existing user-configured {env_key} (skipping managed postgres)"
                ));
            }
            Err(safe_err) => {
                combined_logs.push(format!("[services] ERROR: {safe_err}"));
                let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
                return fail_deploy(
                    db,
                    events,
                    &payload.deployment_id,
                    safe_err,
                    Some(&safe_log),
                )
                .await;
            }
        }
    }

    // 2c-sqlite. Resolve persistent SQLite volume + default env injection when sqlite mode is active.
    let project_sqlite_fmt = project
        .sqlite_format
        .as_deref()
        .and_then(|s| SqliteUrlFormat::parse(s).ok());
    let manifest_sqlite_fmt = loaded_manifest
        .as_ref()
        .and_then(ProjectManifest::sqlite_format);
    let desired_sqlite: Option<(String, String, Option<SqliteUrlFormat>)> =
        if project.db_mode == "sqlite" {
            let key = project
                .db_env_key
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("DATABASE_URL")
                .to_owned();
            let path_from_env = env_vars
                .iter()
                .find(|(k, _)| k == &key)
                .and_then(|(_, v)| extract_sqlite_path_from_value(v));
            let path = path_from_env
                .or_else(|| {
                    loaded_manifest
                        .as_ref()
                        .and_then(ProjectManifest::sqlite_spec)
                        .map(|(_, p)| p.to_owned())
                })
                .unwrap_or_else(|| "/data/app.db".to_owned());
            let explicit_fmt = project_sqlite_fmt.or(manifest_sqlite_fmt);
            Some((key, path, explicit_fmt))
        } else if project.db_mode == "auto" {
            loaded_manifest
                .as_ref()
                .and_then(ProjectManifest::sqlite_spec)
                .map(|(k, p)| {
                    let effective_key = project
                        .db_env_key
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(k)
                        .to_owned();
                    let explicit_fmt = manifest_sqlite_fmt.or(project_sqlite_fmt);
                    (effective_key, p.to_owned(), explicit_fmt)
                })
        } else {
            None
        };

    let mut effective_sqlite_volume: Option<(String, String)> = None;
    if let Some((env_key, db_path, explicit_fmt)) = desired_sqlite {
        match validate_sqlite_container_path(&db_path) {
            Ok(mount_dir) => {
                let vol_name = derive_sqlite_volume_name(&project.slug);
                let effective_fmt =
                    explicit_fmt.unwrap_or_else(|| SqliteUrlFormat::default_for_env_key(&env_key));
                let formatted_val = effective_fmt.format_path(&db_path);
                if let Some((_, existing_val)) = env_vars.iter_mut().find(|(k, _)| k == &env_key) {
                    if explicit_fmt.is_some()
                        && existing_val.as_str() != formatted_val
                        && SqliteUrlFormat::matches_any_preset(existing_val, &db_path)
                    {
                        SecretRepo::upsert(
                            &db.writer,
                            cipher,
                            &project.id,
                            &env_key,
                            &formatted_val,
                        )
                        .await?;
                        *existing_val = formatted_val;
                        combined_logs.push(format!(
                            "[services] updated {env_key} to '{}' SQLite URL format",
                            effective_fmt.as_str()
                        ));
                    }
                } else {
                    SecretRepo::upsert(&db.writer, cipher, &project.id, &env_key, &formatted_val)
                        .await?;
                    env_vars.push((env_key.clone(), formatted_val));
                }
                combined_logs.push(format!(
                    "[services] persistent SQLite volume {vol_name}:{mount_dir} ready -> {env_key} (format={})",
                    effective_fmt.as_str()
                ));
                effective_sqlite_volume = Some((vol_name, mount_dir));
            }
            Err(msg) => {
                combined_logs.push(format!("[services] ERROR: {msg}"));
                let safe_log = redact_multiline_logs(&combined_logs.join("\n"), &secret_values);
                return fail_deploy(db, events, &payload.deployment_id, msg, Some(&safe_log)).await;
            }
        }
    }

    // 2d. Block DNS alias hijacking & collisions (scoped to stack for isolated stacks, global on rustops-shared).
    let explicit_alias = project
        .network_alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            loaded_manifest
                .as_ref()
                .and_then(|m| m.network.alias.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    let isolated_stack = stack_opt.as_ref().filter(|s| s.network_mode == "isolated");
    let shared_stack = stack_opt.as_ref().filter(|s| s.network_mode == "shared");
    let manifest_explicit_shared = loaded_manifest
        .as_ref()
        .is_some_and(|m| m.network.shared_network);
    let manifest_wants_shared = loaded_manifest
        .as_ref()
        .is_some_and(ProjectManifest::uses_shared_network);
    let explicit_global_shared =
        project.shared_network || shared_stack.is_some() || manifest_wants_shared;
    let effective_shared_network = explicit_global_shared || desired_pg.is_some();
    // Least-privilege dual network: isolated stack members only expose a global alias on
    // rustops-shared when explicitly requested via rustops.toml `network.shared_network = true`
    // (not merely via managed PostgreSQL).
    let shared_network_expose_alias = effective_shared_network
        && (isolated_stack.is_none()
            || manifest_explicit_shared
            || (project.shared_network && desired_pg.is_none()));

    let candidate_alias_raw = explicit_alias
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| project.slug.to_ascii_lowercase().replace('_', "-"));
    let validated_alias =
        if isolated_stack.is_some() || shared_network_expose_alias || explicit_alias.is_some() {
            match validate_network_alias(&candidate_alias_raw) {
                Ok(clean) => Some(clean),
                Err(msg) => {
                    combined_logs.push(format!("[manifest] ERROR: {msg}"));
                    let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
                    return fail_deploy(db, events, &payload.deployment_id, msg, Some(&safe_log))
                        .await;
                }
            }
        } else {
            None
        };

    if let Some(clean_alias) = validated_alias.as_deref() {
        let mut conflict_msg: Option<String> = None;
        if let Some(st) = isolated_stack
            && let Some(other_slug) =
                ProjectRepo::find_alias_conflict(&db.reader, clean_alias, &project.id, Some(&st.id))
                    .await?
        {
            conflict_msg = Some(format!(
                "deployment blocked: network alias '{clean_alias}' conflicts with sibling project '{other_slug}' in stack '{}'",
                st.slug
            ));
        }
        if conflict_msg.is_none()
            && (shared_network_expose_alias
                || (isolated_stack.is_none() && explicit_alias.is_some()))
            && let Some(other_slug) =
                ProjectRepo::find_alias_conflict(&db.reader, clean_alias, &project.id, None).await?
        {
            conflict_msg = Some(format!(
                "deployment blocked by rustops.toml: network.alias '{clean_alias}' conflicts with existing project '{other_slug}'"
            ));
        }
        if let Some(msg) = conflict_msg {
            combined_logs.push(format!("[manifest] BLOCKED: {msg}"));
            let log_snapshot = redact_log_line(&combined_logs.join("\n"), &secret_values);
            let _ = DeploymentRepo::update_progress(
                &db.writer,
                &payload.deployment_id,
                DeploymentProgress {
                    state: "failed",
                    commit_sha: resolved_commit.as_deref(),
                    error_message: Some(&msg),
                    build_log: Some(&log_snapshot),
                    finished: true,
                    ..Default::default()
                },
            )
            .await;
            publish_deployment(db, events, &payload.deployment_id).await;
            return Err(JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::PolicyDenied,
                message: msg,
            }));
        }
    }

    // 2e. Enforce [env].required after managed PostgreSQL injection.
    if let Some(m) = loaded_manifest.as_ref()
        && !m.env.required.is_empty()
    {
        let missing: Vec<&str> = m
            .env
            .required
            .iter()
            .map(String::as_str)
            .filter(|req_key| {
                !env_vars
                    .iter()
                    .any(|(k, _)| k == req_key && k != "GIT_TOKEN" && k != "WEBHOOK_SECRET")
            })
            .collect();
        if !missing.is_empty() {
            let msg = format!(
                "deployment blocked by rustops.toml: missing required environment variable(s): {}",
                missing.join(", ")
            );
            combined_logs.push(format!("[manifest] BLOCKED: {msg}"));
            let log_snapshot = redact_log_line(&combined_logs.join("\n"), &secret_values);
            let _ = DeploymentRepo::update_progress(
                &db.writer,
                &payload.deployment_id,
                DeploymentProgress {
                    state: "failed",
                    commit_sha: resolved_commit.as_deref(),
                    error_message: Some(&msg),
                    build_log: Some(&log_snapshot),
                    finished: true,
                    ..Default::default()
                },
            )
            .await;
            publish_deployment(db, events, &payload.deployment_id).await;
            return Err(JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::PolicyDenied,
                message: msg,
            }));
        }
    }

    let _ = DeploymentRepo::update_progress(
        &db.writer,
        &payload.deployment_id,
        DeploymentProgress {
            state: "staging",
            commit_sha: resolved_commit.as_deref(),
            ..Default::default()
        },
    )
    .await;
    publish_deployment(db, events, &payload.deployment_id).await;

    let effective_components = if !project.stack_services.is_empty() {
        project.stack_services.clone()
    } else {
        loaded_manifest
            .as_ref()
            .map(|m| m.components.clone())
            .unwrap_or_default()
    };

    let effective_port = project
        .port
        .or_else(|| {
            effective_components
                .iter()
                .find(|c| c.primary)
                .and_then(|c| c.port)
                .or_else(|| effective_components.iter().find_map(|c| c.port))
        })
        .or_else(|| loaded_manifest.as_ref().and_then(|m| m.network.port));
    let effective_compose = payload
        .compose_file
        .clone()
        .or_else(|| project.compose_file.clone())
        .or_else(|| {
            loaded_manifest
                .as_ref()
                .and_then(|m| m.compose.file.clone())
        });
    let runtime_mode = if project.runtime == "auto" {
        loaded_manifest
            .as_ref()
            .map(|m| m.project.runtime.clone())
            .or_else(|| Some("auto".to_owned()))
    } else {
        Some(project.runtime.clone())
    };
    let effective_rollback = payload.rollback_on_failure
        && loaded_manifest
            .as_ref()
            .map(|m| m.deployment.rollback_on_failure)
            .unwrap_or(true);

    let effective_network_alias = if shared_network_expose_alias {
        validated_alias.clone()
    } else {
        None
    };
    let effective_stack_network = match isolated_stack {
        Some(st) => match stack_network_name(&st.slug) {
            Ok(net) => Some(net),
            Err(msg) => {
                combined_logs.push(format!("[stack] ERROR: {msg}"));
                let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
                return fail_deploy(db, events, &payload.deployment_id, msg, Some(&safe_log)).await;
            }
        },
        None => None,
    };
    let effective_stack_alias = if effective_stack_network.is_some() {
        validated_alias.clone()
    } else {
        None
    };
    // Keep RUSTOPS_SERVICE_ALIAS aligned with the validated manifest/effective alias so both
    // the staged `.env` and `active_env_fingerprint` match after manifest defaults are synced.
    if stack_opt.is_some()
        && let Some(clean_alias) = validated_alias.as_deref()
    {
        if let Some(entry) = env_vars
            .iter_mut()
            .find(|(k, _)| k == "RUSTOPS_SERVICE_ALIAS")
        {
            entry.1 = clean_alias.to_owned();
        } else {
            env_vars.push(("RUSTOPS_SERVICE_ALIAS".to_owned(), clean_alias.to_owned()));
        }
    }
    let final_env_fingerprint = compute_env_fingerprint(&env_vars);
    let effective_compose_service = loaded_manifest
        .as_ref()
        .and_then(|m| m.compose.service.clone())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            effective_components
                .iter()
                .find(|c| c.primary)
                .map(|c| c.name.trim().to_owned())
        });
    let effective_migrate_command = project
        .migrate_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            loaded_manifest
                .as_ref()
                .and_then(|m| m.deployment.migrate_command.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(ToOwned::to_owned);

    if cancel.is_cancelled() {
        combined_logs.push("[stage] CANCELLED by operator".to_owned());
        let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
        return cancel_deploy(db, events, &payload.deployment_id, Some(&safe_log)).await;
    }

    let stage_resp = match call_agent_cancellable(
        agent,
        RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: job_id.to_owned(),
            actor: actor.to_owned(),
            timeout_secs: Some(600),
            operation: AgentOperation::StageRelease {
                project_slug: project.slug.clone(),
                release_id: payload.release_id.clone(),
                source_dir: effective_source_dir,
                env_vars,
                run_on_host_build: payload.run_on_host_build,
                compose_file: effective_compose.clone(),
                runtime_mode: runtime_mode.clone(),
                port: effective_port,
                shared_network: effective_shared_network,
                network_alias: effective_network_alias,
                compose_service: effective_compose_service.clone(),
                components: effective_components,
                sqlite_volume: effective_sqlite_volume,
                stack_network: effective_stack_network,
                stack_alias: effective_stack_alias,
                shared_network_expose_alias,
            },
        },
        cancel,
    )
    .await
    {
        Ok(res) => res,
        Err(JobRunnerError::Cancelled) => {
            combined_logs.push("[stage] CANCELLED by operator".to_owned());
            let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
            return cancel_deploy(db, events, &payload.deployment_id, Some(&safe_log)).await;
        }
        Err(err) => return Err(err),
    };

    let (release_path, artifact_digest, detected_runtime) = match stage_resp {
        Ok(AgentResponse::ReleaseStaged {
            release_path,
            artifact_digest,
            build_log,
            detected_runtime,
        }) => {
            if let Some(log) = build_log {
                combined_logs.push(redact_log_line(&log, &secret_values));
            }
            (release_path, artifact_digest, detected_runtime)
        }
        Ok(other) => {
            return fail_deploy(
                db,
                events,
                &payload.deployment_id,
                format!("unexpected response to StageRelease: {other:?}"),
                Some(&combined_logs.join("\n")),
            )
            .await;
        }
        Err(err) => {
            let safe_err = redact_log_line(&err.to_string(), &secret_values);
            combined_logs.push(format!("[stage] ERROR: {safe_err}"));
            return fail_deploy(
                db,
                events,
                &payload.deployment_id,
                safe_err,
                Some(&combined_logs.join("\n")),
            )
            .await;
        }
    };

    // 3. Activate release atomically (symlink swap + docker compose up / systemd restart).
    let log_snapshot = redact_log_line(&combined_logs.join("\n"), &secret_values);
    let _ = DeploymentRepo::update_progress(
        &db.writer,
        &payload.deployment_id,
        DeploymentProgress {
            state: "activating",
            commit_sha: resolved_commit.as_deref(),
            artifact_digest: Some(&artifact_digest),
            release_path: Some(&release_path),
            build_log: Some(&log_snapshot),
            ..Default::default()
        },
    )
    .await;
    publish_deployment(db, events, &payload.deployment_id).await;

    let effective_runtime = detected_runtime.or(runtime_mode);
    let registry_auths =
        resolve_registry_auths_for_project(db, cipher, &project, &mut secret_values).await?;
    if !registry_auths.is_empty() {
        let hosts: Vec<&str> = registry_auths.iter().map(|a| a.registry.as_str()).collect();
        combined_logs.push(format!(
            "[activate] loaded {} container registry auth(s): {}",
            registry_auths.len(),
            hosts.join(", ")
        ));
    }

    if cancel.is_cancelled() {
        combined_logs.push("[activate] CANCELLED by operator".to_owned());
        let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
        return cancel_deploy(db, events, &payload.deployment_id, Some(&safe_log)).await;
    }

    let activate_resp = match call_agent_cancellable(
        agent,
        RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: job_id.to_owned(),
            actor: actor.to_owned(),
            timeout_secs: Some(600),
            operation: AgentOperation::ActivateRelease {
                project_slug: project.slug.clone(),
                release_id: payload.release_id.clone(),
                systemd_unit: payload.systemd_unit.clone(),
                runtime_mode: effective_runtime.clone(),
                port: effective_port,
                compose_file: effective_compose.clone(),
                registry_auths: registry_auths.clone(),
            },
        },
        cancel,
    )
    .await
    {
        Ok(res) => res,
        Err(JobRunnerError::Cancelled) => {
            combined_logs.push("[activate] CANCELLED by operator".to_owned());
            let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
            return cancel_deploy(db, events, &payload.deployment_id, Some(&safe_log)).await;
        }
        Err(err) => return Err(err),
    };

    match activate_resp {
        Ok(AgentResponse::ReleaseActivated { runtime_log, .. }) => {
            if let Some(log) = runtime_log {
                combined_logs.push(redact_log_line(&log, &secret_values));
            }
        }
        Ok(other) => {
            return fail_deploy(
                db,
                events,
                &payload.deployment_id,
                format!("unexpected response to ActivateRelease: {other:?}"),
                Some(&combined_logs.join("\n")),
            )
            .await;
        }
        Err(err) => {
            let safe_err = redact_log_line(&err.to_string(), &secret_values);
            combined_logs.push(format!("[activate] ERROR: {safe_err}"));
            return fail_deploy(
                db,
                events,
                &payload.deployment_id,
                safe_err,
                Some(&combined_logs.join("\n")),
            )
            .await;
        }
    }

    // 3b. Optional post-activate database migration command inside the primary app container.
    if let Some(migrate_cmd) = effective_migrate_command.as_deref() {
        if cancel.is_cancelled() {
            combined_logs.push("[migrate] CANCELLED by operator".to_owned());
            let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
            return cancel_deploy(db, events, &payload.deployment_id, Some(&safe_log)).await;
        }
        combined_logs.push(format!("[migrate] running: {migrate_cmd}"));
        let mig_resp = match call_agent_cancellable(
            agent,
            RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: job_id.to_owned(),
                actor: actor.to_owned(),
                timeout_secs: Some(180),
                operation: AgentOperation::RunProjectCommand {
                    project_slug: project.slug.clone(),
                    service: effective_compose_service.clone(),
                    command: migrate_cmd.to_owned(),
                    timeout_secs: Some(150),
                },
            },
            cancel,
        )
        .await
        {
            Ok(res) => res,
            Err(JobRunnerError::Cancelled) => {
                combined_logs.push("[migrate] CANCELLED by operator".to_owned());
                let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
                return cancel_deploy(db, events, &payload.deployment_id, Some(&safe_log)).await;
            }
            Err(err) => return Err(err),
        };
        match mig_resp {
            Ok(AgentResponse::ProjectCommandResult {
                exit_code,
                stdout,
                stderr,
                service,
            }) => {
                if !stdout.trim().is_empty() {
                    combined_logs.push(redact_log_line(stdout.trim(), &secret_values));
                }
                if !stderr.trim().is_empty() {
                    combined_logs.push(redact_log_line(stderr.trim(), &secret_values));
                }
                if exit_code != 0 {
                    let msg = format!(
                        "migration command failed in service '{service}' with exit code {exit_code}"
                    );
                    combined_logs.push(format!("[migrate] ERROR: {msg}"));
                    let final_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
                    return fail_deploy(db, events, &payload.deployment_id, msg, Some(&final_log))
                        .await;
                }
                combined_logs.push(format!("[migrate] completed ok in service '{service}'"));
            }
            Ok(other) => {
                let msg = format!("unexpected response to RunProjectCommand: {other:?}");
                combined_logs.push(format!("[migrate] ERROR: {msg}"));
                let final_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
                return fail_deploy(db, events, &payload.deployment_id, msg, Some(&final_log))
                    .await;
            }
            Err(err) => {
                let safe_err = redact_log_line(&err.to_string(), &secret_values);
                combined_logs.push(format!("[migrate] ERROR: {safe_err}"));
                let final_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
                return fail_deploy(
                    db,
                    events,
                    &payload.deployment_id,
                    safe_err,
                    Some(&final_log),
                )
                .await;
            }
        }
    }

    // 4. Optional SSRF-safe healthcheck (explicit override -> project healthcheck_path -> rustops.toml)
    // with automatic rollback to previous_release_id on failure!
    let derived_hc: Option<(HealthcheckKind, String, u32)> = match (
        payload.healthcheck_kind,
        payload.healthcheck_target.as_deref(),
    ) {
        (Some(k), Some(t)) => Some((k, t.to_owned(), 5)),
        _ => match (effective_port, project.healthcheck_path.as_deref()) {
            (Some(port), Some(path)) if !path.trim().is_empty() => {
                let p = if path.starts_with('/') {
                    path.to_owned()
                } else {
                    format!("/{path}")
                };
                Some((
                    HealthcheckKind::Http,
                    format!("http://127.0.0.1:{port}{p}"),
                    5,
                ))
            }
            _ => match loaded_manifest
                .as_ref()
                .and_then(|m| m.healthcheck.as_ref())
            {
                Some(mhc) => match mhc.resolve_target(effective_port) {
                    Ok(target) => Some((mhc.kind, target, mhc.timeout_secs.clamp(1, 30))),
                    Err(msg) => {
                        combined_logs.push(format!("[manifest] ERROR: {msg}"));
                        return fail_deploy(
                            db,
                            events,
                            &payload.deployment_id,
                            msg,
                            Some(&combined_logs.join("\n")),
                        )
                        .await;
                    }
                },
                None if payload.fallback_tcp_healthcheck => effective_port
                    .map(|port| (HealthcheckKind::Tcp, format!("127.0.0.1:{port}"), 5)),
                None => None,
            },
        },
    };

    let mut health_summary = "skipped".to_owned();
    if let Some((kind, target, hc_timeout_secs)) = derived_hc {
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(u64::from(hc_timeout_secs));
        let mut attempt: u32 = 0;

        // Poll through the configured healthcheck timeout window for transient startup errors
        // (e.g. Connection refused while DB migrations / bot init finish), while failing fast
        // after 3 attempts on deterministic unhealthy responses.
        let (healthy, detail) = loop {
            if cancel.is_cancelled() {
                combined_logs.push("[healthcheck] CANCELLED by operator".to_owned());
                let safe_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
                return cancel_deploy(db, events, &payload.deployment_id, Some(&safe_log)).await;
            }
            attempt = attempt.saturating_add(1);
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let probe_timeout_secs = u32::try_from(remaining.as_millis().div_ceil(1000))
                .unwrap_or(hc_timeout_secs)
                .clamp(1, hc_timeout_secs);
            let rpc_timeout_secs = probe_timeout_secs.saturating_add(5);

            let hc_res = agent
                .call(RpcRequestEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: job_id.to_owned(),
                    actor: actor.to_owned(),
                    timeout_secs: Some(rpc_timeout_secs),
                    operation: AgentOperation::RunHealthcheck {
                        kind,
                        target: target.clone(),
                        timeout_secs: probe_timeout_secs,
                    },
                })
                .await;

            let (ok, d) = match hc_res {
                Ok(AgentResponse::HealthcheckResult {
                    healthy: ok,
                    detail: d,
                }) => (ok, d),
                Ok(other) => (false, format!("unexpected healthcheck response: {other:?}")),
                Err(err) => (false, err.to_string()),
            };
            if ok {
                break (true, d);
            }
            let transient = is_transient_healthcheck_failure(&d);
            if !transient && attempt >= 3 {
                break (false, d);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break (false, d);
            }
            let sleep_dur = Duration::from_millis(500).min(deadline.saturating_duration_since(now));
            if sleep_dur.is_zero() {
                break (false, d);
            }
            tokio::time::sleep(sleep_dur).await;
        };
        health_summary = detail.clone();
        combined_logs.push(format!("[healthcheck] {target} -> {detail}"));

        if !healthy {
            // Capture last ~40 lines of container logs BEFORE rolling back or marking failed
            // so startup crashes (DB errors, missing env, panics) appear directly in Deploy Logs.
            match agent
                .call(RpcRequestEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: job_id.to_owned(),
                    actor: actor.to_owned(),
                    timeout_secs: Some(20),
                    operation: AgentOperation::FetchProjectLogs {
                        project_slug: project.slug.clone(),
                        tail_lines: 40,
                        compose_file: effective_compose.clone(),
                        redact_values: secret_values.clone(),
                    },
                })
                .await
            {
                Ok(AgentResponse::ProjectLogs { logs }) => {
                    let trimmed = logs.trim();
                    if !trimmed.is_empty() {
                        let safe_crash_logs = redact_multiline_logs(trimmed, &secret_values);
                        combined_logs.push(format!(
                            "[container-logs] last 40 lines from rustops-{}:\n{safe_crash_logs}",
                            project.slug
                        ));
                    }
                }
                Ok(_) => {}
                Err(err) if err.code == RpcErrorCode::UnsupportedRuntime => {}
                Err(err) => {
                    let safe_err = redact_log_line(&err.message, &secret_values);
                    combined_logs.push(format!("[container-logs] unavailable: {safe_err}"));
                }
            }

            if effective_rollback && let Some(prev_rel) = payload.previous_release_id.as_deref() {
                let _ = agent
                    .call(RpcRequestEnvelope {
                        version: PROTOCOL_VERSION,
                        request_id: job_id.to_owned(),
                        actor: actor.to_owned(),
                        timeout_secs: Some(120),
                        operation: AgentOperation::ActivateRelease {
                            project_slug: project.slug.clone(),
                            release_id: prev_rel.to_owned(),
                            systemd_unit: payload.systemd_unit.clone(),
                            runtime_mode: effective_runtime.clone(),
                            port: effective_port,
                            compose_file: effective_compose.clone(),
                            registry_auths: registry_auths.clone(),
                        },
                    })
                    .await;

                let msg = format!("healthcheck failed ({detail}); rolled back to {prev_rel}");
                combined_logs.push(format!("[rollback] {msg}"));
                let final_log = redact_multiline_logs(&combined_logs.join("\n"), &secret_values);
                let _ = DeploymentRepo::update_progress(
                    &db.writer,
                    &payload.deployment_id,
                    DeploymentProgress {
                        state: "rolled_back",
                        commit_sha: resolved_commit.as_deref(),
                        artifact_digest: Some(&artifact_digest),
                        release_path: Some(&release_path),
                        health_result: Some(&detail),
                        error_message: Some(&msg),
                        build_log: Some(&final_log),
                        finished: true,
                    },
                )
                .await;
                record_deploy_audit(
                    db,
                    events,
                    actor,
                    "deployment.rollback",
                    &payload.deployment_id,
                    "ok",
                    json!({"reason": msg}),
                )
                .await;
                publish_deployment(db, events, &payload.deployment_id).await;
                return Err(JobRunnerError::Agent(RpcError {
                    code: RpcErrorCode::RuntimeError,
                    message: msg,
                }));
            }
            let final_log = redact_multiline_logs(&combined_logs.join("\n"), &secret_values);
            return fail_deploy(
                db,
                events,
                &payload.deployment_id,
                format!("healthcheck failed: {detail}"),
                Some(&final_log),
            )
            .await;
        }
    }

    // 5. Optional automatic Nginx subdomain provisioning when globally configured and project has a port.
    if let Some(port) = effective_port
        && let Ok(settings) = NginxSettingsRepo::get(&db.reader).await
        && settings.auto_subdomain_enabled
        && let Some(base_domain) = settings.base_domain.as_deref().filter(|s| !s.is_empty())
    {
        let label = loaded_manifest
            .as_ref()
            .and_then(|m| m.network.subdomain.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .unwrap_or_else(|| project.slug.replace('_', "-"));
        let auto_domain = format!("{label}.{base_domain}");
        let existing = DomainRepo::get_by_domain(&db.reader, &auto_domain)
            .await
            .ok()
            .flatten();
        // Refuse to overwrite ANY existing domain unless it is already linked to this exact project.
        let owned_by_other = existing
            .as_ref()
            .is_some_and(|d| d.project_id.as_deref() != Some(project.id.as_str()));

        if owned_by_other {
            combined_logs.push(format!(
                "[nginx] skipped auto-subdomain {auto_domain}: domain already exists and is not linked to this project"
            ));
        } else if crate::api::paas::is_safe_domain(&auto_domain) {
            let upstream = format!("http://127.0.0.1:{port}");
            let effective_ws = loaded_manifest
                .as_ref()
                .and_then(|m| m.network.websocket)
                .unwrap_or(settings.default_websocket);
            let effective_max_body = loaded_manifest
                .as_ref()
                .and_then(|m| m.network.max_body_size.as_deref())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .or_else(|| settings.default_client_max_body_size.clone());
            let mut ssl_mode =
                NginxSslMode::parse(&settings.default_ssl_mode).unwrap_or(NginxSslMode::Http);
            let mut ssl_cert_path = settings.default_ssl_cert_path.clone();
            let mut ssl_key_path = settings.default_ssl_key_path.clone();

            if ssl_mode == NginxSslMode::Certbot && existing.is_none() {
                match agent
                    .call(RpcRequestEnvelope {
                        version: PROTOCOL_VERSION,
                        request_id: job_id.to_owned(),
                        actor: actor.to_owned(),
                        timeout_secs: Some(120),
                        operation: AgentOperation::IssueCertbotCert {
                            domain: auto_domain.clone(),
                            email: settings.certbot_email.clone(),
                        },
                    })
                    .await
                {
                    Ok(AgentResponse::CertbotIssued {
                        cert_path,
                        key_path,
                        ..
                    }) => {
                        ssl_cert_path = Some(cert_path);
                        ssl_key_path = Some(key_path);
                        combined_logs.push(format!(
                            "[nginx] issued Let's Encrypt cert for {auto_domain}"
                        ));
                    }
                    Ok(_) | Err(_) => {
                        ssl_mode = NginxSslMode::Http;
                        ssl_cert_path = None;
                        ssl_key_path = None;
                        combined_logs.push(format!(
                            "[nginx] warning: Certbot issuance failed for {auto_domain}; provisioning HTTP site (retry SSL from Domains)"
                        ));
                    }
                }
            } else if ssl_mode == NginxSslMode::Certbot {
                ssl_cert_path = Some(format!("/etc/letsencrypt/live/{auto_domain}/fullchain.pem"));
                ssl_key_path = Some(format!("/etc/letsencrypt/live/{auto_domain}/privkey.pem"));
            }

            let spec = NginxSiteSpec {
                domain: auto_domain.clone(),
                upstream: upstream.clone(),
                ssl_mode,
                ssl_cert_path: ssl_cert_path.clone(),
                ssl_key_path: ssl_key_path.clone(),
                force_https: settings.default_force_https,
                websocket: effective_ws,
                proxy_buffering: settings.default_proxy_buffering,
                client_max_body_size: effective_max_body.clone(),
                proxy_read_timeout_secs: settings.default_proxy_read_timeout_secs,
            };

            match agent
                .call(RpcRequestEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: job_id.to_owned(),
                    actor: actor.to_owned(),
                    timeout_secs: Some(25),
                    operation: AgentOperation::ApplyNginxSite {
                        domain: auto_domain.clone(),
                        upstream: upstream.clone(),
                        ssl_enabled: ssl_mode != NginxSslMode::Http,
                        spec: Some(spec),
                    },
                })
                .await
            {
                Ok(AgentResponse::NginxApplied {
                    config_path,
                    reloaded,
                }) => {
                    let _ = DomainRepo::upsert(
                        &db.writer,
                        UpsertDomain {
                            project_id: Some(project.id.clone()),
                            domain: auto_domain.clone(),
                            upstream: upstream.clone(),
                            ssl_enabled: ssl_mode != NginxSslMode::Http,
                            ssl_mode: ssl_mode.as_str().to_owned(),
                            ssl_cert_path,
                            ssl_key_path,
                            force_https: settings.default_force_https,
                            websocket: effective_ws,
                            proxy_buffering: settings.default_proxy_buffering,
                            client_max_body_size: effective_max_body,
                            proxy_read_timeout_secs: settings.default_proxy_read_timeout_secs,
                            auto_managed: true,
                            config_path,
                        },
                    )
                    .await;
                    let scheme = if ssl_mode != NginxSslMode::Http {
                        "https"
                    } else {
                        "http"
                    };
                    combined_logs.push(format!(
                        "[nginx] auto-provisioned {scheme}://{auto_domain} -> {upstream} (reloaded={reloaded})"
                    ));
                }
                Ok(other) => {
                    combined_logs.push(format!(
                        "[nginx] warning: unexpected response provisioning {auto_domain}: {other:?}"
                    ));
                }
                Err(err) => {
                    combined_logs.push(format!(
                        "[nginx] warning: failed auto-provisioning {auto_domain}: {err}"
                    ));
                }
            }
        }
    }

    let final_log = redact_log_line(&combined_logs.join("\n"), &secret_values);
    let _ = DeploymentRepo::update_progress(
        &db.writer,
        &payload.deployment_id,
        DeploymentProgress {
            state: "succeeded",
            commit_sha: resolved_commit.as_deref(),
            artifact_digest: Some(&artifact_digest),
            release_path: Some(&release_path),
            health_result: Some(&health_summary),
            build_log: Some(&final_log),
            finished: true,
            ..Default::default()
        },
    )
    .await;

    let _ =
        ProjectRepo::set_active_env_fingerprint(&db.writer, &project.id, &final_env_fingerprint)
            .await;

    let manifest_alias_to_sync = loaded_manifest
        .as_ref()
        .and_then(|m| m.network.alias.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|raw| validate_network_alias(raw).ok());
    let _ = ProjectRepo::sync_manifest_network_defaults(
        &db.writer,
        &project.id,
        effective_port,
        manifest_alias_to_sync.as_deref(),
    )
    .await;

    let result = json!({
        "deployment_id": payload.deployment_id,
        "release_id": payload.release_id,
        "commit_sha": resolved_commit,
        "artifact_digest": artifact_digest,
        "health": health_summary,
        "env_fingerprint": final_env_fingerprint,
    });
    record_deploy_audit(
        db,
        events,
        actor,
        "deployment.succeeded",
        &payload.deployment_id,
        "ok",
        result.clone(),
    )
    .await;
    publish_deployment(db, events, &payload.deployment_id).await;
    Ok(result)
}

pub async fn execute_rollback(
    db: &DbPools,
    agent: &dyn AgentClient,
    events: &EventBus,
    cipher: &SecretsCipher,
    job: &JobRecord,
) -> Result<serde_json::Value, JobRunnerError> {
    let payload: RollbackJobPayload =
        serde_json::from_value(job.payload_json.clone()).map_err(|err| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!("invalid rollback payload: {err}"),
            })
        })?;

    let project = ProjectRepo::get_by_id_or_slug(&db.reader, &payload.project_id)
        .await?
        .ok_or_else(|| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::NotFound,
                message: format!("project '{}' not found", payload.project_id),
            })
        })?;

    let mut rollback_secrets = Vec::new();
    let registry_auths =
        resolve_registry_auths_for_project(db, cipher, &project, &mut rollback_secrets).await?;

    agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: job.id.clone(),
            actor: job.created_by.clone(),
            timeout_secs: Some(120),
            operation: AgentOperation::ActivateRelease {
                project_slug: project.slug.clone(),
                release_id: payload.target_release_id.clone(),
                systemd_unit: payload.systemd_unit.clone(),
                runtime_mode: Some(project.runtime.clone()),
                port: project.port,
                compose_file: project.compose_file.clone(),
                registry_auths,
            },
        })
        .await?;

    let _ = DeploymentRepo::update_progress(
        &db.writer,
        &payload.deployment_id,
        DeploymentProgress {
            state: "rolled_back",
            health_result: Some("manual rollback"),
            finished: true,
            ..Default::default()
        },
    )
    .await;

    let res = json!({
        "deployment_id": payload.deployment_id,
        "rolled_back_to": payload.target_release_id,
    });
    record_deploy_audit(
        db,
        events,
        &job.created_by,
        "deployment.manual_rollback",
        &payload.deployment_id,
        "ok",
        res.clone(),
    )
    .await;
    publish_deployment(db, events, &payload.deployment_id).await;
    Ok(res)
}

/// Resolves the effective container registry credentials for a project in deterministic
/// precedence order (lowest -> highest):
/// 1. Global default registry credentials (`registry_credentials.is_default = 1`)
/// 2. Project's saved GitHub Git Credential reused for `ghcr.io` (when `reuse_git_credential_for_ghcr = true`)
/// 3. Project's explicit `registry_credential_id`
///
/// Every decrypted token AND its base64-encoded Basic auth value are appended to `secret_values`
/// for redaction across all build/activation logs.
async fn resolve_registry_auths_for_project(
    db: &DbPools,
    cipher: &SecretsCipher,
    project: &ProjectRecord,
    secret_values: &mut Vec<String>,
) -> Result<Vec<RegistryAuth>, JobRunnerError> {
    let mut by_host: BTreeMap<String, RegistryAuth> = BTreeMap::new();

    // 1. Global defaults
    for auth in RegistryCredentialRepo::decrypt_defaults(&db.reader, cipher).await? {
        if let Ok(host) = normalize_registry_host(&auth.registry) {
            by_host.insert(
                host.clone(),
                RegistryAuth {
                    registry: host,
                    username: auth.username,
                    password_or_token: auth.password_or_token,
                },
            );
        }
    }

    // 2. Optional reuse of the project's saved GitHub Git Credential for ghcr.io
    if project.reuse_git_credential_for_ghcr
        && let Some(cid) = project.credential_id.as_deref()
        && let Some((provider, username, secret)) =
            CredentialRepo::decrypt_provider_auth(&db.reader, cipher, cid).await?
        && provider == "github"
        && !secret.trim().is_empty()
    {
        by_host.insert(
            "ghcr.io".to_owned(),
            RegistryAuth {
                registry: "ghcr.io".to_owned(),
                username,
                password_or_token: secret,
            },
        );
    }

    // 3. Explicit per-project registry credential (highest precedence)
    if let Some(rcid) = project.registry_credential_id.as_deref()
        && let Some(auth) = RegistryCredentialRepo::decrypt_by_id(&db.reader, cipher, rcid).await?
        && let Ok(host) = normalize_registry_host(&auth.registry)
    {
        by_host.insert(
            host.clone(),
            RegistryAuth {
                registry: host,
                username: auth.username,
                password_or_token: auth.password_or_token,
            },
        );
    }

    let resolved: Vec<RegistryAuth> = by_host.into_values().collect();
    for auth in &resolved {
        if !auth.password_or_token.is_empty() {
            secret_values.push(auth.password_or_token.clone());
            secret_values
                .push(BASE64_STD.encode(format!("{}:{}", auth.username, auth.password_or_token)));
        }
    }
    Ok(resolved)
}

fn is_transient_healthcheck_failure(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("broken pipe")
        || lower.contains("unexpected end of file")
        || lower.contains("http status 0")
        || lower.contains("http status 502")
        || lower.contains("http status 503")
        || lower.contains("timed out")
        || lower.contains("status: starting")
}

async fn call_agent_cancellable(
    agent: &dyn AgentClient,
    req: RpcRequestEnvelope,
    cancel: &CancellationToken,
) -> Result<Result<AgentResponse, RpcError>, JobRunnerError> {
    if cancel.is_cancelled() {
        return Err(JobRunnerError::Cancelled);
    }
    let op_id = req.request_id.clone();
    let actor = req.actor.clone();
    tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                agent.call(RpcRequestEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: format!("cancel-{op_id}"),
                    actor,
                    timeout_secs: Some(2),
                    operation: AgentOperation::CancelOperation { op_id },
                }),
            )
            .await;
            Err(JobRunnerError::Cancelled)
        }
        res = agent.call(req) => match res {
            Err(err) if err.code == RpcErrorCode::Cancelled => Err(JobRunnerError::Cancelled),
            other => Ok(other),
        }
    }
}

async fn cancel_deploy(
    db: &DbPools,
    events: &EventBus,
    deployment_id: &str,
    build_log: Option<&str>,
) -> Result<serde_json::Value, JobRunnerError> {
    let _ = DeploymentRepo::cancel(
        &db.writer,
        deployment_id,
        "Cancelled by operator",
        build_log,
    )
    .await;
    publish_deployment(db, events, deployment_id).await;
    Err(JobRunnerError::Cancelled)
}

async fn fail_deploy(
    db: &DbPools,
    events: &EventBus,
    deployment_id: &str,
    msg: String,
    build_log: Option<&str>,
) -> Result<serde_json::Value, JobRunnerError> {
    let _ = DeploymentRepo::update_progress(
        &db.writer,
        deployment_id,
        DeploymentProgress {
            state: "failed",
            error_message: Some(&msg),
            build_log,
            finished: true,
            ..Default::default()
        },
    )
    .await;
    publish_deployment(db, events, deployment_id).await;
    Err(JobRunnerError::Agent(RpcError {
        code: RpcErrorCode::RuntimeError,
        message: msg,
    }))
}

async fn publish_deployment(db: &DbPools, events: &EventBus, deployment_id: &str) {
    if let Ok(Some(dep)) = DeploymentRepo::get_by_id(&db.reader, deployment_id).await
        && let Ok(val) = serde_json::to_value(&dep)
    {
        events.publish(EVENT_DEPLOYMENT_UPDATED, val);
    }
}

async fn record_deploy_audit(
    db: &DbPools,
    events: &EventBus,
    actor: &str,
    action: &str,
    deployment_id: &str,
    result: &str,
    details_json: serde_json::Value,
) {
    if let Ok(audit) = AuditRepo::record(
        &db.writer,
        NewAuditEntry {
            actor: actor.to_owned(),
            actor_type: "system".to_owned(),
            action: action.to_owned(),
            target_type: Some("deployment".to_owned()),
            target_id: Some(deployment_id.to_owned()),
            result: result.to_owned(),
            request_id: new_id(),
            details_json,
        },
    )
    .await
        && let Ok(val) = serde_json::to_value(&audit)
    {
        events.publish(EVENT_AUDIT_CREATED, val);
    }
}

#[derive(Debug, Clone)]
pub struct ProvisionedPostgresSummary {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: String,
    pub detail: String,
}

/// Provisions an isolated PostgreSQL database & role (shared or dedicated) for a project,
/// persists the encrypted connection string into `SecretRepo`, and updates `env_vars` in place.
/// Returns `Ok(None)` when `force_managed == false` and the user already configured an external URL.
#[allow(clippy::too_many_arguments)]
pub async fn provision_managed_postgres_for_project(
    db: &DbPools,
    agent: &dyn AgentClient,
    cipher: &SecretsCipher,
    project: &ProjectRecord,
    mode: PostgresMode,
    env_key: &str,
    request_id: &str,
    actor: &str,
    env_vars: &mut Vec<(String, String)>,
    secret_values: &mut Vec<String>,
    force_managed: bool,
) -> Result<Option<ProvisionedPostgresSummary>, String> {
    let db_ident = derive_managed_pg_ident(&project.slug);
    let expected_host = match mode {
        PostgresMode::Shared => SHARED_POSTGRES_HOST.to_owned(),
        PostgresMode::Dedicated => format!("rustops-pg-{}", project.slug.replace('_', "-")),
    };
    let existing_val = env_vars
        .iter()
        .find(|(k, _)| k == env_key)
        .map(|(_, v)| v.clone());

    let db_password = match existing_val.as_deref() {
        Some(existing_url) => {
            if let Some(pw) =
                parse_managed_postgres_password(existing_url, &db_ident, &db_ident, &expected_host)
            {
                pw
            } else if force_managed {
                generate_pg_password()
            } else {
                return Ok(None);
            }
        }
        None => generate_pg_password(),
    };

    let provisional_url = format!(
        "postgres://{db_ident}:{db_password}@{expected_host}:{SHARED_POSTGRES_PORT}/{db_ident}"
    );
    secret_values.push(db_password.clone());
    secret_values.push(provisional_url);

    let prov_resp = agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.to_owned(),
            actor: actor.to_owned(),
            timeout_secs: Some(180),
            operation: AgentOperation::ProvisionPostgres {
                project_slug: project.slug.clone(),
                db_name: db_ident.clone(),
                db_user: db_ident.clone(),
                db_password: db_password.clone(),
                mode,
            },
        })
        .await;

    match prov_resp {
        Ok(AgentResponse::PostgresProvisioned {
            host,
            port,
            database,
            username,
            detail,
            ..
        }) => {
            let final_url = format!("postgres://{username}:{db_password}@{host}:{port}/{database}");
            secret_values.push(final_url.clone());
            if existing_val.as_deref() != Some(final_url.as_str()) {
                SecretRepo::upsert(&db.writer, cipher, &project.id, env_key, &final_url)
                    .await
                    .map_err(|err| format!("failed saving {env_key} secret: {err}"))?;
                if let Some(entry) = env_vars.iter_mut().find(|(k, _)| k == env_key) {
                    entry.1 = final_url;
                } else {
                    env_vars.push((env_key.to_owned(), final_url));
                }
            }
            Ok(Some(ProvisionedPostgresSummary {
                host,
                port,
                database,
                username,
                detail,
            }))
        }
        Ok(other) => Err(redact_log_line(
            &format!("unexpected response to ProvisionPostgres: {other:?}"),
            secret_values,
        )),
        Err(err) => Err(redact_log_line(&err.to_string(), secret_values)),
    }
}

/// Deterministic named Docker volume for persistent SQLite storage (`rustops_sqlite_<slug>`).
pub fn derive_sqlite_volume_name(project_slug: &str) -> String {
    let clean: String = project_slug
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('_');
    let label = if trimmed.is_empty() { "app" } else { trimmed };
    let truncated: String = label.chars().take(48).collect();
    format!("rustops_sqlite_{truncated}")
}

fn extract_sqlite_path_from_value(val: &str) -> Option<String> {
    let v = val.trim();
    let raw_path = v
        .strip_prefix("sqlite+aiosqlite:///")
        .filter(|s| s.starts_with('/'))
        .or_else(|| v.strip_prefix("sqlite+aiosqlite://"))
        .or_else(|| v.strip_prefix("sqlite:///").filter(|s| s.starts_with('/')))
        .or_else(|| v.strip_prefix("sqlite://"))
        .or_else(|| v.strip_prefix("file:"))
        .unwrap_or(v);
    let clean = raw_path.split('?').next().unwrap_or(raw_path).trim();
    if clean.starts_with('/') {
        Some(clean.to_owned())
    } else {
        None
    }
}

/// Deterministically derives an isolated PostgreSQL identifier (`app_<slug>_<6hex>`) from
/// a project slug so untrusted `rustops.toml` manifests can never select another project's DB
/// and visually similar slugs (`my-app` vs `my_app`) never collide.
pub fn derive_managed_pg_ident(project_slug: &str) -> String {
    let digest = Sha256::digest(project_slug.as_bytes());
    let suffix = format!("{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2]);

    let mut sanitized = String::with_capacity(project_slug.len().min(48));
    let mut last_was_underscore = false;
    for ch in project_slug.chars() {
        let mapped = if ch.is_ascii_alphanumeric() {
            last_was_underscore = false;
            Some(ch.to_ascii_lowercase())
        } else if !last_was_underscore {
            last_was_underscore = true;
            Some('_')
        } else {
            None
        };
        if let Some(c) = mapped {
            if sanitized.len() >= 48 {
                break;
            }
            sanitized.push(c);
        }
    }
    let clean = sanitized.trim_matches('_');
    let prefix = if clean.is_empty() { "proj" } else { clean };
    format!("app_{prefix}_{suffix}")
}

pub fn generate_pg_password() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut buf = [0u8; 32];
    OsRng.fill_bytes(&mut buf);
    buf.into_iter()
        .map(|b| ALPHABET[(b as usize) % ALPHABET.len()] as char)
        .collect()
}

fn parse_managed_postgres_password(
    url: &str,
    expected_user: &str,
    expected_db: &str,
    expected_host: &str,
) -> Option<String> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("postgres://")
        .or_else(|| trimmed.strip_prefix("postgresql://"))?;
    let (creds, host_and_db) = rest.split_once('@')?;
    let (user, pass) = creds.split_once(':')?;
    if user != expected_user
        || pass.len() < 16
        || pass.len() > 128
        || !pass.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    let host_and_db = host_and_db.split('?').next()?;
    let (host_port, db) = host_and_db.split_once('/')?;
    if db != expected_db || host_port != format!("{expected_host}:{SHARED_POSTGRES_PORT}") {
        return None;
    }
    Some(pass.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_pg_ident_is_deterministic_and_collision_free() {
        let a = derive_managed_pg_ident("self");
        let b = derive_managed_pg_ident("drive");
        assert!(a.starts_with("app_self_"));
        assert!(b.starts_with("app_drive_"));
        assert_eq!(a, derive_managed_pg_ident("self"));
        assert_ne!(a, b);

        let dash = derive_managed_pg_ident("my-app");
        let under = derive_managed_pg_ident("my_app");
        assert_ne!(
            dash, under,
            "hash suffix must prevent dash/underscore collisions"
        );

        let long = derive_managed_pg_ident(&"a".repeat(90));
        assert!(long.len() <= 63);
    }

    #[test]
    fn parses_only_matching_managed_postgres_urls() {
        let ident = derive_managed_pg_ident("self");
        let pw = "AbCdEfGh12345678901234567890abcd";
        let managed = format!(
            "postgres://{ident}:{pw}@{SHARED_POSTGRES_HOST}:{SHARED_POSTGRES_PORT}/{ident}"
        );
        assert_eq!(
            parse_managed_postgres_password(&managed, &ident, &ident, SHARED_POSTGRES_HOST)
                .as_deref(),
            Some(pw)
        );

        let with_query = format!("{managed}?sslmode=disable");
        assert_eq!(
            parse_managed_postgres_password(&with_query, &ident, &ident, SHARED_POSTGRES_HOST)
                .as_deref(),
            Some(pw)
        );

        let external = format!("postgres://{ident}:{pw}@db.example.com:5432/{ident}");
        assert!(
            parse_managed_postgres_password(&external, &ident, &ident, SHARED_POSTGRES_HOST)
                .is_none()
        );

        let wrong_db = format!(
            "postgres://{ident}:{pw}@{SHARED_POSTGRES_HOST}:{SHARED_POSTGRES_PORT}/other_db"
        );
        assert!(
            parse_managed_postgres_password(&wrong_db, &ident, &ident, SHARED_POSTGRES_HOST)
                .is_none()
        );
    }

    #[test]
    fn extracts_sqlite_path_across_all_supported_url_formats() {
        assert_eq!(
            extract_sqlite_path_from_value("file:/data/app.db").as_deref(),
            Some("/data/app.db")
        );
        assert_eq!(
            extract_sqlite_path_from_value("file:/data/app.db?mode=rwc").as_deref(),
            Some("/data/app.db")
        );
        assert_eq!(
            extract_sqlite_path_from_value("sqlite:///data/app.db").as_deref(),
            Some("/data/app.db")
        );
        assert_eq!(
            extract_sqlite_path_from_value("sqlite:////data/app.db").as_deref(),
            Some("/data/app.db")
        );
        assert_eq!(
            extract_sqlite_path_from_value("sqlite+aiosqlite:////data/app.db").as_deref(),
            Some("/data/app.db")
        );
        assert_eq!(
            extract_sqlite_path_from_value("sqlite+aiosqlite:///data/app.db").as_deref(),
            Some("/data/app.db")
        );
        assert_eq!(
            extract_sqlite_path_from_value("/data/app.db").as_deref(),
            Some("/data/app.db")
        );
        assert_eq!(extract_sqlite_path_from_value("sqlite://:memory:"), None);
        assert_eq!(extract_sqlite_path_from_value("relative/app.db"), None);
    }
}
