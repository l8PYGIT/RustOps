use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Extension, Path, State};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use rustops_protocol::normalize_registry_host;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{
    AuditRepo, CredentialRepo, NewAuditEntry, NewCredential, NewRegistryCredential,
    RegistryCredentialRepo, UpdateCredential, UpdateRegistryCredential,
};
use crate::redact::redact_log_line;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteRepoView {
    pub full_name: String,
    pub name: String,
    pub clone_url: String,
    pub default_branch: String,
    pub private: bool,
    pub description: Option<String>,
    pub updated_at: Option<String>,
}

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

/// Explicitly decrypts and returns a saved Git credential secret for operator inspection.
/// Uses POST (CSRF-protected for browser sessions), disables HTTP caching, and writes a
/// metadata-only audit record without ever logging the plaintext secret.
pub async fn reveal_credential(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let meta = CredentialRepo::get_metadata(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("credential '{id}' not found")))?;

    let Some((_, _, secret)) =
        CredentialRepo::decrypt_provider_auth(&state.db.reader, &state.cipher, &id)
            .await
            .map_err(|err| {
                ApiError::internal(&request_id, format!("failed decrypting credential: {err}"))
            })?
    else {
        return Err(ApiError::not_found(
            &request_id,
            format!("credential '{id}' not found"),
        ));
    };

    // Audit metadata ONLY — NEVER log secret value!
    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "credential.reveal".to_owned(),
            target_type: Some("credential".to_owned()),
            target_id: Some(meta.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "name": meta.name,
                "provider": meta.provider,
                "key_version": meta.key_version,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "id": meta.id,
            "secret": secret,
            "key_version": meta.key_version,
        })),
    ))
}

#[derive(Debug, Deserialize)]
pub struct CreateRegistryCredentialRequest {
    pub name: String,
    pub registry: String,
    pub username: String,
    pub password_or_token: String,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateRegistryCredentialRequest {
    pub name: Option<String>,
    pub registry: Option<String>,
    pub username: Option<String>,
    pub password_or_token: Option<String>,
    pub is_default: Option<bool>,
}

fn validate_registry_username(raw: &str) -> Result<String, &'static str> {
    let u = raw.trim();
    if u.is_empty() || u.len() > 128 {
        return Err("registry username must be 1..128 characters");
    }
    if u.chars().any(|c| matches!(c, '\0' | '\r' | '\n' | ':')) {
        return Err("registry username contains forbidden characters");
    }
    Ok(u.to_owned())
}

pub async fn list_registry_credentials(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let credentials = RegistryCredentialRepo::list(&state.db.reader)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({
        "registry_credentials": credentials,
        "total": credentials.len(),
    })))
}

pub async fn create_registry_credential(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<CreateRegistryCredentialRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let name = req.name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(ApiError::bad_request(
            &request_id,
            "registry credential name must be 1..80 characters",
        ));
    }
    let registry = normalize_registry_host(&req.registry)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let username = validate_registry_username(&req.username)
        .map_err(|msg| ApiError::bad_request(&request_id, msg))?;
    let secret = req.password_or_token.trim();
    if secret.is_empty() || secret.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err(ApiError::bad_request(
            &request_id,
            "registry password or token is required and must be a single line",
        ));
    }

    let cred = RegistryCredentialRepo::create(
        &state.db.writer,
        &state.cipher,
        NewRegistryCredential {
            name,
            registry: &registry,
            username: &username,
            password_or_token: secret,
            is_default: req.is_default,
            created_by: &actor.audit_actor(),
        },
    )
    .await
    .map_err(|err| {
        if err.to_string().contains("UNIQUE") {
            ApiError::new(
                StatusCode::CONFLICT,
                "conflict",
                "a registry credential with that name already exists",
                &request_id,
            )
        } else {
            ApiError::internal(
                &request_id,
                format!("failed saving registry credential: {err}"),
            )
        }
    })?;

    // Audit metadata ONLY — NEVER log secret value!
    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "registry_credential.create".to_owned(),
            target_type: Some("registry_credential".to_owned()),
            target_id: Some(cred.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "name": cred.name,
                "registry": cred.registry,
                "is_default": cred.is_default,
                "key_version": cred.key_version,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((
        StatusCode::CREATED,
        Json(json!({ "registry_credential": cred })),
    ))
}

