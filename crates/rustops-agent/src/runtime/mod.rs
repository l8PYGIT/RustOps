use std::path::Path;

use bollard::Docker;
use bollard::container::{
    LogsOptions, RestartContainerOptions, StartContainerOptions, StopContainerOptions,
};
use futures_util::StreamExt;
use rustops_protocol::{
    LogEntry, RpcError, RpcErrorCode, Runtime, ServiceActionKind, ServiceLogsPage, ServiceMetrics,
    ServiceStatus, SupervisorActionKind, SupervisorLogStream,
};
use tokio::process::Command;
use zbus::{Connection, proxy};

use crate::policy_engine::PolicyEngine;
use crate::supervisor;

pub const MAX_LOG_LINES: usize = 500;

#[proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1"
)]
trait SystemdControl {
    fn start_unit(&self, name: &str, mode: &str) -> zbus::Result<zbus::zvariant::OwnedObjectPath>;
    fn stop_unit(&self, name: &str, mode: &str) -> zbus::Result<zbus::zvariant::OwnedObjectPath>;
    fn restart_unit(&self, name: &str, mode: &str)
    -> zbus::Result<zbus::zvariant::OwnedObjectPath>;
}

/// Executes a start/stop/restart action ONLY AFTER validating the target against PolicyEngine.
pub async fn execute_service_action(
    policy: &PolicyEngine,
    runtime: Runtime,
    target: &str,
    action: ServiceActionKind,
) -> Result<(ServiceStatus, String), RpcError> {
    // Hard security gate: protected targets & out-of-policy targets are ALWAYS rejected here.
    policy.evaluate_target(runtime, target)?;

    match runtime {
        Runtime::Systemd => {
            let conn = Connection::system().await.map_err(runtime_err)?;
            let proxy = SystemdControlProxy::new(&conn).await.map_err(runtime_err)?;
            match action {
                ServiceActionKind::Start => {
                    proxy
                        .start_unit(target, "replace")
                        .await
                        .map_err(runtime_err)?;
                }
                ServiceActionKind::Stop => {
                    proxy
                        .stop_unit(target, "replace")
                        .await
                        .map_err(runtime_err)?;
                }
                ServiceActionKind::Restart => {
                    proxy
                        .restart_unit(target, "replace")
                        .await
                        .map_err(runtime_err)?;
                }
            }
            let status = query_service_status(policy, runtime, target)
                .await
                .unwrap_or(ServiceStatus::Unknown);
            Ok((
                status,
                format!(
                    "systemd {action_s} requested for {target}",
                    action_s = action.as_str()
                ),
            ))
        }
        Runtime::Docker => {
            let docker = Docker::connect_with_local_defaults().map_err(runtime_err)?;
            match action {
                ServiceActionKind::Start => {
                    docker
                        .start_container(target, None::<StartContainerOptions<String>>)
                        .await
                        .map_err(runtime_err)?;
                }
                ServiceActionKind::Stop => {
                    docker
                        .stop_container(target, Some(StopContainerOptions { t: 10 }))
                        .await
                        .map_err(runtime_err)?;
                }
                ServiceActionKind::Restart => {
                    docker
                        .restart_container(target, Some(RestartContainerOptions { t: 10 }))
                        .await
                        .map_err(runtime_err)?;
                }
            }
            let status = query_service_status(policy, runtime, target)
                .await
                .unwrap_or(ServiceStatus::Unknown);
            Ok((
                status,
                format!("docker {} completed for {target}", action.as_str()),
            ))
        }
        Runtime::Compose => {
            let canonical = policy.validate_path_within_roots(
                Path::new(target),
                &policy.config().adopt_boundaries.allow_compose_roots,
            )?;
            let mut cmd = Command::new("docker");
            cmd.arg("compose").arg("-f").arg(&canonical);
            match action {
                ServiceActionKind::Start => {
                    cmd.arg("up").arg("-d");
                }
                ServiceActionKind::Stop => {
                    cmd.arg("stop");
                }
                ServiceActionKind::Restart => {
                    cmd.arg("restart");
                }
            }
            let out = cmd.output().await.map_err(runtime_err)?;
            if !out.status.success() {
                return Err(RpcError {
                    code: RpcErrorCode::RuntimeError,
                    message: format!(
                        "docker compose {} failed: {}",
                        action.as_str(),
                        String::from_utf8_lossy(&out.stderr).trim()
                    ),
                });
            }
            let status = match action {
                ServiceActionKind::Stop => ServiceStatus::Stopped,
                ServiceActionKind::Start | ServiceActionKind::Restart => ServiceStatus::Running,
            };
            Ok((status, format!("compose {} succeeded", action.as_str())))
        }
        Runtime::Supervisor => {
            let sup_action = match action {
                ServiceActionKind::Start => SupervisorActionKind::Start,
                ServiceActionKind::Stop => SupervisorActionKind::Stop,
                ServiceActionKind::Restart => SupervisorActionKind::Restart,
            };
            let res =
                supervisor::execute_action(policy, None, sup_action, Some(target), None).await?;
            let status = query_service_status(policy, runtime, target)
                .await
                .unwrap_or(match action {
                    ServiceActionKind::Stop => ServiceStatus::Stopped,
                    ServiceActionKind::Start | ServiceActionKind::Restart => ServiceStatus::Running,
                });
            Ok((status, res.message))
        }
        Runtime::Python | Runtime::Native => Err(RpcError {
            code: RpcErrorCode::UnsupportedRuntime,
            message: format!("direct control for runtime '{runtime}' uses systemd"),
        }),
    }
}

