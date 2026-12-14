use rustops_protocol::{
    AgentOperation, AgentResponse, PROTOCOL_VERSION, PostgresMode, RpcError, RpcErrorCode,
    RpcRequestEnvelope, SHARED_POSTGRES_HOST, SHARED_POSTGRES_PORT, ServiceActionKind,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent_client::AgentClient;
use crate::crypto::SecretsCipher;
use crate::db::{
    AuditRepo, DbPools, DeploymentRepo, JobRecord, NewAuditEntry, NewDeployment, NewJob,
    ProjectRepo, SecretRepo, UpdateProject, new_id,
};
use crate::events::{EVENT_AUDIT_CREATED, EventBus};
use crate::jobs::deploy::{derive_managed_pg_ident, generate_pg_password};
use crate::jobs::{JobRunner, JobRunnerError};
use crate::redact::redact_log_line;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseMigrateJobPayload {
    pub project_id: String,
    pub target_mode: String,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default = "default_true")]
    pub stop_app: bool,
    #[serde(default = "default_true")]
    pub redeploy_after: bool,
}

fn default_true() -> bool {
    true
}

fn dedicated_pg_host(project_slug: &str) -> String {
    let clean: String = project_slug
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('-');
    let label = if trimmed.is_empty() { "app" } else { trimmed };
    format!("rustops-pg-{label}")
}

