use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::crypto::SecretsCipher;
use crate::db::{DbError, ProjectRecord, ProjectRepo, new_id, now_rfc3339};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackRecord {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub network_mode: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct NewStack {
    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub network_mode: String,
}

#[derive(Debug, Default, Clone)]
pub struct UpdateStack {
    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub network_mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackSecretMetadata {
    pub id: String,
    pub stack_id: String,
    pub key: String,
    pub key_version: i64,
    pub updated_at: String,
}

pub struct StackRepo;

impl StackRepo {
    pub async fn create(pool: &SqlitePool, new: NewStack) -> Result<StackRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        let network_mode = normalize_network_mode(&new.network_mode);
        sqlx::query(
            r#"
            INSERT INTO project_stacks (id, slug, name, description, network_mode, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
            "#,
        )
        .bind(&id)
        .bind(&new.slug)
        .bind(&new.name)
        .bind(&new.description)
        .bind(&network_mode)
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(StackRecord {
            id,
            slug: new.slug,
            name: new.name,
            description: new.description,
            network_mode,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn list(pool: &SqlitePool) -> Result<Vec<StackRecord>, DbError> {
        let rows = sqlx::query(
            r#"
            SELECT id, slug, name, description, network_mode, created_at, updated_at
            FROM project_stacks
            ORDER BY name ASC, slug ASC
            "#,
        )
        .fetch_all(pool)
        .await?;

        rows.into_iter().map(row_to_stack).collect()
    }

    pub async fn get_by_id_or_slug(
        pool: &SqlitePool,
        key: &str,
    ) -> Result<Option<StackRecord>, DbError> {
        let row = sqlx::query(
            r#"
            SELECT id, slug, name, description, network_mode, created_at, updated_at
            FROM project_stacks
            WHERE id = ?1 OR slug = ?1
            LIMIT 1
            "#,
        )
        .bind(key)
        .fetch_optional(pool)
        .await?;

        row.map(row_to_stack).transpose()
    }

    pub async fn update(
        pool: &SqlitePool,
        stack_id: &str,
        patch: UpdateStack,
    ) -> Result<Option<StackRecord>, DbError> {
        let Some(existing) = Self::get_by_id_or_slug(pool, stack_id).await? else {
            return Ok(None);
        };
        let name = patch.name.unwrap_or(existing.name);
        let description = patch.description.unwrap_or(existing.description);
        let network_mode = patch
            .network_mode
            .map(|m| normalize_network_mode(&m))
            .unwrap_or_else(|| existing.network_mode.clone());
        let network_mode_changed = network_mode != existing.network_mode;
        let now = now_rfc3339();
        let mut tx = pool.begin().await?;

        sqlx::query(
            r#"
            UPDATE project_stacks
            SET name = ?2,
                description = ?3,
                network_mode = ?4,
                updated_at = ?5
            WHERE id = ?1
            "#,
        )
        .bind(&existing.id)
        .bind(&name)
        .bind(&description)
        .bind(&network_mode)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        if network_mode_changed {
            sqlx::query(
                r#"
                UPDATE projects
                SET active_env_fingerprint = 'stale:network_mode',
                    updated_at = ?2
                WHERE stack_id = ?1
                  AND active_env_fingerprint IS NOT NULL
                "#,
            )
            .bind(&existing.id)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;

        Self::get_by_id_or_slug(pool, &existing.id).await
    }

    pub async fn delete(pool: &SqlitePool, stack_id: &str) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM project_stacks WHERE id = ?1")
            .bind(stack_id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn list_members(
        pool: &SqlitePool,
        stack_id: &str,
    ) -> Result<Vec<ProjectRecord>, DbError> {
        ProjectRepo::list_by_stack(pool, stack_id).await
    }

    /// Atomically replaces the membership and `deploy_order` of a stack.
    /// Projects previously in this stack that are omitted from `members` are detached (`stack_id = NULL`).
    pub async fn set_members(
        pool: &SqlitePool,
        stack_id: &str,
        members: &[(String, i32)],
    ) -> Result<Vec<ProjectRecord>, DbError> {
        let now = now_rfc3339();
        let mut tx = pool.begin().await?;

        sqlx::query("UPDATE projects SET stack_id = NULL, updated_at = ?2 WHERE stack_id = ?1")
            .bind(stack_id)
            .bind(&now)
            .execute(&mut *tx)
            .await?;

        for (project_id, deploy_order) in members {
            sqlx::query(
                r#"
                UPDATE projects
                SET stack_id = ?2, deploy_order = ?3, updated_at = ?4
                WHERE id = ?1 OR slug = ?1
                "#,
            )
            .bind(project_id)
            .bind(stack_id)
            .bind(*deploy_order)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query("UPDATE project_stacks SET updated_at = ?2 WHERE id = ?1")
            .bind(stack_id)
            .bind(&now)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Self::list_members(pool, stack_id).await
    }

    pub async fn upsert_secret(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        stack_id: &str,
        key: &str,
        plaintext_value: &str,
    ) -> Result<StackSecretMetadata, DbError> {
        let (ct, nonce) = cipher
            .encrypt(plaintext_value.as_bytes())
            .map_err(|e| DbError::InvalidDomainValue(e.to_string()))?;
        let id = new_id();
        let now = now_rfc3339();
        let key_version = cipher.key_version();

        sqlx::query(
            r#"
            INSERT INTO stack_secrets (id, stack_id, key, ciphertext, nonce, key_version, created_at, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
            ON CONFLICT(stack_id, key) DO UPDATE SET
                ciphertext = excluded.ciphertext,
                nonce = excluded.nonce,
                key_version = excluded.key_version,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&id)
        .bind(stack_id)
        .bind(key)
        .bind(&ct)
        .bind(nonce.as_slice())
        .bind(key_version)
        .bind(&now)
        .execute(pool)
        .await?;

        Ok(StackSecretMetadata {
            id,
            stack_id: stack_id.to_owned(),
            key: key.to_owned(),
            key_version,
            updated_at: now,
        })
    }

    pub async fn list_secret_metadata(
        pool: &SqlitePool,
        stack_id: &str,
    ) -> Result<Vec<StackSecretMetadata>, DbError> {
        let rows = sqlx::query(
            "SELECT id, stack_id, key, key_version, updated_at FROM stack_secrets WHERE stack_id = ?1 ORDER BY key ASC",
        )
        .bind(stack_id)
        .fetch_all(pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                Ok(StackSecretMetadata {
                    id: r.try_get("id")?,
                    stack_id: r.try_get("stack_id")?,
                    key: r.try_get("key")?,
                    key_version: r.try_get("key_version")?,
                    updated_at: r.try_get("updated_at")?,
                })
            })
            .collect()
    }

    pub async fn decrypt_all_for_stack(
        pool: &SqlitePool,
        cipher: &SecretsCipher,
        stack_id: &str,
    ) -> Result<Vec<(String, String)>, DbError> {
        let rows = sqlx::query(
            "SELECT key, ciphertext, nonce FROM stack_secrets WHERE stack_id = ?1 ORDER BY key ASC",
        )
        .bind(stack_id)
        .fetch_all(pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let key: String = row.try_get("key")?;
            let ct: Vec<u8> = row.try_get("ciphertext")?;
            let nonce: Vec<u8> = row.try_get("nonce")?;
            let plain = cipher
                .decrypt(&ct, &nonce)
                .map_err(|e| DbError::InvalidDomainValue(e.to_string()))?;
            let val =
                String::from_utf8(plain).map_err(|e| DbError::InvalidDomainValue(e.to_string()))?;
            out.push((key, val));
        }
        Ok(out)
    }

    pub async fn delete_secret(
        pool: &SqlitePool,
        stack_id: &str,
        key: &str,
    ) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM stack_secrets WHERE stack_id = ?1 AND key = ?2")
            .bind(stack_id)
            .bind(key)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}

fn normalize_network_mode(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "shared" => "shared".to_owned(),
        _ => "isolated".to_owned(),
    }
}

fn row_to_stack(row: sqlx::sqlite::SqliteRow) -> Result<StackRecord, DbError> {
    Ok(StackRecord {
        id: row.try_get("id")?,
        slug: row.try_get("slug")?,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        network_mode: row.try_get("network_mode")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}
