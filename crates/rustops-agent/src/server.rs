use std::ffi::CString;
use std::fs;
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use rustops_protocol::{
    AgentOperation, AgentResponse, FramingError, PROTOCOL_VERSION, RpcError, RpcErrorCode,
    RpcRequestEnvelope, RpcResponseEnvelope, read_frame, write_frame,
};
use tokio::net::{UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

use crate::deploy;
use crate::deploy_digests;
use crate::discovery;
use crate::host::collect_host_info;
use crate::nginx;
use crate::ops::OperationRegistry;
use crate::optimize;
use crate::policy_engine::PolicyEngine;
use crate::redis_storage;
use crate::runtime;
use crate::runtime_services;
use crate::supervisor;
use crate::update;

pub struct AgentServer {
    listener: UnixListener,
    socket_path: PathBuf,
    policy: Arc<RwLock<PolicyEngine>>,
    ops: Arc<OperationRegistry>,
    allowed_uids: Vec<u32>,
    started_at: Instant,
}

impl AgentServer {
    pub fn bind(
        socket_path: &Path,
        policy: Arc<RwLock<PolicyEngine>>,
        allowed_uids: Vec<u32>,
    ) -> io::Result<Self> {
        if let Some(parent) = socket_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        if fs::symlink_metadata(socket_path).is_ok() {
            fs::remove_file(socket_path)?;
        }

        let listener = UnixListener::bind(socket_path)?;
        fs::set_permissions(socket_path, fs::Permissions::from_mode(0o660))?;

        if unsafe { libc::geteuid() } == 0 {
            let peer_user = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.config().rpc.allowed_peer_user.clone()
            };
            if let Ok((_uid, gid)) = resolve_user_ids(&peer_user) {
                chown_socket(socket_path, 0, gid)?;
            }
        }

        Ok(Self {
            listener,
            socket_path: socket_path.to_path_buf(),
            policy,
            ops: Arc::new(OperationRegistry::new()),
            allowed_uids,
            started_at: Instant::now(),
        })
    }

    pub fn ops(&self) -> Arc<OperationRegistry> {
        Arc::clone(&self.ops)
    }

    pub async fn serve(self, shutdown: CancellationToken) -> io::Result<()> {
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => {
                    tracing::info!("agent server shutting down");
                    break;
                }
                accept_res = self.listener.accept() => {
                    match accept_res {
                        Ok((stream, _addr)) => {
                            let cred = match stream.peer_cred() {
                                Ok(c) => c,
                                Err(err) => {
                                    tracing::warn!(error = %err, "failed to read SO_PEERCRED; dropping connection");
                                    continue;
                                }
                            };
                            let uid = cred.uid();
                            if !self.allowed_uids.contains(&uid) {
                                tracing::warn!(
                                    uid,
                                    pid = ?cred.pid(),
                                    "rejected unauthorized peer on agent socket"
                                );
                                drop(stream);
                                continue;
                            }

                            let policy = Arc::clone(&self.policy);
                            let ops = Arc::clone(&self.ops);
                            let started_at = self.started_at;
                            let conn_shutdown = shutdown.clone();
                            tokio::spawn(async move {
                                handle_connection(stream, policy, ops, started_at, conn_shutdown).await;
                            });
                        }
                        Err(err) => {
                            tracing::error!(error = %err, "error accepting unix socket connection");
                        }
                    }
                }
            }
        }

        let _ = fs::remove_file(&self.socket_path);
        Ok(())
    }
}

