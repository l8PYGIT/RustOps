pub mod docker;
pub mod fs_scan;
pub mod nginx;
pub mod ports;
pub mod supervisor;
pub mod systemd;

use std::path::Path;
use std::time::Duration;

use rustops_protocol::{DiscoverySnapshot, ProjectDirSummary, RpcError, RpcErrorCode};

use crate::policy_engine::PolicyEngine;

/// Executes all read-only host discovery adapters within the policy scan timeout.
/// Individual unavailable runtimes (e.g. Docker or Supervisor not running) emit non-fatal warnings.
pub async fn discover_all(policy: &PolicyEngine) -> Result<DiscoverySnapshot, RpcError> {
    let cfg = policy.config().discovery.clone();
    let timeout_secs = u64::from(cfg.scan_timeout_secs.max(1));
    let policy_systemd = policy.clone();
    let policy_fs = policy.clone();

    let fut = async move {
        let mut snapshot = DiscoverySnapshot::default();

        let (docker_res, systemd_res, supervisor_res, fs_and_proc_res) = tokio::join!(
            docker::discover_docker(),
            systemd::discover_systemd(&policy_systemd),
            supervisor::discover_supervisor(),
            tokio::task::spawn_blocking(move || {
                let ports = ports::discover_listening_ports();
                let (nginx, nginx_warns) = nginx::discover_nginx_sites(&policy_fs);
                let (dirs, dir_warns) = fs_scan::scan_project_dirs(&policy_fs);
                (ports, nginx, nginx_warns, dirs, dir_warns)
            }),
        );

        match docker_res {
            Ok(items) => snapshot.docker = items,
            Err(warn) => snapshot.warnings.push(format!("docker: {warn}")),
        }

        match systemd_res {
            Ok(items) => snapshot.systemd = items,
            Err(warn) => snapshot.warnings.push(format!("systemd: {warn}")),
        }

        match supervisor_res {
            Ok(items) => snapshot.supervisor = items,
            Err(warn) => snapshot.warnings.push(format!("supervisor: {warn}")),
        }

        match fs_and_proc_res {
            Ok((ports, nginx_sites, nginx_warns, dirs, dir_warns)) => {
                snapshot.ports = ports;
                snapshot.nginx = nginx_sites;
                snapshot.directories = dirs;
                snapshot.warnings.extend(nginx_warns);
                snapshot.warnings.extend(dir_warns);
            }
            Err(err) => snapshot
                .warnings
                .push(format!("host fs/ports scan failed: {err}")),
        }

        snapshot
    };

    tokio::time::timeout(Duration::from_secs(timeout_secs), fut)
        .await
        .map_err(|_| RpcError {
            code: RpcErrorCode::Timeout,
            message: format!("discovery scan timed out after {timeout_secs}s"),
        })
}

pub fn inspect_project_dir(
    policy: &PolicyEngine,
    path: &Path,
) -> Result<ProjectDirSummary, RpcError> {
    fs_scan::inspect_project_dir(policy, path)
}