pub async fn query_service_status(
    policy: &PolicyEngine,
    runtime: Runtime,
    target: &str,
) -> Result<ServiceStatus, RpcError> {
    if target.is_empty() || target.contains('\0') {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "invalid service target".to_owned(),
        });
    }
    match runtime {
        Runtime::Systemd => {
            let out = Command::new("systemctl")
                .args(["is-active", "--quiet", target])
                .status()
                .await
                .map_err(runtime_err)?;
            if out.success() {
                return Ok(ServiceStatus::Running);
            }
            let failed = Command::new("systemctl")
                .args(["is-failed", "--quiet", target])
                .status()
                .await
                .map(|s| s.success())
                .unwrap_or(false);
            Ok(if failed {
                ServiceStatus::Failed
            } else {
                ServiceStatus::Stopped
            })
        }
        Runtime::Docker => {
            let docker = Docker::connect_with_local_defaults().map_err(runtime_err)?;
            let info = docker
                .inspect_container(target, None)
                .await
                .map_err(runtime_err)?;
            let running = info.state.as_ref().and_then(|s| s.running).unwrap_or(false);
            let oom = info
                .state
                .as_ref()
                .and_then(|s| s.oom_killed)
                .unwrap_or(false);
            Ok(if running {
                ServiceStatus::Running
            } else if oom {
                ServiceStatus::Failed
            } else {
                ServiceStatus::Stopped
            })
        }
        Runtime::Compose => {
            let _ = policy.validate_path_within_roots(
                Path::new(target),
                &policy.config().adopt_boundaries.allow_compose_roots,
            )?;
            Ok(ServiceStatus::Unknown)
        }
        Runtime::Supervisor => {
            let info = supervisor::get_process_info(None, target).await?;
            Ok(info.to_service_status())
        }
        _ => Ok(ServiceStatus::Unknown),
    }
}

