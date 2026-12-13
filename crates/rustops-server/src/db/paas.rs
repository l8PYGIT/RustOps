use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::db::{DbError, new_id, now_rfc3339};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DomainRecord {
    pub id: String,
    pub project_id: Option<String>,
    pub domain: String,
    pub upstream: String,
    pub ssl_enabled: bool,
    pub ssl_mode: String,
    pub ssl_cert_path: Option<String>,
    pub ssl_key_path: Option<String>,
    pub force_https: bool,
    pub websocket: bool,
    pub proxy_buffering: bool,
    pub client_max_body_size: Option<String>,
    pub proxy_read_timeout_secs: u32,
    pub auto_managed: bool,
    pub config_path: String,
    pub owner: String,
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct UpsertDomain {
    pub project_id: Option<String>,
    pub domain: String,
    pub upstream: String,
    pub ssl_enabled: bool,
    pub ssl_mode: String,
    pub ssl_cert_path: Option<String>,
    pub ssl_key_path: Option<String>,
    pub force_https: bool,
    pub websocket: bool,
    pub proxy_buffering: bool,
    pub client_max_body_size: Option<String>,
    pub proxy_read_timeout_secs: u32,
    pub auto_managed: bool,
    pub config_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NginxSettingsRecord {
    pub base_domain: Option<String>,
    pub auto_subdomain_enabled: bool,
    pub default_ssl_mode: String,
    pub default_ssl_cert_path: Option<String>,
    pub default_ssl_key_path: Option<String>,
    pub default_force_https: bool,
    pub default_websocket: bool,
    pub default_proxy_buffering: bool,
    pub default_client_max_body_size: Option<String>,
    pub default_proxy_read_timeout_secs: u32,
    pub certbot_email: Option<String>,
    pub updated_at: String,
}

impl Default for NginxSettingsRecord {
    fn default() -> Self {
        Self {
            base_domain: None,
            auto_subdomain_enabled: false,
            default_ssl_mode: "http".to_owned(),
            default_ssl_cert_path: None,
            default_ssl_key_path: None,
            default_force_https: true,
            default_websocket: true,
            default_proxy_buffering: false,
            default_client_max_body_size: Some("20m".to_owned()),
            default_proxy_read_timeout_secs: 120,
            certbot_email: None,
            updated_at: String::new(),
        }
    }
}

pub struct DomainRepo;

const DOMAIN_SELECT_COLS: &str = r#"
    id, project_id, domain, upstream, ssl_enabled,
    ssl_mode, ssl_cert_path, ssl_key_path, force_https,
    websocket, proxy_buffering, client_max_body_size,
    proxy_read_timeout_secs, auto_managed,
    config_path, owner, state, created_at, updated_at
"#;

impl DomainRepo {
    pub async fn upsert(pool: &SqlitePool, item: UpsertDomain) -> Result<DomainRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO domains (
                id, project_id, domain, upstream, ssl_enabled,
                ssl_mode, ssl_cert_path, ssl_key_path, force_https,
                websocket, proxy_buffering, client_max_body_size,
                proxy_read_timeout_secs, auto_managed,
                config_path, owner, state, created_at, updated_at
            )
            VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9,
                ?10, ?11, ?12,
                ?13, ?14,
                ?15, 'rustops', 'active', ?16, ?16
            )
            ON CONFLICT(domain) DO UPDATE SET
                project_id = excluded.project_id,
                upstream = excluded.upstream,
                ssl_enabled = excluded.ssl_enabled,
                ssl_mode = excluded.ssl_mode,
                ssl_cert_path = excluded.ssl_cert_path,
                ssl_key_path = excluded.ssl_key_path,
                force_https = excluded.force_https,
                websocket = excluded.websocket,
                proxy_buffering = excluded.proxy_buffering,
                client_max_body_size = excluded.client_max_body_size,
                proxy_read_timeout_secs = excluded.proxy_read_timeout_secs,
                auto_managed = excluded.auto_managed,
                config_path = excluded.config_path,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&id)
        .bind(&item.project_id)
        .bind(&item.domain)
        .bind(&item.upstream)
        .bind(if item.ssl_enabled { 1i64 } else { 0i64 })
        .bind(&item.ssl_mode)
        .bind(&item.ssl_cert_path)
        .bind(&item.ssl_key_path)
        .bind(if item.force_https { 1i64 } else { 0i64 })
        .bind(if item.websocket { 1i64 } else { 0i64 })
        .bind(if item.proxy_buffering { 1i64 } else { 0i64 })
        .bind(&item.client_max_body_size)
        .bind(i64::from(item.proxy_read_timeout_secs))
        .bind(if item.auto_managed { 1i64 } else { 0i64 })
        .bind(&item.config_path)
        .bind(&now)
        .execute(pool)
        .await?;

        Self::get_by_domain(pool, &item.domain)
            .await?
            .ok_or_else(|| DbError::InvalidDomainValue(item.domain))
    }

    pub async fn get_by_id(pool: &SqlitePool, id: &str) -> Result<Option<DomainRecord>, DbError> {
        let query = format!("SELECT {DOMAIN_SELECT_COLS} FROM domains WHERE id = ?1");
        let row = sqlx::query(&query).bind(id).fetch_optional(pool).await?;
        row.map(row_to_domain).transpose()
    }

    pub async fn get_by_domain(
        pool: &SqlitePool,
        domain: &str,
    ) -> Result<Option<DomainRecord>, DbError> {
        let query = format!("SELECT {DOMAIN_SELECT_COLS} FROM domains WHERE domain = ?1");
        let row = sqlx::query(&query)
            .bind(domain)
            .fetch_optional(pool)
            .await?;
        row.map(row_to_domain).transpose()
    }

    pub async fn list(pool: &SqlitePool) -> Result<Vec<DomainRecord>, DbError> {
        let query = format!("SELECT {DOMAIN_SELECT_COLS} FROM domains ORDER BY domain ASC");
        let rows = sqlx::query(&query).fetch_all(pool).await?;
        rows.into_iter().map(row_to_domain).collect()
    }

    pub async fn list_for_project(
        pool: &SqlitePool,
        project_id: &str,
    ) -> Result<Vec<DomainRecord>, DbError> {
        let query = format!(
            "SELECT {DOMAIN_SELECT_COLS} FROM domains WHERE project_id = ?1 ORDER BY domain ASC"
        );
        let rows = sqlx::query(&query).bind(project_id).fetch_all(pool).await?;
        rows.into_iter().map(row_to_domain).collect()
    }

    pub async fn delete(pool: &SqlitePool, id: &str) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM domains WHERE id = ?1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}