pub async fn update_registry_credential(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
    Json(req): Json<UpdateRegistryCredentialRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let name = match req.name.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.len() > 80 {
                return Err(ApiError::bad_request(
                    &request_id,
                    "registry credential name must be 1..80 characters",
                ));
            }
            Some(trimmed)
        }
        None => None,
    };
    let registry = match req.registry.as_deref() {
        Some(raw) => Some(
            normalize_registry_host(raw).map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        ),
        None => None,
    };
    let username = match req.username.as_deref() {
        Some(raw) => Some(
            validate_registry_username(raw)
                .map_err(|msg| ApiError::bad_request(&request_id, msg))?,
        ),
        None => None,
    };
    let password_or_token = match req.password_or_token.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
                return Err(ApiError::bad_request(
                    &request_id,
                    "registry password or token must be a single line",
                ));
            } else {
                Some(trimmed)
            }
        }
        None => None,
    };

    let updated = RegistryCredentialRepo::update(
        &state.db.writer,
        &state.cipher,
        &id,
        UpdateRegistryCredential {
            name,
            registry: registry.as_deref(),
            username: username.as_deref(),
            password_or_token,
            is_default: req.is_default,
        },
    )
    .await
    .map_err(|err| {
        if err.to_string().contains("UNIQUE") {
            ApiError::new(
                StatusCode::CONFLICT,
                "conflict",
                "a registry credential with that name already exists",
                &request_id,
            )
        } else {
            ApiError::internal(
                &request_id,
                format!("failed updating registry credential: {err}"),
            )
        }
    })?
    .ok_or_else(|| {
        ApiError::not_found(&request_id, format!("registry credential '{id}' not found"))
    })?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "registry_credential.update".to_owned(),
            target_type: Some("registry_credential".to_owned()),
            target_id: Some(updated.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "name": updated.name,
                "registry": updated.registry,
                "is_default": updated.is_default,
                "rotated_secret": password_or_token.is_some(),
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "registry_credential": updated })))
}

pub async fn delete_registry_credential(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let deleted = RegistryCredentialRepo::delete(&state.db.writer, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    if !deleted {
        return Err(ApiError::not_found(
            &request_id,
            format!("registry credential '{id}' not found"),
        ));
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "registry_credential.delete".to_owned(),
            target_type: Some("registry_credential".to_owned()),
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

/// Explicitly decrypts and returns a saved container registry credential token for operator
/// inspection. Uses POST (CSRF-protected for browser sessions), disables HTTP caching, and writes
/// a metadata-only audit record without ever logging the plaintext secret.
pub async fn reveal_registry_credential(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let meta = RegistryCredentialRepo::get_metadata(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("registry credential '{id}' not found"))
        })?;

    let Some(auth) =
        RegistryCredentialRepo::decrypt_by_id(&state.db.reader, &state.cipher, &id)
            .await
            .map_err(|err| {
                ApiError::internal(
                    &request_id,
                    format!("failed decrypting registry credential: {err}"),
                )
            })?
    else {
        return Err(ApiError::not_found(
            &request_id,
            format!("registry credential '{id}' not found"),
        ));
    };

    // Audit metadata ONLY — NEVER log secret value!
    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "registry_credential.reveal".to_owned(),
            target_type: Some("registry_credential".to_owned()),
            target_id: Some(meta.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "name": meta.name,
                "registry": meta.registry,
                "key_version": meta.key_version,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "id": meta.id,
            "password_or_token": auth.password_or_token,
            "key_version": meta.key_version,
        })),
    ))
}

