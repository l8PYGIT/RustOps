use chrono::Utc;
use rustops_protocol::{
    AgentOperation, AgentResponse, PROTOCOL_VERSION, RpcError, RpcErrorCode, RpcRequestEnvelope,
    SHARED_POSTGRES_HOST,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent_client::AgentClient;
use crate::crypto::SecretsCipher;
use crate::db::{
    AuditRepo, CronRepo, DbPools, JobRecord, NewAuditEntry, ProjectRepo, SecretRepo, new_id,
};
use crate::events::{EVENT_AUDIT_CREATED, EventBus};
use crate::jobs::JobRunnerError;
use crate::jobs::deploy::{derive_managed_pg_ident, derive_sqlite_volume_name};
use crate::redact::redact_log_line;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronExecuteJobPayload {
    pub cron_job_id: String,
    pub cron_run_id: String,
    #[serde(default = "default_trigger_kind")]
    pub trigger_kind: String,
}

fn default_trigger_kind() -> String {
    "scheduled".to_owned()
}

pub async fn execute_cron_job(
    db: &DbPools,
    agent: &dyn AgentClient,
    events: &EventBus,
    cipher: &SecretsCipher,
    job: &JobRecord,
    cancel: &CancellationToken,
) -> Result<serde_json::Value, JobRunnerError> {
    let payload: CronExecuteJobPayload =
        serde_json::from_value(job.payload_json.clone()).map_err(|err| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: format!("invalid cron.execute payload: {err}"),
            })
        })?;

    if cancel.is_cancelled() {
        return Err(JobRunnerError::Cancelled);
    }

    let cron_job = CronRepo::get_by_id(&db.reader, &payload.cron_job_id)
        .await?
        .ok_or_else(|| {
            JobRunnerError::Agent(RpcError {
                code: RpcErrorCode::NotFound,
                message: format!("cron job '{}' not found", payload.cron_job_id),
            })
        })?;

    let _ = CronRepo::update_run(
        &db.writer,
        &payload.cron_run_id,
        "running",
        None,
        None,
        false,
    )
    .await;

    let exec_res: Result<(String, serde_json::Value), RpcError> = match cron_job
        .action_kind
        .as_str()
    {
        "project_command" => {
            execute_project_command_action(db, agent, cipher, &cron_job, &job.id, &job.created_by)
                .await
        }
        "postgres_backup" => {
            execute_postgres_backup_action(db, agent, &cron_job, &job.id, &job.created_by).await
        }
        "sqlite_backup" => {
            execute_sqlite_backup_action(db, agent, &cron_job, &job.id, &job.created_by).await
        }
        other => Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("unsupported cron action_kind '{other}'"),
        }),
    };

    let finished_at = Utc::now();
    match exec_res {
        Ok((snippet, details)) => {
            let trimmed_snippet: String = snippet.chars().take(4000).collect();
            let _ = CronRepo::update_run(
                &db.writer,
                &payload.cron_run_id,
                "succeeded",
                Some(&trimmed_snippet),
                None,
                true,
            )
            .await;
            let _ = CronRepo::record_run_status(
                &db.writer,
                &cron_job.id,
                "succeeded",
                Some(&job.id),
                None,
                finished_at,
            )
            .await;

            if let Ok(audit) = AuditRepo::record(
                &db.writer,
                NewAuditEntry {
                    actor: job.created_by.clone(),
                    actor_type: "system".to_owned(),
                    action: "cron.executed".to_owned(),
                    target_type: Some("cron_job".to_owned()),
                    target_id: Some(cron_job.id.clone()),
                    result: "ok".to_owned(),
                    request_id: new_id(),
                    details_json: json!({
                        "name": cron_job.name,
                        "action_kind": cron_job.action_kind,
                        "trigger_kind": payload.trigger_kind,
                        "details": details,
                    }),
                },
            )
            .await
                && let Ok(val) = serde_json::to_value(&audit)
            {
                events.publish(EVENT_AUDIT_CREATED, val);
            }

            Ok(json!({
                "cron_job_id": cron_job.id,
                "cron_run_id": payload.cron_run_id,
                "action_kind": cron_job.action_kind,
                "output": trimmed_snippet,
                "details": details,
            }))
        }
        Err(err) => {
            let msg = err.message.clone();
            let _ = CronRepo::update_run(
                &db.writer,
                &payload.cron_run_id,
                "failed",
                None,
                Some(&msg),
                true,
            )
            .await;
            let _ = CronRepo::record_run_status(
                &db.writer,
                &cron_job.id,
                "failed",
                Some(&job.id),
                Some(&msg),
                finished_at,
            )
            .await;

            if let Ok(audit) = AuditRepo::record(
                &db.writer,
                NewAuditEntry {
                    actor: job.created_by.clone(),
                    actor_type: "system".to_owned(),
                    action: "cron.executed".to_owned(),
                    target_type: Some("cron_job".to_owned()),
                    target_id: Some(cron_job.id.clone()),
                    result: "error".to_owned(),
                    request_id: new_id(),
                    details_json: json!({
                        "name": cron_job.name,
                        "action_kind": cron_job.action_kind,
                        "trigger_kind": payload.trigger_kind,
                        "error": msg,
                    }),
                },
            )
            .await
                && let Ok(val) = serde_json::to_value(&audit)
            {
                events.publish(EVENT_AUDIT_CREATED, val);
            }

            Err(JobRunnerError::Agent(err))
        }
    }
}