fn row_to_domain(r: sqlx::sqlite::SqliteRow) -> Result<DomainRecord, DbError> {
    let ssl: i64 = r.try_get("ssl_enabled")?;
    let force_https: i64 = r.try_get("force_https")?;
    let websocket: i64 = r.try_get("websocket")?;
    let proxy_buffering: i64 = r.try_get("proxy_buffering")?;
    let timeout: i64 = r.try_get("proxy_read_timeout_secs")?;
    let auto_managed: i64 = r.try_get("auto_managed")?;
    Ok(DomainRecord {
        id: r.try_get("id")?,
        project_id: r.try_get("project_id")?,
        domain: r.try_get("domain")?,
        upstream: r.try_get("upstream")?,
        ssl_enabled: ssl != 0,
        ssl_mode: r.try_get("ssl_mode")?,
        ssl_cert_path: r.try_get("ssl_cert_path")?,
        ssl_key_path: r.try_get("ssl_key_path")?,
        force_https: force_https != 0,
        websocket: websocket != 0,
        proxy_buffering: proxy_buffering != 0,
        client_max_body_size: r.try_get("client_max_body_size")?,
        proxy_read_timeout_secs: u32::try_from(timeout.max(5)).unwrap_or(120),
        auto_managed: auto_managed != 0,
        config_path: r.try_get("config_path")?,
        owner: r.try_get("owner")?,
        state: r.try_get("state")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

pub struct NginxSettingsRepo;

impl NginxSettingsRepo {
    pub async fn get(pool: &SqlitePool) -> Result<NginxSettingsRecord, DbError> {
        let row = sqlx::query(
            r#"
            SELECT base_domain, auto_subdomain_enabled, default_ssl_mode,
                   default_ssl_cert_path, default_ssl_key_path, default_force_https,
                   default_websocket, default_proxy_buffering, default_client_max_body_size,
                   default_proxy_read_timeout_secs, certbot_email, updated_at
            FROM nginx_settings
            WHERE id = 1
            "#,
        )
        .fetch_optional(pool)
        .await?;

        let Some(r) = row else {
            return Ok(NginxSettingsRecord::default());
        };
        let auto_sub: i64 = r.try_get("auto_subdomain_enabled")?;
        let force_https: i64 = r.try_get("default_force_https")?;
        let ws: i64 = r.try_get("default_websocket")?;
        let buf: i64 = r.try_get("default_proxy_buffering")?;
        let timeout: i64 = r.try_get("default_proxy_read_timeout_secs")?;

        Ok(NginxSettingsRecord {
            base_domain: r.try_get("base_domain")?,
            auto_subdomain_enabled: auto_sub != 0,
            default_ssl_mode: r.try_get("default_ssl_mode")?,
            default_ssl_cert_path: r.try_get("default_ssl_cert_path")?,
            default_ssl_key_path: r.try_get("default_ssl_key_path")?,
            default_force_https: force_https != 0,
            default_websocket: ws != 0,
            default_proxy_buffering: buf != 0,
            default_client_max_body_size: r.try_get("default_client_max_body_size")?,
            default_proxy_read_timeout_secs: u32::try_from(timeout.max(5)).unwrap_or(120),
            certbot_email: r.try_get("certbot_email")?,
            updated_at: r.try_get("updated_at")?,
        })
    }

    pub async fn save(
        pool: &SqlitePool,
        settings: &NginxSettingsRecord,
    ) -> Result<NginxSettingsRecord, DbError> {
        let now = now_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO nginx_settings (
                id, base_domain, auto_subdomain_enabled, default_ssl_mode,
                default_ssl_cert_path, default_ssl_key_path, default_force_https,
                default_websocket, default_proxy_buffering, default_client_max_body_size,
                default_proxy_read_timeout_secs, certbot_email, updated_at
            )
            VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
            ON CONFLICT(id) DO UPDATE SET
                base_domain = excluded.base_domain,
                auto_subdomain_enabled = excluded.auto_subdomain_enabled,
                default_ssl_mode = excluded.default_ssl_mode,
                default_ssl_cert_path = excluded.default_ssl_cert_path,
                default_ssl_key_path = excluded.default_ssl_key_path,
                default_force_https = excluded.default_force_https,
                default_websocket = excluded.default_websocket,
                default_proxy_buffering = excluded.default_proxy_buffering,
                default_client_max_body_size = excluded.default_client_max_body_size,
                default_proxy_read_timeout_secs = excluded.default_proxy_read_timeout_secs,
                certbot_email = excluded.certbot_email,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&settings.base_domain)
        .bind(if settings.auto_subdomain_enabled {
            1i64
        } else {
            0i64
        })
        .bind(&settings.default_ssl_mode)
        .bind(&settings.default_ssl_cert_path)
        .bind(&settings.default_ssl_key_path)
        .bind(if settings.default_force_https {
            1i64
        } else {
            0i64
        })
        .bind(if settings.default_websocket {
            1i64
        } else {
            0i64
        })
        .bind(if settings.default_proxy_buffering {
            1i64
        } else {
            0i64
        })
        .bind(&settings.default_client_max_body_size)
        .bind(i64::from(settings.default_proxy_read_timeout_secs))
        .bind(&settings.certbot_email)
        .bind(&now)
        .execute(pool)
        .await?;

        Self::get(pool).await
    }
}

pub struct WebhookDeliveryRepo;

impl WebhookDeliveryRepo {
    /// Atomically inserts a delivery_id; returns `Ok(false)` if already seen (replay detected!).
    pub async fn record_once(
        pool: &SqlitePool,
        delivery_id: &str,
        project_id: &str,
    ) -> Result<bool, DbError> {
        let now = now_rfc3339();
        let res = sqlx::query(
            r#"
            INSERT OR IGNORE INTO webhook_deliveries (delivery_id, project_id, received_at)
            VALUES (?1, ?2, ?3)
            "#,
        )
        .bind(delivery_id)
        .bind(project_id)
        .bind(&now)
        .execute(pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }
}