async fn handle_connection(
    mut stream: UnixStream,
    policy: Arc<RwLock<PolicyEngine>>,
    ops: Arc<OperationRegistry>,
    started_at: Instant,
    shutdown: CancellationToken,
) {
    loop {
        let max_frame_bytes = {
            let guard = policy.read().expect("policy lock poisoned");
            guard.config().rpc.max_frame_bytes
        };

        let frame_res = tokio::select! {
            _ = shutdown.cancelled() => break,
            res = read_frame::<_, RpcRequestEnvelope>(&mut stream, max_frame_bytes) => res,
        };

        let req = match frame_res {
            Ok(req) => req,
            Err(FramingError::Eof) => break,
            Err(FramingError::EmptyFrame) => {
                let err_env = RpcResponseEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: String::new(),
                    result: Err(RpcError {
                        code: RpcErrorCode::InvalidRequest,
                        message: "empty frame (length 0)".to_owned(),
                    }),
                };
                let _ = write_frame(&mut stream, &err_env, max_frame_bytes).await;
                break;
            }
            Err(FramingError::TooLarge { len, max_bytes }) => {
                let err_env = RpcResponseEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: String::new(),
                    result: Err(RpcError {
                        code: RpcErrorCode::FrameTooLarge,
                        message: format!("frame length {len} exceeds maximum {max_bytes} bytes"),
                    }),
                };
                let _ = write_frame(&mut stream, &err_env, max_frame_bytes).await;
                break;
            }
            Err(FramingError::Json(err)) => {
                let err_env = RpcResponseEnvelope {
                    version: PROTOCOL_VERSION,
                    request_id: String::new(),
                    result: Err(RpcError {
                        code: RpcErrorCode::InvalidRequest,
                        message: format!("invalid JSON request: {err}"),
                    }),
                };
                let _ = write_frame(&mut stream, &err_env, max_frame_bytes).await;
                break;
            }
            Err(FramingError::UnexpectedEof | FramingError::Io(_)) => break,
        };

        let response = process_request(req, &policy, &ops, started_at).await;
        if write_frame(&mut stream, &response, max_frame_bytes)
            .await
            .is_err()
        {
            break;
        }
    }
}

async fn process_request(
    req: RpcRequestEnvelope,
    policy: &Arc<RwLock<PolicyEngine>>,
    ops: &Arc<OperationRegistry>,
    started_at: Instant,
) -> RpcResponseEnvelope {
    if req.version != PROTOCOL_VERSION {
        return RpcResponseEnvelope {
            version: PROTOCOL_VERSION,
            request_id: req.request_id,
            result: Err(RpcError {
                code: RpcErrorCode::UnsupportedVersion,
                message: format!(
                    "unsupported protocol version {}, expected {PROTOCOL_VERSION}",
                    req.version
                ),
            }),
        };
    }

    let (policy_default_timeout, policy_build_timeout) = {
        let guard = policy.read().expect("policy lock poisoned");
        (
            guard.config().rpc.default_timeout_secs,
            guard.config().build.timeout_secs,
        )
    };
    let max_timeout = match &req.operation {
        AgentOperation::StageRelease { .. }
        | AgentOperation::ProjectLifecycle { .. }
        | AgentOperation::ProvisionPostgres { .. }
        | AgentOperation::EnsureSharedPostgres
        | AgentOperation::BackupPostgresDatabase { .. }
        | AgentOperation::RestorePostgresDatabase { .. }
        | AgentOperation::ImportPostgresBackup { .. }
        | AgentOperation::DumpExternalPostgres { .. }
        | AgentOperation::RestoreExternalPostgres { .. }
        | AgentOperation::DropPostgresDatabase { .. }
        | AgentOperation::BackupSqliteVolume { .. }
        | AgentOperation::RestoreSqliteBackup { .. }
        | AgentOperation::ImportSqliteDatabase { .. }
        | AgentOperation::RunProjectCommand { .. }
        | AgentOperation::ActivateRelease { .. }
        | AgentOperation::SelfUpdate { .. }
        | AgentOperation::IssueCertbotCert { .. }
        | AgentOperation::MigrateLegacyNginxFile { .. }
        | AgentOperation::OptimizeSystem(_)
        | AgentOperation::SupervisorAction { .. } => {
            policy_build_timeout.max(policy_default_timeout)
        }
        _ => policy_default_timeout,
    };
    let timeout_secs = req
        .timeout_secs
        .unwrap_or(policy_default_timeout)
        .min(max_timeout)
        .max(1);

    let result = match tokio::time::timeout(
        Duration::from_secs(u64::from(timeout_secs)),
        dispatch_operation(&req.request_id, req.operation, policy, ops, started_at),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => Err(RpcError {
            code: RpcErrorCode::Timeout,
            message: format!("operation timed out after {timeout_secs}s"),
        }),
    };

    RpcResponseEnvelope {
        version: PROTOCOL_VERSION,
        request_id: req.request_id,
        result,
    }
}

struct ActiveOpGuard {
    ops: Arc<OperationRegistry>,
    op_id: String,
}

