use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rand::RngCore;
use rand::rngs::OsRng;
use rustops_protocol::{
    InfraSnapshot, PostgresBackupInfo, PostgresDatabaseInfo, PostgresMode, PostgresServerStatus,
    RpcError, RpcErrorCode, SHARED_DOCKER_NETWORK, SHARED_POSTGRES_HOST, SHARED_POSTGRES_PORT,
    ServiceActionKind, SharedNetworkMember, SharedNetworkStatus, SqliteBackupInfo,
    SqliteVolumeInfo, redact_log_line, validate_sqlite_container_path, validate_stack_network_name,
};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Mutex;

use crate::deploy;
use crate::policy_engine::PolicyEngine;

const SHARED_POSTGRES_COMPOSE_PROJECT: &str = "rustops-infra-postgres";
const SHARED_POSTGRES_ADMIN_USER: &str = "rustops_admin";
const SHARED_POSTGRES_VOLUME: &str = "rustops_shared_pgdata";
const DEFAULT_STAGING_ROOT: &str = "/var/lib/rustops/staging";
const SQLITE_MAGIC_HEADER: &[u8; 16] = b"SQLite format 3\0";
const PG_DUMP_MAGIC_HEADER: &[u8; 5] = b"PGDMP";
const MAX_IMPORT_BYTES: u64 = 512 * 1024 * 1024;

static NETWORK_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static POSTGRES_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct ProvisionPostgresRequest<'a> {
    pub project_slug: &'a str,
    pub db_name: &'a str,
    pub db_user: &'a str,
    pub db_password: &'a str,
    pub mode: PostgresMode,
}

#[derive(Debug, Clone)]
pub struct ProvisionPostgresOutput {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: String,
    pub created_server: bool,
    pub created_database: bool,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct RunProjectCommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub service: String,
}

/// Deterministic dedicated Postgres container name (`rustops-pg-<slug>`).
/// Starts with `rustops-`, so `PolicyEngine` automatically protects it.
pub fn dedicated_pg_container_name(project_slug: &str) -> String {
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

/// Deterministic dedicated Postgres volume name (`rustops_pg_<slug>`).
pub fn dedicated_pg_volume_name(project_slug: &str) -> String {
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
    format!("rustops_pg_{label}")
}

/// Ensures a managed Docker bridge network exists idempotently.
/// Returns `Ok(true)` if the network was created, `Ok(false)` if it already existed.
async fn ensure_docker_bridge_network(network_name: &str) -> Result<bool, RpcError> {
    let lock = NETWORK_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().await;

    let inspect = docker_command()
        .args(["network", "inspect", network_name])
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed executing docker network inspect: {err}"),
        })?;
    if inspect.status.success() {
        return Ok(false);
    }

    let create = docker_command()
        .args(["network", "create", "--driver", "bridge", network_name])
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed executing docker network create: {err}"),
        })?;
    if create.status.success() {
        return Ok(true);
    }

    let stderr = String::from_utf8_lossy(&create.stderr);
    if stderr.to_ascii_lowercase().contains("already exists") {
        return Ok(false);
    }

    Err(RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!(
            "failed creating Docker bridge network '{network_name}': {}",
            stderr.trim()
        ),
    })
}

/// Ensures the shared internal Docker bridge network (`rustops-shared`) exists.
/// Returns `Ok(true)` if the network was created, `Ok(false)` if it already existed.
pub async fn ensure_shared_network() -> Result<bool, RpcError> {
    ensure_docker_bridge_network(SHARED_DOCKER_NETWORK).await
}

/// Ensures an isolated per-stack Docker bridge network (`rustops-stack-<slug>`) exists.
pub async fn ensure_stack_network(network_name: &str) -> Result<bool, RpcError> {
    let clean = validate_stack_network_name(network_name).map_err(|msg| RpcError {
        code: RpcErrorCode::InvalidRequest,
        message: msg,
    })?;
    ensure_docker_bridge_network(&clean).await
}

/// Best-effort removes an isolated per-stack Docker bridge network (`rustops-stack-<slug>`).
/// Returns `(removed, message)` — never errors if already missing or still has active endpoints.
pub async fn remove_stack_network(network_name: &str) -> Result<(bool, String), RpcError> {
    let clean = validate_stack_network_name(network_name).map_err(|msg| RpcError {
        code: RpcErrorCode::InvalidRequest,
        message: msg,
    })?;
    let lock = NETWORK_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().await;

    let out = docker_command()
        .args(["network", "rm", &clean])
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed executing docker network rm: {err}"),
        })?;
    if out.status.success() {
        return Ok((true, format!("Removed stack Docker network '{clean}'")));
    }

    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("no such network") || lower.contains("not found") {
        return Ok((
            false,
            format!("Stack Docker network '{clean}' did not exist"),
        ));
    }
    if lower.contains("active endpoints") || lower.contains("in use") {
        return Ok((
            false,
            format!(
                "Stack Docker network '{clean}' still has attached containers; left intact until redeployed"
            ),
        ));
    }

    Err(RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed removing stack Docker network '{clean}': {stderr}"),
    })
}

/// Validates a managed PostgreSQL database or role identifier (`app_<alnum_>`).
pub fn validate_pg_ident(val: &str, field: &str) -> Result<(), RpcError> {
    if !val.starts_with("app_")
        || val.len() < 5
        || val.len() > 63
        || !val
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!(
                "{field} must start with 'app_', be 5..=63 chars, and contain only lowercase letters, digits, or '_'"
            ),
        });
    }
    Ok(())
}

/// Validates a managed PostgreSQL role password (alphanumeric only so SQL and URLs require no escaping).
pub fn validate_pg_password(val: &str) -> Result<(), RpcError> {
    if val.len() < 16 || val.len() > 128 || !val.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "db_password must be 16..=128 ASCII alphanumeric characters".to_owned(),
        });
    }
    Ok(())
}

/// Validates that a container name is a RustOps-managed Postgres instance (`rustops-postgres` or `rustops-pg-<slug>`).
pub fn validate_managed_pg_container(container: &str) -> Result<PostgresMode, RpcError> {
    if container == SHARED_POSTGRES_HOST {
        return Ok(PostgresMode::Shared);
    }
    if let Some(rest) = container.strip_prefix("rustops-pg-")
        && !rest.is_empty()
        && rest.len() <= 64
        && rest
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Ok(PostgresMode::Dedicated);
    }
    Err(RpcError {
        code: RpcErrorCode::PolicyDenied,
        message: format!("container '{container}' is not a RustOps-managed PostgreSQL server"),
    })
}

/// Validates a backup filename under `/srv/rustops/infra/postgres/backups/`.
pub fn validate_backup_filename(filename: &str) -> Result<(), RpcError> {
    if filename.len() < 5
        || filename.len() > 160
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || !(filename.ends_with(".dump") || filename.ends_with(".sql"))
        || !filename
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!(
                "invalid backup filename '{filename}' (expected alphanumeric .dump or .sql filename)"
            ),
        });
    }
    Ok(())
}

/// Generates the Compose manifest for the single shared PostgreSQL container on `rustops-shared`.
/// Intentionally publishes NO host port so it never conflicts with host-installed PostgreSQL.
pub fn build_shared_postgres_compose() -> String {
    build_postgres_compose(SHARED_POSTGRES_HOST, SHARED_POSTGRES_VOLUME, "128MB", 100)
}

/// Generates the Compose manifest for a dedicated per-project PostgreSQL container.
pub fn build_dedicated_postgres_compose(project_slug: &str) -> String {
    let container = dedicated_pg_container_name(project_slug);
    let volume = dedicated_pg_volume_name(project_slug);
    build_postgres_compose(&container, &volume, "64MB", 60)
}

fn build_postgres_compose(
    container_name: &str,
    volume_name: &str,
    shared_buffers: &str,
    max_connections: u16,
) -> String {
    format!(
        "services:\n  postgres:\n    image: postgres:16-alpine\n    container_name: {container_name}\n    restart: unless-stopped\n    command:\n      - postgres\n      - -c\n      - shared_buffers={shared_buffers}\n      - -c\n      - max_connections={max_connections}\n      - -c\n      - work_mem=4MB\n    env_file:\n      - .env\n    environment:\n      - POSTGRES_USER={SHARED_POSTGRES_ADMIN_USER}\n      - POSTGRES_DB=postgres\n    volumes:\n      - {volume_name}:/var/lib/postgresql/data\n    networks:\n      {SHARED_DOCKER_NETWORK}:\n        aliases:\n          - {container_name}\n    healthcheck:\n      test: [\"CMD-SHELL\", \"pg_isready -U {SHARED_POSTGRES_ADMIN_USER} -d postgres\"]\n      interval: 5s\n      timeout: 3s\n      retries: 12\n\nvolumes:\n  {volume_name}:\n    name: {volume_name}\n\nnetworks:\n  {SHARED_DOCKER_NETWORK}:\n    external: true\n"
    )
}

