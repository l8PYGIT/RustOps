use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use rand::RngCore;
use rand::rngs::OsRng;
use rustops_protocol::{
    RpcError, RpcErrorCode, SHARED_DOCKER_NETWORK, SHARED_POSTGRES_HOST, SHARED_POSTGRES_PORT,
};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Mutex;

use crate::deploy;
use crate::policy_engine::PolicyEngine;

const SHARED_POSTGRES_COMPOSE_PROJECT: &str = "rustops-infra-postgres";
const SHARED_POSTGRES_ADMIN_USER: &str = "rustops_admin";
const SHARED_POSTGRES_VOLUME: &str = "rustops_shared_pgdata";

static NETWORK_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static POSTGRES_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct ProvisionPostgresRequest<'a> {
    pub project_slug: &'a str,
    pub db_name: &'a str,
    pub db_user: &'a str,
    pub db_password: &'a str,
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

/// Ensures the shared internal Docker bridge network (`rustops-shared`) exists.
/// Returns `Ok(true)` if the network was created, `Ok(false)` if it already existed.
pub async fn ensure_shared_network() -> Result<bool, RpcError> {
    let lock = NETWORK_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().await;

    let inspect = docker_command()
        .args(["network", "inspect", SHARED_DOCKER_NETWORK])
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
        .args([
            "network",
            "create",
            "--driver",
            "bridge",
            SHARED_DOCKER_NETWORK,
        ])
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
            "failed creating shared Docker network '{SHARED_DOCKER_NETWORK}': {}",
            stderr.trim()
        ),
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

/// Generates the Compose manifest for the single shared PostgreSQL container on `rustops-shared`.
/// Intentionally publishes NO host port so it never conflicts with host-installed PostgreSQL.
pub fn build_shared_postgres_compose() -> String {
    format!(
        "services:\n  postgres:\n    image: postgres:16-alpine\n    container_name: {SHARED_POSTGRES_HOST}\n    restart: unless-stopped\n    command:\n      - postgres\n      - -c\n      - shared_buffers=128MB\n      - -c\n      - max_connections=100\n      - -c\n      - work_mem=4MB\n    env_file:\n      - .env\n    environment:\n      - POSTGRES_USER={SHARED_POSTGRES_ADMIN_USER}\n      - POSTGRES_DB=postgres\n    volumes:\n      - {SHARED_POSTGRES_VOLUME}:/var/lib/postgresql/data\n    networks:\n      {SHARED_DOCKER_NETWORK}:\n        aliases:\n          - {SHARED_POSTGRES_HOST}\n    healthcheck:\n      test: [\"CMD-SHELL\", \"pg_isready -U {SHARED_POSTGRES_ADMIN_USER} -d postgres\"]\n      interval: 5s\n      timeout: 3s\n      retries: 12\n\nvolumes:\n  {SHARED_POSTGRES_VOLUME}:\n    name: {SHARED_POSTGRES_VOLUME}\n\nnetworks:\n  {SHARED_DOCKER_NETWORK}:\n    external: true\n"
    )
}

