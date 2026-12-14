use rustops_protocol::{ManifestComponent, Ownership, Runtime, ServiceStatus};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::db::{DbError, new_id, now_rfc3339};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub ownership: Ownership,
    pub working_dir: String,
    pub repository_url: Option<String>,
    pub branch: Option<String>,
    pub runtime: String,
    pub port: Option<u16>,
    pub auto_deploy: bool,
    pub compose_file: Option<String>,
    pub healthcheck_path: Option<String>,
    pub credential_id: Option<String>,
    pub registry_credential_id: Option<String>,
    pub reuse_git_credential_for_ghcr: bool,
    pub db_mode: String,
    pub db_env_key: Option<String>,
    pub sqlite_format: Option<String>,
    pub shared_network: bool,
    pub network_alias: Option<String>,
    pub migrate_command: Option<String>,
    pub stack_services: Vec<ManifestComponent>,
    pub stack_id: Option<String>,
    pub deploy_order: i32,
    pub active_env_fingerprint: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct NewProject {
    pub slug: String,
    pub name: String,
    pub ownership: Ownership,
    pub working_dir: String,
    pub repository_url: Option<String>,
    pub branch: Option<String>,
    pub runtime: String,
    pub port: Option<u16>,
    pub auto_deploy: bool,
    pub compose_file: Option<String>,
    pub healthcheck_path: Option<String>,
    pub credential_id: Option<String>,
    pub registry_credential_id: Option<String>,
    pub reuse_git_credential_for_ghcr: bool,
    pub db_mode: String,
    pub db_env_key: Option<String>,
    pub sqlite_format: Option<String>,
    pub shared_network: bool,
    pub network_alias: Option<String>,
    pub migrate_command: Option<String>,
    pub stack_services: Vec<ManifestComponent>,
    pub stack_id: Option<String>,
    pub deploy_order: i32,
}

#[derive(Debug, Default, Clone)]
pub struct UpdateProject {
    pub name: Option<String>,
    pub repository_url: Option<Option<String>>,
    pub branch: Option<Option<String>>,
    pub runtime: Option<String>,
    pub port: Option<Option<u16>>,
    pub auto_deploy: Option<bool>,
    pub compose_file: Option<Option<String>>,
    pub healthcheck_path: Option<Option<String>>,
    pub credential_id: Option<Option<String>>,
    pub registry_credential_id: Option<Option<String>>,
    pub reuse_git_credential_for_ghcr: Option<bool>,
    pub db_mode: Option<String>,
    pub db_env_key: Option<Option<String>>,
    pub sqlite_format: Option<Option<String>>,
    pub shared_network: Option<bool>,
    pub network_alias: Option<Option<String>>,
    pub migrate_command: Option<Option<String>>,
    pub stack_services: Option<Vec<ManifestComponent>>,
    pub stack_id: Option<Option<String>>,
    pub deploy_order: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceRecord {
    pub id: String,
    pub project_id: Option<String>,
    pub runtime: Runtime,
    pub external_id: String,
    pub name: String,
    pub ownership: Ownership,
    pub status: ServiceStatus,
    pub metadata_json: serde_json::Value,
    pub last_seen_at: String,
    pub created_at: String,
    pub updated_at: String,
}

impl ServiceRecord {
    /// Extracts the policy/agent runtime target name from `external_id` and `metadata_json`.
    pub fn agent_target(&self) -> String {
        match self.runtime {
            Runtime::Systemd => self
                .external_id
                .strip_prefix("systemd:")
                .unwrap_or(&self.name)
                .to_owned(),
            Runtime::Docker => self
                .external_id
                .strip_prefix("docker:")
                .unwrap_or(&self.name)
                .to_owned(),
            Runtime::Compose => self
                .metadata_json
                .get("compose_file")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    self.external_id
                        .strip_prefix("compose:")
                        .and_then(|rest| rest.split(':').next())
                        .unwrap_or(&self.name)
                        .to_owned()
                }),
            Runtime::Supervisor => self
                .external_id
                .strip_prefix("supervisor:")
                .unwrap_or(&self.name)
                .to_owned(),
            Runtime::Python | Runtime::Native => self.name.clone(),
        }
    }
}

pub struct ProjectRepo;