/// Ensures the shared PostgreSQL container + `rustops-shared` network are running, then returns a fresh snapshot.
pub async fn ensure_shared_postgres_server(
    policy: &PolicyEngine,
) -> Result<InfraSnapshot, RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "shared postgres start denied in strict-deny fallback mode".to_owned(),
        });
    }
    let lock = POSTGRES_LOCK.get_or_init(|| Mutex::new(()));
    {
        let _guard = lock.lock().await;
        let _ = ensure_shared_network().await?;
        let infra_dir = resolve_shared_postgres_dir(policy);
        let _ = start_postgres_compose(
            &infra_dir,
            SHARED_POSTGRES_COMPOSE_PROJECT,
            SHARED_POSTGRES_HOST,
            &build_shared_postgres_compose(),
        )
        .await?;
        wait_for_postgres_ready(SHARED_POSTGRES_HOST).await?;
    }
    inspect_infra_snapshot(policy).await
}

/// Ensures the target PostgreSQL container (shared or dedicated) is running on `rustops-shared`
/// and idempotently provisions an isolated database and role for the requested project.
pub async fn provision_postgres(
    policy: &PolicyEngine,
    req: ProvisionPostgresRequest<'_>,
) -> Result<ProvisionPostgresOutput, RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "postgres provisioning denied in strict-deny fallback mode".to_owned(),
        });
    }

    if req.project_slug.is_empty()
        || req.project_slug.len() > 96
        || !req
            .project_slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "project_slug must be alphanumeric with '-' or '_'".to_owned(),
        });
    }
    validate_pg_ident(req.db_name, "db_name")?;
    validate_pg_ident(req.db_user, "db_user")?;
    validate_pg_password(req.db_password)?;

    let lock = POSTGRES_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().await;

    let created_net = ensure_shared_network().await?;

    let (infra_dir, compose_project, container_name, compose_yaml) = match req.mode {
        PostgresMode::Shared => (
            resolve_shared_postgres_dir(policy),
            SHARED_POSTGRES_COMPOSE_PROJECT.to_owned(),
            SHARED_POSTGRES_HOST.to_owned(),
            build_shared_postgres_compose(),
        ),
        PostgresMode::Dedicated => {
            let cname = dedicated_pg_container_name(req.project_slug);
            (
                resolve_dedicated_postgres_dir(policy, req.project_slug),
                format!("rustops-infra-pg-{}", req.project_slug),
                cname,
                build_dedicated_postgres_compose(req.project_slug),
            )
        }
    };

    let (superuser_pw, created_server) =
        start_postgres_compose(&infra_dir, &compose_project, &container_name, &compose_yaml)
            .await?;

    wait_for_postgres_ready(&container_name).await?;

    // 1. Ensure role exists and password matches the encrypted SecretRepo credential.
    let role_exists_sql = format!(
        "SELECT 1 FROM pg_roles WHERE rolname = '{}';\n",
        req.db_user
    );
    let role_exists = exec_psql(&container_name, &superuser_pw, &role_exists_sql)
        .await?
        .trim()
        == "1";
    let role_sql = if role_exists {
        format!(
            "ALTER ROLE \"{}\" WITH LOGIN PASSWORD '{}';\n",
            req.db_user, req.db_password
        )
    } else {
        format!(
            "CREATE ROLE \"{}\" WITH LOGIN PASSWORD '{}';\n",
            req.db_user, req.db_password
        )
    };
    exec_psql(&container_name, &superuser_pw, &role_sql).await?;

    // 2. Ensure project database exists (top-level statement; cannot run inside DO block).
    let db_exists_sql = format!(
        "SELECT 1 FROM pg_database WHERE datname = '{}';\n",
        req.db_name
    );
    let db_exists = exec_psql(&container_name, &superuser_pw, &db_exists_sql)
        .await?
        .trim()
        == "1";
    let created_database = !db_exists;
    if !db_exists {
        let create_db_sql = format!(
            "CREATE DATABASE \"{}\" OWNER \"{}\";\n",
            req.db_name, req.db_user
        );
        exec_psql(&container_name, &superuser_pw, &create_db_sql).await?;
    }

    // 3. Enforce strict inter-project isolation on PostgreSQL.
    let grant_sql = format!(
        "REVOKE ALL ON DATABASE \"{0}\" FROM PUBLIC;\nGRANT ALL PRIVILEGES ON DATABASE \"{0}\" TO \"{1}\";\n",
        req.db_name, req.db_user
    );
    exec_psql(&container_name, &superuser_pw, &grant_sql).await?;

    let mode_label = req.mode.as_str();
    let detail = format!(
        "{mode_label} postgres ready (host={container_name}:{SHARED_POSTGRES_PORT}, db={}, user={}, created_network={created_net}, started_server={created_server}, created_db={created_database})",
        req.db_name, req.db_user
    );

    Ok(ProvisionPostgresOutput {
        host: container_name,
        port: SHARED_POSTGRES_PORT,
        database: req.db_name.to_owned(),
        username: req.db_user.to_owned(),
        created_server,
        created_database,
        detail,
    })
}

/// Inspects `rustops-shared`, `rustops-postgres`, any dedicated `rustops-pg-*` servers, and saved backups.
pub async fn inspect_infra_snapshot(policy: &PolicyEngine) -> Result<InfraSnapshot, RpcError> {
    let network = inspect_shared_network().await;

    let shared_dir = resolve_shared_postgres_dir(policy);
    let shared_postgres = inspect_pg_server(
        SHARED_POSTGRES_HOST,
        SHARED_POSTGRES_VOLUME,
        PostgresMode::Shared,
        None,
        &shared_dir,
    )
    .await;

    let mut dedicated_postgres = Vec::new();
    let dedicated_names = list_dedicated_pg_containers().await;
    for cname in dedicated_names {
        let slug = cname.strip_prefix("rustops-pg-").map(ToOwned::to_owned);
        let dir = slug
            .as_deref()
            .map(|s| resolve_dedicated_postgres_dir(policy, s))
            .unwrap_or_else(|| resolve_infra_root(policy).join("postgres-dedicated"));
        let vol = slug
            .as_deref()
            .map(dedicated_pg_volume_name)
            .unwrap_or_else(|| "rustops_pg".to_owned());
        dedicated_postgres
            .push(inspect_pg_server(&cname, &vol, PostgresMode::Dedicated, slug, &dir).await);
    }

    let backup_dir = resolve_pg_backup_dir(policy);
    let backups = list_pg_backups(&backup_dir);
    let sqlite_volumes = list_sqlite_volumes().await;
    let sqlite_backup_dir = resolve_sqlite_backup_dir(policy);
    let sqlite_backups = list_sqlite_backups(&sqlite_backup_dir);

    Ok(InfraSnapshot {
        network,
        shared_postgres,
        dedicated_postgres,
        backups,
        backup_dir: backup_dir.display().to_string(),
        sqlite_volumes,
        sqlite_backups,
        sqlite_backup_dir: sqlite_backup_dir.display().to_string(),
    })
}

/// Runs an online `pg_dump -Fc` for a managed PostgreSQL database and saves it under
/// `<infra_root>/postgres/backups/` with `0640` permissions so `rustops-server` can stream downloads.
pub async fn backup_postgres_database(
    policy: &PolicyEngine,
    container_name: &str,
    db_name: &str,
) -> Result<PostgresBackupInfo, RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "postgres backup denied in strict-deny fallback mode".to_owned(),
        });
    }
    let mode = validate_managed_pg_container(container_name)?;
    validate_pg_ident(db_name, "db_name")?;

    let infra_dir = resolve_dir_for_container(policy, container_name, mode);
    let superuser_pw = read_existing_superuser_password(&infra_dir)?;

    let backup_dir = resolve_pg_backup_dir(policy);
    fs::create_dir_all(&backup_dir).map_err(io_err)?;
    let _ = fs::set_permissions(&backup_dir, fs::Permissions::from_mode(0o750));

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let filename = format!("{container_name}__{db_name}__{ts}.dump");
    validate_backup_filename(&filename)?;
    let dest_path = backup_dir.join(&filename);
    let tmp_path = backup_dir.join(format!(".{filename}.tmp"));

    let out = docker_command()
        .env("PGPASSWORD", &superuser_pw)
        .args([
            "exec",
            "-e",
            "PGPASSWORD",
            container_name,
            "pg_dump",
            "-U",
            SHARED_POSTGRES_ADMIN_USER,
            "-Fc",
            db_name,
        ])
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed executing pg_dump: {err}"),
        })?;

    if !out.status.success() {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "pg_dump failed for '{db_name}' in '{container_name}' (exit {:?})",
                out.status.code()
            ),
        });
    }

    let size_bytes = out.stdout.len() as u64;
    let sha256_hex = sha256_hex(&out.stdout);

    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o640)
            .open(&tmp_path)
            .map_err(io_err)?;
        f.write_all(&out.stdout).map_err(io_err)?;
        f.sync_all().map_err(io_err)?;
    }
    fs::rename(&tmp_path, &dest_path).map_err(io_err)?;
    let _ = fs::set_permissions(&dest_path, fs::Permissions::from_mode(0o640));

    Ok(PostgresBackupInfo {
        filename,
        db_name: db_name.to_owned(),
        container_name: container_name.to_owned(),
        size_bytes,
        sha256_hex,
        created_at: format!("{ts}"),
    })
}

