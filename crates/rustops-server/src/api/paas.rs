use std::collections::HashMap;
use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use hmac::{Hmac, Mac};
use rustops_protocol::{
    AgentOperation, AgentResponse, NginxSiteSpec, NginxSslMode, PROTOCOL_VERSION,
    RpcRequestEnvelope,
};
use serde::Deserialize;
use serde_json::json;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::api::services::map_rpc_error;
use crate::api::{ApiError, AppState, RequestId, publish_audit_event};
use crate::auth::Actor;
use crate::db::{
    AuditRepo, DeploymentRepo, DomainRepo, NewAuditEntry, NewDeployment, NewJob,
    NginxSettingsRecord, NginxSettingsRepo, ProjectRepo, SecretRepo, UpsertDomain,
    WebhookDeliveryRepo, new_id,
};

type HmacSha256 = Hmac<Sha256>;

fn default_true() -> bool {
    true
}

fn default_timeout() -> u32 {
    120
}

#[derive(Debug, Deserialize)]
pub struct CreateDomainRequest {
    pub project_id: Option<String>,
    pub domain: String,
    pub upstream: String,
    #[serde(default)]
    pub ssl_enabled: bool,
    pub ssl_mode: Option<String>,
    pub ssl_cert_path: Option<String>,
    pub ssl_key_path: Option<String>,
    #[serde(default = "default_true")]
    pub force_https: bool,
    #[serde(default = "default_true")]
    pub websocket: bool,
    #[serde(default)]
    pub proxy_buffering: bool,
    pub client_max_body_size: Option<String>,
    #[serde(default = "default_timeout")]
    pub proxy_read_timeout_secs: u32,
    #[serde(default)]
    pub issue_cert: bool,
}

#[derive(Debug, Deserialize)]
pub struct UpdateNginxSettingsRequest {
    pub base_domain: Option<String>,
    #[serde(default)]
    pub auto_subdomain_enabled: bool,
    pub default_ssl_mode: Option<String>,
    pub default_ssl_cert_path: Option<String>,
    pub default_ssl_key_path: Option<String>,
    #[serde(default = "default_true")]
    pub default_force_https: bool,
    #[serde(default = "default_true")]
    pub default_websocket: bool,
    #[serde(default)]
    pub default_proxy_buffering: bool,
    pub default_client_max_body_size: Option<String>,
    #[serde(default = "default_timeout")]
    pub default_proxy_read_timeout_secs: u32,
    pub certbot_email: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MigrateLegacyNginxRequest {
    pub source_path: String,
    pub sites: Vec<MigrateSiteItem>,
    #[serde(default = "default_true")]
    pub disable_source: bool,
}

#[derive(Debug, Deserialize)]
pub struct MigrateSiteItem {
    pub domain: String,
    pub upstream: String,
    pub ssl_mode: Option<String>,
    pub ssl_cert_path: Option<String>,
    pub ssl_key_path: Option<String>,
    #[serde(default = "default_true")]
    pub force_https: bool,
    #[serde(default = "default_true")]
    pub websocket: bool,
    #[serde(default)]
    pub proxy_buffering: bool,
    pub client_max_body_size: Option<String>,
    #[serde(default = "default_timeout")]
    pub proxy_read_timeout_secs: u32,
    pub project_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct WebhookPushBody {
    #[serde(rename = "ref")]
    git_ref: Option<String>,
    after: Option<String>,
}

pub async fn list_domains(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let domains = DomainRepo::list(&state.db.reader)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({ "domains": domains, "total": domains.len() })))
}

