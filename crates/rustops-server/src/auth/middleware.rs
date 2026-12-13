use std::net::{IpAddr, SocketAddr};

use axum::Json;
use axum::extract::{ConnectInfo, FromRef, FromRequestParts};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use serde_json::json;

use crate::db::{DbPools, UserRepo};

use super::{hash_session_token, verify_csrf_and_origin};

pub const SESSION_COOKIE_NAME: &str = "rustops_session";
pub const CSRF_COOKIE_NAME: &str = "rustops_csrf";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    WebAdmin {
        user_id: String,
        username: String,
        session_id: String,
    },
    LocalCli {
        uid: u32,
    },
}

impl Actor {
    pub fn audit_actor(&self) -> String {
        match self {
            Self::WebAdmin { username, .. } => username.clone(),
            Self::LocalCli { uid } => format!("cli:uid:{uid}"),
        }
    }

    pub const fn actor_type(&self) -> &'static str {
        match self {
            Self::WebAdmin { .. } => "web",
            Self::LocalCli { .. } => "cli",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerInfo {
    Tcp(SocketAddr),
    UnixCli { uid: u32 },
}

#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub trusted_proxies: Vec<IpAddr>,
    pub session_idle_hours: u64,
    pub session_max_days: u64,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            trusted_proxies: Vec::new(),
            session_idle_hours: 24,
            session_max_days: 7,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AuthState {
    pub db: DbPools,
    pub config: AuthConfig,
}

#[derive(Debug)]
pub struct AuthRejection {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub request_id: String,
}

impl AuthRejection {
    fn unauthorized(message: impl Into<String>, request_id: String) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: "unauthorized",
            message: message.into(),
            request_id,
        }
    }

    fn forbidden(code: &'static str, message: impl Into<String>, request_id: String) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code,
            message: message.into(),
            request_id,
        }
    }
}

impl IntoResponse for AuthRejection {
    fn into_response(self) -> Response {
        let body = json!({
            "error": {
                "code": self.code,
                "message": self.message,
                "request_id": self.request_id,
            }
        });
        (self.status, Json(body)).into_response()
    }
}

impl<S> FromRequestParts<S> for Actor
where
    AuthState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = AuthRejection;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let request_id = parts
            .headers
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();

        let peer = parts
            .extensions
            .get::<PeerInfo>()
            .copied()
            .or_else(|| {
                parts
                    .extensions
                    .get::<ConnectInfo<SocketAddr>>()
                    .map(|ci| PeerInfo::Tcp(ci.0))
            })
            .unwrap_or_else(|| PeerInfo::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))));

        let peer_addr = match peer {
            PeerInfo::UnixCli { uid } => return Ok(Actor::LocalCli { uid }),
            PeerInfo::Tcp(addr) => addr,
        };

        let auth = AuthState::from_ref(state);
        let raw_token = extract_cookie(&parts.headers, SESSION_COOKIE_NAME).ok_or_else(|| {
            AuthRejection::unauthorized("authentication required", request_id.clone())
        })?;

        let token_hash = hash_session_token(raw_token);
        let now = Utc::now();

        let session = UserRepo::find_active_session_by_hash(&auth.db.reader, &token_hash, now)
            .await
            .map_err(|_| {
                AuthRejection::unauthorized("session validation failed", request_id.clone())
            })?
            .ok_or_else(|| {
                AuthRejection::unauthorized("invalid or expired session", request_id.clone())
            })?;

        let user = UserRepo::find_by_id(&auth.db.reader, &session.user_id)
            .await
            .map_err(|_| AuthRejection::unauthorized("user lookup failed", request_id.clone()))?
            .ok_or_else(|| {
                AuthRejection::unauthorized("session user not found", request_id.clone())
            })?;

        let touched = UserRepo::touch_session(
            &auth.db.writer,
            &session.id,
            now,
            auth.config.session_idle_hours,
            auth.config.session_max_days,
        )
        .await
        .map_err(|_| AuthRejection::unauthorized("session update failed", request_id.clone()))?;

        let active_session = touched.ok_or_else(|| {
            AuthRejection::unauthorized("invalid or expired session", request_id.clone())
        })?;

        if is_unsafe_method(&parts.method) {
            let peer_is_trusted_proxy = auth.config.trusted_proxies.contains(&peer_addr.ip());
            verify_csrf_and_origin(
                &active_session.csrf_token,
                &parts.headers,
                peer_is_trusted_proxy,
            )
            .map_err(|err| AuthRejection::forbidden("csrf_failed", err.to_string(), request_id))?;
        }

        Ok(Actor::WebAdmin {
            user_id: user.id,
            username: user.username,
            session_id: active_session.id,
        })
    }
}

fn is_unsafe_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

pub fn extract_cookie<'a>(headers: &'a HeaderMap, cookie_name: &str) -> Option<&'a str> {
    for raw_header in headers.get_all(header::COOKIE) {
        let Ok(header_str) = raw_header.to_str() else {
            continue;
        };
        for pair in header_str.split(';') {
            let pair = pair.trim();
            if let Some((name, value)) = pair.split_once('=')
                && name.trim() == cookie_name
            {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value);
                }
            }
        }
    }
    None
}