/// Restores a saved `.dump` (custom format) or `.sql` backup into a managed PostgreSQL database.
pub async fn restore_postgres_database(
    policy: &PolicyEngine,
    container_name: &str,
    db_name: &str,
    backup_filename: &str,
    target_role: Option<&str>,
) -> Result<String, RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "postgres restore denied in strict-deny fallback mode".to_owned(),
        });
    }
    let mode = validate_managed_pg_container(container_name)?;
    validate_pg_ident(db_name, "db_name")?;
    validate_backup_filename(backup_filename)?;
    if let Some(role) = target_role {
        validate_pg_ident(role, "target_role")?;
    }

    let backup_dir = resolve_pg_backup_dir(policy);
    let backup_path = backup_dir.join(backup_filename);
    let meta = fs::symlink_metadata(&backup_path).map_err(|_| RpcError {
        code: RpcErrorCode::NotFound,
        message: format!("backup file '{backup_filename}' not found"),
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "backup target must be a regular file".to_owned(),
        });
    }
    let payload = fs::read(&backup_path).map_err(io_err)?;

    let infra_dir = resolve_dir_for_container(policy, container_name, mode);
    let superuser_pw = read_existing_superuser_password(&infra_dir)?;

    let mut child = if backup_filename.ends_with(".sql") {
        docker_command()
            .env("PGPASSWORD", &superuser_pw)
            .args([
                "exec",
                "-i",
                "-e",
                "PGPASSWORD",
                container_name,
                "psql",
                "-U",
                SHARED_POSTGRES_ADMIN_USER,
                "-d",
                db_name,
                "-v",
                "ON_ERROR_STOP=1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    } else {
        docker_command()
            .env("PGPASSWORD", &superuser_pw)
            .args([
                "exec",
                "-i",
                "-e",
                "PGPASSWORD",
                container_name,
                "pg_restore",
                "-U",
                SHARED_POSTGRES_ADMIN_USER,
                "-d",
                db_name,
                "--clean",
                "--if-exists",
                "--no-owner",
                "--no-privileges",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    }
    .map_err(|err| RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!("failed spawning postgres restore command: {err}"),
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&payload).await.map_err(io_err)?;
        stdin.shutdown().await.map_err(io_err)?;
    }

    let out = child.wait_with_output().await.map_err(io_err)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let snippet: String = stderr.trim().chars().take(400).collect();
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "restore into '{db_name}' failed (exit {:?}): {snippet}",
                out.status.code()
            ),
        });
    }

    if let Some(role) = target_role {
        reassign_public_ownership(container_name, &superuser_pw, db_name, role).await?;
    }

    Ok(format!(
        "restored '{backup_filename}' ({} bytes) into {container_name}/{db_name}",
        payload.len()
    ))
}

/// Deletes a saved PostgreSQL backup file from `<infra_root>/postgres/backups/`.
pub fn delete_postgres_backup(policy: &PolicyEngine, filename: &str) -> Result<(), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "postgres backup delete denied in strict-deny fallback mode".to_owned(),
        });
    }
    validate_backup_filename(filename)?;
    let backup_path = resolve_pg_backup_dir(policy).join(filename);
    let meta = fs::symlink_metadata(&backup_path).map_err(|_| RpcError {
        code: RpcErrorCode::NotFound,
        message: format!("backup file '{filename}' not found"),
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "backup target must be a regular file".to_owned(),
        });
    }
    fs::remove_file(&backup_path).map_err(io_err)?;
    Ok(())
}

/// Validates a staged PostgreSQL `.dump` or `.sql` upload, archives it in the backup directory,
/// and restores it into the target managed PostgreSQL database.
pub async fn import_postgres_backup(
    policy: &PolicyEngine,
    staged_path: &str,
    container_name: &str,
    db_name: &str,
    target_role: Option<&str>,
    original_filename: Option<&str>,
) -> Result<(String, String), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "postgres import denied in strict-deny fallback mode".to_owned(),
        });
    }
    validate_managed_pg_container(container_name)?;
    validate_pg_ident(db_name, "db_name")?;
    if let Some(role) = target_role {
        validate_pg_ident(role, "target_role")?;
    }

    let canonical = validate_staged_upload_file(policy, staged_path)?;
    let payload = fs::read(&canonical).map_err(io_err)?;
    if payload.is_empty() {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "uploaded PostgreSQL backup file is empty".to_owned(),
        });
    }

    let is_sql = match original_filename.map(|s| s.to_ascii_lowercase()) {
        Some(ref name) if name.ends_with(".sql") => true,
        Some(ref name) if name.ends_with(".dump") => false,
        _ => !payload.starts_with(PG_DUMP_MAGIC_HEADER),
    };
    validate_pg_upload_payload(&payload, is_sql)?;

    let backup_dir = resolve_pg_backup_dir(policy);
    fs::create_dir_all(&backup_dir).map_err(io_err)?;
    let _ = fs::set_permissions(&backup_dir, fs::Permissions::from_mode(0o750));

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let ext = if is_sql { "sql" } else { "dump" };
    let saved_name = format!("{container_name}__{db_name}__upload_{ts}.{ext}");
    validate_backup_filename(&saved_name)?;
    let dest_path = backup_dir.join(&saved_name);
    let tmp_path = backup_dir.join(format!(".{saved_name}.tmp"));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o640)
            .open(&tmp_path)
            .map_err(io_err)?;
        f.write_all(&payload).map_err(io_err)?;
        f.sync_all().map_err(io_err)?;
    }
    fs::rename(&tmp_path, &dest_path).map_err(io_err)?;
    let _ = fs::set_permissions(&dest_path, fs::Permissions::from_mode(0o640));

    let detail =
        restore_postgres_database(policy, container_name, db_name, &saved_name, target_role)
            .await?;
    Ok((saved_name, detail))
}

/// Dumps an external PostgreSQL database using an ephemeral `postgres:16-alpine` container on
/// `rustops-shared` and saves the `.dump` snapshot under `<infra_root>/postgres/backups/`.
pub async fn dump_external_postgres(
    policy: &PolicyEngine,
    external_url: &str,
    label: &str,
) -> Result<PostgresBackupInfo, RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "external postgres dump denied in strict-deny fallback mode".to_owned(),
        });
    }
    let clean_url = validate_external_postgres_url(external_url)?;
    let clean_label = sanitize_backup_label(label);
    let _ = ensure_shared_network().await;

    let out = docker_command()
        .env("PGURL", clean_url)
        .args([
            "run",
            "--rm",
            "--network",
            SHARED_DOCKER_NETWORK,
            "-e",
            "PGURL",
            "postgres:16-alpine",
            "sh",
            "-lc",
            "pg_dump -Fc \"$PGURL\"",
        ])
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed executing external pg_dump: {err}"),
        })?;

    if !out.status.success() {
        let stderr = redact_log_line(
            &String::from_utf8_lossy(&out.stderr),
            &[clean_url.to_owned()],
        );
        let snippet: String = stderr.trim().chars().take(400).collect();
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "external pg_dump failed (exit {:?}): {snippet}",
                out.status.code()
            ),
        });
    }

    if !out.stdout.starts_with(PG_DUMP_MAGIC_HEADER) {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: "external pg_dump did not return a valid PGDMP archive".to_owned(),
        });
    }

    let backup_dir = resolve_pg_backup_dir(policy);
    fs::create_dir_all(&backup_dir).map_err(io_err)?;
    let _ = fs::set_permissions(&backup_dir, fs::Permissions::from_mode(0o750));

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let filename = format!("external__{clean_label}__{ts}.dump");
    validate_backup_filename(&filename)?;
    let dest_path = backup_dir.join(&filename);
    let tmp_path = backup_dir.join(format!(".{filename}.tmp"));
    let size_bytes = out.stdout.len() as u64;
    let sha256_hex = sha256_hex(&out.stdout);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o640)
            .open(&tmp_path)
            .map_err(io_err)?;
        f.write_all(&out.stdout).map_err(io_err)?;
        f.sync_all().map_err(io_err)?;
    }
    fs::rename(&tmp_path, &dest_path).map_err(io_err)?;
    let _ = fs::set_permissions(&dest_path, fs::Permissions::from_mode(0o640));

    Ok(PostgresBackupInfo {
        filename,
        db_name: clean_label,
        container_name: "external".to_owned(),
        size_bytes,
        sha256_hex,
        created_at: format!("{ts}"),
    })
}