impl Drop for ActiveOpGuard {
    fn drop(&mut self) {
        self.ops.remove(&self.op_id);
    }
}

fn track_cancellable_op(
    ops: &Arc<OperationRegistry>,
    request_id: &str,
    label: &str,
) -> (Option<ActiveOpGuard>, Option<CancellationToken>) {
    let id = request_id.trim();
    if id.is_empty() {
        return (None, None);
    }
    let tok = ops.register_running(id, Some(label.to_owned()));
    (
        Some(ActiveOpGuard {
            ops: Arc::clone(ops),
            op_id: id.to_owned(),
        }),
        Some(tok),
    )
}

async fn dispatch_operation(
    request_id: &str,
    op: AgentOperation,
    policy: &Arc<RwLock<PolicyEngine>>,
    ops: &Arc<OperationRegistry>,
    started_at: Instant,
) -> Result<AgentResponse, RpcError> {
    match op {
        AgentOperation::Ping => Ok(AgentResponse::Pong {
            agent_version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol_version: PROTOCOL_VERSION,
            uptime_secs: started_at.elapsed().as_secs(),
        }),
        AgentOperation::HostInfo => {
            let snapshot = tokio::task::spawn_blocking(collect_host_info)
                .await
                .map_err(|err| RpcError {
                    code: RpcErrorCode::RuntimeError,
                    message: format!("host info collector task failed: {err}"),
                })?;
            Ok(AgentResponse::HostInfo(snapshot))
        }
        AgentOperation::PolicySummary => {
            let guard = policy.read().expect("policy lock poisoned");
            Ok(AgentResponse::PolicySummary(guard.summary()))
        }
        AgentOperation::CheckTargetPolicy { runtime, target } => {
            let guard = policy.read().expect("policy lock poisoned");
            match guard.evaluate_target(runtime, &target) {
                Ok(()) => Ok(AgentResponse::PolicyDecision {
                    allowed: true,
                    reason: "allowed by policy".to_owned(),
                }),
                Err(err) if err.code == RpcErrorCode::PolicyDenied => {
                    Ok(AgentResponse::PolicyDecision {
                        allowed: false,
                        reason: err.message,
                    })
                }
                Err(err) => Err(err),
            }
        }
        AgentOperation::OperationStatus { op_id } => {
            ops.get_status(&op_id).map(AgentResponse::OperationStatus)
        }
        AgentOperation::CancelOperation { op_id } => Ok(ops.cancel(&op_id)),
        AgentOperation::DiscoverAll => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let snapshot = discovery::discover_all(&engine).await?;
            Ok(AgentResponse::DiscoverySnapshot(snapshot))
        }
        AgentOperation::InspectProjectDir { path } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let summary = tokio::task::spawn_blocking(move || {
                discovery::inspect_project_dir(&engine, Path::new(&path))
            })
            .await
            .map_err(|err| RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("inspect project dir task failed: {err}"),
            })??;
            Ok(AgentResponse::ProjectDirSummary(summary))
        }
        AgentOperation::ServiceStatus {
            runtime: rt,
            target,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let status = runtime::query_service_status(&engine, rt, &target).await?;
            Ok(AgentResponse::ServiceStatus(status))
        }
        AgentOperation::ServiceAction {
            runtime: rt,
            target,
            action,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (status, message) =
                runtime::execute_service_action(&engine, rt, &target, action).await?;
            Ok(AgentResponse::ServiceActionResult { status, message })
        }
        AgentOperation::ServiceLogs {
            runtime: rt,
            target,
            limit,
            cursor: _,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let page = runtime::fetch_service_logs(&engine, rt, &target, limit).await?;
            Ok(AgentResponse::ServiceLogs(page))
        }
        AgentOperation::ServiceMetrics {
            runtime: rt,
            target,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let metrics = runtime::fetch_service_metrics(&engine, rt, &target).await?;
            Ok(AgentResponse::ServiceMetrics(metrics))
        }
        AgentOperation::StageRelease {
            project_slug,
            release_id,
            source_dir,
            env_vars,
            run_on_host_build,
            compose_file,
            runtime_mode,
            port,
            shared_network,
            network_alias,
            compose_service,
            components,
            sqlite_volume,
            stack_network,
            stack_alias,
            shared_network_expose_alias,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let sqlite_ref = sqlite_volume
                .as_ref()
                .map(|(v, m)| (v.as_str(), m.as_str()));
            let (_op_guard, cancel_tok) = track_cancellable_op(
                ops,
                request_id,
                &format!("staging release {project_slug}/{release_id}"),
            );
            let staged = deploy::stage_release(
                &engine,
                deploy::StageReleaseRequest {
                    project_slug: &project_slug,
                    release_id: &release_id,
                    source_dir: &source_dir,
                    env_vars: &env_vars,
                    run_on_host_build,
                    compose_file: compose_file.as_deref(),
                    runtime_mode: runtime_mode.as_deref(),
                    port,
                    shared_network,
                    network_alias: network_alias.as_deref(),
                    compose_service: compose_service.as_deref(),
                    components: &components,
                    sqlite_volume: sqlite_ref,
                    stack_network: stack_network.as_deref(),
                    stack_alias: stack_alias.as_deref(),
                    shared_network_expose_alias,
                },
                cancel_tok.as_ref(),
            )
            .await?;
            Ok(AgentResponse::ReleaseStaged {
                release_path: staged.release_path,
                artifact_digest: staged.artifact_digest,
                build_log: staged.build_log,
                detected_runtime: staged.detected_runtime,
            })
        }
        AgentOperation::ProjectLifecycle {
            project_slug,
            action,
            compose_file,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (status, message) = deploy::execute_project_lifecycle(
                &engine,
                &project_slug,
                action,
                compose_file.as_deref(),
            )
            .await?;
            Ok(AgentResponse::ServiceActionResult { status, message })
        }
        AgentOperation::FetchProjectLogs {
            project_slug,
            tail_lines,
            compose_file,
            redact_values,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let logs = deploy::fetch_project_compose_logs(
                &engine,
                &project_slug,
                tail_lines,
                compose_file.as_deref(),
                &redact_values,
            )
            .await?;
            Ok(AgentResponse::ProjectLogs { logs })
        }
        AgentOperation::InspectProjectServices {
            project_slug,
            compose_file,
            expected_services,
            active_release,
            include_stats,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let snap = runtime_services::inspect_project_services(
                &engine,
                &project_slug,
                compose_file.as_deref(),
                expected_services,
                active_release,
                include_stats,
            )
            .await?;
            Ok(AgentResponse::ProjectRuntimeSnapshot(snap))
        }
        AgentOperation::ProjectServiceAction {
            project_slug,
            service_name,
            container_name,
            compose_file,
            action,
            registry_auths,
            stop_timeout_secs,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (status, message, output) = runtime_services::execute_project_service_action(
                &engine,
                &project_slug,
                &service_name,
                container_name.as_deref(),
                compose_file.as_deref(),
                action,
                &registry_auths,
                stop_timeout_secs,
            )
            .await?;
            Ok(AgentResponse::ProjectServiceActionResult {
                service_name,
                action,
                status,
                message,
                output,
            })
        }
        AgentOperation::InspectProjectServiceDetail {
            project_slug,
            service_name,
            container_name,
            redact_values,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let detail = runtime_services::inspect_project_service_detail(
                &engine,
                &project_slug,
                &service_name,
                container_name.as_deref(),
                &redact_values,
            )
            .await?;
            Ok(AgentResponse::SanitizedServiceInspect(detail))
        }
        AgentOperation::QueryProjectLogs {
            project_slug,
            service_name,
            compose_file,
            tail_lines,
            since,
            until,
            previous,
            redact_values,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let page = runtime_services::query_project_logs(
                &engine,
                &project_slug,
                service_name.as_deref(),
                compose_file.as_deref(),
                tail_lines,
                since.as_deref(),
                until.as_deref(),
                previous,
                &redact_values,
            )
            .await?;
            Ok(AgentResponse::ProjectLogsPage(page))
        }
        AgentOperation::RemoveStackNetwork { network_name } => {
            let (removed, message) = crate::infra::remove_stack_network(&network_name).await?;
            Ok(AgentResponse::StackNetworkRemoved {
                network_name,
                removed,
                message,
            })
        }
        AgentOperation::ProvisionPostgres {
            project_slug,
            db_name,
            db_user,
            db_password,
            mode,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let out = crate::infra::provision_postgres(
                &engine,
                crate::infra::ProvisionPostgresRequest {
                    project_slug: &project_slug,
                    db_name: &db_name,
                    db_user: &db_user,
                    db_password: &db_password,
                    mode,
                },
            )
            .await?;
            Ok(AgentResponse::PostgresProvisioned {
                host: out.host,
                port: out.port,
                database: out.database,
                username: out.username,
                created_server: out.created_server,
                created_database: out.created_database,
                detail: out.detail,
            })
        }
        AgentOperation::InfraSnapshot => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let snap = crate::infra::inspect_infra_snapshot(&engine).await?;
            Ok(AgentResponse::InfraSnapshot(snap))
        }
        AgentOperation::EnsureSharedPostgres => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let snap = crate::infra::ensure_shared_postgres_server(&engine).await?;
            Ok(AgentResponse::InfraSnapshot(snap))
        }
        AgentOperation::BackupPostgresDatabase {
            container_name,
            db_name,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let info =
                crate::infra::backup_postgres_database(&engine, &container_name, &db_name).await?;
            Ok(AgentResponse::PostgresBackupCreated(info))
        }
        AgentOperation::RestorePostgresDatabase {
            container_name,
            db_name,
            backup_filename,
            target_role,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let detail = crate::infra::restore_postgres_database(
                &engine,
                &container_name,
                &db_name,
                &backup_filename,
                target_role.as_deref(),
            )
            .await?;
            Ok(AgentResponse::PostgresRestored {
                container_name,
                db_name,
                backup_filename,
                detail,
            })
        }
        AgentOperation::DeletePostgresBackup { filename } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            crate::infra::delete_postgres_backup(&engine, &filename)?;
            Ok(AgentResponse::PostgresBackupDeleted { filename })
        }
        AgentOperation::ImportPostgresBackup {
            staged_path,
            container_name,
            db_name,
            target_role,
            original_filename,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (backup_filename, detail) = crate::infra::import_postgres_backup(
                &engine,
                &staged_path,
                &container_name,
                &db_name,
                target_role.as_deref(),
                original_filename.as_deref(),
            )
            .await?;
            Ok(AgentResponse::PostgresRestored {
                container_name,
                db_name,
                backup_filename,
                detail,
            })
        }
        AgentOperation::DumpExternalPostgres {
            external_url,
            label,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let info = crate::infra::dump_external_postgres(&engine, &external_url, &label).await?;
            Ok(AgentResponse::PostgresBackupCreated(info))
        }
        AgentOperation::RestoreExternalPostgres {
            external_url,
            backup_filename,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let detail =
                crate::infra::restore_external_postgres(&engine, &external_url, &backup_filename)
                    .await?;
            Ok(AgentResponse::PostgresRestored {
                container_name: "external".to_owned(),
                db_name: "external".to_owned(),
                backup_filename,
                detail,
            })
        }
        AgentOperation::DropPostgresDatabase {
            container_name,
            db_name,
            db_role,
            remove_dedicated_container,
            backup_first,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (removed_container, backup_filename, detail) =
                crate::infra::drop_postgres_database(
                    &engine,
                    &container_name,
                    &db_name,
                    db_role.as_deref(),
                    remove_dedicated_container,
                    backup_first,
                )
                .await?;
            Ok(AgentResponse::PostgresDatabaseDropped {
                container_name,
                db_name,
                removed_container,
                backup_filename,
                detail,
            })
        }
        AgentOperation::BackupSqliteVolume {
            project_slug,
            volume_name,
            db_path,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let info =
                crate::infra::backup_sqlite_volume(&engine, &project_slug, &volume_name, &db_path)
                    .await?;
            Ok(AgentResponse::SqliteBackupCreated(info))
        }
        AgentOperation::RestoreSqliteBackup {
            project_slug,
            volume_name,
            db_path,
            backup_filename,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (pre_backup_filename, detail) = crate::infra::restore_sqlite_backup(
                &engine,
                &project_slug,
                &volume_name,
                &db_path,
                &backup_filename,
            )
            .await?;
            Ok(AgentResponse::SqliteRestored {
                project_slug,
                volume_name,
                db_path,
                pre_backup_filename,
                detail,
            })
        }
        AgentOperation::ImportSqliteDatabase {
            project_slug,
            volume_name,
            db_path,
            staged_path,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (pre_backup_filename, detail) = crate::infra::import_sqlite_database(
                &engine,
                &project_slug,
                &volume_name,
                &db_path,
                &staged_path,
            )
            .await?;
            Ok(AgentResponse::SqliteRestored {
                project_slug,
                volume_name,
                db_path,
                pre_backup_filename,
                detail,
            })
        }
        AgentOperation::DeleteSqliteBackup { filename } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            crate::infra::delete_sqlite_backup(&engine, &filename)?;
            Ok(AgentResponse::SqliteBackupDeleted { filename })
        }
        AgentOperation::ProvisionRedis(req) => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let info = redis_storage::provision_redis(&engine, &req).await?;
            Ok(AgentResponse::RedisProvisioned(info))
        }
        AgentOperation::InspectRedisOverview => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let ov = redis_storage::inspect_redis_overview(&engine).await?;
            Ok(AgentResponse::RedisOverview(ov))
        }
        AgentOperation::InspectRedisMetrics {
            container_name,
            unix_socket_path,
            password,
        } => {
            let m = redis_storage::inspect_redis_metrics(
                &container_name,
                unix_socket_path.as_deref(),
                password.as_deref(),
            )
            .await?;
            Ok(AgentResponse::RedisMetrics(m))
        }
        AgentOperation::TestRedisConnection {
            target,
            unix_socket_path,
            password,
        } => {
            let (reachable, latency_ms, detail) = redis_storage::test_redis_connection(
                &target,
                unix_socket_path.as_deref(),
                password.as_deref(),
            )
            .await?;
            Ok(AgentResponse::RedisConnectionTested {
                reachable,
                latency_ms,
                detail,
            })
        }
        AgentOperation::RotateRedisPassword {
            container_name,
            acl_username,
            new_password,
            mode,
        } => {
            let detail = redis_storage::rotate_redis_password(
                &container_name,
                acl_username.as_deref(),
                &new_password,
                mode,
            )
            .await?;
            Ok(AgentResponse::RedisPasswordRotated {
                container_name,
                detail,
            })
        }
        AgentOperation::BackupRedis {
            project_slug,
            container_name,
            volume_name,
            password,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let info = redis_storage::backup_redis(
                &engine,
                &project_slug,
                &container_name,
                &volume_name,
                password.as_deref(),
            )
            .await?;
            Ok(AgentResponse::RedisBackupCreated(info))
        }
        AgentOperation::RestoreRedis {
            project_slug: _,
            container_name,
            volume_name,
            backup_filename,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let detail = redis_storage::restore_redis(
                &engine,
                &container_name,
                &volume_name,
                &backup_filename,
            )
            .await?;
            Ok(AgentResponse::RedisRestored {
                container_name,
                backup_filename,
                detail,
            })
        }
        AgentOperation::DeleteRedisBackup { filename } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            redis_storage::delete_redis_backup(&engine, &filename)?;
            Ok(AgentResponse::RedisBackupDeleted { filename })
        }
        AgentOperation::ListVolumes { project_slugs } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (volumes, backups) = redis_storage::list_volumes(&engine, &project_slugs).await?;
            Ok(AgentResponse::VolumesList { volumes, backups })
        }
        AgentOperation::BackupVolume {
            volume_name,
            project_slug,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let info = redis_storage::backup_volume(&engine, &volume_name, project_slug.as_deref())
                .await?;
            Ok(AgentResponse::VolumeBackupCreated(info))
        }
        AgentOperation::RestoreVolume {
            volume_name,
            backup_filename,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let detail =
                redis_storage::restore_volume(&engine, &volume_name, &backup_filename).await?;
            Ok(AgentResponse::VolumeRestored {
                volume_name,
                backup_filename,
                detail,
            })
        }
        AgentOperation::MigrateVolume {
            source_volume,
            target_volume,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let detail =
                redis_storage::migrate_volume(&engine, &source_volume, &target_volume).await?;
            Ok(AgentResponse::VolumeMigrated {
                source_volume,
                target_volume,
                detail,
            })
        }
        AgentOperation::PreviewVolumeCleanup { project_slugs } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let preview = redis_storage::preview_volume_cleanup(&engine, &project_slugs).await?;
            Ok(AgentResponse::VolumeCleanupPreview(preview))
        }
        AgentOperation::PruneOrphanedVolumes { volume_names } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (removed, skipped_protected, reclaimed_bytes) =
                redis_storage::prune_orphaned_volumes(&engine, &volume_names).await?;
            Ok(AgentResponse::VolumesPruned {
                removed,
                skipped_protected,
                reclaimed_bytes,
            })
        }
        AgentOperation::ResolveImageDigests {
            project_slug,
            images,
            registry_auths,
        } => {
            let digests =
                deploy_digests::resolve_image_digests(&project_slug, &images, &registry_auths)
                    .await?;
            Ok(AgentResponse::ImageDigestsResolved(digests))
        }
        AgentOperation::PinReleaseDigests {
            project_slug,
            release_id,
            digests,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let override_path =
                deploy_digests::pin_release_digests(&engine, &project_slug, &release_id, &digests)?;
            Ok(AgentResponse::ReleaseDigestsPinned { override_path })
        }
        AgentOperation::RunProjectCommand {
            project_slug,
            service,
            command,
            timeout_secs,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let out = crate::infra::run_project_command(
                &engine,
                &project_slug,
                service.as_deref(),
                &command,
                timeout_secs,
            )
            .await?;
            Ok(AgentResponse::ProjectCommandResult {
                exit_code: out.exit_code,
                stdout: out.stdout,
                stderr: out.stderr,
                service: out.service,
            })
        }
        AgentOperation::ActivateRelease {
            project_slug,
            release_id,
            systemd_unit,
            runtime_mode,
            port,
            compose_file,
            registry_auths,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (_op_guard, cancel_tok) = track_cancellable_op(
                ops,
                request_id,
                &format!("activating release {project_slug}/{release_id}"),
            );
            let activated = deploy::activate_release(
                &engine,
                deploy::ActivateReleaseRequest {
                    project_slug: &project_slug,
                    release_id: &release_id,
                    systemd_unit: systemd_unit.as_deref(),
                    runtime_mode: runtime_mode.as_deref(),
                    port,
                    compose_file: compose_file.as_deref(),
                    registry_auths: &registry_auths,
                },
                cancel_tok.as_ref(),
            )
            .await?;
            Ok(AgentResponse::ReleaseActivated {
                active_symlink: activated.active_symlink,
                release_path: activated.release_path,
                runtime_log: activated.runtime_log,
                service_target: activated.service_target,
            })
        }
        AgentOperation::RunHealthcheck {
            kind,
            target,
            timeout_secs,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (healthy, detail) =
                deploy::run_healthcheck(&engine, kind, &target, timeout_secs).await?;
            Ok(AgentResponse::HealthcheckResult { healthy, detail })
        }
        AgentOperation::ApplyNginxSite {
            domain,
            upstream,
            ssl_enabled,
            spec,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (config_path, reloaded) =
                nginx::apply_nginx_site(&engine, &domain, &upstream, ssl_enabled, spec).await?;
            Ok(AgentResponse::NginxApplied {
                config_path,
                reloaded,
            })
        }
        AgentOperation::DeleteNginxSite {
            domain,
            config_path,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (removed_path, reloaded) =
                nginx::delete_nginx_site(&engine, &domain, config_path.as_deref()).await?;
            Ok(AgentResponse::NginxDeleted {
                domain,
                removed_path,
                reloaded,
            })
        }
        AgentOperation::IssueCertbotCert { domain, email } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (cert_path, key_path, detail) =
                nginx::issue_certbot_cert(&engine, &domain, email.as_deref()).await?;
            Ok(AgentResponse::CertbotIssued {
                domain,
                cert_path,
                key_path,
                detail,
            })
        }
        AgentOperation::ScanLegacyNginx => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (nginx_available, conf_d_dir, files, certbot_certs) =
                nginx::scan_legacy_nginx(&engine).await;
            Ok(AgentResponse::LegacyNginxScan {
                nginx_available,
                conf_d_dir,
                files,
                certbot_certs,
            })
        }
        AgentOperation::MigrateLegacyNginxFile {
            source_path,
            sites,
            disable_source,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (backup_path, source_disabled, applied_configs, reloaded) =
                nginx::migrate_legacy_nginx_file(&engine, &source_path, &sites, disable_source)
                    .await?;
            Ok(AgentResponse::LegacyNginxMigrated {
                source_path,
                backup_path,
                source_disabled,
                applied_configs,
                reloaded,
            })
        }
        AgentOperation::CheckSslRenewal => {
            let (certbot_available, detail) = nginx::check_ssl_renewal().await;
            Ok(AgentResponse::SslRenewalStatus {
                certbot_available,
                detail,
            })
        }
        AgentOperation::OptimizeSystem(req) => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let report = optimize::optimize_system(&engine, &req).await?;
            Ok(AgentResponse::SystemOptimized(report))
        }
        AgentOperation::SelfUpdate { target_tag } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (tag, restarted, message) =
                update::perform_self_update(&engine, &target_tag).await?;
            Ok(AgentResponse::SelfUpdateApplied {
                target_tag: tag,
                restarted,
                message,
            })
        }
        AgentOperation::SupervisorSnapshot { socket_path } => {
            let snap = supervisor::fetch_snapshot(socket_path.as_deref()).await;
            Ok(AgentResponse::SupervisorSnapshot(snap))
        }
        AgentOperation::SupervisorAction {
            socket_path,
            action,
            target,
            signal,
        } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let res = supervisor::execute_action(
                &engine,
                socket_path.as_deref(),
                action,
                target.as_deref(),
                signal.as_deref(),
            )
            .await?;
            Ok(AgentResponse::SupervisorActionResult(res))
        }
        AgentOperation::SupervisorTailLog {
            socket_path,
            target,
            stream,
            offset,
            length,
        } => {
            let chunk =
                supervisor::tail_log(socket_path.as_deref(), &target, stream, offset, length)
                    .await?;
            Ok(AgentResponse::SupervisorLogChunk(chunk))
        }
        AgentOperation::SupervisorListConfigs => {
            let (conf_dir, available, files) =
                tokio::task::spawn_blocking(supervisor::list_configs)
                    .await
                    .map_err(|err| RpcError {
                        code: RpcErrorCode::RuntimeError,
                        message: format!("supervisor config list task failed: {err}"),
                    })?;
            Ok(AgentResponse::SupervisorConfigList {
                conf_dir,
                available,
                files,
            })
        }
        AgentOperation::SupervisorReadConfig { filename } => {
            let file = tokio::task::spawn_blocking(move || supervisor::read_config(&filename))
                .await
                .map_err(|err| RpcError {
                    code: RpcErrorCode::RuntimeError,
                    message: format!("supervisor config read task failed: {err}"),
                })??;
            Ok(AgentResponse::SupervisorConfigRead(file))
        }
        AgentOperation::SupervisorWriteConfig { filename, content } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (filename, path, backup_path) = tokio::task::spawn_blocking(move || {
                supervisor::write_config(&engine, &filename, &content)
            })
            .await
            .map_err(|err| RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("supervisor config write task failed: {err}"),
            })??;
            Ok(AgentResponse::SupervisorConfigWritten {
                filename,
                path,
                backup_path,
            })
        }
        AgentOperation::SupervisorDeleteConfig { filename } => {
            let engine = {
                let guard = policy.read().expect("policy lock poisoned");
                guard.clone()
            };
            let (filename, path) =
                tokio::task::spawn_blocking(move || supervisor::delete_config(&engine, &filename))
                    .await
                    .map_err(|err| RpcError {
                        code: RpcErrorCode::RuntimeError,
                        message: format!("supervisor config delete task failed: {err}"),
                    })??;
            Ok(AgentResponse::SupervisorConfigDeleted { filename, path })
        }
    }
}

pub fn resolve_user_ids(username: &str) -> io::Result<(u32, u32)> {
    let c_user = CString::new(username)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "username contains NUL byte"))?;
    let mut pwd = MaybeUninit::<libc::passwd>::uninit();
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let mut buf = vec![0u8; 4096];

    loop {
        let rc = unsafe {
            libc::getpwnam_r(
                c_user.as_ptr(),
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &mut result,
            )
        };
        if rc == 0 {
            if result.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("system user '{username}' not found"),
                ));
            }
            let pwd = unsafe { pwd.assume_init() };
            return Ok((pwd.pw_uid, pwd.pw_gid));
        }
        if rc == libc::ERANGE && buf.len() < 65_536 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        return Err(io::Error::from_raw_os_error(rc));
    }
}

pub fn chown_socket(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "socket path contains NUL byte")
    })?;
    let rc = unsafe { libc::chown(c_path.as_ptr(), uid, gid) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