pub async fn fetch_service_logs(
    policy: &PolicyEngine,
    runtime: Runtime,
    target: &str,
    limit: usize,
) -> Result<ServiceLogsPage, RpcError> {
    if target.is_empty() || target.contains('\0') {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "invalid log target".to_owned(),
        });
    }
    let clamped = limit.clamp(1, MAX_LOG_LINES);

    match runtime {
        Runtime::Systemd => {
            let out = Command::new("journalctl")
                .args([
                    "-u",
                    target,
                    "-n",
                    &clamped.to_string(),
                    "--no-pager",
                    "-o",
                    "short-iso",
                ])
                .output()
                .await
                .map_err(runtime_err)?;
            let stdout = String::from_utf8_lossy(&out.stdout);
            let entries: Vec<LogEntry> = stdout
                .lines()
                .take(clamped)
                .map(|line| LogEntry {
                    timestamp: None,
                    stream: "journald".to_owned(),
                    line: line.to_owned(),
                })
                .collect();
            let truncated = entries.len() >= clamped;
            Ok(ServiceLogsPage {
                entries,
                next_cursor: None,
                truncated,
            })
        }
        Runtime::Docker => {
            let docker = Docker::connect_with_local_defaults().map_err(runtime_err)?;
            let mut stream = docker.logs(
                target,
                Some(LogsOptions::<String> {
                    stdout: true,
                    stderr: true,
                    tail: clamped.to_string(),
                    timestamps: true,
                    ..Default::default()
                }),
            );
            let mut entries = Vec::new();
            while let Some(item) = stream.next().await {
                if entries.len() >= clamped {
                    break;
                }
                if let Ok(chunk) = item {
                    let (stream_name, text) = match chunk {
                        bollard::container::LogOutput::StdErr { message } => {
                            ("stderr", String::from_utf8_lossy(&message).into_owned())
                        }
                        other => ("stdout", other.to_string()),
                    };
                    for line in text.lines() {
                        if entries.len() >= clamped {
                            break;
                        }
                        entries.push(LogEntry {
                            timestamp: None,
                            stream: stream_name.to_owned(),
                            line: line.to_owned(),
                        });
                    }
                }
            }
            let truncated = entries.len() >= clamped;
            Ok(ServiceLogsPage {
                entries,
                next_cursor: None,
                truncated,
            })
        }
        Runtime::Compose => {
            let canonical = policy.validate_path_within_roots(
                Path::new(target),
                &policy.config().adopt_boundaries.allow_compose_roots,
            )?;
            let out = Command::new("docker")
                .args([
                    "compose",
                    "-f",
                    &canonical.display().to_string(),
                    "logs",
                    "--no-color",
                    "--tail",
                    &clamped.to_string(),
                ])
                .output()
                .await
                .map_err(runtime_err)?;
            let stdout = String::from_utf8_lossy(&out.stdout);
            let entries: Vec<LogEntry> = stdout
                .lines()
                .take(clamped)
                .map(|line| LogEntry {
                    timestamp: None,
                    stream: "compose".to_owned(),
                    line: line.to_owned(),
                })
                .collect();
            let truncated = entries.len() >= clamped;
            Ok(ServiceLogsPage {
                entries,
                next_cursor: None,
                truncated,
            })
        }
        Runtime::Supervisor => {
            let mut entries = Vec::new();
            let (out_res, err_res) = tokio::join!(
                supervisor::tail_log(None, target, SupervisorLogStream::Stdout, 0, 32_768),
                supervisor::tail_log(None, target, SupervisorLogStream::Stderr, 0, 16_384),
            );
            if let Ok(chunk) = out_res {
                for line in chunk.data.lines() {
                    entries.push(LogEntry {
                        timestamp: None,
                        stream: "stdout".to_owned(),
                        line: line.to_owned(),
                    });
                }
            }
            if let Ok(chunk) = err_res {
                for line in chunk.data.lines() {
                    entries.push(LogEntry {
                        timestamp: None,
                        stream: "stderr".to_owned(),
                        line: line.to_owned(),
                    });
                }
            }
            let truncated = entries.len() > clamped;
            if entries.len() > clamped {
                let keep_from = entries.len() - clamped;
                entries = entries.split_off(keep_from);
            }
            Ok(ServiceLogsPage {
                entries,
                next_cursor: None,
                truncated,
            })
        }
        _ => Ok(ServiceLogsPage::default()),
    }
}

pub async fn fetch_service_metrics(
    _policy: &PolicyEngine,
    runtime: Runtime,
    target: &str,
) -> Result<ServiceMetrics, RpcError> {
    match runtime {
        Runtime::Systemd => {
            let out = Command::new("systemctl")
                .args([
                    "show",
                    target,
                    "-p",
                    "MemoryCurrent",
                    "-p",
                    "TasksCurrent",
                    "--value",
                ])
                .output()
                .await
                .map_err(runtime_err)?;
            let text = String::from_utf8_lossy(&out.stdout);
            let mut lines = text.lines();
            let memory_bytes = lines
                .next()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .filter(|&v| v < u64::MAX / 2);
            let pids = lines
                .next()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .filter(|&v| v < u64::MAX / 2);
            Ok(ServiceMetrics {
                cpu_percent: None,
                memory_bytes,
                pids,
                uptime_secs: None,
            })
        }
        Runtime::Docker => {
            let docker = Docker::connect_with_local_defaults().map_err(runtime_err)?;
            let mut stats_stream = docker.stats(
                target,
                Some(bollard::container::StatsOptions {
                    stream: false,
                    one_shot: true,
                }),
            );
            if let Some(Ok(stat)) = stats_stream.next().await {
                let memory_bytes = stat.memory_stats.usage;
                let pids = stat.pids_stats.current;
                Ok(ServiceMetrics {
                    cpu_percent: None,
                    memory_bytes,
                    pids,
                    uptime_secs: None,
                })
            } else {
                Ok(ServiceMetrics::default())
            }
        }
        Runtime::Supervisor => {
            if let Ok(info) = supervisor::get_process_info(None, target).await {
                Ok(ServiceMetrics {
                    cpu_percent: None,
                    memory_bytes: info.memory_bytes,
                    pids: info.threads.map(u64::from),
                    uptime_secs: info.uptime_secs,
                })
            } else {
                Ok(ServiceMetrics::default())
            }
        }
        _ => Ok(ServiceMetrics::default()),
    }
}

fn runtime_err(err: impl std::fmt::Display) -> RpcError {
    RpcError {
        code: RpcErrorCode::RuntimeError,
        message: err.to_string(),
    }
}
