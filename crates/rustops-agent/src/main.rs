use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, RwLock};

use clap::Parser;
use rustops_agent::{AgentServer, PolicyEngine, chown_socket, resolve_user_ids};
use rustops_protocol::PolicyConfig;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "rustops-agent",
    version,
    about = "RustOps privileged host agent"
)]
struct Cli {
    /// Path to the agent Unix domain socket
    #[arg(long, default_value = "/run/rustops-agent/agent.sock")]
    socket: PathBuf,

    /// Path to policy.toml
    #[arg(long, default_value = "/etc/rustops/policy.toml")]
    policy: PathBuf,

    /// Validate policy file and exit
    #[arg(long)]
    check_policy: bool,
}

fn load_policy_strict(path: &Path) -> Result<PolicyEngine, String> {
    let content = fs::read_to_string(path)
        .map_err(|err| format!("failed to read policy file '{}': {err}", path.display()))?;
    let cfg = PolicyConfig::from_toml_str(&content)
        .map_err(|err| format!("invalid policy file '{}': {err}", path.display()))?;
    Ok(PolicyEngine::new(cfg, false).with_loaded_from(path.display().to_string()))
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();

    if cli.check_policy {
        return match load_policy_strict(&cli.policy) {
            Ok(engine) => {
                let summary = engine.summary();
                println!(
                    "policy OK: schema_version={}, loaded_from={}, allow_systemd_count={}, allow_compose_roots={}, build_enabled_on_host={}",
                    summary.schema_version,
                    summary.loaded_from,
                    summary.allow_systemd_count,
                    summary.allow_compose_roots.len(),
                    summary.build_enabled_on_host
                );
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("policy check failed: {err}");
                ExitCode::FAILURE
            }
        };
    }

    let initial_engine = match load_policy_strict(&cli.policy) {
        Ok(engine) => {
            tracing::info!(policy = %cli.policy.display(), "loaded policy configuration");
            engine
        }
        Err(err) => {
            tracing::warn!(
                policy = %cli.policy.display(),
                error = %err,
                "policy file missing or invalid; falling back to strict_deny_default with strict_deny_mode=true"
            );
            PolicyEngine::new(PolicyConfig::strict_deny_default(), true)
                .with_loaded_from(format!("fallback (failed: {})", cli.policy.display()))
        }
    };

    let euid = unsafe { libc::geteuid() };
    let (allowed_uids, root_peer_gid) = if euid == 0 {
        let peer_user = initial_engine.config().rpc.allowed_peer_user.clone();
        match resolve_user_ids(&peer_user) {
            Ok((uid, gid)) => (vec![0, uid], Some(gid)),
            Err(err) => {
                tracing::error!(
                    allowed_peer_user = %peer_user,
                    error = %err,
                    "running as root but allowed_peer_user could not be resolved; refusing to start"
                );
                return ExitCode::FAILURE;
            }
        }
    } else {
        (vec![euid], None)
    };

    let policy = Arc::new(RwLock::new(initial_engine));
    let server = match AgentServer::bind(&cli.socket, Arc::clone(&policy), allowed_uids) {
        Ok(s) => s,
        Err(err) => {
            tracing::error!(
                socket = %cli.socket.display(),
                error = %err,
                "failed to bind agent unix socket"
            );
            return ExitCode::FAILURE;
        }
    };

    if let Some(gid) = root_peer_gid
        && let Err(err) = chown_socket(&cli.socket, 0, gid)
    {
        tracing::error!(
            socket = %cli.socket.display(),
            gid,
            error = %err,
            "failed to chown agent unix socket"
        );
        return ExitCode::FAILURE;
    }

    tracing::info!(
        socket = %cli.socket.display(),
        euid,
        "rustops-agent listening"
    );

    let shutdown = CancellationToken::new();

    // SIGHUP atomic policy reload
    let reload_policy_path = cli.policy.clone();
    let reload_policy_state = Arc::clone(&policy);
    let reload_shutdown = shutdown.clone();
    let reload_handle = tokio::spawn(async move {
        let Ok(mut sighup) = signal(SignalKind::hangup()) else {
            tracing::error!("failed to register SIGHUP handler");
            return;
        };
        loop {
            tokio::select! {
                _ = reload_shutdown.cancelled() => break,
                sig = sighup.recv() => {
                    if sig.is_none() {
                        break;
                    }
                    match load_policy_strict(&reload_policy_path) {
                        Ok(new_engine) => {
                            let mut guard = reload_policy_state.write().expect("policy lock poisoned");
                            *guard = new_engine;
                            tracing::info!(policy = %reload_policy_path.display(), "reloaded policy configuration via SIGHUP");
                        }
                        Err(err) => {
                            tracing::error!(
                                policy = %reload_policy_path.display(),
                                error = %err,
                                "failed to reload policy on SIGHUP; keeping previous policy"
                            );
                        }
                    }
                }
            }
        }
    });

    // SIGINT / SIGTERM graceful shutdown
    let sig_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("received SIGINT");
            }
            _ = async {
                if let Some(ref mut s) = sigterm {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                tracing::info!("received SIGTERM");
            }
        }
        sig_shutdown.cancel();
    });

    let result = server.serve(shutdown.clone()).await;
    shutdown.cancel();
    let _ = reload_handle.await;

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "agent server exited with error");
            ExitCode::FAILURE
        }
    }
}