pub async fn create_domain(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<CreateDomainRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let domain = req.domain.trim().to_ascii_lowercase();
    let upstream = req.upstream.trim().to_owned();

    if !is_safe_domain(&domain) {
        return Err(ApiError::bad_request(
            &request_id,
            format!("invalid or unsafe domain '{domain}'"),
        ));
    }
    if !is_safe_loopback_upstream(&upstream) {
        return Err(ApiError::bad_request(
            &request_id,
            format!(
                "upstream '{upstream}' must be a valid loopback http://127.0.0.1:<port> or http://[::1]:<port>"
            ),
        ));
    }

    let ssl_mode = match req.ssl_mode.as_deref() {
        Some(raw) => NginxSslMode::parse(raw).ok_or_else(|| {
            ApiError::bad_request(
                &request_id,
                format!("invalid ssl_mode '{raw}' (expected http, certbot, or custom)"),
            )
        })?,
        None => {
            if req.ssl_enabled {
                NginxSslMode::Certbot
            } else {
                NginxSslMode::Http
            }
        }
    };

    let (ssl_cert_path, ssl_key_path) = match ssl_mode {
        NginxSslMode::Http => (None, None),
        NginxSslMode::Certbot => (
            Some(format!("/etc/letsencrypt/live/{domain}/fullchain.pem")),
            Some(format!("/etc/letsencrypt/live/{domain}/privkey.pem")),
        ),
        NginxSslMode::Custom => {
            let cert = req
                .ssl_cert_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ApiError::bad_request(
                        &request_id,
                        "ssl_cert_path is required when ssl_mode is custom",
                    )
                })?;
            let key = req
                .ssl_key_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ApiError::bad_request(
                        &request_id,
                        "ssl_key_path is required when ssl_mode is custom",
                    )
                })?;
            if !is_safe_tls_path(cert) || !is_safe_tls_path(key) {
                return Err(ApiError::bad_request(
                    &request_id,
                    "ssl_cert_path and ssl_key_path must be safe absolute paths",
                ));
            }
            (Some(cert.to_owned()), Some(key.to_owned()))
        }
    };

    let client_max_body_size = req
        .client_max_body_size
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if is_safe_body_size(s) {
                Ok(s.to_ascii_lowercase())
            } else {
                Err(ApiError::bad_request(
                    &request_id,
                    format!("invalid client_max_body_size '{s}' (e.g. 20m, 100m)"),
                ))
            }
        })
        .transpose()?;

    // Optional 1-click Certbot issuance before activating HTTPS site block.
    if ssl_mode == NginxSslMode::Certbot && req.issue_cert {
        let email = NginxSettingsRepo::get(&state.db.reader)
            .await
            .ok()
            .and_then(|s| s.certbot_email);
        state
            .agent
            .call(RpcRequestEnvelope {
                version: PROTOCOL_VERSION,
                request_id: request_id.clone(),
                actor: actor.audit_actor(),
                timeout_secs: Some(120),
                operation: AgentOperation::IssueCertbotCert {
                    domain: domain.clone(),
                    email,
                },
            })
            .await
            .map_err(|err| map_rpc_error(err, &request_id))?;
    }

    let timeout_secs = req.proxy_read_timeout_secs.clamp(5, 3600);
    let ssl_enabled = ssl_mode != NginxSslMode::Http;
    let spec = NginxSiteSpec {
        domain: domain.clone(),
        upstream: upstream.clone(),
        ssl_mode,
        ssl_cert_path: ssl_cert_path.clone(),
        ssl_key_path: ssl_key_path.clone(),
        force_https: req.force_https,
        websocket: req.websocket,
        proxy_buffering: req.proxy_buffering,
        client_max_body_size: client_max_body_size.clone(),
        proxy_read_timeout_secs: timeout_secs,
    };

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(25),
            operation: AgentOperation::ApplyNginxSite {
                domain: domain.clone(),
                upstream: upstream.clone(),
                ssl_enabled,
                spec: Some(spec),
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    let (config_path, reloaded) = match resp {
        AgentResponse::NginxApplied {
            config_path,
            reloaded,
        } => (config_path, reloaded),
        other => {
            return Err(ApiError::internal(
                request_id,
                format!("unexpected response to ApplyNginxSite: {other:?}"),
            ));
        }
    };

    let record = DomainRepo::upsert(
        &state.db.writer,
        UpsertDomain {
            project_id: req.project_id,
            domain,
            upstream,
            ssl_enabled,
            ssl_mode: ssl_mode.as_str().to_owned(),
            ssl_cert_path,
            ssl_key_path,
            force_https: req.force_https,
            websocket: req.websocket,
            proxy_buffering: req.proxy_buffering,
            client_max_body_size,
            proxy_read_timeout_secs: timeout_secs,
            auto_managed: false,
            config_path,
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "domain.apply".to_owned(),
            target_type: Some("domain".to_owned()),
            target_id: Some(record.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "domain": record.domain,
                "upstream": record.upstream,
                "ssl_mode": record.ssl_mode,
                "reloaded": reloaded,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok((
        StatusCode::CREATED,
        Json(json!({ "domain": record, "reloaded": reloaded })),
    ))
}

pub async fn delete_domain(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let record = DomainRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("domain '{id}' not found")))?;

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(25),
            operation: AgentOperation::DeleteNginxSite {
                domain: record.domain.clone(),
                config_path: Some(record.config_path.clone()),
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    let (removed_path, reloaded) = match resp {
        AgentResponse::NginxDeleted {
            removed_path,
            reloaded,
            ..
        } => (removed_path, reloaded),
        other => {
            return Err(ApiError::internal(
                request_id,
                format!("unexpected response to DeleteNginxSite: {other:?}"),
            ));
        }
    };

    DomainRepo::delete(&state.db.writer, &record.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "domain.delete".to_owned(),
            target_type: Some("domain".to_owned()),
            target_id: Some(record.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "domain": record.domain,
                "removed_path": removed_path,
                "reloaded": reloaded,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "deleted": true,
        "domain": record.domain,
        "removed_path": removed_path,
        "reloaded": reloaded,
    })))
}