/// Restores a saved `.dump` or `.sql` backup into an external PostgreSQL database using an
/// ephemeral `postgres:16-alpine` container (credentials passed via env var, never CLI argv).
pub async fn restore_external_postgres(
    policy: &PolicyEngine,
    external_url: &str,
    backup_filename: &str,
) -> Result<String, RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "external postgres restore denied in strict-deny fallback mode".to_owned(),
        });
    }
    let clean_url = validate_external_postgres_url(external_url)?;
    validate_backup_filename(backup_filename)?;

    let backup_path = resolve_pg_backup_dir(policy).join(backup_filename);
    let meta = fs::symlink_metadata(&backup_path).map_err(|_| RpcError {
        code: RpcErrorCode::NotFound,
        message: format!("backup file '{backup_filename}' not found"),
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "backup target must be a regular file".to_owned(),
        });
    }
    let payload = fs::read(&backup_path).map_err(io_err)?;
    let _ = ensure_shared_network().await;

    let restore_cmd = if backup_filename.ends_with(".sql") {
        "psql -v ON_ERROR_STOP=1 \"$PGURL\""
    } else {
        "pg_restore --clean --if-exists --no-owner --no-privileges -d \"$PGURL\""
    };

    let mut child = docker_command()
        .env("PGURL", clean_url)
        .args([
            "run",
            "--rm",
            "-i",
            "--network",
            SHARED_DOCKER_NETWORK,
            "-e",
            "PGURL",
            "postgres:16-alpine",
            "sh",
            "-lc",
            restore_cmd,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed spawning external postgres restore: {err}"),
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&payload).await.map_err(io_err)?;
        stdin.shutdown().await.map_err(io_err)?;
    }

    let out = child.wait_with_output().await.map_err(io_err)?;
    if !out.status.success() {
        let stderr = redact_log_line(
            &String::from_utf8_lossy(&out.stderr),
            &[clean_url.to_owned()],
        );
        let snippet: String = stderr.trim().chars().take(400).collect();
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "external postgres restore failed (exit {:?}): {snippet}",
                out.status.code()
            ),
        });
    }

    Ok(format!(
        "restored '{backup_filename}' ({} bytes) into external PostgreSQL target",
        payload.len()
    ))
}

/// Safely drops a managed PostgreSQL database (with optional pre-drop backup and optional
/// removal of a dedicated `rustops-pg-<slug>` container + volume). Never removes `rustops-postgres`.
pub async fn drop_postgres_database(
    policy: &PolicyEngine,
    container_name: &str,
    db_name: &str,
    db_role: Option<&str>,
    remove_dedicated_container: bool,
    backup_first: bool,
) -> Result<(bool, Option<String>, String), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "postgres drop denied in strict-deny fallback mode".to_owned(),
        });
    }
    let mode = validate_managed_pg_container(container_name)?;
    validate_pg_ident(db_name, "db_name")?;
    if let Some(role) = db_role {
        validate_pg_ident(role, "db_role")?;
    }

    let lock = POSTGRES_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().await;

    let backup_filename = if backup_first && is_container_running(container_name).await {
        let info = backup_postgres_database(policy, container_name, db_name).await?;
        Some(info.filename)
    } else {
        None
    };

    let infra_dir = resolve_dir_for_container(policy, container_name, mode);
    if is_container_running(container_name).await {
        let superuser_pw = read_existing_superuser_password(&infra_dir)?;
        let terminate_sql = format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{db_name}' AND pid <> pg_backend_pid();\n"
        );
        let _ = exec_psql(container_name, &superuser_pw, &terminate_sql).await;
        let drop_db_sql = format!("DROP DATABASE IF EXISTS \"{db_name}\";\n");
        exec_psql(container_name, &superuser_pw, &drop_db_sql).await?;
        if let Some(role) = db_role {
            let drop_role_sql = format!("DROP ROLE IF EXISTS \"{role}\";\n");
            let _ = exec_psql(container_name, &superuser_pw, &drop_role_sql).await;
        }
    }

    let mut removed_container = false;
    if mode == PostgresMode::Dedicated && remove_dedicated_container {
        let slug = container_name
            .strip_prefix("rustops-pg-")
            .unwrap_or(container_name);
        let compose_path = infra_dir.join("compose.yml");
        if compose_path.is_file() {
            let compose_project = format!("rustops-infra-pg-{slug}");
            let out = docker_command()
                .args([
                    "compose",
                    "-p",
                    &compose_project,
                    "-f",
                    &compose_path.display().to_string(),
                    "down",
                    "-v",
                ])
                .current_dir(&infra_dir)
                .output()
                .await
                .map_err(io_err)?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(RpcError {
                    code: RpcErrorCode::RuntimeError,
                    message: format!(
                        "failed removing dedicated postgres container '{container_name}': {}",
                        stderr.trim()
                    ),
                });
            }
            removed_container = true;
            let _ = fs::remove_dir_all(&infra_dir);
        } else {
            let _ = docker_command()
                .args(["rm", "-f", container_name])
                .output()
                .await;
            let vol = dedicated_pg_volume_name(slug);
            let _ = docker_command()
                .args(["volume", "rm", "-f", &vol])
                .output()
                .await;
            removed_container = true;
        }
    }

    let detail = if removed_container {
        format!(
            "Dropped database '{db_name}' and removed dedicated server '{container_name}'{}",
            backup_filename
                .as_deref()
                .map(|f| format!(" (final backup: {f})"))
                .unwrap_or_default()
        )
    } else {
        format!(
            "Dropped database '{db_name}' from '{container_name}'{}",
            backup_filename
                .as_deref()
                .map(|f| format!(" (final backup: {f})"))
                .unwrap_or_default()
        )
    };
    Ok((removed_container, backup_filename, detail))
}

/// Snapshots a SQLite database file from a managed Docker named volume (`rustops_sqlite_<slug>`)
/// into `<infra_root>/sqlite/backups/` with `0640` permissions.
pub async fn backup_sqlite_volume(
    policy: &PolicyEngine,
    project_slug: &str,
    volume_name: &str,
    db_path: &str,
) -> Result<SqliteBackupInfo, RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "sqlite backup denied in strict-deny fallback mode".to_owned(),
        });
    }
    validate_project_slug_ident(project_slug)?;
    validate_sqlite_volume_name(volume_name)?;
    let rel_file = sqlite_rel_path_within_volume(db_path)?;

    // Best-effort WAL checkpoint inside running app container when sqlite3 is available.
    let _ = run_project_command(
        policy,
        project_slug,
        None,
        &format!(
            "if command -v sqlite3 >/dev/null 2>&1 && [ -f '{db_path}' ]; then sqlite3 '{db_path}' 'PRAGMA wal_checkpoint(TRUNCATE);'; fi"
        ),
        Some(15),
    )
    .await;

    let out = docker_command()
        .args([
            "run",
            "--rm",
            "-v",
            &format!("{volume_name}:/vol:ro"),
            "alpine:3",
            "sh",
            "-c",
            "if [ ! -f \"/vol/$1\" ]; then echo 'SQLITE_FILE_MISSING' >&2; exit 44; fi; cat \"/vol/$1\"",
            "--",
            &rel_file,
        ])
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed reading sqlite volume '{volume_name}': {err}"),
        })?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.code() == Some(44) || stderr.contains("SQLITE_FILE_MISSING") {
            return Err(RpcError {
                code: RpcErrorCode::NotFound,
                message: format!(
                    "SQLite database file '{rel_file}' was not found inside volume '{volume_name}'"
                ),
            });
        }
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "failed backing up sqlite volume '{volume_name}': {}",
                stderr.trim()
            ),
        });
    }

    validate_sqlite_magic(&out.stdout)?;

    let backup_dir = resolve_sqlite_backup_dir(policy);
    fs::create_dir_all(&backup_dir).map_err(io_err)?;
    let _ = fs::set_permissions(&backup_dir, fs::Permissions::from_mode(0o750));

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let filename = format!("{project_slug}__{volume_name}__{ts}.db");
    validate_sqlite_backup_filename(&filename)?;
    let dest_path = backup_dir.join(&filename);
    let tmp_path = backup_dir.join(format!(".{filename}.tmp"));
    let size_bytes = out.stdout.len() as u64;
    let sha256_hex = sha256_hex(&out.stdout);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o640)
            .open(&tmp_path)
            .map_err(io_err)?;
        f.write_all(&out.stdout).map_err(io_err)?;
        f.sync_all().map_err(io_err)?;
    }
    fs::rename(&tmp_path, &dest_path).map_err(io_err)?;
    let _ = fs::set_permissions(&dest_path, fs::Permissions::from_mode(0o640));

    Ok(SqliteBackupInfo {
        filename,
        project_slug: project_slug.to_owned(),
        volume_name: volume_name.to_owned(),
        size_bytes,
        sha256_hex,
        created_at: format!("{ts}"),
    })
}

/// Atomically installs a staged uploaded `.db` / `.sqlite` file into the project's named SQLite
/// Docker volume, stopping the app briefly (if running), saving a pre-overwrite snapshot, clearing
/// stale `-wal`/`-shm` sidecars, and restarting the app.
pub async fn import_sqlite_database(
    policy: &PolicyEngine,
    project_slug: &str,
    volume_name: &str,
    db_path: &str,
    staged_path: &str,
) -> Result<(Option<String>, String), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "sqlite import denied in strict-deny fallback mode".to_owned(),
        });
    }
    validate_project_slug_ident(project_slug)?;
    validate_sqlite_volume_name(volume_name)?;
    let canonical = validate_staged_upload_file(policy, staged_path)?;
    let payload = fs::read(&canonical).map_err(io_err)?;
    install_sqlite_bytes_into_volume(policy, project_slug, volume_name, db_path, &payload).await
}