async fn execute_project_command_action(
    db: &DbPools,
    agent: &dyn AgentClient,
    cipher: &SecretsCipher,
    cron_job: &crate::db::CronJobRecord,
    request_id: &str,
    actor: &str,
) -> Result<(String, serde_json::Value), RpcError> {
    let project_ref = cron_job
        .project_id
        .as_deref()
        .or_else(|| {
            cron_job
                .payload_json
                .get("project_slug")
                .and_then(|v| v.as_str())
        })
        .ok_or_else(|| RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "project_command cron job requires a target project".to_owned(),
        })?;
    let project = ProjectRepo::get_by_id_or_slug(&db.reader, project_ref)
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("db error loading project: {err}"),
        })?
        .ok_or_else(|| RpcError {
            code: RpcErrorCode::NotFound,
            message: format!("project '{project_ref}' not found"),
        })?;

    let command = cron_job
        .payload_json
        .get("command")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "project_command cron job requires a non-empty command".to_owned(),
        })?;
    let service = cron_job
        .payload_json
        .get("service")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let timeout_secs = cron_job
        .payload_json
        .get("timeout_secs")
        .and_then(|v| v.as_u64())
        .map(|v| (v as u32).clamp(5, 300));

    let secret_values: Vec<String> =
        SecretRepo::decrypt_all_for_project(&db.reader, cipher, &project.id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|(_, v)| v)
            .collect();

    let resp = agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.to_owned(),
            actor: actor.to_owned(),
            timeout_secs: Some(timeout_secs.unwrap_or(120).saturating_add(30)),
            operation: AgentOperation::RunProjectCommand {
                project_slug: project.slug.clone(),
                service,
                command: command.to_owned(),
                timeout_secs,
            },
        })
        .await?;

    let AgentResponse::ProjectCommandResult {
        exit_code,
        stdout,
        stderr,
        service,
    } = resp
    else {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: "unexpected agent response to RunProjectCommand".to_owned(),
        });
    };

    let safe_out = redact_log_line(stdout.trim(), &secret_values);
    let safe_err = redact_log_line(stderr.trim(), &secret_values);
    let combined = match (safe_out.is_empty(), safe_err.is_empty()) {
        (false, false) => format!("{safe_out}\n[stderr]\n{safe_err}"),
        (false, true) => safe_out,
        (true, false) => safe_err,
        (true, true) => format!(
            "Command completed in {}/{service} (exit {exit_code})",
            project.slug
        ),
    };

    if exit_code != 0 {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "command exited with code {exit_code} in {}/{service}: {}",
                project.slug,
                combined.chars().take(500).collect::<String>()
            ),
        });
    }

    Ok((
        combined,
        json!({
            "project_slug": project.slug,
            "service": service,
            "exit_code": exit_code,
        }),
    ))
}