pub async fn issue_domain_ssl(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let record = DomainRepo::get_by_id(&state.db.reader, &id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| ApiError::not_found(&request_id, format!("domain '{id}' not found")))?;

    let email = NginxSettingsRepo::get(&state.db.reader)
        .await
        .ok()
        .and_then(|s| s.certbot_email);

    let cert_resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(120),
            operation: AgentOperation::IssueCertbotCert {
                domain: record.domain.clone(),
                email,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    let (cert_path, key_path, detail) = match cert_resp {
        AgentResponse::CertbotIssued {
            cert_path,
            key_path,
            detail,
            ..
        } => (cert_path, key_path, detail),
        other => {
            return Err(ApiError::internal(
                request_id,
                format!("unexpected response to IssueCertbotCert: {other:?}"),
            ));
        }
    };

    let spec = NginxSiteSpec {
        domain: record.domain.clone(),
        upstream: record.upstream.clone(),
        ssl_mode: NginxSslMode::Certbot,
        ssl_cert_path: Some(cert_path.clone()),
        ssl_key_path: Some(key_path.clone()),
        force_https: true,
        websocket: record.websocket,
        proxy_buffering: record.proxy_buffering,
        client_max_body_size: record.client_max_body_size.clone(),
        proxy_read_timeout_secs: record.proxy_read_timeout_secs,
    };

    let apply_resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(25),
            operation: AgentOperation::ApplyNginxSite {
                domain: record.domain.clone(),
                upstream: record.upstream.clone(),
                ssl_enabled: true,
                spec: Some(spec),
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    let (config_path, reloaded) = match apply_resp {
        AgentResponse::NginxApplied {
            config_path,
            reloaded,
        } => (config_path, reloaded),
        other => {
            return Err(ApiError::internal(
                request_id,
                format!("unexpected response to ApplyNginxSite: {other:?}"),
            ));
        }
    };

    let updated = DomainRepo::upsert(
        &state.db.writer,
        UpsertDomain {
            project_id: record.project_id,
            domain: record.domain.clone(),
            upstream: record.upstream,
            ssl_enabled: true,
            ssl_mode: "certbot".to_owned(),
            ssl_cert_path: Some(cert_path),
            ssl_key_path: Some(key_path),
            force_https: true,
            websocket: record.websocket,
            proxy_buffering: record.proxy_buffering,
            client_max_body_size: record.client_max_body_size,
            proxy_read_timeout_secs: record.proxy_read_timeout_secs,
            auto_managed: record.auto_managed,
            config_path,
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "domain.issue_ssl".to_owned(),
            target_type: Some("domain".to_owned()),
            target_id: Some(updated.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "domain": updated.domain,
                "reloaded": reloaded,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "domain": updated,
        "reloaded": reloaded,
        "detail": detail,
    })))
}

pub async fn get_nginx_settings(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let settings = NginxSettingsRepo::get(&state.db.reader)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    Ok(Json(json!({ "settings": settings })))
}

pub async fn update_nginx_settings(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<UpdateNginxSettingsRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let base_domain = req
        .base_domain
        .as_deref()
        .map(|s| s.trim().trim_start_matches("*.").to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if let Some(bd) = &base_domain
        && !is_safe_domain(bd)
    {
        return Err(ApiError::bad_request(
            &request_id,
            format!("invalid base_domain '{bd}'"),
        ));
    }
    if req.auto_subdomain_enabled && base_domain.is_none() {
        return Err(ApiError::bad_request(
            &request_id,
            "base_domain is required when auto_subdomain_enabled is true",
        ));
    }

    let ssl_mode = match req.default_ssl_mode.as_deref() {
        Some(raw) => NginxSslMode::parse(raw).ok_or_else(|| {
            ApiError::bad_request(
                &request_id,
                format!("invalid default_ssl_mode '{raw}' (expected http, certbot, or custom)"),
            )
        })?,
        None => NginxSslMode::Http,
    };

    let cert_path = req
        .default_ssl_cert_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let key_path = req
        .default_ssl_key_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if ssl_mode == NginxSslMode::Custom {
        let Some(c) = cert_path.as_deref() else {
            return Err(ApiError::bad_request(
                &request_id,
                "default_ssl_cert_path is required for custom/wildcard SSL mode",
            ));
        };
        let Some(k) = key_path.as_deref() else {
            return Err(ApiError::bad_request(
                &request_id,
                "default_ssl_key_path is required for custom/wildcard SSL mode",
            ));
        };
        if !is_safe_tls_path(c) || !is_safe_tls_path(k) {
            return Err(ApiError::bad_request(
                &request_id,
                "default SSL cert/key paths must be safe absolute paths",
            ));
        }
    }

    let max_body = req
        .default_client_max_body_size
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if is_safe_body_size(s) {
                Ok(s.to_ascii_lowercase())
            } else {
                Err(ApiError::bad_request(
                    &request_id,
                    format!("invalid default_client_max_body_size '{s}'"),
                ))
            }
        })
        .transpose()?;

    let certbot_email = req
        .certbot_email
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|e| {
            if e.len() >= 5 && e.len() <= 254 && e.contains('@') && !e.contains(char::is_whitespace)
            {
                Ok(e.to_owned())
            } else {
                Err(ApiError::bad_request(
                    &request_id,
                    format!("invalid certbot_email '{e}'"),
                ))
            }
        })
        .transpose()?;

    let saved = NginxSettingsRepo::save(
        &state.db.writer,
        &NginxSettingsRecord {
            base_domain,
            auto_subdomain_enabled: req.auto_subdomain_enabled,
            default_ssl_mode: ssl_mode.as_str().to_owned(),
            default_ssl_cert_path: cert_path,
            default_ssl_key_path: key_path,
            default_force_https: req.default_force_https,
            default_websocket: req.default_websocket,
            default_proxy_buffering: req.default_proxy_buffering,
            default_client_max_body_size: max_body,
            default_proxy_read_timeout_secs: req.default_proxy_read_timeout_secs.clamp(5, 3600),
            certbot_email,
            updated_at: String::new(),
        },
    )
    .await
    .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "nginx.settings.update".to_owned(),
            target_type: Some("nginx_settings".to_owned()),
            target_id: Some("global".to_owned()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "base_domain": saved.base_domain,
                "auto_subdomain_enabled": saved.auto_subdomain_enabled,
                "default_ssl_mode": saved.default_ssl_mode,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({ "settings": saved })))
}