/// Restores a saved SQLite backup from `<infra_root>/sqlite/backups/` into the project's named volume.
pub async fn restore_sqlite_backup(
    policy: &PolicyEngine,
    project_slug: &str,
    volume_name: &str,
    db_path: &str,
    backup_filename: &str,
) -> Result<(Option<String>, String), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "sqlite restore denied in strict-deny fallback mode".to_owned(),
        });
    }
    validate_project_slug_ident(project_slug)?;
    validate_sqlite_volume_name(volume_name)?;
    validate_sqlite_backup_filename(backup_filename)?;

    let backup_path = resolve_sqlite_backup_dir(policy).join(backup_filename);
    let meta = fs::symlink_metadata(&backup_path).map_err(|_| RpcError {
        code: RpcErrorCode::NotFound,
        message: format!("SQLite backup file '{backup_filename}' not found"),
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "backup target must be a regular file".to_owned(),
        });
    }
    let payload = fs::read(&backup_path).map_err(io_err)?;
    install_sqlite_bytes_into_volume(policy, project_slug, volume_name, db_path, &payload).await
}

/// Deletes a saved SQLite backup file from `<infra_root>/sqlite/backups/`.
pub fn delete_sqlite_backup(policy: &PolicyEngine, filename: &str) -> Result<(), RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "sqlite backup delete denied in strict-deny fallback mode".to_owned(),
        });
    }
    validate_sqlite_backup_filename(filename)?;
    let backup_path = resolve_sqlite_backup_dir(policy).join(filename);
    let meta = fs::symlink_metadata(&backup_path).map_err(|_| RpcError {
        code: RpcErrorCode::NotFound,
        message: format!("SQLite backup file '{filename}' not found"),
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "backup target must be a regular file".to_owned(),
        });
    }
    fs::remove_file(&backup_path).map_err(io_err)?;
    Ok(())
}

async fn install_sqlite_bytes_into_volume(
    policy: &PolicyEngine,
    project_slug: &str,
    volume_name: &str,
    db_path: &str,
    payload: &[u8],
) -> Result<(Option<String>, String), RpcError> {
    validate_sqlite_magic(payload)?;
    let rel_file = sqlite_rel_path_within_volume(db_path)?;

    // Stop active project stack briefly so SQLite file descriptors/WAL are closed cleanly.
    let stopped_project =
        deploy::execute_project_lifecycle(policy, project_slug, ServiceActionKind::Stop, None)
            .await
            .is_ok();

    let install_res: Result<(Option<String>, String), RpcError> = async {
        // Ensure named Docker volume exists (works even before first project deploy).
        let create_vol = docker_command()
            .args(["volume", "create", volume_name])
            .output()
            .await
            .map_err(io_err)?;
        if !create_vol.status.success() {
            let stderr = String::from_utf8_lossy(&create_vol.stderr);
            return Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!(
                    "failed ensuring docker volume '{volume_name}': {}",
                    stderr.trim()
                ),
            });
        }

        // Best-effort snapshot of existing SQLite file before overwriting.
        let pre_backup = backup_sqlite_volume(policy, project_slug, volume_name, db_path)
            .await
            .ok()
            .map(|b| b.filename);

        let mut child = docker_command()
            .args([
                "run",
                "--rm",
                "-i",
                "-v",
                &format!("{volume_name}:/vol"),
                "alpine:3",
                "sh",
                "-c",
                "mkdir -p \"$(dirname \"/vol/$1\")\" && cat > \"/vol/$1.tmp\" && mv -f \"/vol/$1.tmp\" \"/vol/$1\" && chmod 0666 \"/vol/$1\" && rm -f \"/vol/$1-wal\" \"/vol/$1-shm\"",
                "--",
                &rel_file,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("failed spawning sqlite volume writer: {err}"),
            })?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(payload).await.map_err(io_err)?;
            stdin.shutdown().await.map_err(io_err)?;
        }

        let out = child.wait_with_output().await.map_err(io_err)?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!(
                    "failed writing sqlite database into '{volume_name}/{rel_file}': {}",
                    stderr.trim()
                ),
            });
        }

        let detail = format!(
            "Installed SQLite database ({} bytes) into {volume_name}:{db_path}{}",
            payload.len(),
            pre_backup
                .as_deref()
                .map(|f| format!(" (previous file backed up to {f})"))
                .unwrap_or_default()
        );
        Ok((pre_backup, detail))
    }
    .await;

    if stopped_project {
        let _ =
            deploy::execute_project_lifecycle(policy, project_slug, ServiceActionKind::Start, None)
                .await;
    }

    install_res
}

async fn reassign_public_ownership(
    container_name: &str,
    superuser_pw: &str,
    db_name: &str,
    target_role: &str,
) -> Result<(), RpcError> {
    let sql = format!(
        "GRANT ALL ON SCHEMA public TO \"{role}\";\n\
         ALTER SCHEMA public OWNER TO \"{role}\";\n\
         DO $$\n\
         DECLARE r RECORD;\n\
         BEGIN\n\
           FOR r IN SELECT tablename FROM pg_tables WHERE schemaname = 'public' LOOP\n\
             EXECUTE format('ALTER TABLE public.%I OWNER TO %I', r.tablename, '{role}');\n\
           END LOOP;\n\
           FOR r IN SELECT sequencename FROM pg_sequences WHERE schemaname = 'public' LOOP\n\
             EXECUTE format('ALTER SEQUENCE public.%I OWNER TO %I', r.sequencename, '{role}');\n\
           END LOOP;\n\
           FOR r IN SELECT viewname FROM pg_views WHERE schemaname = 'public' LOOP\n\
             EXECUTE format('ALTER VIEW public.%I OWNER TO %I', r.viewname, '{role}');\n\
           END LOOP;\n\
           FOR r IN SELECT matviewname FROM pg_matviews WHERE schemaname = 'public' LOOP\n\
             EXECUTE format('ALTER MATERIALIZED VIEW public.%I OWNER TO %I', r.matviewname, '{role}');\n\
           END LOOP;\n\
         END $$;\n",
        role = target_role
    );
    exec_psql_on_db(container_name, superuser_pw, db_name, &sql).await?;
    Ok(())
}

pub fn validate_sqlite_volume_name(vol_name: &str) -> Result<(), RpcError> {
    if !vol_name.starts_with("rustops_sqlite_")
        || vol_name.len() < 16
        || vol_name.len() > 63
        || !vol_name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!(
                "invalid sqlite volume name '{vol_name}' (must start with 'rustops_sqlite_')"
            ),
        });
    }
    Ok(())
}

pub fn validate_sqlite_backup_filename(filename: &str) -> Result<(), RpcError> {
    if filename.len() < 5
        || filename.len() > 160
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || !(filename.ends_with(".db")
            || filename.ends_with(".sqlite")
            || filename.ends_with(".sqlite3"))
        || !filename
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!(
                "invalid sqlite backup filename '{filename}' (expected alphanumeric .db/.sqlite/.sqlite3 filename)"
            ),
        });
    }
    Ok(())
}

pub fn validate_external_postgres_url(url: &str) -> Result<&str, RpcError> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://"))
        || trimmed.len() < 16
        || trimmed.len() > 1024
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "external_url must be a valid single-line postgres:// or postgresql:// URL"
                .to_owned(),
        });
    }
    Ok(trimmed)
}

pub fn validate_sqlite_magic(bytes: &[u8]) -> Result<(), RpcError> {
    if bytes.len() < 100 || !bytes.starts_with(SQLITE_MAGIC_HEADER) {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "file is not a valid SQLite 3 database (missing 'SQLite format 3' header)"
                .to_owned(),
        });
    }
    Ok(())
}

pub fn validate_pg_upload_payload(bytes: &[u8], is_sql: bool) -> Result<(), RpcError> {
    if bytes.is_empty() {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "uploaded PostgreSQL backup file is empty".to_owned(),
        });
    }
    if is_sql {
        if bytes.contains(&0) || std::str::from_utf8(bytes).is_err() {
            return Err(RpcError {
                code: RpcErrorCode::InvalidRequest,
                message: "uploaded .sql file must be valid UTF-8 text without NUL bytes".to_owned(),
            });
        }
    } else if !bytes.starts_with(PG_DUMP_MAGIC_HEADER) {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "uploaded .dump file is not a valid PostgreSQL custom archive (missing PGDMP header)"
                .to_owned(),
        });
    }
    Ok(())
}

fn validate_project_slug_ident(slug: &str) -> Result<(), RpcError> {
    if slug.is_empty()
        || slug.len() > 96
        || !slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "project_slug must be alphanumeric with '-' or '_'".to_owned(),
        });
    }
    Ok(())
}