/// Fetches repositories accessible to a saved GitHub or GitLab credential using `curl --config -`
/// (auth header passed strictly over stdin, never CLI args/logs).
pub async fn list_credential_repos(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some((provider, _user, secret)) =
        CredentialRepo::decrypt_provider_auth(&state.db.reader, &state.cipher, &id)
            .await
            .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
    else {
        return Err(ApiError::not_found(
            &request_id,
            format!("credential '{id}' not found"),
        ));
    };

    let (api_url, stdin_config) = match provider.as_str() {
        "github" => {
            let base = std::env::var("RUSTOPS_GITHUB_API_BASE")
                .unwrap_or_else(|_| "https://api.github.com".to_owned());
            let url = format!(
                "{}/user/repos?sort=updated&per_page=100&affiliation=owner,collaborator,organization_member",
                base.trim_end_matches('/')
            );
            let sanitized_secret = secret.replace(['\n', '\r', '"'], "");
            let cfg = format!(
                "header = \"Authorization: Bearer {sanitized_secret}\"\nheader = \"Accept: application/vnd.github+json\"\nheader = \"X-GitHub-Api-Version: 2022-11-28\"\nheader = \"User-Agent: RustOps/1.3\"\n"
            );
            (url, cfg)
        }
        "gitlab" => {
            let base = std::env::var("RUSTOPS_GITLAB_API_BASE")
                .unwrap_or_else(|_| "https://gitlab.com".to_owned());
            let url = format!(
                "{}/api/v4/projects?membership=true&simple=true&per_page=100&order_by=updated_at",
                base.trim_end_matches('/')
            );
            let sanitized_secret = secret.replace(['\n', '\r', '"'], "");
            let cfg = format!(
                "header = \"PRIVATE-TOKEN: {sanitized_secret}\"\nheader = \"User-Agent: RustOps/1.3\"\n"
            );
            (url, cfg)
        }
        other => {
            return Err(ApiError::bad_request(
                &request_id,
                format!(
                    "automatic repository listing is supported for github and gitlab credentials (got '{other}'); paste the repository URL manually"
                ),
            ));
        }
    };

    let mut cmd = Command::new("curl");
    let allow_http =
        api_url.starts_with("http://127.0.0.1") || api_url.starts_with("http://localhost");
    if allow_http {
        cmd.args(["-fsSL", "--max-time", "15", "--config", "-", &api_url]);
    } else {
        cmd.args([
            "-fsSL",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--max-time",
            "15",
            "--config",
            "-",
            &api_url,
        ]);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|err| {
        ApiError::internal(
            &request_id,
            format!("failed executing curl to list repositories (is curl installed?): {err}"),
        )
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_config.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let out = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                "timeout",
                "timed out fetching repositories from provider",
                &request_id,
            )
        })?
        .map_err(|err| ApiError::internal(&request_id, format!("curl error: {err}")))?;

    if !out.status.success() {
        let stderr = redact_log_line(&String::from_utf8_lossy(&out.stderr), &[secret]);
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "provider_error",
            format!(
                "failed fetching repositories from {provider} (check token permissions / expiration): {}",
                stderr.trim()
            ),
            &request_id,
        ));
    }

    let repos = parse_provider_repos(&provider, &out.stdout).map_err(|msg| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "provider_parse_error",
            msg,
            &request_id,
        )
    })?;

    Ok(Json(json!({
        "provider": provider,
        "repos": repos,
        "total": repos.len(),
    })))
}

pub fn parse_provider_repos(provider: &str, body: &[u8]) -> Result<Vec<RemoteRepoView>, String> {
    let items: Vec<serde_json::Value> =
        serde_json::from_slice(body).map_err(|e| format!("invalid JSON from {provider}: {e}"))?;

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if provider == "github" {
            let full_name = item["full_name"].as_str().unwrap_or("").trim();
            let clone_url = item["clone_url"].as_str().unwrap_or("").trim();
            if full_name.is_empty() || clone_url.is_empty() {
                continue;
            }
            let name = item["name"]
                .as_str()
                .unwrap_or_else(|| full_name.rsplit('/').next().unwrap_or(full_name))
                .to_owned();
            let default_branch = item["default_branch"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("main")
                .to_owned();
            out.push(RemoteRepoView {
                full_name: full_name.to_owned(),
                name,
                clone_url: clone_url.to_owned(),
                default_branch,
                private: item["private"].as_bool().unwrap_or(false),
                description: item["description"].as_str().map(str::to_owned),
                updated_at: item["updated_at"].as_str().map(str::to_owned),
            });
        } else {
            let full_name = item["path_with_namespace"].as_str().unwrap_or("").trim();
            let clone_url = item["http_url_to_repo"].as_str().unwrap_or("").trim();
            if full_name.is_empty() || clone_url.is_empty() {
                continue;
            }
            let name = item["path"]
                .as_str()
                .or_else(|| item["name"].as_str())
                .unwrap_or(full_name)
                .to_owned();
            let default_branch = item["default_branch"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("main")
                .to_owned();
            let visibility = item["visibility"].as_str().unwrap_or("private");
            out.push(RemoteRepoView {
                full_name: full_name.to_owned(),
                name,
                clone_url: clone_url.to_owned(),
                default_branch,
                private: visibility != "public",
                description: item["description"].as_str().map(str::to_owned),
                updated_at: item["last_activity_at"].as_str().map(str::to_owned),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_and_gitlab_repo_payloads() {
        let gh = br#"[{"full_name":"l8PYGIT/RustOps","name":"RustOps","clone_url":"https://github.com/l8PYGIT/RustOps.git","default_branch":"main","private":false,"description":"Local PaaS","updated_at":"2026-12-13T12:00:00Z"}]"#;
        let parsed = parse_provider_repos("github", gh).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].full_name, "l8PYGIT/RustOps");
        assert_eq!(parsed[0].default_branch, "main");
        assert!(!parsed[0].private);

        let gl = br#"[{"path_with_namespace":"team/api","path":"api","http_url_to_repo":"https://gitlab.com/team/api.git","default_branch":"develop","visibility":"private","last_activity_at":"2026-12-13T12:00:00Z"}]"#;
        let parsed_gl = parse_provider_repos("gitlab", gl).unwrap();
        assert_eq!(parsed_gl.len(), 1);
        assert_eq!(parsed_gl[0].clone_url, "https://gitlab.com/team/api.git");
        assert!(parsed_gl[0].private);
    }
}
