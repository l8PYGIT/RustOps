use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use rustops_server::agent_client::{AgentClient, UnixAgentClient};
use rustops_server::api::AppState;
use rustops_server::auth::{LoginRateLimiter, MIN_PASSWORD_LEN, hash_password_async};
use rustops_server::config::ServerConfig;
use rustops_server::cron::CronScheduler;
use rustops_server::crypto::SecretsCipher;
use rustops_server::db::{AuditRepo, DbPools, NewAuditEntry, UserRepo, new_id};
use rustops_server::events::EventBus;
use rustops_server::jobs::JobRunner;
use rustops_server::{AuthorizedUnixListener, serve_with_listeners};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "rustops-server", version, about = "RustOps web & API server")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start HTTP and CLI Unix socket listeners
    Serve {
        /// Path to config.toml (defaults to /etc/rustops/config.toml if present)
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Create an initial administrator account
    InitAdmin {
        /// Username for the admin account
        #[arg(long)]
        username: String,

        /// Read password from stdin instead of interactive TTY prompt
        #[arg(long)]
        password_stdin: bool,

        /// Path to config.toml (defaults to /etc/rustops/config.toml if present)
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();

    let res = match cli.command {
        Commands::Serve { config } => run_serve(config.as_deref()).await,
        Commands::InitAdmin {
            username,
            password_stdin,
            config,
        } => run_init_admin(&username, password_stdin, config.as_deref()).await,
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_serve(config_path: Option<&Path>) -> Result<(), String> {
    let config = ServerConfig::load_optional(config_path).map_err(|e| e.to_string())?;
    config.validate().map_err(|e| e.to_string())?;

    ensure_parent_dir(&config.db_path)?;
    let db = DbPools::connect(&config.db_path).await.map_err(|e| {
        format!(
            "failed to connect SQLite DB '{}': {e}",
            config.db_path.display()
        )
    })?;

    let key_path = config.db_path.with_extension("key");
    let cipher = SecretsCipher::load_or_create(&key_path).map_err(|e| {
        format!(
            "failed to load/create secrets key '{}': {e}",
            key_path.display()
        )
    })?;
    let agent: Arc<dyn AgentClient> = Arc::new(UnixAgentClient::new(&config.agent_socket));
    let events = Arc::new(EventBus::new());
    let staging_root = config
        .db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("/var/lib/rustops"))
        .join("staging");
    let jobs = JobRunner::new(db.clone(), Arc::clone(&agent), (*events).clone())
        .with_cipher(cipher.clone())
        .with_staging_root(staging_root);

    let report = jobs
        .reconcile_on_startup()
        .await
        .map_err(|e| format!("startup job reconciliation failed: {e}"))?;
    if report.requeued > 0 || report.failed > 0 {
        tracing::warn!(
            requeued = report.requeued,
            failed = report.failed,
            "reconciled orphaned jobs on startup"
        );
    }

    let shutdown = CancellationToken::new();
    let runner_handle = jobs.clone().spawn(shutdown.clone());
    let cron_handle = CronScheduler::new(db.clone(), jobs.clone()).spawn(shutdown.clone());

    let tcp_listener = TcpListener::bind(config.bind_addr)
        .await
        .map_err(|e| format!("failed to bind TCP listener {}: {e}", config.bind_addr))?;

    let euid = unsafe { libc::geteuid() };
    let allowed_uids = if euid == 0 { vec![0] } else { vec![0, euid] };
    let unix_listener =
        AuthorizedUnixListener::bind(&config.cli_socket, allowed_uids).map_err(|e| {
            format!(
                "failed to bind CLI socket '{}': {e}",
                config.cli_socket.display()
            )
        })?;

    tracing::info!(
        tcp = %config.bind_addr,
        cli_socket = %config.cli_socket.display(),
        agent_socket = %config.agent_socket.display(),
        db_path = %config.db_path.display(),
        "rustops-server listening"
    );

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

    let obs_handle = rustops_server::observability::spawn_observability_supervisor(
        db.clone(),
        Arc::clone(&agent),
        cipher.clone(),
        config.disable_external_notifications,
        shutdown.clone(),
    );

    let state = Arc::new(AppState {
        db: db.clone(),
        agent,
        events,
        jobs,
        cipher,
        rate_limiter: Arc::new(LoginRateLimiter::new()),
        config,
    });

    let serve_res =
        serve_with_listeners(state, tcp_listener, unix_listener, shutdown.clone()).await;
    shutdown.cancel();
    let _ = obs_handle.await;
    let _ = cron_handle.await;
    let _ = runner_handle.await;
    db.close().await;

    serve_res.map_err(|e| format!("server exited with error: {e}"))
}

async fn run_init_admin(
    raw_username: &str,
    password_stdin: bool,
    config_path: Option<&Path>,
) -> Result<(), String> {
    let username = raw_username.trim();
    if username.is_empty() || username.chars().any(char::is_control) {
        return Err("username must be non-empty and free of control characters".to_owned());
    }

    let config = ServerConfig::load_optional(config_path).map_err(|e| e.to_string())?;
    ensure_parent_dir(&config.db_path)?;

    let db = DbPools::connect(&config.db_path).await.map_err(|e| {
        format!(
            "failed to connect SQLite DB '{}': {e}",
            config.db_path.display()
        )
    })?;

    if UserRepo::find_by_username(&db.reader, username)
        .await
        .map_err(|e| format!("database query failed: {e}"))?
        .is_some()
    {
        db.close().await;
        return Err(format!("user '{username}' already exists"));
    }

    let password = read_admin_password(password_stdin)?;
    if password.chars().count() < MIN_PASSWORD_LEN {
        db.close().await;
        return Err(format!(
            "password must be at least {MIN_PASSWORD_LEN} characters"
        ));
    }

    let password_hash = hash_password_async(password)
        .await
        .map_err(|e| format!("password hashing failed: {e}"))?;

    let user = UserRepo::create_user(&db.writer, username, &password_hash, "admin")
        .await
        .map_err(|e| format!("failed to create admin user: {e}"))?;

    AuditRepo::record(
        &db.writer,
        NewAuditEntry {
            actor: username.to_owned(),
            actor_type: "cli".to_owned(),
            action: "admin.init".to_owned(),
            target_type: Some("user".to_owned()),
            target_id: Some(user.id.clone()),
            result: "ok".to_owned(),
            request_id: new_id(),
            details_json: json!({
                "role": user.role,
            }),
        },
    )
    .await
    .map_err(|e| format!("failed to record admin.init audit entry: {e}"))?;

    db.close().await;
    println!("Admin user '{}' created (id: {}).", user.username, user.id);
    Ok(())
}

fn ensure_parent_dir(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory '{}': {e}", parent.display()))?;
    }
    Ok(())
}

fn read_admin_password(password_stdin: bool) -> Result<String, String> {
    if password_stdin {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed to read password from stdin: {e}"))?;
        let trimmed = buf.trim_end_matches(['\r', '\n']).to_owned();
        if trimmed.is_empty() {
            return Err("password from stdin was empty".to_owned());
        }
        return Ok(trimmed);
    }

    let stdin = io::stdin();
    if unsafe { libc::isatty(stdin.as_raw_fd()) } != 1 {
        return Err("stdin is not a TTY; re-run interactively or pass --password-stdin".to_owned());
    }

    let first = prompt_hidden_line("Password (min 12 chars): ")?;
    let second = prompt_hidden_line("Confirm password: ")?;
    if first != second {
        return Err("passwords do not match".to_owned());
    }
    Ok(first)
}

fn prompt_hidden_line(prompt: &str) -> Result<String, String> {
    let mut stderr = io::stderr();
    stderr
        .write_all(prompt.as_bytes())
        .and_then(|_| stderr.flush())
        .map_err(|e| format!("failed to write prompt: {e}"))?;

    let stdin = io::stdin();
    let fd = stdin.as_raw_fd();
    let mut orig = std::mem::MaybeUninit::<libc::termios>::uninit();
    if unsafe { libc::tcgetattr(fd, orig.as_mut_ptr()) } != 0 {
        return Err(format!(
            "failed to read terminal attributes: {}",
            io::Error::last_os_error()
        ));
    }
    let orig = unsafe { orig.assume_init() };

    let mut no_echo = orig;
    no_echo.c_lflag &= !libc::ECHO;
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &no_echo) } != 0 {
        return Err(format!(
            "failed to disable terminal echo: {}",
            io::Error::last_os_error()
        ));
    }

    let mut line = String::new();
    let read_res = stdin.lock().read_line(&mut line);

    let _ = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &orig) };
    let _ = stderr.write_all(b"\n");
    let _ = stderr.flush();

    read_res.map_err(|e| format!("failed to read password: {e}"))?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}