fn sqlite_rel_path_within_volume(db_path: &str) -> Result<String, RpcError> {
    let mount_dir = validate_sqlite_container_path(db_path).map_err(|msg| RpcError {
        code: RpcErrorCode::InvalidRequest,
        message: msg,
    })?;
    let trimmed = db_path.trim();
    let rel = trimmed
        .strip_prefix(&mount_dir)
        .unwrap_or("")
        .trim_start_matches('/');
    if rel.is_empty() || rel.contains('/') || rel.contains("..") {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!("invalid sqlite database filename in path '{db_path}'"),
        });
    }
    Ok(rel.to_owned())
}

fn sanitize_backup_label(label: &str) -> String {
    let clean: String = label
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
    let truncated: String = trimmed.chars().take(48).collect();
    if truncated.is_empty() {
        "db".to_owned()
    } else {
        truncated
    }
}

fn validate_staged_upload_file(policy: &PolicyEngine, raw_path: &str) -> Result<PathBuf, RpcError> {
    let mut allowed_roots = policy.config().discovery.allow_scan_roots.clone();
    let default_staging = PathBuf::from(DEFAULT_STAGING_ROOT);
    if !allowed_roots.iter().any(|r| r == &default_staging) {
        allowed_roots.push(default_staging);
    }
    let canonical = policy.validate_path_within_roots(Path::new(raw_path), &allowed_roots)?;
    let meta = fs::symlink_metadata(&canonical).map_err(|_| RpcError {
        code: RpcErrorCode::NotFound,
        message: format!("staged upload '{}' not found", canonical.display()),
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "staged upload path must be a regular file".to_owned(),
        });
    }
    if meta.len() > MAX_IMPORT_BYTES {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!(
                "staged upload exceeds maximum size of {} bytes",
                MAX_IMPORT_BYTES
            ),
        });
    }
    Ok(canonical)
}

/// Runs an in-container command (such as database migrations) inside a deployed project's Compose service.
pub async fn run_project_command(
    policy: &PolicyEngine,
    project_slug: &str,
    service: Option<&str>,
    command: &str,
    timeout_secs: Option<u32>,
) -> Result<RunProjectCommandOutput, RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "project command execution denied in strict-deny fallback mode".to_owned(),
        });
    }
    if project_slug.is_empty()
        || project_slug.len() > 96
        || !project_slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "project_slug must be alphanumeric with '-' or '_'".to_owned(),
        });
    }
    let cmd = command.trim();
    if cmd.is_empty() || cmd.len() > 512 || cmd.contains('\0') || cmd.contains(['\n', '\r']) {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "command must be a non-empty single line (max 512 chars)".to_owned(),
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
                "project '{project_slug}' has no active release at '{}'",
                current_dir.display()
            ),
        });
    }

    let cf_rel = deploy::find_active_compose_file(&current_dir).ok_or_else(|| RpcError {
        code: RpcErrorCode::NotFound,
        message: format!("no compose file found in active release for '{project_slug}'"),
    })?;
    let cf_path = current_dir.join(&cf_rel);
    let content = fs::read_to_string(&cf_path).map_err(io_err)?;
    let services = deploy::extract_compose_services(&content);
    let target_service = match service.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => {
            if !services.is_empty() && !services.iter().any(|cand| cand == s) {
                return Err(RpcError {
                    code: RpcErrorCode::InvalidRequest,
                    message: format!(
                        "service '{s}' not found in compose stack ({})",
                        services.join(", ")
                    ),
                });
            }
            s.to_owned()
        }
        None => {
            if services.is_empty() {
                "app".to_owned()
            } else {
                ["app", "web", "api"]
                    .iter()
                    .find_map(|pref| services.iter().find(|s| s.as_str() == *pref).cloned())
                    .unwrap_or_else(|| services[0].clone())
            }
        }
    };

    let compose_project = format!("rustops-{project_slug}");
    let timeout = Duration::from_secs(u64::from(timeout_secs.unwrap_or(120).clamp(5, 300)));

    let fut = docker_command()
        .args([
            "compose",
            "-p",
            &compose_project,
            "-f",
            &cf_path.display().to_string(),
            "exec",
            "-T",
            &target_service,
            "sh",
            "-lc",
            cmd,
        ])
        .current_dir(&current_dir)
        .output();

    let out = match tokio::time::timeout(timeout, fut).await {
        Ok(Ok(o)) => o,
        Ok(Err(err)) => {
            return Err(RpcError {
                code: RpcErrorCode::RuntimeError,
                message: format!("failed executing compose command: {err}"),
            });
        }
        Err(_) => {
            return Err(RpcError {
                code: RpcErrorCode::Timeout,
                message: format!("project command timed out after {}s", timeout.as_secs()),
            });
        }
    };

    Ok(RunProjectCommandOutput {
        exit_code: out.status.code().unwrap_or(-1),
        stdout: truncate_output(&String::from_utf8_lossy(&out.stdout), 32 * 1024),
        stderr: truncate_output(&String::from_utf8_lossy(&out.stderr), 32 * 1024),
        service: target_service,
    })
}

async fn start_postgres_compose(
    infra_dir: &Path,
    compose_project: &str,
    container_name: &str,
    compose_yaml: &str,
) -> Result<(String, bool), RpcError> {
    fs::create_dir_all(infra_dir).map_err(io_err)?;
    fs::set_permissions(infra_dir, fs::Permissions::from_mode(0o700)).map_err(io_err)?;

    let superuser_pw = ensure_superuser_password(infra_dir)?;
    let compose_path = infra_dir.join("compose.yml");
    deploy::validate_compose_security(compose_yaml)?;
    fs::write(&compose_path, compose_yaml).map_err(io_err)?;

    let was_running = is_container_running(container_name).await;

    let up = docker_command()
        .args([
            "compose",
            "-p",
            compose_project,
            "-f",
            &compose_path.display().to_string(),
            "up",
            "-d",
        ])
        .current_dir(infra_dir)
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed starting postgres container '{container_name}': {err}"),
        })?;
    if !up.status.success() {
        let stderr = String::from_utf8_lossy(&up.stderr);
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "docker compose up for '{container_name}' failed: {}",
                stderr.trim()
            ),
        });
    }

    Ok((superuser_pw, !was_running))
}