pub async fn scan_legacy_nginx(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(25),
            operation: AgentOperation::ScanLegacyNginx,
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::LegacyNginxScan {
            nginx_available,
            conf_d_dir,
            files,
            certbot_certs,
        } => Ok(Json(json!({
            "nginx_available": nginx_available,
            "conf_d_dir": conf_d_dir,
            "files": files,
            "certbot_certs": certbot_certs,
        }))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to ScanLegacyNginx: {other:?}"),
        )),
    }
}

pub async fn migrate_legacy_nginx(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    Json(req): Json<MigrateLegacyNginxRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if req.sites.is_empty() {
        return Err(ApiError::bad_request(
            &request_id,
            "select at least one site to migrate",
        ));
    }

    let mut specs = Vec::with_capacity(req.sites.len());
    let mut explicit_projects: HashMap<String, Option<String>> = HashMap::new();

    for item in &req.sites {
        let domain = item.domain.trim().to_ascii_lowercase();
        let upstream = item.upstream.trim().to_owned();
        if !is_safe_domain(&domain) {
            return Err(ApiError::bad_request(
                &request_id,
                format!("invalid domain '{domain}'"),
            ));
        }
        if !is_safe_loopback_upstream(&upstream) {
            return Err(ApiError::bad_request(
                &request_id,
                format!("upstream for '{domain}' must be loopback http://127.0.0.1:<port>"),
            ));
        }
        let ssl_mode = match item.ssl_mode.as_deref() {
            Some(raw) => NginxSslMode::parse(raw).ok_or_else(|| {
                ApiError::bad_request(&request_id, format!("invalid ssl_mode '{raw}'"))
            })?,
            None => NginxSslMode::Http,
        };
        let (cert, key) = match ssl_mode {
            NginxSslMode::Http => (None, None),
            NginxSslMode::Certbot => (
                Some(format!("/etc/letsencrypt/live/{domain}/fullchain.pem")),
                Some(format!("/etc/letsencrypt/live/{domain}/privkey.pem")),
            ),
            NginxSslMode::Custom => {
                let c = item
                    .ssl_cert_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ApiError::bad_request(
                            &request_id,
                            format!("ssl_cert_path missing for '{domain}'"),
                        )
                    })?;
                let k = item
                    .ssl_key_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ApiError::bad_request(
                            &request_id,
                            format!("ssl_key_path missing for '{domain}'"),
                        )
                    })?;
                if !is_safe_tls_path(c) || !is_safe_tls_path(k) {
                    return Err(ApiError::bad_request(
                        &request_id,
                        format!("invalid TLS cert/key path for '{domain}'"),
                    ));
                }
                (Some(c.to_owned()), Some(k.to_owned()))
            }
        };
        let max_body = item
            .client_max_body_size
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                if is_safe_body_size(s) {
                    Ok(s.to_ascii_lowercase())
                } else {
                    Err(ApiError::bad_request(
                        &request_id,
                        format!("invalid client_max_body_size '{s}' for '{domain}'"),
                    ))
                }
            })
            .transpose()?;

        explicit_projects.insert(domain.clone(), item.project_id.clone());
        specs.push(NginxSiteSpec {
            domain,
            upstream,
            ssl_mode,
            ssl_cert_path: cert,
            ssl_key_path: key,
            force_https: item.force_https,
            websocket: item.websocket,
            proxy_buffering: item.proxy_buffering,
            client_max_body_size: max_body,
            proxy_read_timeout_secs: item.proxy_read_timeout_secs.clamp(5, 3600),
        });
    }

    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(60),
            operation: AgentOperation::MigrateLegacyNginxFile {
                source_path: req.source_path.trim().to_owned(),
                sites: specs.clone(),
                disable_source: req.disable_source,
            },
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    let (backup_path, source_disabled, applied_configs, reloaded) = match resp {
        AgentResponse::LegacyNginxMigrated {
            backup_path,
            source_disabled,
            applied_configs,
            reloaded,
            ..
        } => (backup_path, source_disabled, applied_configs, reloaded),
        other => {
            return Err(ApiError::internal(
                request_id,
                format!("unexpected response to MigrateLegacyNginxFile: {other:?}"),
            ));
        }
    };

    // Match projects by slug if user didn't explicitly link one (e.g. `balepay.l8py.com` -> `balepay`).
    let projects_by_slug: HashMap<String, String> = ProjectRepo::list(&state.db.reader)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|p| (p.slug.replace('_', "-"), p.id))
        .collect();
    let path_by_domain: HashMap<String, String> = applied_configs.into_iter().collect();

    let mut migrated_records = Vec::with_capacity(specs.len());
    for spec in specs {
        let config_path = path_by_domain
            .get(&spec.domain)
            .cloned()
            .unwrap_or_else(|| format!("/etc/nginx/conf.d/rustops-{}.conf", spec.domain));
        let linked_project = explicit_projects
            .get(&spec.domain)
            .cloned()
            .flatten()
            .or_else(|| {
                spec.domain
                    .split('.')
                    .next()
                    .and_then(|label| projects_by_slug.get(label).cloned())
            });
        let rec = DomainRepo::upsert(
            &state.db.writer,
            UpsertDomain {
                project_id: linked_project,
                domain: spec.domain,
                upstream: spec.upstream,
                ssl_enabled: spec.ssl_mode != NginxSslMode::Http,
                ssl_mode: spec.ssl_mode.as_str().to_owned(),
                ssl_cert_path: spec.ssl_cert_path,
                ssl_key_path: spec.ssl_key_path,
                force_https: spec.force_https,
                websocket: spec.websocket,
                proxy_buffering: spec.proxy_buffering,
                client_max_body_size: spec.client_max_body_size,
                proxy_read_timeout_secs: spec.proxy_read_timeout_secs,
                auto_managed: false,
                config_path,
            },
        )
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
        migrated_records.push(rec);
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: actor.audit_actor(),
            actor_type: actor.actor_type().to_owned(),
            action: "nginx.legacy.migrate".to_owned(),
            target_type: Some("nginx".to_owned()),
            target_id: Some(req.source_path.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "source_path": req.source_path,
                "backup_path": backup_path,
                "source_disabled": source_disabled,
                "migrated_count": migrated_records.len(),
                "reloaded": reloaded,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "migrated": migrated_records,
        "backup_path": backup_path,
        "source_disabled": source_disabled,
        "reloaded": reloaded,
    })))
}