/// Ensures the shared PostgreSQL container is running on `rustops-shared` and idempotently
/// provisions an isolated database and role for the requested project.
pub async fn provision_postgres(
    policy: &PolicyEngine,
    req: ProvisionPostgresRequest<'_>,
) -> Result<ProvisionPostgresOutput, RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "shared postgres provisioning denied in strict-deny fallback mode".to_owned(),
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

    let infra_dir = resolve_postgres_infra_dir(policy);
    fs::create_dir_all(&infra_dir).map_err(io_err)?;
    fs::set_permissions(&infra_dir, fs::Permissions::from_mode(0o700)).map_err(io_err)?;

    let superuser_pw = ensure_superuser_password(&infra_dir)?;
    let compose_path = infra_dir.join("compose.yml");
    let compose_yaml = build_shared_postgres_compose();
    deploy::validate_compose_security(&compose_yaml)?;
    fs::write(&compose_path, compose_yaml).map_err(io_err)?;

    let was_running = is_container_running(SHARED_POSTGRES_HOST).await;

    let up = docker_command()
        .args([
            "compose",
            "-p",
            SHARED_POSTGRES_COMPOSE_PROJECT,
            "-f",
            &compose_path.display().to_string(),
            "up",
            "-d",
        ])
        .current_dir(&infra_dir)
        .output()
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed starting shared postgres container: {err}"),
        })?;
    if !up.status.success() {
        let stderr = String::from_utf8_lossy(&up.stderr);
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "docker compose up for shared postgres failed: {}",
                stderr.trim()
            ),
        });
    }

    wait_for_postgres_ready().await?;

    // 1. Ensure role exists and password matches the encrypted SecretRepo credential.
    let role_exists_sql = format!(
        "SELECT 1 FROM pg_roles WHERE rolname = '{}';\n",
        req.db_user
    );
    let role_exists = exec_psql(&superuser_pw, &role_exists_sql).await?.trim() == "1";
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
    exec_psql(&superuser_pw, &role_sql).await?;

    // 2. Ensure project database exists (top-level statement; cannot run inside DO block).
    let db_exists_sql = format!(
        "SELECT 1 FROM pg_database WHERE datname = '{}';\n",
        req.db_name
    );
    let db_exists = exec_psql(&superuser_pw, &db_exists_sql).await?.trim() == "1";
    let created_database = !db_exists;
    if !db_exists {
        let create_db_sql = format!(
            "CREATE DATABASE \"{}\" OWNER \"{}\";\n",
            req.db_name, req.db_user
        );
        exec_psql(&superuser_pw, &create_db_sql).await?;
    }

    // 3. Enforce strict inter-project isolation on the shared PostgreSQL instance.
    let grant_sql = format!(
        "REVOKE ALL ON DATABASE \"{0}\" FROM PUBLIC;\nGRANT ALL PRIVILEGES ON DATABASE \"{0}\" TO \"{1}\";\n",
        req.db_name, req.db_user
    );
    exec_psql(&superuser_pw, &grant_sql).await?;

    let created_server = !was_running;
    let detail = format!(
        "shared postgres ready (host={SHARED_POSTGRES_HOST}:{SHARED_POSTGRES_PORT}, db={}, user={}, created_network={created_net}, started_server={created_server}, created_db={created_database})",
        req.db_name, req.db_user
    );

    Ok(ProvisionPostgresOutput {
        host: SHARED_POSTGRES_HOST.to_owned(),
        port: SHARED_POSTGRES_PORT,
        database: req.db_name.to_owned(),
        username: req.db_user.to_owned(),
        created_server,
        created_database,
        detail,
    })
}

fn resolve_postgres_infra_dir(policy: &PolicyEngine) -> PathBuf {
    policy
        .config()
        .adopt_boundaries
        .allow_compose_roots
        .first()
        .map(|root| root.parent().unwrap_or(root).join("infra").join("postgres"))
        .unwrap_or_else(|| PathBuf::from("/srv/rustops/infra/postgres"))
}

fn ensure_superuser_password(infra_dir: &Path) -> Result<String, RpcError> {
    let env_path = infra_dir.join(".env");
    if env_path.is_file() {
        let content = fs::read_to_string(&env_path).map_err(io_err)?;
        for line in content.lines() {
            if let Some(val) = line.strip_prefix("POSTGRES_PASSWORD=") {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Ok(trimmed.to_owned());
                }
            }
        }
        return Err(RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!(
                "shared postgres .env at '{}' is missing POSTGRES_PASSWORD",
                env_path.display()
            ),
        });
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

async fn wait_for_postgres_ready() -> Result<(), RpcError> {
    for _ in 0..60 {
        let check = docker_command()
            .args([
                "exec",
                SHARED_POSTGRES_HOST,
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
        message: format!(
            "shared postgres container '{SHARED_POSTGRES_HOST}' did not become ready within 30s"
        ),
    })
}

async fn exec_psql(superuser_pw: &str, sql_stdin: &str) -> Result<String, RpcError> {
    // Pass PGPASSWORD via inherited env (-e PGPASSWORD with no value) and SQL via stdin so
    // neither superuser nor project passwords ever appear in process command lines.
    let mut child = docker_command()
        .env("PGPASSWORD", superuser_pw)
        .args([
            "exec",
            "-i",
            "-e",
            "PGPASSWORD",
            SHARED_POSTGRES_HOST,
            "psql",
            "-U",
            SHARED_POSTGRES_ADMIN_USER,
            "-d",
            "postgres",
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
                "psql provisioning command failed with exit {:?}",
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
    fn validates_pg_identifiers_and_passwords_strictly() {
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
    }

    #[test]
    fn shared_postgres_compose_passes_security_and_exposes_no_host_port() {
        let yaml = build_shared_postgres_compose();
        assert!(deploy::validate_compose_security(&yaml).is_ok());
        assert!(yaml.contains("container_name: rustops-postgres"));
        assert!(yaml.contains("rustops-shared"));
        assert!(yaml.contains("rustops_shared_pgdata"));
        assert!(
            !yaml.contains("ports:"),
            "shared postgres must not bind host port 5432"
        );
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
}
