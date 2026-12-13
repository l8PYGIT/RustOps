pub mod middleware;
pub mod rate_limit;

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use axum::http::{HeaderMap, Uri, header, uri::Authority};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;

pub use middleware::{Actor, AuthConfig, AuthRejection, AuthState, PeerInfo};
pub use rate_limit::{LoginRateLimiter, extract_client_ip};

pub const MIN_PASSWORD_LEN: usize = 12;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("password must be at least {MIN_PASSWORD_LEN} characters")]
    PasswordTooShort,
    #[error("password hashing failed: {0}")]
    HashingFailed(String),
    #[error("missing X-RustOps-CSRF header")]
    MissingCsrf,
    #[error("invalid X-RustOps-CSRF header")]
    InvalidCsrf,
    #[error("origin does not match host")]
    OriginMismatch,
}

pub fn hash_password(password: &str) -> Result<String, AuthError> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(AuthError::PasswordTooShort);
    }

    let params =
        Params::new(19456, 2, 1, None).map_err(|err| AuthError::HashingFailed(err.to_string()))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);

    let mut salt_bytes = [0u8; 16];
    OsRng.fill_bytes(&mut salt_bytes);
    let salt = SaltString::encode_b64(&salt_bytes)
        .map_err(|err| AuthError::HashingFailed(err.to_string()))?;

    argon2
        .hash_password(password.as_bytes(), &salt)
        .map(|ph| ph.to_string())
        .map_err(|err| AuthError::HashingFailed(err.to_string()))
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub async fn hash_password_async(password: String) -> Result<String, AuthError> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|err| AuthError::HashingFailed(format!("blocking task failed: {err}")))?
}

pub async fn verify_password_async(password: String, hash: String) -> bool {
    tokio::task::spawn_blocking(move || verify_password(&password, &hash))
        .await
        .unwrap_or(false)
}

pub fn generate_random_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn hash_session_token(raw: &str) -> String {
    let digest = Sha256::digest(raw.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub fn verify_csrf_and_origin(
    expected_csrf: &str,
    headers: &HeaderMap,
    peer_is_trusted_proxy: bool,
) -> Result<(), AuthError> {
    let provided = headers
        .get("x-rustops-csrf")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or(AuthError::MissingCsrf)?;

    if expected_csrf.is_empty() || !bool::from(provided.as_bytes().ct_eq(expected_csrf.as_bytes()))
    {
        return Err(AuthError::InvalidCsrf);
    }

    let source_header = headers
        .get(header::ORIGIN)
        .or_else(|| headers.get(header::REFERER));

    if let Some(raw_source) = source_header {
        let source_str = raw_source
            .to_str()
            .map_err(|_| AuthError::OriginMismatch)?
            .trim();
        if source_str.is_empty() || source_str.eq_ignore_ascii_case("null") {
            return Err(AuthError::OriginMismatch);
        }

        let source_uri: Uri = source_str.parse().map_err(|_| AuthError::OriginMismatch)?;
        let source_scheme = source_uri.scheme_str().ok_or(AuthError::OriginMismatch)?;
        let source_auth = source_uri.authority().ok_or(AuthError::OriginMismatch)?;
        if source_auth.as_str().contains('@') {
            return Err(AuthError::OriginMismatch);
        }

        let expected_host_str = if peer_is_trusted_proxy {
            headers
                .get("x-forwarded-host")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(',').next())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    headers
                        .get(header::HOST)
                        .and_then(|v| v.to_str().ok())
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                })
        } else {
            headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|v| !v.is_empty())
        }
        .ok_or(AuthError::OriginMismatch)?;

        if expected_host_str.contains('@') {
            return Err(AuthError::OriginMismatch);
        }
        let expected_auth: Authority = expected_host_str
            .parse()
            .map_err(|_| AuthError::OriginMismatch)?;

        if !source_auth
            .host()
            .eq_ignore_ascii_case(expected_auth.host())
        {
            return Err(AuthError::OriginMismatch);
        }

        let source_port = source_auth.port_u16();
        let expected_port = expected_auth.port_u16();
        let ports_match = match (source_port, expected_port) {
            (Some(a), Some(b)) => a == b,
            (None, None) => true,
            (Some(p), None) | (None, Some(p)) => default_port_for_scheme(source_scheme) == Some(p),
        };
        if !ports_match {
            return Err(AuthError::OriginMismatch);
        }
    }

    Ok(())
}

fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    if scheme.eq_ignore_ascii_case("http") {
        Some(80)
    } else if scheme.eq_ignore_ascii_case("https") {
        Some(443)
    } else {
        None
    }
}
