use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::crypto::SecretsCipher;
use crate::db::{DbError, new_id, now_rfc3339};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupervisorInstanceMetadata {
    pub id: String,
    pub name: String,
    pub url: String,
    pub username: Option<String>,
    pub has_password: bool,
    pub tags: String,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct NewSupervisorInstance<'a> {
    pub name: &'a str,
    pub url: &'a str,
    pub username: Option<&'a str>,
    pub password: Option<&'a str>,
    pub tags: &'a str,
    pub enabled: bool,
}

#[derive(Debug, Default, Clone)]
pub struct UpdateSupervisorInstance<'a> {
    pub name: Option<&'a str>,
    pub url: Option<&'a str>,
    pub username: Option<Option<&'a str>>,
    pub password: Option<&'a str>,
    pub clear_password: bool,
    pub tags: Option<&'a str>,
    pub enabled: Option<bool>,
}

pub struct SupervisorInstanceRepo;

impl SupervisorInstanceRepo {
    pub async fn create(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        new: NewSupervisorInstance<'_>,
    ) -> Result<SupervisorInstanceMetadata, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        let key_version = cipher.key_version();

        let (ct, nonce, has_password) = match new.password.filter(|p| !p.is_empty()) {
            Some(secret) => {
                let (ct, nonce) = cipher
                    .encrypt(secret.as_bytes())
                    .map_err(|e| DbError::InvalidDomainValue(e.to_string()))?;
                (Some(ct), Some(nonce.to_vec()), true)
            }
            None => (None, None, false),
        };

        sqlx::query(
            r#"
            INSERT INTO supervisor_instances (
                id, name, url, username, password_ciphertext, password_nonce,
                key_version, tags, enabled, created_at, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)
            "#,
        )
        .bind(&id)
        .bind(new.name)
        .bind(new.url)
        .bind(new.username)
        .bind(&ct)
        .bind(&nonce)
        .bind(key_version)
        .bind(new.tags)
        .bind(if new.enabled { 1i64 } else { 0i64 })
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(SupervisorInstanceMetadata {
            id,
            name: new.name.to_owned(),
            url: new.url.to_owned(),
            username: new.username.map(str::to_owned),
            has_password,
            tags: new.tags.to_owned(),
            enabled: new.enabled,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn list(pool: &SqlitePool) -> Result<Vec<SupervisorInstanceMetadata>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, name, url, username,
                   (password_ciphertext IS NOT NULL) AS has_password,
                   tags, enabled, created_at, updated_at
            FROM supervisor_instances
            ORDER BY name ASC
            "#,
        )
        .fetch_all(pool)
        .await?;

        rows.into_iter().map(row_to_metadata).collect()
    }

    pub async fn get(
        pool: &SqlitePool,
        id: &str,
    ) -> Result<Option<SupervisorInstanceMetadata>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT id, name, url, username,
                   (password_ciphertext IS NOT NULL) AS has_password,
                   tags, enabled, created_at, updated_at
            FROM supervisor_instances
            WHERE id = ?1
            LIMIT 1
            "#,
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;

        row.map(row_to_metadata).transpose()
    }

    pub async fn decrypt_password(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        id: &str,
    ) -> Result<Option<String>, DbError> {
        let row = sqlx::query(
            "SELECT password_ciphertext, password_nonce FROM supervisor_instances WHERE id = ?1 LIMIT 1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;

        let Some(r) = row else {
            return Ok(None);
        };
        let ct: Option<Vec<u8>> = r.try_get("password_ciphertext")?;
        let nonce: Option<Vec<u8>> = r.try_get("password_nonce")?;
        let (Some(ct), Some(nonce)) = (ct, nonce) else {
            return Ok(None);
        };
        let plain = cipher
            .decrypt(&ct, &nonce)
            .map_err(|e| DbError::InvalidDomainValue(e.to_string()))?;
        let text = String::from_utf8(plain)
            .map_err(|_| DbError::InvalidDomainValue("non-UTF8 supervisor password".to_owned()))?;
        Ok(Some(text))
    }

    pub async fn update(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        id: &str,
        patch: UpdateSupervisorInstance<'_>,
    ) -> Result<Option<SupervisorInstanceMetadata>, DbError> {
        let Some(existing) = Self::get(pool, id).await? else {
            return Ok(None);
        };
        let name = patch.name.unwrap_or(&existing.name);
        let url = patch.url.unwrap_or(&existing.url);
        let username = match patch.username {
            Some(u) => u.map(str::to_owned),
            None => existing.username.clone(),
        };
        let tags = patch.tags.unwrap_or(&existing.tags);
        let enabled = patch.enabled.unwrap_or(existing.enabled);
        let now = now_rfc3339();

        if patch.clear_password {
            sqlx::query(
                r#"
                UPDATE supervisor_instances
                SET name = ?2, url = ?3, username = ?4,
                    password_ciphertext = NULL, password_nonce = NULL,
                    tags = ?5, enabled = ?6, updated_at = ?7
                WHERE id = ?1
                "#,
            )
            .bind(id)
            .bind(name)
            .bind(url)
            .bind(&username)
            .bind(tags)
            .bind(if enabled { 1i64 } else { 0i64 })
            .bind(&now)
            .execute(pool)
            .await?;
        } else if let Some(new_pw) = patch.password.filter(|p| !p.is_empty()) {
            let (ct, nonce) = cipher
                .encrypt(new_pw.as_bytes())
                .map_err(|e| DbError::InvalidDomainValue(e.to_string()))?;
            let key_version = cipher.key_version();
            sqlx::query(
                r#"
                UPDATE supervisor_instances
                SET name = ?2, url = ?3, username = ?4,
                    password_ciphertext = ?5, password_nonce = ?6, key_version = ?7,
                    tags = ?8, enabled = ?9, updated_at = ?10
                WHERE id = ?1
                "#,
            )
            .bind(id)
            .bind(name)
            .bind(url)
            .bind(&username)
            .bind(&ct)
            .bind(nonce.as_slice())
            .bind(key_version)
            .bind(tags)
            .bind(if enabled { 1i64 } else { 0i64 })
            .bind(&now)
            .execute(pool)
            .await?;
        } else {
            sqlx::query(
                r#"
                UPDATE supervisor_instances
                SET name = ?2, url = ?3, username = ?4,
                    tags = ?5, enabled = ?6, updated_at = ?7
                WHERE id = ?1
                "#,
            )
            .bind(id)
            .bind(name)
            .bind(url)
            .bind(&username)
            .bind(tags)
            .bind(if enabled { 1i64 } else { 0i64 })
            .bind(&now)
            .execute(pool)
            .await?;
        }

        Self::get(pool, id).await
    }

    pub async fn delete(pool: &SqlitePool, id: &str) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM supervisor_instances WHERE id = ?1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}

fn row_to_metadata(r: sqlx::sqlite::SqliteRow) -> Result<SupervisorInstanceMetadata, DbError> {
    let has_pw: i64 = r.try_get("has_password")?;
    let enabled: i64 = r.try_get("enabled")?;
    Ok(SupervisorInstanceMetadata {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        url: r.try_get("url")?,
        username: r.try_get("username")?,
        has_password: has_pw != 0,
        tags: r.try_get("tags")?,
        enabled: enabled != 0,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}
