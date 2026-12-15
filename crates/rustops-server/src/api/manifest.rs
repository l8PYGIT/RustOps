use std::fs;
use std::path::Path;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, Path as AxumPath, State};
use rustops_protocol::{
    ConfigSource, EffectiveConfigField, EffectiveConfigPreview, ManifestValidationResult,
    ParsedComposeFile, ProjectManifest, SHARED_DOCKER_NETWORK, parse_compose_file,
    stack_network_name,
};
use serde::Deserialize;
use serde_json::json;

use crate::api::{ApiError, AppState, RequestId};
use crate::auth::Actor;
use crate::db::{ProjectRecord, ProjectRepo, StackRecord, StackRepo};

#[derive(Debug, Default, Deserialize)]
pub struct ManifestInspectRequest {
    #[serde(default)]
    pub toml_content: Option<String>,
    #[serde(default)]
    pub compose_content: Option<String>,
}

const COMPOSE_CANDIDATES: &[&str] = &[
    "docker-compose.yml",
    "docker-compose.yaml",
    "compose.yml",
    "compose.yaml",
];

pub async fn validate_project_manifest(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
    Json(req): Json<ManifestInspectRequest>,
) -> Result<Json<ManifestValidationResult>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let raw_toml = resolve_manifest_toml(&project, req.toml_content.as_deref());
    let compose = resolve_compose_file(&project, req.compose_content.as_deref(), None);
    let validation = validate_manifest_and_compose(raw_toml.as_deref(), compose.as_ref());
    Ok(Json(validation))
}

pub async fn preview_project_effective_config(
    State(state): State<Arc<AppState>>,
    _actor: Actor,
    Extension(RequestId(request_id)): Extension<RequestId>,
    AxumPath(id_or_slug): AxumPath<String>,
    Json(req): Json<ManifestInspectRequest>,
) -> Result<Json<EffectiveConfigPreview>, ApiError> {
    let project = ProjectRepo::get_by_id_or_slug(&state.db.reader, &id_or_slug)
        .await
        .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
        .ok_or_else(|| {
            ApiError::not_found(&request_id, format!("project '{id_or_slug}' not found"))
        })?;

    let stack = if let Some(sid) = project.stack_id.as_deref() {
        StackRepo::get_by_id_or_slug(&state.db.reader, sid)
            .await
            .map_err(|err| ApiError::internal(&request_id, format!("db error: {err}")))?
    } else {
        None
    };

    let raw_toml = resolve_manifest_toml(&project, req.toml_content.as_deref());
    let parsed_manifest = raw_toml
        .as_deref()
        .and_then(|s| ProjectManifest::from_toml_str(s).ok());
    let compose = resolve_compose_file(
        &project,
        req.compose_content.as_deref(),
        parsed_manifest.as_ref(),
    );

    let preview = compute_effective_config_preview(
        &project,
        stack.as_ref(),
        raw_toml.as_deref(),
        compose.as_ref(),
    );
    Ok(Json(preview))
}

fn resolve_manifest_toml(project: &ProjectRecord, supplied: Option<&str>) -> Option<String> {
    if let Some(s) = supplied.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_owned());
    }
    let path = Path::new(&project.working_dir).join("rustops.toml");
    if path.is_file() {
        fs::read_to_string(path).ok()
    } else {
        None
    }
}

fn resolve_compose_file(
    project: &ProjectRecord,
    supplied: Option<&str>,
    manifest: Option<&ProjectManifest>,
) -> Option<ParsedComposeFile> {
    if let Some(s) = supplied.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(parse_compose_file(s));
    }
    let dir = Path::new(&project.working_dir);
    let preferred = project
        .compose_file
        .as_deref()
        .or_else(|| manifest.and_then(|m| m.compose.file.as_deref()));
    if let Some(rel) = preferred {
        let p = dir.join(rel);
        if p.is_file()
            && let Ok(text) = fs::read_to_string(p)
        {
            return Some(parse_compose_file(&text));
        }
    }
    for cand in COMPOSE_CANDIDATES {
        let p = dir.join(cand);
        if p.is_file()
            && let Ok(text) = fs::read_to_string(p)
        {
            return Some(parse_compose_file(&text));
        }
    }
    None
}