async fn inspect_shared_network() -> SharedNetworkStatus {
    let mut status = SharedNetworkStatus {
        name: SHARED_DOCKER_NETWORK.to_owned(),
        exists: false,
        subnet: None,
        gateway: None,
        members: Vec::new(),
    };

    let Ok(out) = docker_command()
        .args(["network", "inspect", SHARED_DOCKER_NETWORK])
        .output()
        .await
    else {
        return status;
    };
    if !out.status.success() {
        return status;
    }

    let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return status;
    };
    let Some(net) = parsed.as_array().and_then(|arr| arr.first()) else {
        return status;
    };

    status.exists = true;
    if let Some(cfg) = net
        .get("IPAM")
        .and_then(|v| v.get("Config"))
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
    {
        status.subnet = cfg
            .get("Subnet")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        status.gateway = cfg
            .get("Gateway")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
    }

    let mut ids: Vec<String> = Vec::new();
    let mut base_members: HashMap<String, (String, Option<String>)> = HashMap::new();
    if let Some(containers) = net.get("Containers").and_then(|v| v.as_object()) {
        for (cid, info) in containers {
            let name = info
                .get("Name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim_start_matches('/')
                .to_owned();
            let ipv4 = info
                .get("IPv4Address")
                .and_then(|v| v.as_str())
                .map(|s| s.split('/').next().unwrap_or(s).to_owned());
            ids.push(cid.clone());
            base_members.insert(cid.clone(), (name, ipv4));
        }
    }

    if !ids.is_empty() {
        let mut inspect_args = vec!["inspect".to_owned()];
        inspect_args.extend(ids.iter().cloned());
        if let Ok(cout) = docker_command().args(&inspect_args).output().await
            && cout.status.success()
            && let Ok(arr) = serde_json::from_slice::<Vec<serde_json::Value>>(&cout.stdout)
        {
            for c in arr {
                let cid = c
                    .get("Id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let (fallback_name, fallback_ip) = base_members
                    .remove(&cid)
                    .unwrap_or_else(|| (String::new(), None));
                let cname = c
                    .get("Name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim_start_matches('/').to_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(fallback_name);
                let cstatus = c
                    .get("State")
                    .and_then(|v| v.get("Status"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_owned();
                let net_obj = c
                    .get("NetworkSettings")
                    .and_then(|v| v.get("Networks"))
                    .and_then(|v| v.get(SHARED_DOCKER_NETWORK));
                let ipv4 = net_obj
                    .and_then(|v| v.get("IPAddress"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .or(fallback_ip);
                let mut aliases: Vec<String> = net_obj
                    .and_then(|v| v.get("Aliases"))
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                            .filter(|al| !cid.starts_with(al.as_str()))
                            .collect()
                    })
                    .unwrap_or_default();
                aliases.sort();
                aliases.dedup();
                let compose_project = c
                    .get("Config")
                    .and_then(|v| v.get("Labels"))
                    .and_then(|v| v.get("com.docker.compose.project"))
                    .and_then(|v| v.as_str());
                let project_slug = compose_project.and_then(|p| {
                    p.strip_prefix("rustops-")
                        .filter(|s| !s.starts_with("infra-"))
                        .map(ToOwned::to_owned)
                });
                status.members.push(SharedNetworkMember {
                    container_id: cid.chars().take(12).collect(),
                    container_name: cname,
                    ipv4,
                    aliases,
                    project_slug,
                    status: cstatus,
                });
            }
        }
    }

    for (cid, (name, ipv4)) in base_members {
        status.members.push(SharedNetworkMember {
            container_id: cid.chars().take(12).collect(),
            container_name: name,
            ipv4,
            aliases: Vec::new(),
            project_slug: None,
            status: "running".to_owned(),
        });
    }
    status
        .members
        .sort_by(|a, b| a.container_name.cmp(&b.container_name));
    status
}

async fn list_dedicated_pg_containers() -> Vec<String> {
    let Ok(out) = docker_command()
        .args([
            "ps",
            "-a",
            "--filter",
            "name=^/rustops-pg-",
            "--format",
            "{{.Names}}",
        ])
        .output()
        .await
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut names: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| s.starts_with("rustops-pg-"))
        .map(ToOwned::to_owned)
        .collect();
    names.sort();
    names.dedup();
    names
}

async fn inspect_pg_server(
    container_name: &str,
    volume: &str,
    mode: PostgresMode,
    project_slug: Option<String>,
    infra_dir: &Path,
) -> PostgresServerStatus {
    let running = is_container_running(container_name).await;
    let image = container_image(container_name).await;
    let mut databases = Vec::new();

    if running
        && let Ok(pw) = read_existing_superuser_password(infra_dir)
        && let Ok(rows) = exec_psql(
            container_name,
            &pw,
            "SELECT d.datname, pg_get_userbyid(d.datdba), pg_database_size(d.datname), COALESCE((SELECT count(*) FROM pg_stat_activity a WHERE a.datname = d.datname), 0) FROM pg_database d WHERE d.datistemplate = false AND d.datname <> 'postgres' ORDER BY d.datname;\n",
        )
        .await
    {
        for line in rows.lines() {
            let parts: Vec<&str> = line.split('|').collect();
            if parts.len() >= 4 {
                databases.push(PostgresDatabaseInfo {
                    name: parts[0].trim().to_owned(),
                    owner: parts[1].trim().to_owned(),
                    size_bytes: parts[2].trim().parse().unwrap_or(0),
                    active_connections: parts[3].trim().parse().unwrap_or(0),
                    container_name: container_name.to_owned(),
                    mode,
                    project_slug: project_slug.clone(),
                });
            }
        }
    }

    PostgresServerStatus {
        container_name: container_name.to_owned(),
        host: container_name.to_owned(),
        port: SHARED_POSTGRES_PORT,
        mode,
        running,
        image,
        volume: volume.to_owned(),
        project_slug,
        databases,
    }
}

fn list_pg_backups(backup_dir: &Path) -> Vec<PostgresBackupInfo> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(backup_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if validate_backup_filename(fname).is_err() {
            continue;
        }
        // Format: <container>__<db_name>__<unix_ts>.dump
        let stem = fname
            .strip_suffix(".dump")
            .or_else(|| fname.strip_suffix(".sql"))
            .unwrap_or(fname);
        let parts: Vec<&str> = stem.split("__").collect();
        let (container_name, db_name, created_at) = if parts.len() >= 3 {
            (
                parts[0].to_owned(),
                parts[1].to_owned(),
                parts[2].to_owned(),
            )
        } else {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs().to_string())
                .unwrap_or_default();
            (SHARED_POSTGRES_HOST.to_owned(), stem.to_owned(), mtime)
        };
        out.push(PostgresBackupInfo {
            filename: fname.to_owned(),
            db_name,
            container_name,
            size_bytes: meta.len(),
            sha256_hex: String::new(),
            created_at,
        });
    }
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then(a.filename.cmp(&b.filename))
    });
    out
}

fn resolve_infra_root(policy: &PolicyEngine) -> PathBuf {
    policy
        .config()
        .adopt_boundaries
        .allow_compose_roots
        .first()
        .map(|root| root.parent().unwrap_or(root).join("infra"))
        .unwrap_or_else(|| PathBuf::from("/srv/rustops/infra"))
}

fn resolve_shared_postgres_dir(policy: &PolicyEngine) -> PathBuf {
    resolve_infra_root(policy).join("postgres")
}

fn resolve_dedicated_postgres_dir(policy: &PolicyEngine, project_slug: &str) -> PathBuf {
    resolve_infra_root(policy)
        .join("postgres-dedicated")
        .join(project_slug)
}

fn resolve_dir_for_container(
    policy: &PolicyEngine,
    container_name: &str,
    mode: PostgresMode,
) -> PathBuf {
    match mode {
        PostgresMode::Shared => resolve_shared_postgres_dir(policy),
        PostgresMode::Dedicated => {
            let slug = container_name
                .strip_prefix("rustops-pg-")
                .unwrap_or(container_name);
            let direct = resolve_dedicated_postgres_dir(policy, slug);
            if direct.is_dir() {
                return direct;
            }
            let alt = resolve_dedicated_postgres_dir(policy, &slug.replace('-', "_"));
            if alt.is_dir() { alt } else { direct }
        }
    }
}

pub fn resolve_pg_backup_dir(policy: &PolicyEngine) -> PathBuf {
    resolve_shared_postgres_dir(policy).join("backups")
}

pub fn resolve_sqlite_backup_dir(policy: &PolicyEngine) -> PathBuf {
    resolve_infra_root(policy).join("sqlite").join("backups")
}

async fn list_sqlite_volumes() -> Vec<SqliteVolumeInfo> {
    let Ok(out) = docker_command()
        .args([
            "volume",
            "ls",
            "--filter",
            "name=rustops_sqlite_",
            "--format",
            "{{.Name}}",
        ])
        .output()
        .await
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut names: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| s.starts_with("rustops_sqlite_"))
        .map(ToOwned::to_owned)
        .collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .map(|volume_name| {
            let slug = volume_name
                .strip_prefix("rustops_sqlite_")
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            SqliteVolumeInfo {
                volume_name,
                project_slug: slug,
            }
        })
        .collect()
}

fn list_sqlite_backups(backup_dir: &Path) -> Vec<SqliteBackupInfo> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(backup_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if validate_sqlite_backup_filename(fname).is_err() {
            continue;
        }
        let stem = fname
            .strip_suffix(".sqlite3")
            .or_else(|| fname.strip_suffix(".sqlite"))
            .or_else(|| fname.strip_suffix(".db"))
            .unwrap_or(fname);
        let parts: Vec<&str> = stem.split("__").collect();
        let (project_slug, volume_name, created_at) = if parts.len() >= 3 {
            (
                parts[0].to_owned(),
                parts[1].to_owned(),
                parts[2].to_owned(),
            )
        } else {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs().to_string())
                .unwrap_or_default();
            (stem.to_owned(), format!("rustops_sqlite_{stem}"), mtime)
        };
        out.push(SqliteBackupInfo {
            filename: fname.to_owned(),
            project_slug,
            volume_name,
            size_bytes: meta.len(),
            sha256_hex: String::new(),
            created_at,
        });
    }
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then(a.filename.cmp(&b.filename))
    });
    out
}

fn read_existing_superuser_password(infra_dir: &Path) -> Result<String, RpcError> {
    let env_path = infra_dir.join(".env");
    let content = fs::read_to_string(&env_path).map_err(|err| RpcError {
        code: RpcErrorCode::NotFound,
        message: format!(
            "postgres credentials not found at '{}': {err}",
            env_path.display()
        ),
    })?;
    for line in content.lines() {
        if let Some(val) = line.strip_prefix("POSTGRES_PASSWORD=") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_owned());
            }
        }
    }
    Err(RpcError {
        code: RpcErrorCode::RuntimeError,
        message: format!(
            "postgres .env at '{}' is missing POSTGRES_PASSWORD",
            env_path.display()
        ),
    })
}

fn ensure_superuser_password(infra_dir: &Path) -> Result<String, RpcError> {
    let env_path = infra_dir.join(".env");
    if env_path.is_file() {
        return read_existing_superuser_password(infra_dir);
    }

    let pw = generate_alphanumeric_secret(32);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&env_path)
        .map_err(io_err)?;
    writeln!(file, "POSTGRES_PASSWORD={pw}").map_err(io_err)?;
    file.sync_all().map_err(io_err)?;
    Ok(pw)
}