pub async fn ssl_status(
    State(state): State<Arc<AppState>>,
    actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let resp = state
        .agent
        .call(RpcRequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: request_id.clone(),
            actor: actor.audit_actor(),
            timeout_secs: Some(20),
            operation: AgentOperation::CheckSslRenewal,
        })
        .await
        .map_err(|err| map_rpc_error(err, &request_id))?;

    match resp {
        AgentResponse::SslRenewalStatus {
            certbot_available,
            detail,
        } => Ok(Json(json!({
            "certbot_available": certbot_available,
            "detail": detail,
        }))),
        other => Err(ApiError::internal(
            request_id,
            format!("unexpected response to CheckSslRenewal: {other:?}"),
        )),
    }
}

/// Authenticated via constant-time HMAC-SHA256 (`X-Hub-Signature-256: sha256=<hex>`) +
/// delivery replay protection (`X-GitHub-Delivery` / `X-RustOps-Delivery`).
pub async fn git_webhook(
    State(state): State<Arc<AppState>>,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(project_key): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &project_key)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{project_key}' not found"))
        })?;

    let sig_header = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::unauthorized(&request_id, "missing X-Hub-Signature-256 header"))?;

    let delivery_id = headers
        .get("x-github-delivery")
        .or_else(|| headers.get("x-rustops-delivery"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or_else(|| {
            ApiError::bad_request(
                &request_id,
                "missing X-GitHub-Delivery or X-RustOps-Delivery header for replay protection",
            )
        })?;

    let secrets = SecretRepo::decrypt_all_for_project(&state.db.reader, &state.cipher, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("secret error: {err}")))?;
    let webhook_secret = secrets
        .into_iter()
        .find(|(k, _)| k == "WEBHOOK_SECRET")
        .map(|(_, v)| v)
        .ok_or_else(|| {
            ApiError::unauthorized(
                &request_id,
                "WEBHOOK_SECRET is not configured for this project",
            )
        })?;

    if !verify_hmac_sha256(&webhook_secret, &body, sig_header) {
        if let Ok(audit) = AuditRepo::record(
            &state.db.writer,
            NewAuditEntry {
                actor: "webhook".to_owned(),
                actor_type: "webhook".to_owned(),
                action: "webhook.rejected".to_owned(),
                target_type: Some("project".to_owned()),
                target_id: Some(project.id.clone()),
                result: "denied".to_owned(),
                request_id: request_id.clone(),
                details_json: json!({ "reason": "invalid_signature", "delivery_id": delivery_id }),
            },
        )
        .await
        {
            publish_audit_event(&state.events, &audit);
        }
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid_signature",
            "webhook HMAC-SHA256 signature verification failed",
            request_id,
        ));
    }

    // Replay protection check
    let is_fresh = WebhookDeliveryRepo::record_once(&state.db.writer, delivery_id, &project.id)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?;
    if !is_fresh {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "replay_detected",
            format!("webhook delivery '{delivery_id}' was already processed"),
            request_id,
        ));
    }

    let push: WebhookPushBody = serde_json::from_slice(&body).unwrap_or_default();
    let allowed_branch = project.branch.as_deref().unwrap_or("main");
    let pushed_branch = push
        .git_ref
        .as_deref()
        .and_then(|r| r.strip_prefix("refs/heads/"));
    let branch_matched = pushed_branch.map(|b| b == allowed_branch).unwrap_or(true);

    let mut triggered_deployment_id: Option<String> = None;
    let mut triggered_job_id: Option<String> = None;
    if project.auto_deploy && branch_matched {
        let prev = DeploymentRepo::latest_succeeded(&state.db.reader, &project.id)
            .await
            .ok()
            .flatten()
            .map(|d| d.release_id);
        let release_id = format!(
            "rel-{}",
            new_id()
                .replace('-', "")
                .chars()
                .take(12)
                .collect::<String>()
        );
        if let Ok(dep) = DeploymentRepo::create(
            &state.db.writer,
            NewDeployment {
                project_id: project.id.clone(),
                release_id: release_id.clone(),
                commit_sha: push.after.clone(),
                previous_release_id: prev.clone(),
                created_by: "webhook".to_owned(),
            },
        )
        .await
            && let Ok(job) = state
                .jobs
                .enqueue_and_wake(NewJob {
                    kind: "project.deploy".to_owned(),
                    target_type: Some("project".to_owned()),
                    target_id: Some(project.id.clone()),
                    idempotency_key: Some(format!("webhook:{delivery_id}")),
                    payload_json: json!({
                        "deployment_id": dep.id,
                        "project_id": project.id,
                        "release_id": release_id,
                        "previous_release_id": prev,
                        "run_on_host_build": false,
                        "compose_file": project.compose_file,
                        "systemd_unit": null,
                        "healthcheck_kind": null,
                        "healthcheck_target": null,
                        "rollback_on_failure": true,
                    }),
                    max_attempts: 1,
                    created_by: "webhook".to_owned(),
                })
                .await
        {
            triggered_deployment_id = Some(dep.id);
            triggered_job_id = Some(job.id);
        }
    }

    if let Ok(audit) = AuditRepo::record(
        &state.db.writer,
        NewAuditEntry {
            actor: "webhook".to_owned(),
            actor_type: "webhook".to_owned(),
            action: "webhook.accepted".to_owned(),
            target_type: Some("project".to_owned()),
            target_id: Some(project.id.clone()),
            result: "ok".to_owned(),
            request_id,
            details_json: json!({
                "delivery_id": delivery_id,
                "branch": pushed_branch,
                "branch_matched": branch_matched,
                "commit": push.after,
                "auto_deploy": project.auto_deploy,
                "deployment_id": triggered_deployment_id,
                "job_id": triggered_job_id,
            }),
        },
    )
    .await
    {
        publish_audit_event(&state.events, &audit);
    }

    Ok(Json(json!({
        "accepted": true,
        "delivery_id": delivery_id,
        "branch_matched": branch_matched,
        "auto_deploy": project.auto_deploy,
        "deployment_id": triggered_deployment_id,
        "job_id": triggered_job_id,
    })))
}