pub fn validate_manifest_and_compose(
    raw_toml: Option<&str>,
    compose: Option<&ParsedComposeFile>,
) -> ManifestValidationResult {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    let manifest = match raw_toml {
        Some(text) => match ProjectManifest::from_toml_str(text) {
            Ok(m) => Some(m),
            Err(err) => {
                errors.push(err.to_string());
                None
            }
        },
        None => {
            warnings.push("No rustops.toml found; project/UI defaults will apply".to_owned());
            None
        }
    };

    if let (Some(m), Some(c)) = (&manifest, compose) {
        if let Some(primary_svc) = m.compose.service.as_deref()
            && !c.services.iter().any(|s| s.name == primary_svc)
        {
            errors.push(format!(
                "compose.service '{primary_svc}' does not exist in Compose file (found: {})",
                c.service_names().join(", ")
            ));
        }

        let detected_redis = c.detected_redis_services();
        if !detected_redis.is_empty() && m.redis_spec().is_some() {
            let names: Vec<&str> = detected_redis
                .iter()
                .map(|r| r.service_name.as_str())
                .collect();
            warnings.push(format!(
                "Repository Compose already defines Redis/Valkey service(s): {}. Duplicate managed Redis provisioning will be prevented.",
                names.join(", ")
            ));
        }
    }

    ManifestValidationResult {
        valid: errors.is_empty(),
        errors,
        warnings,
    }
}