fn generate_alphanumeric_secret(len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut buf = vec![0u8; len];
    OsRng.fill_bytes(&mut buf);
    buf.into_iter()
        .map(|b| ALPHABET[(b as usize) % ALPHABET.len()] as char)
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn truncate_output(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut idx = input.len() - max_bytes;
    while !input.is_char_boundary(idx) && idx < input.len() {
        idx += 1;
    }
    format!("...[truncated]...\n{}", &input[idx..])
}

async fn is_container_running(name: &str) -> bool {
    match docker_command()
        .args(["inspect", "-f", "{{.State.Running}}", name])
        .output()
        .await
    {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim() == "true",
        _ => false,
    }
}

async fn container_image(name: &str) -> Option<String> {
    let out = docker_command()
        .args(["inspect", "-f", "{{.Config.Image}}", name])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let img = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if img.is_empty() { None } else { Some(img) }
}

async fn wait_for_postgres_ready(container_name: &str) -> Result<(), RpcError> {
    for _ in 0..60 {
        let check = docker_command()
            .args([
                "exec",
                container_name,
                "pg_isready",
                "-U",
                SHARED_POSTGRES_ADMIN_USER,
                "-d",
                "postgres",
            ])
            .output()
            .await;
        if let Ok(out) = check
            && out.status.success()
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(RpcError {
        code: RpcErrorCode::Timeout,
        message: format!("postgres container '{container_name}' did not become ready within 30s"),
    })
}

async fn exec_psql(
    container_name: &str,
    superuser_pw: &str,
    sql_stdin: &str,
) -> Result<String, RpcError> {
    exec_psql_on_db(container_name, superuser_pw, "postgres", sql_stdin).await
}

async fn exec_psql_on_db(
    container_name: &str,
    superuser_pw: &str,
    db_name: &str,
    sql_stdin: &str,
) -> Result<String, RpcError> {
    // Pass PGPASSWORD via inherited env (-e PGPASSWORD with no value) and SQL via stdin so
    // neither superuser nor project passwords ever appear in process command lines.
    let mut child = docker_command()
        .env("PGPASSWORD", superuser_pw)
        .args([
            "exec",
            "-i",
            "-e",
            "PGPASSWORD",
            container_name,
            "psql",
            "-U",
            SHARED_POSTGRES_ADMIN_USER,
            "-d",
            db_name,
            "-v",
            "ON_ERROR_STOP=1",
            "-tA",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed spawning docker exec psql: {err}"),
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(sql_stdin.as_bytes())
            .await
            .map_err(io_err)?;
        stdin.shutdown().await.map_err(io_err)?;
    }

    let out = child.wait_with_output().await.map_err(io_err)?;
    if !out.status.success() {
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "psql command failed on '{container_name}' with exit {:?}",
                out.status.code()
            ),
        });
    }

    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn docker_command() -> Command {
    let runtime_home = deploy::resolve_writable_docker_home();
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
        .env("XDG_CACHE_HOME", &xdg_cache);
    cmd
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
    use rustops_protocol::PolicyConfig;

    #[test]
    fn validates_pg_identifiers_passwords_containers_and_backups() {
        assert!(validate_pg_ident("app_self_a1b2c3", "db_name").is_ok());
        assert!(validate_pg_ident("app_drive_001122", "db_user").is_ok());
        assert!(validate_pg_ident("postgres", "db_name").is_err());
        assert!(validate_pg_ident("app_", "db_name").is_err());
        assert!(validate_pg_ident("app_Self", "db_name").is_err());
        assert!(validate_pg_ident("app_self;drop", "db_name").is_err());
        assert!(validate_pg_ident(&format!("app_{}", "a".repeat(60)), "db_name").is_err());

        assert!(validate_pg_password("AbCdEfGh12345678").is_ok());
        assert!(validate_pg_password("short123").is_err());
        assert!(validate_pg_password("has_symbol!12345678").is_err());
        assert!(validate_pg_password("has'quote1234567890").is_err());

        assert_eq!(
            validate_managed_pg_container("rustops-postgres").unwrap(),
            PostgresMode::Shared
        );
        assert_eq!(
            validate_managed_pg_container("rustops-pg-drive").unwrap(),
            PostgresMode::Dedicated
        );
        assert!(validate_managed_pg_container("arbitrary-db").is_err());
        assert!(validate_managed_pg_container("rustops-pg-").is_err());

        assert!(validate_backup_filename("rustops-postgres__app_self_123456__170000.dump").is_ok());
        assert!(validate_backup_filename("../evil.dump").is_err());
        assert!(validate_backup_filename("notes.txt").is_err());
    }

    #[test]
    fn shared_and_dedicated_postgres_compose_pass_security_and_expose_no_host_port() {
        let shared = build_shared_postgres_compose();
        assert!(deploy::validate_compose_security(&shared).is_ok());
        assert!(shared.contains("container_name: rustops-postgres"));
        assert!(shared.contains("rustops-shared"));
        assert!(shared.contains("rustops_shared_pgdata"));
        assert!(
            !shared.contains("ports:"),
            "shared postgres must not bind host port 5432"
        );

        let dedicated = build_dedicated_postgres_compose("drive");
        assert!(deploy::validate_compose_security(&dedicated).is_ok());
        assert!(dedicated.contains("container_name: rustops-pg-drive"));
        assert!(dedicated.contains("rustops_pg_drive"));
        assert!(dedicated.contains("shared_buffers=64MB"));
        assert!(!dedicated.contains("ports:"));
    }

    #[tokio::test]
    async fn provision_postgres_rejects_in_strict_deny_mode() {
        let engine = PolicyEngine::new(PolicyConfig::strict_deny_default(), true);
        let err = provision_postgres(
            &engine,
            ProvisionPostgresRequest {
                project_slug: "self",
                db_name: "app_self_123456",
                db_user: "app_self_123456",
                db_password: "AbCdEfGh1234567890123456",
                mode: PostgresMode::Shared,
            },
        )
        .await
        .expect_err("strict deny must block postgres provisioning");
        assert_eq!(err.code, RpcErrorCode::PolicyDenied);
    }

    #[test]
    fn ensure_superuser_password_creates_once_and_preserves_existing() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pw1 = ensure_superuser_password(tmp.path()).expect("create pw");
        assert_eq!(pw1.len(), 32);
        assert!(pw1.chars().all(|c| c.is_ascii_alphanumeric()));

        let pw2 = ensure_superuser_password(tmp.path()).expect("read existing pw");
        assert_eq!(
            pw1, pw2,
            "existing superuser password must never be overwritten"
        );
    }

    #[test]
    fn validates_sqlite_magic_pg_payloads_and_external_urls() {
        let mut valid_sqlite = vec![0u8; 128];
        valid_sqlite[..16].copy_from_slice(SQLITE_MAGIC_HEADER);
        assert!(validate_sqlite_magic(&valid_sqlite).is_ok());
        assert!(validate_sqlite_magic(b"not a sqlite file").is_err());

        assert!(validate_pg_upload_payload(b"PGDMP\x01\x0e\x00", false).is_ok());
        assert!(validate_pg_upload_payload(b"CREATE TABLE t(id int);", false).is_err());
        assert!(validate_pg_upload_payload(b"CREATE TABLE t(id int);", true).is_ok());
        assert!(validate_pg_upload_payload(b"CREATE\0TABLE", true).is_err());

        assert!(validate_external_postgres_url("postgres://u:p@db.example.com:5432/app").is_ok());
        assert!(validate_external_postgres_url("postgresql://u:p@10.0.0.2:5432/app").is_ok());
        assert!(validate_external_postgres_url("mysql://u:p@db:3306/app").is_err());
        assert!(validate_external_postgres_url("postgres://u:p@db/app\nDROP").is_err());

        assert!(validate_sqlite_volume_name("rustops_sqlite_myapp").is_ok());
        assert!(validate_sqlite_volume_name("other_vol").is_err());
        assert!(validate_sqlite_backup_filename("myapp__rustops_sqlite_myapp__1700000.db").is_ok());
        assert!(validate_sqlite_backup_filename("../evil.db").is_err());
        assert_eq!(
            sqlite_rel_path_within_volume("/data/app.db").unwrap(),
            "app.db"
        );
    }

    #[test]
    fn delete_postgres_and_sqlite_backup_removes_regular_file_and_blocks_traversal() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut cfg = PolicyConfig::strict_deny_default();
        cfg.adopt_boundaries
            .allow_compose_roots
            .push(tmp.path().join("releases"));
        let engine = PolicyEngine::new(cfg, false);

        let pg_dir = resolve_pg_backup_dir(&engine);
        fs::create_dir_all(&pg_dir).unwrap();
        let pg_file = pg_dir.join("rustops-postgres__app_a_123456__170000.dump");
        fs::write(&pg_file, b"PGDMPtest").unwrap();
        assert!(
            delete_postgres_backup(&engine, "rustops-postgres__app_a_123456__170000.dump").is_ok()
        );
        assert!(!pg_file.exists());
        assert!(delete_postgres_backup(&engine, "../escape.dump").is_err());

        let sq_dir = resolve_sqlite_backup_dir(&engine);
        fs::create_dir_all(&sq_dir).unwrap();
        let sq_file = sq_dir.join("demo__rustops_sqlite_demo__170000.db");
        fs::write(&sq_file, b"SQLite format 3\0").unwrap();
        assert!(delete_sqlite_backup(&engine, "demo__rustops_sqlite_demo__170000.db").is_ok());
        assert!(!sq_file.exists());
    }
}
