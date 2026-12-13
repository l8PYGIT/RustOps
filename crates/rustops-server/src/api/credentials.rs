use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::json;

use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{AuditRepo, CredentialRepo, NewAuditEntry, NewCredential, UpdateCredential};

#[derive(Debug, Deserialize)]
pub struct CreateCredentialRequest {
    pub name: String,
    pub provider: String,
    pub username: Option<String>,
    pub secret: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateCredentialRequest {
    pub name: Option<String>,
    pub username: Option<String>,
    pub secret: Option<String>,
}

fn validate_provider(raw: &str) -> Result<String, &'static str> {
    let p = raw.trim().to_ascii_lowercase();
    match p.as_str() {
        "github" | "gitlab" | "gitea" | "generic" => Ok(p),
        _ => Err("provider must be one of: github, gitlab, gitea, generic"),
    }
}

pub async fn list_credentials(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let credentials = CredentialRepo::list(&state.db.reader)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({
        "credentials": credentials,
        "total": credentials.len(),
    })))
}

pub async fn create_credential(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<CreateCredentialRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let name = req.name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(ApiError::bad_request(
            &request_id,
            "credential name must be 1..80 characters",
        ));
    }
    let provider =
        validate_provider(&req.provider).map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let secret = req.secret.trim();
    if secret.is_empty() {
        return Err(ApiError::bad_request(
            &request_id,
            "credential secret/token is required",
        ));
    }
    let username = req
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());

    let cred = CredentialRepo::create(
        &state.db.writer,
        &state.cipher,
        NewCredential {
            name,
            provider: &provider,
            kind: "pat",
            username,
            secret,
            created_by: &actor.audit_actor(),
        },
    )
    .await
    .map_err(|err| {
        if err.to_string().contains("UNIQUE") {
            ApiError::new(
                StatusCode::CONFLICT,
                "conflict",
                "a credential with that name already exists",
                &request_id,
            )
        } else {
            ApiError::internal(&request_id, format!("failed saving credential: {err}"))
        }
    })?;

    // Audit metadata ONLY — NEVER log secret value!
    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "credential.create".to_owned(),
            target_type: Some("credential".to_owned()),
            target_id: Some(cred.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "name": cred.name,
                "provider": cred.provider,
                "key_version": cred.key_version,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((StatusCode::CREATED, Json(json!({ "credential": cred }))))
}

pub async fn update_credential(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    Json(req): Json<UpdateCredentialRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let name = req.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let username = req.username.as_deref().map(|u| {
        let trimmed = u.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    });
    let secret = req
        .secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let updated = CredentialRepo::update(
        &state.db.writer,
        &state.cipher,
        &id,
        UpdateCredential {
            name,
            username,
            secret,
        },
    )
    .await
    .map_err(|err| {
        if err.to_string().contains("UNIQUE") {
            ApiError::new(
                StatusCode::CONFLICT,
                "conflict",
                "a credential with that name already exists",
                &request_id,
            )
        } else {
            ApiError::internal(&request_id, format!("failed updating credential: {err}"))
        }
    })?
    .ok_or_else(|| ApiError::not_found(&request_id, format!("credential '{id}' not found")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "credential.update".to_owned(),
            target_type: Some("credential".to_owned()),
            target_id: Some(updated.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "name": updated.name,
                "rotated_secret": secret.is_some(),
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "credential": updated })))
}

pub async fn delete_credential(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let deleted = CredentialRepo::delete(&state.db.writer, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    if !deleted {
        return Err(ApiError::not_found(
            &request_id,
            format!("credential '{id}' not found"),
        ));
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "credential.delete".to_owned(),
            target_type: Some("credential".to_owned()),
            target_id: Some(id),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({}),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "deleted": true })))
}
