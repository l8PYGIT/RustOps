use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};

use super::{DbError, format_utc, new_id, now_rfc3339, parse_utc};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct UserRecord {
    pub id: String,
    pub username: String,
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub role: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct SessionRecord {
    pub id: String,
    pub user_id: String,
    #[serde(skip_serializing)]
    pub token_hash: String,
    pub csrf_token: String,
    pub expires_at: String,
    pub revoked_at: Option<String>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub created_at: String,
    pub last_seen_at: String,
}

#[derive(Debug, Clone)]
pub struct NewSession {
    pub user_id: String,
    pub token_hash: String,
    pub csrf_token: String,
    pub expires_at: DateTime<Utc>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
}

pub struct UserRepo;

impl UserRepo {
    pub async fn count_users(pool: &SqlitePool) -> Result<i64, DbError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(pool)
            .await?;
        Ok(count)
    }

    pub async fn create_user(
        pool: &SqlitePool,
        username: &str,
        password_hash: &str,
        role: &str,
    ) -> Result<UserRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        let user = sqlx::query_as::<_, UserRecord>(
            "INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)
             RETURNING id, username, password_hash, role, created_at, updated_at",
        )
        .bind(&id)
        .bind(username)
        .bind(password_hash)
        .bind(role)
        .bind(&now)
        .bind(&now)
        .fetch_one(pool)
        .await?;
        Ok(user)
    }

    pub async fn find_by_username(
        pool: &SqlitePool,
        username: &str,
    ) -> Result<Option<UserRecord>, DbError> {
        let user = sqlx::query_as::<_, UserRecord>(
            "SELECT id, username, password_hash, role, created_at, updated_at
             FROM users
             WHERE username = ?",
        )
        .bind(username)
        .fetch_optional(pool)
        .await?;
        Ok(user)
    }

    pub async fn find_by_id(pool: &SqlitePool, id: &str) -> Result<Option<UserRecord>, DbError> {
        let user = sqlx::query_as::<_, UserRecord>(
            "SELECT id, username, password_hash, role, created_at, updated_at
             FROM users
             WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(user)
    }

    pub async fn create_session(
        pool: &SqlitePool,
        new_session: NewSession,
    ) -> Result<SessionRecord, DbError> {
        let id = new_id();
        let now = now_rfc3339();
        let expires_at = format_utc(new_session.expires_at);
        let session = sqlx::query_as::<_, SessionRecord>(
            "INSERT INTO sessions (
                id, user_id, token_hash, csrf_token, expires_at,
                revoked_at, ip_address, user_agent, created_at, last_seen_at
             )
             VALUES (?, ?, ?, ?, ?, NULL, ?, ?, ?, ?)
             RETURNING id, user_id, token_hash, csrf_token, expires_at,
                       revoked_at, ip_address, user_agent, created_at, last_seen_at",
        )
        .bind(&id)
        .bind(&new_session.user_id)
        .bind(&new_session.token_hash)
        .bind(&new_session.csrf_token)
        .bind(&expires_at)
        .bind(&new_session.ip_address)
        .bind(&new_session.user_agent)
        .bind(&now)
        .bind(&now)
        .fetch_one(pool)
        .await?;
        Ok(session)
    }

    pub async fn find_active_session_by_hash(
        pool: &SqlitePool,
        token_hash: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<SessionRecord>, DbError> {
        let now_str = format_utc(now);
        let session = sqlx::query_as::<_, SessionRecord>(
            "SELECT id, user_id, token_hash, csrf_token, expires_at,
                    revoked_at, ip_address, user_agent, created_at, last_seen_at
             FROM sessions
             WHERE token_hash = ?
               AND revoked_at IS NULL
               AND expires_at > ?",
        )
        .bind(token_hash)
        .bind(&now_str)
        .fetch_optional(pool)
        .await?;
        Ok(session)
    }

    pub async fn touch_session(
        pool: &SqlitePool,
        session_id: &str,
        now: DateTime<Utc>,
        idle_hours: u64,
        max_days: u64,
    ) -> Result<Option<SessionRecord>, DbError> {
        let now_str = format_utc(now);
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT created_at
             FROM sessions
             WHERE id = ?
               AND revoked_at IS NULL
               AND expires_at > ?",
        )
        .bind(session_id)
        .bind(&now_str)
        .fetch_optional(pool)
        .await?;

        let Some((created_at_str,)) = row else {
            return Ok(None);
        };

        let created_at = parse_utc(&created_at_str)?;
        let idle_secs = i64::try_from(idle_hours)
            .unwrap_or(i64::MAX)
            .saturating_mul(3600);
        let max_secs = i64::try_from(max_days)
            .unwrap_or(i64::MAX)
            .saturating_mul(86_400);

        let idle_expiry = now
            .checked_add_signed(TimeDelta::seconds(idle_secs))
            .unwrap_or(now);
        let absolute_expiry = created_at
            .checked_add_signed(TimeDelta::seconds(max_secs))
            .unwrap_or(created_at);
        let new_expires_at = format_utc(std::cmp::min(idle_expiry, absolute_expiry));

        let updated = sqlx::query_as::<_, SessionRecord>(
            "UPDATE sessions
             SET last_seen_at = ?,
                 expires_at = ?
             WHERE id = ?
               AND revoked_at IS NULL
               AND expires_at > ?
             RETURNING id, user_id, token_hash, csrf_token, expires_at,
                       revoked_at, ip_address, user_agent, created_at, last_seen_at",
        )
        .bind(&now_str)
        .bind(&new_expires_at)
        .bind(session_id)
        .bind(&now_str)
        .fetch_optional(pool)
        .await?;

        Ok(updated)
    }

    pub async fn revoke_session(
        pool: &SqlitePool,
        session_id: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, DbError> {
        let now_str = format_utc(now);
        let res = sqlx::query(
            "UPDATE sessions
             SET revoked_at = ?
             WHERE id = ? AND revoked_at IS NULL",
        )
        .bind(&now_str)
        .bind(session_id)
        .execute(pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }
}