/// Executes a durable PostgreSQL data migration between `shared_postgres`, `dedicated_postgres`,
/// and `external` (PostgreSQL URL) without deleting the source database.
pub async fn execute_database_migrate(
    db: &DbPools,
    agent: &dyn AgentClient,
    events: &EventBus,
    cipher: &SecretsCipher,
    jobs: &JobRunner,
    job: &JobRecord,
    cancel: &CancellationToken,
) -> Result<serde_json::Value, JobRunnerError> {
    let payload: DatabaseMigrateJobPayload = serde_json::from_value(job.payload_json.clone())
        .map_err(|err| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!("invalid database.migrate payload: {err}"),
            })
        })?;

    if cancel.is_cancelled() {
        return Err(JobRunnerError::Cancelled);
    }

    let project = ProjectRepo::get_by_id_or_slug(&db.reader, &payload.project_id)
        .await?
        .ok_or_else(|| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::NotFound,
                message: format!("project '{}' not found", payload.project_id),
            })
        })?;

    let source_mode = project.db_mode.as_str();
    let target_mode = payload.target_mode.trim();
    if !matches!(
        source_mode,
        "shared_postgres" | "dedicated_postgres" | "external"
    ) {
        return Err(JobRunnerError::Agent(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!(
                "source db_mode '{source_mode}' is not PostgreSQL; use SQLite/Postgres upload instead"
            ),
        }));
    }
    if !matches!(
        target_mode,
        "shared_postgres" | "dedicated_postgres" | "external"
    ) {
        return Err(JobRunnerError::Agent(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!(
                "target_mode '{target_mode}' must be shared_postgres, dedicated_postgres, or external"
            ),
        }));
    }
    if source_mode == target_mode && target_mode != "external" {
        return Err(JobRunnerError::Agent(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("project is already using '{target_mode}'"),
        }));
    }

    let env_key = project
        .db_env_key
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("DATABASE_URL")
        .to_owned();
    let secrets = SecretRepo::decrypt_all_for_project(&db.reader, cipher, &project.id).await?;
    let mut secret_values: Vec<String> = secrets.iter().map(|(_, v)| v.clone()).collect();
    let existing_url = secrets
        .iter()
        .find(|(k, _)| k == &env_key)
        .map(|(_, v)| v.clone());

    if let Some(ext) = payload.external_url.as_ref() {
        secret_values.push(ext.clone());
    }

    let target_ext_url = if target_mode == "external" {
        let raw = payload
            .external_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                JobRunnerError::Agent(RpcError {
                    code: RpcErrorCode::InvalidRequest,
                    message: "external_url is required when migrating to external Postgres"
                        .to_owned(),
                })
            })?;
        if !(raw.starts_with("postgres://") || raw.starts_with("postgresql://")) {
            return Err(JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: "external_url must start with postgres:// or postgresql://".to_owned(),
            }));
        }
        Some(raw.to_owned())
    } else {
        None
    };

    let source_ext_url = if source_mode == "external" {
        let raw = existing_url.as_deref().map(str::trim).ok_or_else(|| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!("project has no {env_key} secret configured for external source"),
            })
        })?;
        if !(raw.starts_with("postgres://") || raw.starts_with("postgresql://")) {
            return Err(JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!(
                    "existing {env_key} is not a postgres:// URL; cannot run pg_dump migration"
                ),
            }));
        }
        Some(raw.to_owned())
    } else {
        None
    };

    let db_ident = derive_managed_pg_ident(&project.slug);
    let source_container = match source_mode {
        "shared_postgres" => SHARED_POSTGRES_HOST.to_owned(),
        "dedicated_postgres" => dedicated_pg_host(&project.slug),
        _ => "external".to_owned(),
    };

    // Step 1: Optional brief stop to avoid in-flight writes during dump/restore.
    let mut stopped_app = false;
    if payload.stop_app {
        let stop_res = agent
            .call(RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: job.id.clone(),
                actor: job.created_by.clone(),
                timeout_secs: Some(60),
                operation: AgentOperation::ProjectLifecycle {
                    project_slug: project.slug.clone(),
                    action: ServiceActionKind::Stop,
                    compose_file: project.compose_file.clone(),
                },
            })
            .await;
        if stop_res.is_ok() {
            stopped_app = true;
        }
    }

    let migration_result: Result<(String, String, Option<String>), RpcError> = async {
        // Step 2: Online dump of source database (also preserved as a rollback backup).
        let backup_filename = if let Some(ext_url) = source_ext_url.as_deref() {
            match agent
                .call(RpcRequestEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: job.id.clone(),
                    actor: job.created_by.clone(),
                    timeout_secs: Some(300),
                    operation: AgentOperation::DumpExternalPostgres {
                        external_url: ext_url.to_owned(),
                        label: project.slug.clone(),
                    },
                })
                .await?
            {
                AgentResponse::PostgresBackupCreated(info) => info.filename,
                other => {
                    return Err(RpcError {
                        code: RpcErrorCode::RuntimeError,
                        message: format!("unexpected response to DumpExternalPostgres: {other:?}"),
                    });
                }
            }
        } else {
            match agent
                .call(RpcRequestEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: job.id.clone(),
                    actor: job.created_by.clone(),
                    timeout_secs: Some(300),
                    operation: AgentOperation::BackupPostgresDatabase {
                        container_name: source_container.clone(),
                        db_name: db_ident.clone(),
                    },
                })
                .await?
            {
                AgentResponse::PostgresBackupCreated(info) => info.filename,
                other => {
                    return Err(RpcError {
                        code: RpcErrorCode::RuntimeError,
                        message: format!(
                            "unexpected response to BackupPostgresDatabase: {other:?}"
                        ),
                    });
                }
            }
        };

        // Step 3 & 4: Provision target (if managed) and restore dump with role ownership.
        let (new_url, target_container_label) = match target_mode {
            "shared_postgres" | "dedicated_postgres" => {
                let pg_mode = if target_mode == "dedicated_postgres" {
                    PostgresMode::Dedicated
                } else {
                    PostgresMode::Shared
                };
                let new_pw = generate_pg_password();
                secret_values.push(new_pw.clone());

                let (host, port, database, username) = match agent
                    .call(RpcRequestEnvelope {
                        version: PROTOCOL_VERSION,
                        request_id: job.id.clone(),
                        actor: job.created_by.clone(),
                        timeout_secs: Some(180),
                        operation: AgentOperation::ProvisionPostgres {
                            project_slug: project.slug.clone(),
                            db_name: db_ident.clone(),
                            db_user: db_ident.clone(),
                            db_password: new_pw.clone(),
                            mode: pg_mode,
                        },
                    })
                    .await?
                {
                    AgentResponse::PostgresProvisioned {
                        host,
                        port,
                        database,
                        username,
                        ..
                    } => (host, port, database, username),
                    other => {
                        return Err(RpcError {
                            code: RpcErrorCode::RuntimeError,
                            message: format!("unexpected response to ProvisionPostgres: {other:?}"),
                        });
                    }
                };

                let _ = agent
                    .call(RpcRequestEnvelope {
                        version: PROTOCOL_VERSION,
                        request_id: job.id.clone(),
                        actor: job.created_by.clone(),
                        timeout_secs: Some(300),
                        operation: AgentOperation::RestorePostgresDatabase {
                            container_name: host.clone(),
                            db_name: database.clone(),
                            backup_filename: backup_filename.clone(),
                            target_role: Some(username.clone()),
                        },
                    })
                    .await?;

                let final_url = format!("postgres://{username}:{new_pw}@{host}:{port}/{database}");
                secret_values.push(final_url.clone());
                (final_url, Some(host))
            }
            "external" => {
                let ext_url = target_ext_url.as_deref().unwrap_or("");
                let _ = agent
                    .call(RpcRequestEnvelope {
                        version: PROTOCOL_VERSION,
                        request_id: job.id.clone(),
                        actor: job.created_by.clone(),
                        timeout_secs: Some(300),
                        operation: AgentOperation::RestoreExternalPostgres {
                            external_url: ext_url.to_owned(),
                            backup_filename: backup_filename.clone(),
                        },
                    })
                    .await?;
                (ext_url.to_owned(), Some("external".to_owned()))
            }
            _ => unreachable!(),
        };

        Ok((backup_filename, new_url, target_container_label))
    }
    .await;

    let (backup_filename, new_url, target_container) = match migration_result {
        Ok(res) => res,
        Err(err) => {
            // Restart app if we stopped it so failed migration doesn't leave app down.
            if stopped_app {
                let _ = agent
                    .call(RpcRequestEnvelope {
                        version: PROTOCOL_VERSION,
                        request_id: job.id.clone(),
                        actor: job.created_by.clone(),
                        timeout_secs: Some(60),
                        operation: AgentOperation::ProjectLifecycle {
                            project_slug: project.slug.clone(),
                            action: ServiceActionKind::Start,
                            compose_file: project.compose_file.clone(),
                        },
                    })
                    .await;
            }
            return Err(JobRunnerError::Agent(RpcError {
                code: err.code,
                message: redact_log_line(&err.message, &secret_values),
            }));
        }
    };

    // Step 5: Persist new db_mode + encrypted connection string.
    let needs_shared_net = matches!(target_mode, "shared_postgres" | "dedicated_postgres");
    ProjectRepo::update(
        &db.writer,
        &project.id,
        UpdateProject {
            db_mode: Some(target_mode.to_owned()),
            shared_network: if needs_shared_net { Some(true) } else { None },
            ..Default::default()
        },
    )
    .await?;
    SecretRepo::upsert(&db.writer, cipher, &project.id, &env_key, &new_url).await?;

    // Step 6: Enqueue project redeploy so staged `.env` picks up the new DATABASE_URL.
    let mut redeploy_job_id: Option<String> = None;
    let has_deploy_source = project
        .repository_url
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || !project.working_dir.trim().is_empty();
    if payload.redeploy_after && has_deploy_source {
        let prev_release_id = DeploymentRepo::latest_succeeded(&db.reader, &project.id)
            .await?
            .map(|d| d.release_id);
        let release_id = format!("rel-{}", &new_id()[..8]);
        let dep = DeploymentRepo::create(
            &db.writer,
            NewDeployment {
                project_id: project.id.clone(),
                release_id: release_id.clone(),
                previous_release_id: prev_release_id.clone(),
                commit_sha: None,
                created_by: format!("db-migrate:{}", job.created_by),
            },
        )
        .await?;
        let deploy_payload = json!({
            "deployment_id": dep.id,
            "project_id": project.id,
            "release_id": release_id,
            "previous_release_id": prev_release_id,
            "run_on_host_build": false,
            "compose_file": project.compose_file,
            "systemd_unit": null,
            "healthcheck_kind": null,
            "healthcheck_target": null,
            "fallback_tcp_healthcheck": true,
            "rollback_on_failure": true,
        });
        if let Ok(enqueued) = jobs
            .enqueue_and_wake(NewJob {
                kind: "project.deploy".to_owned(),
                target_type: Some("project".to_owned()),
                target_id: Some(project.id.clone()),
                payload_json: deploy_payload,
                created_by: job.created_by.clone(),
                idempotency_key: None,
                max_attempts: 1,
            })
            .await
        {
            redeploy_job_id = Some(enqueued.id);
        }
    } else if stopped_app {
        let _ = agent
            .call(RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: job.id.clone(),
                actor: job.created_by.clone(),
                timeout_secs: Some(60),
                operation: AgentOperation::ProjectLifecycle {
                    project_slug: project.slug.clone(),
                    action: ServiceActionKind::Start,
                    compose_file: project.compose_file.clone(),
                },
            })
            .await;
    }

    let result = json!({
        "project_slug": project.slug,
        "source_mode": source_mode,
        "target_mode": target_mode,
        "source_container": source_container,
        "target_container": target_container,
        "db_name": db_ident,
        "env_key": env_key,
        "source_backup_filename": backup_filename,
        "redeploy_job_id": redeploy_job_id,
        "note": format!(
            "Migrated {} -> {}. Source database was preserved; drop it manually once verified.",
            source_mode, target_mode
        ),
    });

    if let Ok(audit) = AuditRepo::record(
        &db.writer,
        NewAuditEntry {
            actor: job.created_by.clone(),
            actor_type: "system".to_owned(),
            action: "project.database.migrated".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id: job.id.clone(),
            details_json: result.clone(),
        },
    )
    .await
        && let Ok(val) = serde_json::to_value(&audit)
    {
        events.publish(EVENT_AUDIT_CREATED, val);
    }

    Ok(result)
}

pub fn managed_postgres_port() -> u16 {
    SHARED_POSTGRES_PORT
}
