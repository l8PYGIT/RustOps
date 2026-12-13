use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::crypto::SecretsCipher;
use crate::db::{DbError, new_id, now_rfc3339};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialMetadata {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub kind: String,
    pub username: Option<String>,
    pub key_version: i64,
    pub projects_count: i64,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct NewCredential<'a> {
    pub name: &'a str,
    pub provider: &'a str,
    pub kind: &'a str,
    pub username: Option<&'a str>,
    pub secret: &'a str,
    pub created_by: &'a str,
}

#[derive(Debug, Default, Clone)]
pub struct UpdateCredential<'a> {
    pub name: Option<&'a str>,
    pub username: Option<Option<&'a str>>,
    pub secret: Option<&'a str>,
}

pub struct CredentialRepo;

impl CredentialRepo {
    pub async fn create(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        new: NewCredential<'_>,
    ) -> Result<CredentialMetadata, DbError> {
        let (ct, nonce) = cipher
            .encrypt(new.secret.as_bytes())
            .map_err(|e| DbError::InvalidDomainValue(e.to_string()))?;
        let id = new_id();
        let now = now_rfc3339();
        let key_version = cipher.key_version();

        sqlx::query(
            r#"
            INSERT INTO credentials (
                id, name, provider, kind, username, ciphertext, nonce, key_version,
                created_by, created_at, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)
            "#,
        )
        .bind(&id)
        .bind(new.name)
        .bind(new.provider)
        .bind(new.kind)
        .bind(new.username)
        .bind(&ct)
        .bind(nonce.as_slice())
        .bind(key_version)
        .bind(new.created_by)
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(CredentialMetadata {
            id,
            name: new.name.to_owned(),
            provider: new.provider.to_owned(),
            kind: new.kind.to_owned(),
            username: new.username.map(str::to_owned),
            key_version,
            projects_count: 0,
            created_by: new.created_by.to_owned(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn list(pool: &SqlitePool) -> Result<Vec<CredentialMetadata>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT c.id, c.name, c.provider, c.kind, c.username, c.key_version,
                   c.created_by, c.created_at, c.updated_at,
                   COUNT(p.id) AS projects_count
            FROM credentials c
            LEFT JOIN projects p ON p.credential_id = c.id
            GROUP BY c.id
            ORDER BY c.name ASC
            "#,
        )
        .fetch_all(pool)
        .await?;

        rows.into_iter().map(row_to_metadata).collect()
    }

    pub async fn get_metadata(
        pool: &SqlitePool,
        id: &str,
    ) -> Result<Option<CredentialMetadata>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT c.id, c.name, c.provider, c.kind, c.username, c.key_version,
                   c.created_by, c.created_at, c.updated_at,
                   COUNT(p.id) AS projects_count
            FROM credentials c
            LEFT JOIN projects p ON p.credential_id = c.id
            WHERE c.id = ?1
            GROUP BY c.id
            LIMIT 1
            "#,
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;

        row.map(row_to_metadata).transpose()
    }

    /// Decrypts a credential secret in memory and returns `(effective_git_username, secret)`.
    pub async fn decrypt_git_auth(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        id: &str,
    ) -> Result<Option<(String, String)>, DbError> {
        Ok(Self::decrypt_provider_auth(pool, cipher, id)
            .await?
            .map(|(_, user, secret)| (user, secret)))
    }

    /// Decrypts a credential in memory and returns `(provider, effective_git_username, secret)`.
    pub async fn decrypt_provider_auth(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        id: &str,
    ) -> Result<Option<(String, String, String)>, DbError> {
        let row = sqlx::query(
            "SELECT provider, username, ciphertext, nonce FROM credentials WHERE id = ?1 LIMIT 1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;

        let Some(r) = row else {
            return Ok(None);
        };
        let provider: String = r.try_get("provider")?;
        let username: Option<String> = r.try_get("username")?;
        let ct: Vec<u8> = r.try_get("ciphertext")?;
        let nonce: Vec<u8> = r.try_get("nonce")?;

        let plain = cipher
            .decrypt(&ct, &nonce)
            .map_err(|e| DbError::InvalidDomainValue(e.to_string()))?;
        let secret = String::from_utf8(plain)
            .map_err(|_| DbError::InvalidDomainValue("non-UTF8 credential secret".to_owned()))?;

        let effective_user = username
            .map(|u| u.trim().to_owned())
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| default_git_username(&provider).to_owned());

        Ok(Some((provider, effective_user, secret)))
    }

    pub async fn update(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        id: &str,
        patch: UpdateCredential<'_>,
    ) -> Result<Option<CredentialMetadata>, DbError> {
        let Some(existing) = Self::get_metadata(pool, id).await? else {
            return Ok(None);
        };
        let name = patch.name.unwrap_or(&existing.name);
        let username = match patch.username {
            Some(u) => u.map(str::to_owned),
            None => existing.username.clone(),
        };
        let now = now_rfc3339();

        if let Some(new_secret) = patch.secret {
            let (ct, nonce) = cipher
                .encrypt(new_secret.as_bytes())
                .map_err(|e| DbError::InvalidDomainValue(e.to_string()))?;
            let key_version = cipher.key_version();
            sqlx::query(
                r#"
                UPDATE credentials
                SET name = ?2, username = ?3, ciphertext = ?4, nonce = ?5,
                    key_version = ?6, updated_at = ?7
                WHERE id = ?1
                "#,
            )
            .bind(id)
            .bind(name)
            .bind(&username)
            .bind(&ct)
            .bind(nonce.as_slice())
            .bind(key_version)
            .bind(&now)
            .execute(pool)
            .await?;
        } else {
            sqlx::query(
                "UPDATE credentials SET name = ?2, username = ?3, updated_at = ?4 WHERE id = ?1",
            )
            .bind(id)
            .bind(name)
            .bind(&username)
            .bind(&now)
            .execute(pool)
            .await?;
        }

        Self::get_metadata(pool, id).await
    }

    pub async fn delete(pool: &SqlitePool, id: &str) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM credentials WHERE id = ?1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}

pub fn default_git_username(provider: &str) -> &'static str {
    match provider {
        "github" => "x-access-token",
        "gitlab" => "oauth2",
        _ => "git",
    }
}

fn row_to_metadata(r: sqlx::sqlite::SqliteRow) -> Result<CredentialMetadata, DbError> {
    Ok(CredentialMetadata {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        provider: r.try_get("provider")?,
        kind: r.try_get("kind")?,
        username: r.try_get("username")?,
        key_version: r.try_get("key_version")?,
        projects_count: r.try_get("projects_count")?,
        created_by: r.try_get("created_by")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}
