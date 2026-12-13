use std::sync::Arc;
use std::time::Instant;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::middleware::{CSRF_COOKIE_NAME, SESSION_COOKIE_NAME, extract_cookie};
use crate::auth::{
    Actor, extract_client_ip, generate_random_token, hash_session_token, verify_password_async,
};
use crate::config::ServerConfig;
use crate::db::{AuditRepo, NewAuditEntry, NewSession, UserRepo};

use super::{ApiError, AppState, ClientPeer, RequestId, publish_audit_event};

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Serialize)]
pub struct UserView {
    pub id: String,
    pub username: String,
    pub role: String,
}

#[derive(Debug, Serialize)]
pub struct AuthMeResponse {
    pub user: UserView,
    pub csrf_token: String,
}

pub async fn login(
    State(state): State<Arc<AppState>>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    ClientPeer(peer_ip): ClientPeer,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let payload: LoginRequest = serde_json::from_slice(&body)
        .map_err(|err| ApiError::bad_request(&req_id, format!("invalid login JSON body: {err}")))?;

    let peer_is_trusted_proxy = state.config.trusted_proxies.contains(&peer_ip);
    let client_ip = extract_client_ip(peer_ip, &headers, &state.config.trusted_proxies);
    let username = payload.username.trim().to_owned();
    let now_inst = Instant::now();

    if let Err(retry_after) = state.rate_limiter.check(client_ip, &username, now_inst) {
        let secs = retry_after.as_secs().max(1);
        return Err(ApiError::too_many_requests(
            req_id,
            format!("too many failed login attempts; retry after {secs}s"),
            secs,
        ));
    }

    let user_count = UserRepo::count_users(&state.db.reader)
        .await
        .map_err(|err| ApiError::internal(&req_id, format!("failed to query users: {err}")))?;

    if user_count == 0 {
        return Err(ApiError::unauthorized(
            req_id,
            "no admin account configured; run `rustops-server init-admin --username admin` first",
        ));
    }

    if username.is_empty() || payload.password.is_empty() {
        state
            .rate_limiter
            .record_failure(client_ip, &username, now_inst);
        return Err(ApiError::unauthorized(
            req_id,
            "invalid username or password",
        ));
    }

    let maybe_user = UserRepo::find_by_username(&state.db.reader, &username)
        .await
        .map_err(|err| ApiError::internal(&req_id, format!("user lookup failed: {err}")))?;

    let Some(user) = maybe_user else {
        state
            .rate_limiter
            .record_failure(client_ip, &username, now_inst);
        record_login_failure(&state, &username, client_ip.to_string(), &req_id).await;
        return Err(ApiError::unauthorized(
            req_id,
            "invalid username or password",
        ));
    };

    let password_ok = verify_password_async(payload.password, user.password_hash.clone()).await;
    if !password_ok {
        state
            .rate_limiter
            .record_failure(client_ip, &username, now_inst);
        record_login_failure(&state, &user.username, client_ip.to_string(), &req_id).await;
        return Err(ApiError::unauthorized(
            req_id,
            "invalid username or password",
        ));
    }

    state.rate_limiter.clear_username(&user.username);

    let raw_token = generate_random_token();
    let token_hash = hash_session_token(&raw_token);
    let csrf_token = generate_random_token();
    let idle_hours = i64::try_from(state.config.session_idle_hours).unwrap_or(24);
    let expires_at = Utc::now() + TimeDelta::hours(idle_hours);
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.chars().take(256).collect());

    let session = UserRepo::create_session(
        &state.db.writer,
        NewSession {
            user_id: user.id.clone(),
            token_hash,
            csrf_token: csrf_token.clone(),
            expires_at,
            ip_address: Some(client_ip.to_string()),
            user_agent,
        },
    )
    .await
    .map_err(|err| ApiError::internal(&req_id, format!("failed to create session: {err}")))?;

    let audit = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: user.username.clone(),
            actor_type: "web".to_owned(),
            action: "auth.login".to_owned(),
            target_type: Some("session".to_owned()),
            target_id: Some(session.id),
            result: "ok".to_owned(),
            request_id: req_id.clone(),
            details_json: json!({
                "ip": client_ip.to_string(),
            }),
        },
    )
    .await
    .map_err(|err| ApiError::internal(&req_id, format!("failed to record login audit: {err}")))?;
    publish_audit_event(&state.events, &audit);

    let secure_cookie = is_https_request(&state.config, &headers, peer_is_trusted_proxy);
    let body = AuthMeResponse {
        user: UserView {
            id: user.id,
            username: user.username,
            role: user.role,
        },
        csrf_token: csrf_token.clone(),
    };

    let mut response = (StatusCode::OK, Json(body)).into_response();
    append_auth_cookies(&mut response, &raw_token, &csrf_token, secure_cookie, false);
    Ok(response)
}