pub fn verify_hmac_sha256(secret: &str, body: &[u8], header_value: &str) -> bool {
    let Some(hex_sig) = header_value.trim().strip_prefix("sha256=") else {
        return false;
    };
    let Ok(provided) = hex::decode(hex_sig) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    let expected = mac.finalize().into_bytes();
    provided.len() == expected.len() && bool::from(provided.as_slice().ct_eq(expected.as_slice()))
}

pub fn is_safe_domain(d: &str) -> bool {
    !d.is_empty()
        && d.len() <= 253
        && d.contains('.')
        && !d.starts_with('.')
        && !d.ends_with('.')
        && !d.contains("..")
        && d.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

fn is_safe_loopback_upstream(u: &str) -> bool {
    let Some(rest) = u.strip_prefix("http://") else {
        return false;
    };
    if rest.contains(['/', ';', '{', '}', '\n', '\r', ' ', '\t']) {
        return false;
    }
    rest.strip_prefix("127.0.0.1:")
        .or_else(|| rest.strip_prefix("[::1]:"))
        .and_then(|p| p.parse::<u16>().ok())
        .is_some_and(|p| p > 0)
}

fn is_safe_tls_path(p: &str) -> bool {
    p.len() >= 3
        && p.len() <= 512
        && p.starts_with('/')
        && !p.contains("..")
        && !p.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, ';' | '{' | '}' | '"' | '\'' | '$' | '\\' | '`')
        })
}

fn is_safe_body_size(s: &str) -> bool {
    if s.is_empty() || s.len() > 8 {
        return false;
    }
    let digits = match s.chars().last() {
        Some('k' | 'K' | 'm' | 'M' | 'g' | 'G') => &s[..s.len() - 1],
        _ => s,
    };
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}