pub fn compute_effective_config_preview(
    project: &ProjectRecord,
    stack: Option<&StackRecord>,
    raw_toml: Option<&str>,
    compose: Option<&ParsedComposeFile>,
) -> EffectiveConfigPreview {
    let validation = validate_manifest_and_compose(raw_toml, compose);
    let manifest = raw_toml.and_then(|s| ProjectManifest::from_toml_str(s).ok());
    let mut fields = Vec::new();

    // Runtime
    let (runtime_val, runtime_src) = if project.runtime != "auto" {
        (project.runtime.clone(), ConfigSource::Project)
    } else if let Some(rt) = manifest.as_ref().map(|m| m.project.runtime.clone())
        && rt != "auto"
    {
        (rt, ConfigSource::Repository)
    } else if compose.is_some() {
        ("compose".to_owned(), ConfigSource::Repository)
    } else {
        ("auto".to_owned(), ConfigSource::Default)
    };
    fields.push(EffectiveConfigField {
        key: "runtime".to_owned(),
        value: json!(runtime_val),
        source: runtime_src,
        note: None,
    });

    // Port
    let (port_val, port_src) = if let Some(p) = project.port {
        (json!(p), ConfigSource::Project)
    } else if let Some(p) = manifest.as_ref().and_then(|m| m.network.port) {
        (json!(p), ConfigSource::Repository)
    } else {
        (json!(null), ConfigSource::Default)
    };
    fields.push(EffectiveConfigField {
        key: "network.port".to_owned(),
        value: port_val,
        source: port_src,
        note: None,
    });

    // Network alias
    let (alias_val, alias_src) = if let Some(a) = project
        .network_alias
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        (json!(a), ConfigSource::UiOverride)
    } else if let Some(a) = manifest
        .as_ref()
        .and_then(|m| m.network.alias.as_deref())
        .filter(|s| !s.trim().is_empty())
    {
        (json!(a), ConfigSource::Repository)
    } else {
        (json!(project.slug), ConfigSource::Default)
    };
    fields.push(EffectiveConfigField {
        key: "network.alias".to_owned(),
        value: alias_val,
        source: alias_src,
        note: None,
    });

    // Stack network
    if let Some(st) = stack {
        let net_name = if st.network_mode == "isolated" {
            stack_network_name(&st.slug).unwrap_or_else(|_| SHARED_DOCKER_NETWORK.to_owned())
        } else {
            SHARED_DOCKER_NETWORK.to_owned()
        };
        fields.push(EffectiveConfigField {
            key: "network.stack_bridge".to_owned(),
            value: json!(net_name),
            source: ConfigSource::Stack,
            note: Some(format!("App Stack '{}' ({})", st.name, st.network_mode)),
        });
    }

    // Shared network
    let manifest_shared = manifest
        .as_ref()
        .is_some_and(ProjectManifest::uses_shared_network);
    let (shared_val, shared_src) = if project.shared_network {
        (true, ConfigSource::UiOverride)
    } else if manifest_shared {
        (true, ConfigSource::Repository)
    } else {
        (false, ConfigSource::Default)
    };
    fields.push(EffectiveConfigField {
        key: "network.shared_network".to_owned(),
        value: json!(shared_val),
        source: shared_src,
        note: Some("Primary service only; sidecars remain isolated on Compose default".to_owned()),
    });

    // Database mode
    let (db_val, db_src) = if project.db_mode != "auto" {
        (project.db_mode.clone(), ConfigSource::UiOverride)
    } else if let Some((mode, _)) = manifest.as_ref().and_then(|m| m.postgres_spec()) {
        (
            format!("postgres_{}", mode.as_str()),
            ConfigSource::Repository,
        )
    } else if manifest.as_ref().and_then(|m| m.sqlite_spec()).is_some() {
        ("sqlite".to_owned(), ConfigSource::Repository)
    } else {
        ("none".to_owned(), ConfigSource::Default)
    };
    fields.push(EffectiveConfigField {
        key: "services.database".to_owned(),
        value: json!(db_val),
        source: db_src,
        note: None,
    });

    // Redis detection & duplicate prevention
    let detected_redis_services: Vec<String> = compose
        .map(|c| {
            c.detected_redis_services()
                .into_iter()
                .map(|r| r.service_name.clone())
                .collect()
        })
        .unwrap_or_default();
    let manifest_redis = manifest.as_ref().and_then(|m| m.redis_spec());
    let duplicate_redis_prevented = !detected_redis_services.is_empty() && manifest_redis.is_some();

    let (redis_val, redis_src, redis_note) = if !detected_redis_services.is_empty() {
        (
            json!({
                "mode": "existing",
                "services": detected_redis_services,
                "duplicate_prevented": duplicate_redis_prevented,
            }),
            ConfigSource::Repository,
            Some("Auto-detected existing Redis/Valkey in repository Compose file".to_owned()),
        )
    } else if let Some(spec) = manifest_redis {
        (
            json!({
                "mode": spec.mode().as_str(),
                "engine": spec.engine().as_str(),
                "image": spec.image(),
                "connection": spec.connection().as_str(),
                "maxmemory": spec.maxmemory(),
                "eviction_policy": spec.eviction_policy(),
                "persistence": spec.is_persistent(),
                "env_key": spec.env_key(),
                "required": spec.is_required(),
            }),
            ConfigSource::Repository,
            None,
        )
    } else {
        (json!(null), ConfigSource::Default, None)
    };
    fields.push(EffectiveConfigField {
        key: "services.redis".to_owned(),
        value: redis_val,
        source: redis_src,
        note: redis_note,
    });

    // Migrate command
    let (mig_val, mig_src) = if let Some(cmd) = project
        .migrate_command
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        (json!(cmd), ConfigSource::UiOverride)
    } else if let Some(cmd) = manifest
        .as_ref()
        .and_then(|m| m.deployment.migrate_command.as_deref())
        .filter(|s| !s.trim().is_empty())
    {
        (json!(cmd), ConfigSource::Repository)
    } else {
        (json!(null), ConfigSource::Default)
    };
    fields.push(EffectiveConfigField {
        key: "deployment.migrate_command".to_owned(),
        value: mig_val,
        source: mig_src,
        note: None,
    });

    // Components source
    let (comp_count, comp_src) = if !project.stack_services.is_empty() {
        (project.stack_services.len(), ConfigSource::UiOverride)
    } else if let Some(m) = manifest.as_ref()
        && !m.components.is_empty()
    {
        (m.components.len(), ConfigSource::Repository)
    } else {
        (0, ConfigSource::Default)
    };
    fields.push(EffectiveConfigField {
        key: "components.count".to_owned(),
        value: json!(comp_count),
        source: comp_src,
        note: None,
    });

    let detected_compose_services = compose
        .map(ParsedComposeFile::service_names)
        .unwrap_or_default();

    EffectiveConfigPreview {
        validation,
        fields,
        detected_compose_services,
        detected_redis_services,
        duplicate_redis_prevented,
    }
}