impl ProjectRepo {
    pub async fn create(pool: &SqlitePool, new: NewProject) -> Result<ProjectRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        let runtime = if new.runtime.trim().is_empty() {
            "auto".to_owned()
        } else {
            new.runtime
        };
        let db_mode = if new.db_mode.trim().is_empty() {
            "auto".to_owned()
        } else {
            new.db_mode
        };
        let stack_json = if new.stack_services.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&new.stack_services)?)
        };
        sqlx::query(
            r#"
            INSERT INTO projects (
                id, slug, name, ownership, working_dir, repository_url, branch,
                runtime, port, auto_deploy, compose_file, healthcheck_path, credential_id,
                registry_credential_id, reuse_git_credential_for_ghcr,
                db_mode, db_env_key, sqlite_format, shared_network, network_alias, migrate_command, stack_services_json,
                stack_id, deploy_order, created_at, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?25)
            "#,
        )
        .bind(&id)
        .bind(&new.slug)
        .bind(&new.name)
        .bind(new.ownership.as_str())
        .bind(&new.working_dir)
        .bind(&new.repository_url)
        .bind(&new.branch)
        .bind(&runtime)
        .bind(new.port.map(i64::from))
        .bind(if new.auto_deploy { 1i64 } else { 0i64 })
        .bind(&new.compose_file)
        .bind(&new.healthcheck_path)
        .bind(&new.credential_id)
        .bind(&new.registry_credential_id)
        .bind(if new.reuse_git_credential_for_ghcr {
            1i64
        } else {
            0i64
        })
        .bind(&db_mode)
        .bind(&new.db_env_key)
        .bind(&new.sqlite_format)
        .bind(if new.shared_network { 1i64 } else { 0i64 })
        .bind(&new.network_alias)
        .bind(&new.migrate_command)
        .bind(&stack_json)
        .bind(&new.stack_id)
        .bind(new.deploy_order)
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(ProjectRecord {
            id,
            slug: new.slug,
            name: new.name,
            ownership: new.ownership,
            working_dir: new.working_dir,
            repository_url: new.repository_url,
            branch: new.branch,
            runtime,
            port: new.port,
            auto_deploy: new.auto_deploy,
            compose_file: new.compose_file,
            healthcheck_path: new.healthcheck_path,
            credential_id: new.credential_id,
            registry_credential_id: new.registry_credential_id,
            reuse_git_credential_for_ghcr: new.reuse_git_credential_for_ghcr,
            db_mode,
            db_env_key: new.db_env_key,
            sqlite_format: new.sqlite_format,
            shared_network: new.shared_network,
            network_alias: new.network_alias,
            migrate_command: new.migrate_command,
            stack_services: new.stack_services,
            stack_id: new.stack_id,
            deploy_order: new.deploy_order,
            active_env_fingerprint: None,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn list(pool: &SqlitePool) -> Result<Vec<ProjectRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, slug, name, ownership, working_dir, repository_url, branch,
                   runtime, port, auto_deploy, compose_file, healthcheck_path, credential_id,
                   registry_credential_id, reuse_git_credential_for_ghcr,
                   db_mode, db_env_key, sqlite_format, shared_network, network_alias, migrate_command, stack_services_json,
                   stack_id, deploy_order, active_env_fingerprint, created_at, updated_at
            FROM projects
            ORDER BY name ASC
            "#,
        )
        .fetch_all(pool)
        .await?;

        rows.into_iter().map(row_to_project).collect()
    }

    pub async fn list_by_stack(
        pool: &SqlitePool,
        stack_id: &str,
    ) -> Result<Vec<ProjectRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, slug, name, ownership, working_dir, repository_url, branch,
                   runtime, port, auto_deploy, compose_file, healthcheck_path, credential_id,
                   registry_credential_id, reuse_git_credential_for_ghcr,
                   db_mode, db_env_key, sqlite_format, shared_network, network_alias, migrate_command, stack_services_json,
                   stack_id, deploy_order, active_env_fingerprint, created_at, updated_at
            FROM projects
            WHERE stack_id = ?1
            ORDER BY deploy_order ASC, slug ASC
            "#,
        )
        .bind(stack_id)
        .fetch_all(pool)
        .await?;

        rows.into_iter().map(row_to_project).collect()
    }

    pub async fn get_by_id_or_slug(
        pool: &SqlitePool,
        key: &str,
    ) -> Result<Option<ProjectRecord>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT id, slug, name, ownership, working_dir, repository_url, branch,
                   runtime, port, auto_deploy, compose_file, healthcheck_path, credential_id,
                   registry_credential_id, reuse_git_credential_for_ghcr,
                   db_mode, db_env_key, sqlite_format, shared_network, network_alias, migrate_command, stack_services_json,
                   stack_id, deploy_order, active_env_fingerprint, created_at, updated_at
            FROM projects
            WHERE id = ?1 OR slug = ?1
            LIMIT 1
            "#,
        )
        .bind(key)
        .fetch_optional(pool)
        .await?;

        row.map(row_to_project).transpose()
    }

    pub async fn set_active_env_fingerprint(
        pool: &SqlitePool,
        project_id: &str,
        fingerprint: &str,
    ) -> Result<(), DbError> {
        let now = now_rfc3339();
        sqlx::query(
            "UPDATE projects SET active_env_fingerprint = ?2, updated_at = ?3 WHERE id = ?1",
        )
        .bind(project_id)
        .bind(fingerprint)
        .bind(&now)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Persists `rustops.toml`-derived `port` and `network_alias` onto the project record ONLY
    /// when the corresponding column is still unset (`NULL`/empty), preserving explicit UI overrides.
    pub async fn sync_manifest_network_defaults(
        pool: &SqlitePool,
        project_id: &str,
        port: Option<u16>,
        network_alias: Option<&str>,
    ) -> Result<(), DbError> {
        let clean_alias = network_alias.map(str::trim).filter(|s| !s.is_empty());
        if port.is_none() && clean_alias.is_none() {
            return Ok(());
        }
        let now = now_rfc3339();
        sqlx::query(
            r#"
            UPDATE projects
            SET port = COALESCE(port, ?2),
                network_alias = COALESCE(NULLIF(TRIM(network_alias), ''), ?3),
                updated_at = ?4
            WHERE id = ?1
            "#,
        )
        .bind(project_id)
        .bind(port.map(i64::from))
        .bind(clean_alias)
        .bind(&now)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Checks whether `alias` collides with another project's DNS alias in the target scope.
    /// When `stack_scope` is `Some(stack_id)`, checks uniqueness within that stack.
    /// When `stack_scope` is `None`, checks global `rustops-shared` alias & slug collisions.
    pub async fn find_alias_conflict(
        pool: &SqlitePool,
        alias: &str,
        exclude_project_id: &str,
        stack_scope: Option<&str>,
    ) -> Result<Option<String>, DbError> {
        let clean = alias.trim().to_ascii_lowercase();
        let row = if let Some(sid) = stack_scope {
            sqlx::query(
                r#"
                SELECT slug
                FROM projects
                WHERE stack_id = ?1
                  AND id != ?2
                  AND LOWER(COALESCE(NULLIF(TRIM(network_alias), ''), REPLACE(slug, '_', '-'))) = ?3
                LIMIT 1
                "#,
            )
            .bind(sid)
            .bind(exclude_project_id)
            .bind(&clean)
            .fetch_optional(pool)
            .await?
        } else {
            sqlx::query(
                r#"
                SELECT slug
                FROM projects
                WHERE id != ?1
                  AND (
                    REPLACE(LOWER(slug), '_', '-') = ?2
                    OR (
                      shared_network = 1
                      AND LOWER(COALESCE(NULLIF(TRIM(network_alias), ''), REPLACE(slug, '_', '-'))) = ?2
                    )
                  )
                LIMIT 1
                "#,
            )
            .bind(exclude_project_id)
            .bind(&clean)
            .fetch_optional(pool)
            .await?
        };
        Ok(row.and_then(|r| r.try_get::<String, _>("slug").ok()))
    }

    pub async fn update(
        pool: &SqlitePool,
        project_id: &str,
        patch: UpdateProject,
    ) -> Result<Option<ProjectRecord>, DbError> {
        let Some(existing) = Self::get_by_id_or_slug(pool, project_id).await? else {
            return Ok(None);
        };
        let name = patch.name.unwrap_or(existing.name);
        let repository_url = patch.repository_url.unwrap_or(existing.repository_url);
        let branch = patch.branch.unwrap_or(existing.branch);
        let runtime = patch.runtime.unwrap_or(existing.runtime);
        let port = patch.port.unwrap_or(existing.port);
        let auto_deploy = patch.auto_deploy.unwrap_or(existing.auto_deploy);
        let compose_file = patch.compose_file.unwrap_or(existing.compose_file);
        let healthcheck_path = patch.healthcheck_path.unwrap_or(existing.healthcheck_path);
        let credential_id = patch.credential_id.unwrap_or(existing.credential_id);
        let registry_credential_id = patch
            .registry_credential_id
            .unwrap_or(existing.registry_credential_id);
        let reuse_git_credential_for_ghcr = patch
            .reuse_git_credential_for_ghcr
            .unwrap_or(existing.reuse_git_credential_for_ghcr);
        let db_mode = patch.db_mode.unwrap_or(existing.db_mode);
        let db_env_key = patch.db_env_key.unwrap_or(existing.db_env_key);
        let sqlite_format = patch.sqlite_format.unwrap_or(existing.sqlite_format);
        let shared_network = patch.shared_network.unwrap_or(existing.shared_network);
        let network_alias = patch.network_alias.unwrap_or(existing.network_alias);
        let migrate_command = patch.migrate_command.unwrap_or(existing.migrate_command);
        let stack_services = patch.stack_services.unwrap_or(existing.stack_services);
        let stack_id = patch.stack_id.unwrap_or(existing.stack_id);
        let deploy_order = patch.deploy_order.unwrap_or(existing.deploy_order);
        let shared_network_changed = shared_network != existing.shared_network;
        let active_env_fingerprint =
            if shared_network_changed && existing.active_env_fingerprint.is_some() {
                Some("stale:network_config".to_owned())
            } else {
                existing.active_env_fingerprint
            };
        let stack_json = if stack_services.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&stack_services)?)
        };
        let now = now_rfc3339();

        sqlx::query(
            r#"
            UPDATE projects
            SET name = ?2,
                repository_url = ?3,
                branch = ?4,
                runtime = ?5,
                port = ?6,
                auto_deploy = ?7,
                compose_file = ?8,
                healthcheck_path = ?9,
                credential_id = ?10,
                registry_credential_id = ?11,
                reuse_git_credential_for_ghcr = ?12,
                db_mode = ?13,
                db_env_key = ?14,
                sqlite_format = ?15,
                shared_network = ?16,
                network_alias = ?17,
                migrate_command = ?18,
                stack_services_json = ?19,
                stack_id = ?20,
                deploy_order = ?21,
                active_env_fingerprint = ?22,
                updated_at = ?23
            WHERE id = ?1
            "#,
        )
        .bind(&existing.id)
        .bind(&name)
        .bind(&repository_url)
        .bind(&branch)
        .bind(&runtime)
        .bind(port.map(i64::from))
        .bind(if auto_deploy { 1i64 } else { 0i64 })
        .bind(&compose_file)
        .bind(&healthcheck_path)
        .bind(&credential_id)
        .bind(&registry_credential_id)
        .bind(if reuse_git_credential_for_ghcr {
            1i64
        } else {
            0i64
        })
        .bind(&db_mode)
        .bind(&db_env_key)
        .bind(&sqlite_format)
        .bind(if shared_network { 1i64 } else { 0i64 })
        .bind(&network_alias)
        .bind(&migrate_command)
        .bind(&stack_json)
        .bind(&stack_id)
        .bind(deploy_order)
        .bind(&active_env_fingerprint)
        .bind(&now)
        .execute(pool)
        .await?;

        Self::get_by_id_or_slug(pool, &existing.id).await
    }

    pub async fn delete(pool: &SqlitePool, project_id: &str) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM projects WHERE id = ?1")
            .bind(project_id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn set_ownership(
        pool: &SqlitePool,
        project_id: &str,
        ownership: Ownership,
    ) -> Result<bool, DbError> {
        let now = now_rfc3339();
        let res = sqlx::query("UPDATE projects SET ownership = ?2, updated_at = ?3 WHERE id = ?1")
            .bind(project_id)
            .bind(ownership.as_str())
            .bind(&now)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}

pub struct ServiceRepo;

impl ServiceRepo {
    pub async fn list(pool: &SqlitePool) -> Result<Vec<ServiceRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, runtime, external_id, name, ownership, status,
                   metadata_json, last_seen_at, created_at, updated_at
            FROM services
            ORDER BY ownership ASC, runtime ASC, name ASC
            "#,
        )
        .fetch_all(pool)
        .await?;

        rows.into_iter().map(row_to_service).collect()
    }

    pub async fn list_for_project(
        pool: &SqlitePool,
        project_id: &str,
    ) -> Result<Vec<ServiceRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, project_id, runtime, external_id, name, ownership, status,
                   metadata_json, last_seen_at, created_at, updated_at
            FROM services
            WHERE project_id = ?1
            ORDER BY name ASC
            "#,
        )
        .bind(project_id)
        .fetch_all(pool)
        .await?;

        rows.into_iter().map(row_to_service).collect()
    }

    pub async fn get_by_id_or_external(
        pool: &SqlitePool,
        key: &str,
    ) -> Result<Option<ServiceRecord>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT id, project_id, runtime, external_id, name, ownership, status,
                   metadata_json, last_seen_at, created_at, updated_at
            FROM services
            WHERE id = ?1 OR external_id = ?1
            LIMIT 1
            "#,
        )
        .bind(key)
        .fetch_optional(pool)
        .await?;

        row.map(row_to_service).transpose()
    }

    pub async fn set_ownership(
        pool: &SqlitePool,
        service_id: &str,
        ownership: Ownership,
    ) -> Result<bool, DbError> {
        let now = now_rfc3339();
        let res = sqlx::query("UPDATE services SET ownership = ?2, updated_at = ?3 WHERE id = ?1")
            .bind(service_id)
            .bind(ownership.as_str())
            .bind(&now)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn update_status(
        pool: &SqlitePool,
        service_id: &str,
        status: ServiceStatus,
    ) -> Result<bool, DbError> {
        let now = now_rfc3339();
        let res = sqlx::query(
            "UPDATE services SET status = ?2, last_seen_at = ?3, updated_at = ?3 WHERE id = ?1",
        )
        .bind(service_id)
        .bind(status.as_str())
        .bind(&now)
        .execute(pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }
}

fn row_to_project(row: sqlx::sqlite::SqliteRow) -> Result<ProjectRecord, DbError> {
    let own_str: String = row.try_get("ownership")?;
    let port_raw: Option<i64> = row.try_get("port")?;
    let auto_dep: i64 = row.try_get("auto_deploy")?;
    let reuse_ghcr: i64 = row.try_get("reuse_git_credential_for_ghcr").unwrap_or(0);
    let shared_net: i64 = row.try_get("shared_network")?;
    let stack_raw: Option<String> = row.try_get("stack_services_json")?;
    let stack_services: Vec<ManifestComponent> = match stack_raw {
        Some(raw) if !raw.trim().is_empty() => serde_json::from_str(&raw).unwrap_or_default(),
        _ => Vec::new(),
    };
    Ok(ProjectRecord {
        id: row.try_get("id")?,
        slug: row.try_get("slug")?,
        name: row.try_get("name")?,
        ownership: own_str
            .parse()
            .map_err(|_| DbError::InvalidDomainValue(own_str))?,
        working_dir: row.try_get("working_dir")?,
        repository_url: row.try_get("repository_url")?,
        branch: row.try_get("branch")?,
        runtime: row.try_get("runtime")?,
        port: port_raw.and_then(|p| u16::try_from(p).ok()),
        auto_deploy: auto_dep != 0,
        compose_file: row.try_get("compose_file")?,
        healthcheck_path: row.try_get("healthcheck_path")?,
        credential_id: row.try_get("credential_id")?,
        registry_credential_id: row.try_get("registry_credential_id").ok().flatten(),
        reuse_git_credential_for_ghcr: reuse_ghcr != 0,
        db_mode: row.try_get("db_mode")?,
        db_env_key: row.try_get("db_env_key")?,
        sqlite_format: row.try_get("sqlite_format")?,
        shared_network: shared_net != 0,
        network_alias: row.try_get("network_alias")?,
        migrate_command: row.try_get("migrate_command")?,
        stack_services,
        stack_id: row.try_get("stack_id")?,
        deploy_order: row
            .try_get::<i64, _>("deploy_order")
            .ok()
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(100),
        active_env_fingerprint: row.try_get("active_env_fingerprint")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn row_to_service(row: sqlx::sqlite::SqliteRow) -> Result<ServiceRecord, DbError> {
    let rt_str: String = row.try_get("runtime")?;
    let own_str: String = row.try_get("ownership")?;
    let st_str: String = row.try_get("status")?;
    let meta_raw: String = row.try_get("metadata_json")?;
    Ok(ServiceRecord {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        runtime: rt_str
            .parse()
            .map_err(|_| DbError::InvalidDomainValue(rt_str))?,
        external_id: row.try_get("external_id")?,
        name: row.try_get("name")?,
        ownership: own_str
            .parse()
            .map_err(|_| DbError::InvalidDomainValue(own_str))?,
        status: st_str
            .parse()
            .map_err(|_| DbError::InvalidDomainValue(st_str))?,
        metadata_json: serde_json::from_str(&meta_raw)?,
        last_seen_at: row.try_get("last_seen_at")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}