async fn execute_postgres_backup_action(
    db: &DbPools,
    agent: &dyn AgentClient,
    cron_job: &crate::db::CronJobRecord,
    request_id: &str,
    actor: &str,
) -> Result<(String, serde_json::Value), RpcError> {
    let (container_name, db_name) = if let Some(pid) = cron_job.project_id.as_deref() {
        let project = ProjectRepo::get_by_id_or_slug(&db.reader, pid)
            .await
            .map_err(|err| RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("db error loading project: {err}"),
            })?
            .ok_or_else(|| RpcError {
                code: RpcErrorCode::NotFound,
                message: format!("project '{pid}' not found"),
            })?;
        let container = cron_job
            .payload_json
            .get("container_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| match project.db_mode.as_str() {
                "dedicated_postgres" => {
                    format!("rustops-pg-{}", project.slug.replace('_', "-"))
                }
                _ => SHARED_POSTGRES_HOST.to_owned(),
            });
        let dbname = cron_job
            .payload_json
            .get("db_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| derive_managed_pg_ident(&project.slug));
        (container, dbname)
    } else {
        let container = cron_job
            .payload_json
            .get("container_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: "postgres_backup requires project_id or container_name + db_name"
                    .to_owned(),
            })?
            .to_owned();
        let dbname = cron_job
            .payload_json
            .get("db_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: "postgres_backup requires db_name".to_owned(),
            })?
            .to_owned();
        (container, dbname)
    };

    let resp = agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.to_owned(),
            actor: actor.to_owned(),
            timeout_secs: Some(240),
            operation: AgentOperation::BackupPostgresDatabase {
                container_name: container_name.clone(),
                db_name: db_name.clone(),
            },
        })
        .await?;

    let AgentResponse::PostgresBackupCreated(backup) = resp else {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: "unexpected agent response to BackupPostgresDatabase".to_owned(),
        });
    };

    let retention = cron_job
        .payload_json
        .get("retention_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let mut pruned: Vec<String> = Vec::new();
    if retention > 0
        && let Ok(AgentResponse::InfraSnapshot(snap)) = agent
            .call(RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: request_id.to_owned(),
                actor: actor.to_owned(),
                timeout_secs: Some(30),
                operation: AgentOperation::InfraSnapshot,
            })
            .await
    {
        let mut matching: Vec<_> = snap
            .backups
            .into_iter()
            .filter(|b| b.container_name == container_name && b.db_name == db_name)
            .collect();
        matching.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then(b.filename.cmp(&a.filename))
        });
        for old in matching.into_iter().skip(retention) {
            if agent
                .call(RpcRequestEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: request_id.to_owned(),
                    actor: actor.to_owned(),
                    timeout_secs: Some(30),
                    operation: AgentOperation::DeletePostgresBackup {
                        filename: old.filename.clone(),
                    },
                })
                .await
                .is_ok()
            {
                pruned.push(old.filename);
            }
        }
    }

    let summary = format!(
        "Created PostgreSQL backup {} ({} bytes){}",
        backup.filename,
        backup.size_bytes,
        if pruned.is_empty() {
            String::new()
        } else {
            format!("; pruned {} old backup(s)", pruned.len())
        }
    );
    Ok((
        summary,
        json!({
            "container_name": container_name,
            "db_name": db_name,
            "filename": backup.filename,
            "size_bytes": backup.size_bytes,
            "pruned": pruned,
        }),
    ))
}

async fn execute_sqlite_backup_action(
    db: &DbPools,
    agent: &dyn AgentClient,
    cron_job: &crate::db::CronJobRecord,
    request_id: &str,
    actor: &str,
) -> Result<(String, serde_json::Value), RpcError> {
    let project_ref = cron_job
        .project_id
        .as_deref()
        .or_else(|| {
            cron_job
                .payload_json
                .get("project_slug")
                .and_then(|v| v.as_str())
        })
        .ok_or_else(|| RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "sqlite_backup cron job requires a target project".to_owned(),
        })?;
    let project = ProjectRepo::get_by_id_or_slug(&db.reader, project_ref)
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("db error loading project: {err}"),
        })?
        .ok_or_else(|| RpcError {
            code: RpcErrorCode::NotFound,
            message: format!("project '{project_ref}' not found"),
        })?;

    let db_path = cron_job
        .payload_json
        .get("db_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/data/app.db")
        .to_owned();
    let volume_name = derive_sqlite_volume_name(&project.slug);

    let resp = agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.to_owned(),
            actor: actor.to_owned(),
            timeout_secs: Some(180),
            operation: AgentOperation::BackupSqliteVolume {
                project_slug: project.slug.clone(),
                volume_name: volume_name.clone(),
                db_path: db_path.clone(),
            },
        })
        .await?;

    let AgentResponse::SqliteBackupCreated(backup) = resp else {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: "unexpected agent response to BackupSqliteVolume".to_owned(),
        });
    };

    let retention = cron_job
        .payload_json
        .get("retention_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let mut pruned: Vec<String> = Vec::new();
    if retention > 0
        && let Ok(AgentResponse::InfraSnapshot(snap)) = agent
            .call(RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: request_id.to_owned(),
                actor: actor.to_owned(),
                timeout_secs: Some(30),
                operation: AgentOperation::InfraSnapshot,
            })
            .await
    {
        let mut matching: Vec<_> = snap
            .sqlite_backups
            .into_iter()
            .filter(|b| b.project_slug == project.slug)
            .collect();
        matching.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then(b.filename.cmp(&a.filename))
        });
        for old in matching.into_iter().skip(retention) {
            if agent
                .call(RpcRequestEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: request_id.to_owned(),
                    actor: actor.to_owned(),
                    timeout_secs: Some(30),
                    operation: AgentOperation::DeleteSqliteBackup {
                        filename: old.filename.clone(),
                    },
                })
                .await
                .is_ok()
            {
                pruned.push(old.filename);
            }
        }
    }

    let summary = format!(
        "Created SQLite backup {} ({} bytes){}",
        backup.filename,
        backup.size_bytes,
        if pruned.is_empty() {
            String::new()
        } else {
            format!("; pruned {} old backup(s)", pruned.len())
        }
    );
    Ok((
        summary,
        json!({
            "project_slug": project.slug,
            "volume_name": volume_name,
            "db_path": db_path,
            "filename": backup.filename,
            "size_bytes": backup.size_bytes,
            "pruned": pruned,
        }),
    ))
}