pub async fn logout(
    actor: Actor,
    State(state): State<Arc<AppState>>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    ClientPeer(peer_ip): ClientPeer,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let target_session = match &actor {
        Actor::WebAdmin { session_id, .. } => {
            UserRepo::revoke_session(&state.db.writer, session_id, Utc::now())
                .await
                .map_err(|err| {
                    ApiError::internal(&req_id, format!("failed to revoke session: {err}"))
                })?;
            Some(session_id.clone())
        }
        Actor::LocalCli { .. } => None,
    };

    let audit = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "auth.logout".to_owned(),
            target_type: target_session.as_ref().map(|_| "session".to_owned()),
            target_id: target_session,
            result: "ok".to_owned(),
            request_id: req_id.clone(),
            details_json: json!({}),
        },
    )
    .await
    .map_err(|err| ApiError::internal(&req_id, format!("failed to record logout audit: {err}")))?;
    publish_audit_event(&state.events, &audit);

    let peer_is_trusted_proxy = state.config.trusted_proxies.contains(&peer_ip);
    let secure_cookie = is_https_request(&state.config, &headers, peer_is_trusted_proxy);

    let mut response = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    append_auth_cookies(&mut response, "", "", secure_cookie, true);
    Ok(response)
}

pub async fn me(
    actor: Actor,
    State(state): State<Arc<AppState>>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    headers: HeaderMap,
) -> Result<Json<AuthMeResponse>, ApiError> {
    match actor {
        Actor::WebAdmin {
            user_id,
            username,
            session_id: _,
        } => {
            let user = UserRepo::find_by_id(&state.db.reader, &user_id)
                .await
                .map_err(|err| ApiError::internal(&req_id, format!("failed to load user: {err}")))?
                .ok_or_else(|| ApiError::unauthorized(&req_id, "session user not found"))?;

            let raw_token = extract_cookie(&headers, SESSION_COOKIE_NAME)
                .ok_or_else(|| ApiError::unauthorized(&req_id, "authentication required"))?;
            let token_hash = hash_session_token(raw_token);
            let session =
                UserRepo::find_active_session_by_hash(&state.db.reader, &token_hash, Utc::now())
                    .await
                    .map_err(|err| {
                        ApiError::internal(&req_id, format!("failed to load session: {err}"))
                    })?
                    .ok_or_else(|| ApiError::unauthorized(&req_id, "invalid or expired session"))?;

            Ok(Json(AuthMeResponse {
                user: UserView {
                    id: user.id,
                    username,
                    role: user.role,
                },
                csrf_token: session.csrf_token,
            }))
        }
        Actor::LocalCli { uid } => {
            let id = format!("cli:uid:{uid}");
            Ok(Json(AuthMeResponse {
                user: UserView {
                    id: id.clone(),
                    username: id,
                    role: "cli".to_owned(),
                },
                csrf_token: String::new(),
            }))
        }
    }
}

async fn record_login_failure(state: &AppState, actor: &str, client_ip: String, request_id: &str) {
    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.to_owned(),
            actor_type: "web".to_owned(),
            action: "auth.login".to_owned(),
            target_type: Some("user".to_owned()),
            target_id: None,
            result: "denied".to_owned(),
            request_id: request_id.to_owned(),
            details_json: json!({ "ip": client_ip }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }
}

fn is_https_request(
    config: &ServerConfig,
    headers: &HeaderMap,
    peer_is_trusted_proxy: bool,
) -> bool {
    if config.cookie_secure {
        return true;
    }
    if !peer_is_trusted_proxy {
        return false;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .is_some_and(|proto| proto.eq_ignore_ascii_case("https"))
}

fn append_auth_cookies(
    response: &mut Response,
    raw_session: &str,
    csrf_token: &str,
    secure: bool,
    clear: bool,
) {
    let secure_attr = if secure { "; Secure" } else { "" };
    let max_age_attr = if clear { "; Max-Age=0" } else { "" };

    let session_cookie = format!(
        "{SESSION_COOKIE_NAME}={raw_session}; HttpOnly; SameSite=Lax; Path=/{max_age_attr}{secure_attr}"
    );
    let csrf_cookie =
        format!("{CSRF_COOKIE_NAME}={csrf_token}; SameSite=Lax; Path=/{max_age_attr}{secure_attr}");

    if let Ok(val) = HeaderValue::from_str(&session_cookie) {
        response.headers_mut().append(header::SET_COOKIE, val);
    }
    if let Ok(val) = HeaderValue::from_str(&csrf_cookie) {
        response.headers_mut().append(header::SET_COOKIE, val);
    }
}
