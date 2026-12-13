mod client;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use rustops_protocol::{HostInfoSnapshot, JobState, PolicySummaryView};
use serde::Deserialize;

use crate::client::{CliClient, ClientError};

const DEFAULT_CLI_SOCKET: &str = "/run/rustops/cli.sock";
const DOCTOR_ASYNC_TIMEOUT: Duration = Duration::from_secs(30);
const DOCTOR_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Parser)]
#[command(name = "rustops", version, about = "RustOps operator CLI")]
struct Cli {
    /// Path to the rustops-server CLI Unix domain socket
    #[arg(long, global = true, default_value = DEFAULT_CLI_SOCKET)]
    socket: PathBuf,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Show server, agent, policy, and host summary
    Status {
        /// Output raw JSON from /api/v1/system/info
        #[arg(long)]
        json: bool,
    },
    /// Verify CLI socket, server health, agent connectivity, and optional live system check
    Doctor {
        /// Enqueue POST /api/v1/system/check and wait for terminal job completion
        #[arg(long = "async")]
        run_async: bool,
    },
    /// Run read-only host discovery scan and print inventory summary
    Scan {
        /// Output raw JSON from /api/v1/discovery/results after scan completes
        #[arg(long)]
        json: bool,
    },
    /// Manage projects
    Projects {
        #[command(subcommand)]
        command: ProjectsCommands,
    },
    /// Manage services (list, adopt, start, stop, restart)
    Service {
        #[command(subcommand)]
        command: ServiceCommands,
    },
    /// Fetch bounded redacted logs for a service
    Logs {
        /// Service ID or external_id
        service: String,
        /// Number of lines (1..=500)
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Trigger a deployment for a project
    Deploy {
        /// Project ID or slug
        project: String,
    },
    /// Roll back a deployment to its previous release
    Rollback {
        /// Deployment ID
        deployment_id: String,
    },
    /// Manage backups and isolated restore verification drills
    Backup {
        #[command(subcommand)]
        command: BackupCommands,
    },
    /// Generate a safe dry-run cleanup plan
    Cleanup {
        /// Generate dry-run cleanup plan without deleting anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Inspect background jobs
    Jobs {
        #[command(subcommand)]
        command: JobsCommands,
    },
    /// Create an initial administrator account (delegates to rustops-server init-admin)
    InitAdmin {
        /// Username for the admin account
        #[arg(long)]
        username: String,

        /// Read password from stdin instead of interactive TTY prompt
        #[arg(long)]
        password_stdin: bool,

        /// Path to server config.toml
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum ProjectsCommands {
    /// List registered projects
    List,
    /// Adopt a project within host policy boundaries
    Adopt { id: String },
}

#[derive(Debug, Subcommand)]
enum ServiceCommands {
    /// List discovered and adopted services
    List,
    /// Adopt a discovered service within host policy boundaries
    Adopt { id: String },
    /// Start an adopted/managed service
    Start { id: String },
    /// Stop an adopted/managed service
    Stop { id: String },
    /// Restart an adopted/managed service
    Restart { id: String },
}

#[derive(Debug, Subcommand)]
enum BackupCommands {
    /// List recorded backups
    List,
    /// Create a WAL-safe online SQLite backup
    Create {
        #[arg(long, default_value = "rustops-panel")]
        label: String,
    },
    /// Run isolated checksum + integrity_check restore drill
    Verify { id: String },
}

#[derive(Debug, Subcommand)]
enum JobsCommands {
    /// List recent jobs
    List {
        /// Maximum number of jobs to return (1..=500)
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
}

#[derive(Debug, Deserialize)]
struct HealthResponse {
    status: String,
}

#[derive(Debug, Deserialize)]
struct SystemInfoResponse {
    agent: AgentStatusView,
    host: Option<HostInfoSnapshot>,
    policy: Option<PolicySummaryView>,
    last_seen_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AgentStatusView {
    connected: bool,
    version: Option<String>,
    uptime_secs: Option<u64>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SystemCheckAccepted {
    job_id: String,
}

#[derive(Debug, Deserialize)]
struct JobEnvelope {
    job: JobView,
}

#[derive(Debug, Deserialize)]
struct JobsListResponse {
    jobs: Vec<JobView>,
    total: i64,
}

#[derive(Debug, Deserialize)]
struct JobView {
    id: String,
    kind: String,
    state: JobState,
    error_message: Option<String>,
    attempts: i64,
    max_attempts: i64,
    created_by: String,
    created_at: String,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let client = CliClient::new(&cli.socket);

    match cli.command {
        Commands::Status { json } => run_status(&client, json).await,
        Commands::Doctor { run_async } => run_doctor(&client, run_async).await,
        Commands::Scan { json } => run_scan(&client, json).await,
        Commands::Projects { command } => match command {
            ProjectsCommands::List => run_projects_list(&client).await,
            ProjectsCommands::Adopt { id } => {
                run_simple_post(
                    &client,
                    &format!("/api/v1/projects/{id}/adopt"),
                    "project adopt",
                )
                .await
            }
        },
        Commands::Service { command } => match command {
            ServiceCommands::List => run_services_list(&client).await,
            ServiceCommands::Adopt { id } => {
                run_simple_post(
                    &client,
                    &format!("/api/v1/services/{id}/adopt"),
                    "service adopt",
                )
                .await
            }
            ServiceCommands::Start { id } => {
                run_simple_post(
                    &client,
                    &format!("/api/v1/services/{id}/start"),
                    "service start",
                )
                .await
            }
            ServiceCommands::Stop { id } => {
                run_simple_post(
                    &client,
                    &format!("/api/v1/services/{id}/stop"),
                    "service stop",
                )
                .await
            }
            ServiceCommands::Restart { id } => {
                run_simple_post(
                    &client,
                    &format!("/api/v1/services/{id}/restart"),
                    "service restart",
                )
                .await
            }
        },
        Commands::Logs { service, limit } => run_service_logs(&client, &service, limit).await,
        Commands::Deploy { project } => {
            run_simple_post(
                &client,
                &format!("/api/v1/projects/{project}/deploy"),
                "deploy",
            )
            .await
        }
        Commands::Rollback { deployment_id } => {
            run_simple_post(
                &client,
                &format!("/api/v1/deployments/{deployment_id}/rollback"),
                "rollback",
            )
            .await
        }
        Commands::Backup { command } => match command {
            BackupCommands::List => run_simple_get(&client, "/api/v1/backups", "backup list").await,
            BackupCommands::Create { label } => {
                run_post_body(
                    &client,
                    "/api/v1/backups",
                    serde_json::json!({ "label": label }),
                    "backup create",
                )
                .await
            }
            BackupCommands::Verify { id } => {
                run_simple_post(
                    &client,
                    &format!("/api/v1/backups/{id}/verify-restore"),
                    "backup verify",
                )
                .await
            }
        },
        Commands::Cleanup { dry_run } => {
            if !dry_run {
                eprintln!(
                    "safety gate: pass `--dry-run` to generate a cleanup plan before executing via API/UI"
                );
                return ExitCode::FAILURE;
            }
            run_simple_post(&client, "/api/v1/cleanup/plan", "cleanup --dry-run").await
        }
        Commands::Jobs { command } => match command {
            JobsCommands::List { limit } => run_jobs_list(&client, limit).await,
        },
        Commands::InitAdmin {
            username,
            password_stdin,
            config,
        } => run_init_admin(&username, password_stdin, config.as_deref()),
    }
}

async fn run_status(client: &CliClient, raw_json: bool) -> ExitCode {
    if raw_json {
        match client
            .get_json::<serde_json::Value>("/api/v1/system/info")
            .await
        {
            Ok(val) => match serde_json::to_string_pretty(&val) {
                Ok(out) => {
                    println!("{out}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: failed to format JSON: {err}");
                    ExitCode::FAILURE
                }
            },
            Err(err) => {
                print_client_error("status", client.socket_path(), &err);
                ExitCode::FAILURE
            }
        }
    } else {
        match client
            .get_json::<SystemInfoResponse>("/api/v1/system/info")
            .await
        {
            Ok(info) => {
                println!("Socket:   {}", client.socket_path().display());
                if info.agent.connected {
                    println!(
                        "Agent:    connected (version {}, uptime {}s)",
                        info.agent.version.as_deref().unwrap_or("unknown"),
                        info.agent.uptime_secs.unwrap_or(0)
                    );
                } else {
                    println!(
                        "Agent:    disconnected ({})",
                        info.agent.error.as_deref().unwrap_or("unavailable")
                    );
                }

                if let Some(policy) = &info.policy {
                    let mode = if policy.strict_deny_mode {
                        "strict-deny"
                    } else {
                        "policy-bounded"
                    };
                    println!(
                        "Policy:   {} (schema v{}, source: {}, systemd allow rules: {}, compose roots: {})",
                        mode,
                        policy.schema_version,
                        policy.loaded_from,
                        policy.allow_systemd_count,
                        policy.allow_compose_roots.len()
                    );
                } else {
                    println!("Policy:   unavailable");
                }

                if let Some(host) = &info.host {
                    let mem_used = host
                        .mem_total_bytes
                        .saturating_sub(host.mem_available_bytes);
                    println!(
                        "Host:     {} ({}, kernel {}, {})",
                        host.hostname, host.os_pretty, host.kernel, host.arch
                    );
                    println!(
                        "Compute:  {} vCPU | RAM {} / {} | Swap {} / {} | Root Disk {} / {}",
                        host.cpu_count,
                        format_bytes(mem_used),
                        format_bytes(host.mem_total_bytes),
                        format_bytes(host.swap_used_bytes),
                        format_bytes(host.swap_total_bytes),
                        format_bytes(host.disk_root_used_bytes),
                        format_bytes(host.disk_root_total_bytes),
                    );
                } else {
                    println!("Host:     no snapshot recorded yet");
                }

                if let Some(seen) = &info.last_seen_at {
                    println!("Updated:  {seen}");
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                print_client_error("status", client.socket_path(), &err);
                ExitCode::FAILURE
            }
        }
    }
}

async fn run_doctor(client: &CliClient, run_async: bool) -> ExitCode {
    let sock = client.socket_path();

    // 1. Check socket presence and /api/v1/health
    let health = match client.get_json::<HealthResponse>("/api/v1/health").await {
        Ok(h) => h,
        Err(err) => {
            eprintln!("[FAIL] CLI socket & server health ({})", sock.display());
            print_client_error("doctor", sock, &err);
            return ExitCode::FAILURE;
        }
    };

    if health.status != "ok" {
        eprintln!(
            "[FAIL] Server health returned unexpected status '{}'; inspect `sudo journalctl -u rustops.service -n 50`",
            health.status
        );
        return ExitCode::FAILURE;
    }
    println!("[OK]   Server health is ok via {}", sock.display());

    // 2. Check /api/v1/system/info (agent connectivity & policy mode)
    let info = match client
        .get_json::<SystemInfoResponse>("/api/v1/system/info")
        .await
    {
        Ok(i) => i,
        Err(err) => {
            eprintln!("[FAIL] Querying system info failed");
            print_client_error("doctor", sock, &err);
            return ExitCode::FAILURE;
        }
    };

    if !info.agent.connected {
        eprintln!(
            "[FAIL] Agent is disconnected: {}",
            info.agent.error.as_deref().unwrap_or("unknown error")
        );
        eprintln!(
            "remediation: verify rustops-agent.service is active (`sudo systemctl status rustops-agent.service`) and /run/rustops-agent/agent.sock has permissions root:rustops 0660"
        );
        return ExitCode::FAILURE;
    }
    println!(
        "[OK]   Agent connected (version {}, uptime {}s)",
        info.agent.version.as_deref().unwrap_or("unknown"),
        info.agent.uptime_secs.unwrap_or(0)
    );

    if let Some(policy) = &info.policy {
        let mode = if policy.strict_deny_mode {
            "strict_deny (fallback)"
        } else {
            "policy_bounded"
        };
        println!("[OK]   Policy mode: {mode} (from {})", policy.loaded_from);
    }

    if let Some(host) = &info.host {
        println!(
            "[OK]   Host telemetry: {} ({}, {} vCPU)",
            host.hostname, host.os_pretty, host.cpu_count
        );
    }

    if !run_async {
        return ExitCode::SUCCESS;
    }

    // 3. Trigger POST /api/v1/system/check and poll until terminal state
    let accepted = match client
        .post_json::<SystemCheckAccepted>("/api/v1/system/check", None)
        .await
    {
        Ok(a) => a,
        Err(err) => {
            eprintln!("[FAIL] Failed to enqueue system.check job");
            print_client_error("doctor --async", sock, &err);
            return ExitCode::FAILURE;
        }
    };
    println!("[INFO] Enqueued system.check job {}", accepted.job_id);

    let deadline = Instant::now() + DOCTOR_ASYNC_TIMEOUT;
    loop {
        let path = format!("/api/v1/jobs/{}", accepted.job_id);
        let env = match client.get_json::<JobEnvelope>(&path).await {
            Ok(e) => e,
            Err(err) => {
                eprintln!("[FAIL] Failed polling job {}", accepted.job_id);
                print_client_error("doctor --async", sock, &err);
                return ExitCode::FAILURE;
            }
        };

        match env.job.state {
            JobState::Succeeded => {
                println!("[OK]   system.check job {} succeeded", env.job.id);
                return ExitCode::SUCCESS;
            }
            JobState::Failed => {
                eprintln!(
                    "[FAIL] system.check job {} failed: {}",
                    env.job.id,
                    env.job
                        .error_message
                        .as_deref()
                        .unwrap_or("unknown job failure")
                );
                return ExitCode::FAILURE;
            }
            JobState::Cancelled => {
                eprintln!("[FAIL] system.check job {} was cancelled", env.job.id);
                return ExitCode::FAILURE;
            }
            JobState::Queued | JobState::Leased | JobState::Running | JobState::Reconciling => {
                if Instant::now() >= deadline {
                    eprintln!(
                        "[FAIL] Timed out waiting for system.check job {} (last state: {})",
                        env.job.id, env.job.state
                    );
                    return ExitCode::FAILURE;
                }
                tokio::time::sleep(DOCTOR_POLL_INTERVAL).await;
            }
        }
    }
}

async fn run_scan(client: &CliClient, raw_json: bool) -> ExitCode {
    let sock = client.socket_path();
    let accepted = match client
        .post_json::<SystemCheckAccepted>("/api/v1/discovery/scan", None)
        .await
    {
        Ok(a) => a,
        Err(err) => {
            print_client_error("scan", sock, &err);
            return ExitCode::FAILURE;
        }
    };

    let deadline = Instant::now() + DOCTOR_ASYNC_TIMEOUT;
    loop {
        let path = format!("/api/v1/jobs/{}", accepted.job_id);
        let env = match client.get_json::<JobEnvelope>(&path).await {
            Ok(e) => e,
            Err(err) => {
                print_client_error("scan", sock, &err);
                return ExitCode::FAILURE;
            }
        };
        match env.job.state {
            JobState::Succeeded => break,
            JobState::Failed => {
                eprintln!(
                    "error (scan): discovery job {} failed: {}",
                    env.job.id,
                    env.job.error_message.as_deref().unwrap_or("unknown error")
                );
                return ExitCode::FAILURE;
            }
            JobState::Cancelled => {
                eprintln!("error (scan): discovery job {} cancelled", env.job.id);
                return ExitCode::FAILURE;
            }
            JobState::Queued | JobState::Leased | JobState::Running | JobState::Reconciling => {
                if Instant::now() >= deadline {
                    eprintln!(
                        "error (scan): timed out waiting for discovery job {}",
                        env.job.id
                    );
                    return ExitCode::FAILURE;
                }
                tokio::time::sleep(DOCTOR_POLL_INTERVAL).await;
            }
        }
    }

    match client
        .get_json::<serde_json::Value>("/api/v1/discovery/results")
        .await
    {
        Ok(val) => {
            if raw_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                );
            } else {
                let items = val
                    .get("items")
                    .and_then(|v| v.as_array())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let deps = val
                    .get("dependencies")
                    .and_then(|v| v.as_array())
                    .map(Vec::len)
                    .unwrap_or(0);
                println!(
                    "Discovered {} service(s), {} dependency edge(s).",
                    items.len(),
                    deps
                );
                for item in items {
                    println!(
                        "  [{:<10}] {:<10} {:<10} {}",
                        item.get("runtime").and_then(|v| v.as_str()).unwrap_or("-"),
                        item.get("status").and_then(|v| v.as_str()).unwrap_or("-"),
                        item.get("ownership")
                            .and_then(|v| v.as_str())
                            .unwrap_or("-"),
                        item.get("external_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("-")
                    );
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_client_error("scan", sock, &err);
            ExitCode::FAILURE
        }
    }
}

async fn run_projects_list(client: &CliClient) -> ExitCode {
    match client
        .get_json::<serde_json::Value>("/api/v1/projects")
        .await
    {
        Ok(val) => {
            let list = val
                .get("projects")
                .and_then(|v| v.as_array())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if list.is_empty() {
                println!("No projects registered.");
            } else {
                for p in list {
                    println!(
                        "{:<20}  {:<12}  {}",
                        p.get("slug").and_then(|v| v.as_str()).unwrap_or("-"),
                        p.get("ownership").and_then(|v| v.as_str()).unwrap_or("-"),
                        p.get("working_dir").and_then(|v| v.as_str()).unwrap_or("-")
                    );
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_client_error("projects list", client.socket_path(), &err);
            ExitCode::FAILURE
        }
    }
}

async fn run_services_list(client: &CliClient) -> ExitCode {
    match client
        .get_json::<serde_json::Value>("/api/v1/services")
        .await
    {
        Ok(val) => {
            let list = val
                .get("services")
                .and_then(|v| v.as_array())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if list.is_empty() {
                println!("No services found. Run `rustops scan` first.");
            } else {
                for s in list {
                    println!(
                        "{:<10}  {:<10}  {:<10}  {}",
                        s.get("runtime").and_then(|v| v.as_str()).unwrap_or("-"),
                        s.get("ownership").and_then(|v| v.as_str()).unwrap_or("-"),
                        s.get("status").and_then(|v| v.as_str()).unwrap_or("-"),
                        s.get("external_id").and_then(|v| v.as_str()).unwrap_or("-")
                    );
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_client_error("service list", client.socket_path(), &err);
            ExitCode::FAILURE
        }
    }
}

async fn run_simple_get(client: &CliClient, path: &str, label: &str) -> ExitCode {
    match client.get_json::<serde_json::Value>(path).await {
        Ok(val) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_client_error(label, client.socket_path(), &err);
            ExitCode::FAILURE
        }
    }
}

async fn run_post_body(
    client: &CliClient,
    path: &str,
    body: serde_json::Value,
    label: &str,
) -> ExitCode {
    match client
        .post_json::<serde_json::Value>(path, Some(&body))
        .await
    {
        Ok(val) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_client_error(label, client.socket_path(), &err);
            ExitCode::FAILURE
        }
    }
}

async fn run_simple_post(client: &CliClient, path: &str, label: &str) -> ExitCode {
    match client.post_json::<serde_json::Value>(path, None).await {
        Ok(val) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_client_error(label, client.socket_path(), &err);
            ExitCode::FAILURE
        }
    }
}

async fn run_service_logs(client: &CliClient, service: &str, limit: usize) -> ExitCode {
    let uri = format!(
        "/api/v1/services/{service}/logs?limit={}",
        limit.clamp(1, 500)
    );
    match client.get_json::<serde_json::Value>(&uri).await {
        Ok(val) => {
            let entries = val
                .pointer("/logs/entries")
                .and_then(|v| v.as_array())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            for entry in entries {
                if let Some(line) = entry.get("line").and_then(|v| v.as_str()) {
                    println!("{line}");
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_client_error("logs", client.socket_path(), &err);
            ExitCode::FAILURE
        }
    }
}

async fn run_jobs_list(client: &CliClient, limit: u32) -> ExitCode {
    let clamped = limit.clamp(1, 500);
    let uri = format!("/api/v1/jobs?limit={clamped}&offset=0");
    match client.get_json::<JobsListResponse>(&uri).await {
        Ok(resp) => {
            if resp.jobs.is_empty() {
                println!("No jobs found (total: 0).");
                return ExitCode::SUCCESS;
            }
            println!(
                "{:<36}  {:<14}  {:<12}  {:<8}  {:<16}  CREATED AT",
                "ID", "KIND", "STATE", "ATTEMPTS", "CREATED BY"
            );
            for job in &resp.jobs {
                println!(
                    "{:<36}  {:<14}  {:<12}  {:<8}  {:<16}  {}",
                    job.id,
                    job.kind,
                    job.state,
                    format!("{}/{}", job.attempts, job.max_attempts),
                    job.created_by,
                    job.created_at
                );
            }
            println!(
                "Showing {} of {} total job(s).",
                resp.jobs.len(),
                resp.total
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_client_error("jobs list", client.socket_path(), &err);
            ExitCode::FAILURE
        }
    }
}

fn run_init_admin(username: &str, password_stdin: bool, config: Option<&Path>) -> ExitCode {
    let server_bin = resolve_server_binary();
    let mut cmd = Command::new(&server_bin);
    cmd.arg("init-admin").arg("--username").arg(username);
    if password_stdin {
        cmd.arg("--password-stdin");
    }
    if let Some(cfg) = config {
        cmd.arg("--config").arg(cfg);
    }
    cmd.stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    match cmd.status() {
        Ok(status) => {
            if status.success() {
                ExitCode::SUCCESS
            } else {
                let code = status.code().unwrap_or(1) as u8;
                ExitCode::from(code.max(1))
            }
        }
        Err(err) => {
            eprintln!(
                "error: failed to execute '{}' for init-admin: {err}",
                server_bin.display()
            );
            eprintln!(
                "remediation: ensure rustops-server is installed alongside rustops or in PATH"
            );
            ExitCode::FAILURE
        }
    }
}

fn resolve_server_binary() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("rustops-server");
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from("rustops-server")
}

fn print_client_error(op: &str, socket_path: &Path, err: &ClientError) {
    eprintln!("error ({op}): {err}");
    match err {
        ClientError::SocketMissing { .. } | ClientError::ConnectionRefused { .. } => {
            eprintln!(
                "remediation: verify rustops.service is running (`sudo systemctl start rustops.service`) or pass `--socket <path>` if using a non-default socket (tried: {})",
                socket_path.display()
            );
        }
        ClientError::PermissionDenied { .. } => {
            eprintln!(
                "remediation: run with `sudo -u rustops rustops ...` or as root so SO_PEERCRED allows access to {}",
                socket_path.display()
            );
        }
        _ => {}
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.0} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}
