use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::crypto::SecretsCipher;
use crate::db::{DomainRepo, ProjectRecord, SecretRepo, StackRecord, StackRepo};

const RESERVED_SECRET_KEYS: [&str; 2] = ["GIT_TOKEN", "WEBHOOK_SECRET"];

#[derive(Debug, Clone)]
pub struct PeerContext {
    pub project_id: String,
    pub slug: String,
    pub alias: String,
    pub port: Option<u16>,
    pub public_url: Option<String>,
    pub raw_secrets: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedTopologyEdge {
    pub from_project_id: String,
    pub from_slug: String,
    pub to_project_id: String,
    pub to_slug: String,
    pub to_alias: String,
    pub properties: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableReferenceChip {
    pub expression: String,
    pub label: String,
    pub category: String,
    pub target_alias: String,
    pub preview: Option<String>,
    pub is_secret: bool,
}

#[derive(Debug, Clone)]
pub struct ResolvedEnvOutput {
    pub env_vars: Vec<(String, String)>,
    pub secret_values_for_redaction: Vec<String>,
    pub env_fingerprint: String,
    pub inherited_keys: Vec<String>,
    pub overridden_keys: Vec<String>,
    pub detected_edges: Vec<DetectedTopologyEdge>,
}

pub fn effective_project_alias(project: &ProjectRecord) -> String {
    project
        .network_alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| project.slug.to_ascii_lowercase().replace('_', "-"))
}

pub fn is_reserved_secret_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    RESERVED_SECRET_KEYS.contains(&upper.as_str())
}

/// Computes a deterministic SHA-256 hex fingerprint over the final resolved environment map.
pub fn compute_env_fingerprint(env_vars: &[(String, String)]) -> String {
    let mut sorted: BTreeMap<&str, &str> = BTreeMap::new();
    for (k, v) in env_vars {
        if !is_reserved_secret_key(k) {
            sorted.insert(k.as_str(), v.as_str());
        }
    }
    let mut hasher = Sha256::new();
    for (k, v) in sorted {
        hasher.update(k.as_bytes());
        hasher.update(b"=");
        hasher.update(v.as_bytes());
        hasher.update(b"\0");
    }
    hex::encode(hasher.finalize())
}

/// Pure, single-pass environment merge + `${{namespace.PROPERTY}}` resolver.
///
/// Precedence (lowest → highest):
/// 1. Stack system defaults (`RUSTOPS_STACK`, `RUSTOPS_SERVICE_ALIAS`) when in a stack
/// 2. Stack shared secrets (`stack_secrets`)
/// 3. Project secrets (`project_secrets`, excluding `GIT_TOKEN` / `WEBHOOK_SECRET`)
///
/// Security invariants:
/// - Peers are scoped strictly to members of the **same stack**.
/// - `GIT_TOKEN` and `WEBHOOK_SECRET` can never be referenced or inherited.
/// - Single-pass expansion only: referenced values containing `${{` are rejected to guarantee
///   zero cycles or amplification bombs.
pub fn resolve_project_env_pure(
    self_project_id: &str,
    self_slug: &str,
    self_alias: &str,
    stack_slug: Option<&str>,
    stack_secrets: &BTreeMap<String, String>,
    project_secrets: &BTreeMap<String, String>,
    same_stack_peers: &[PeerContext],
) -> Result<ResolvedEnvOutput, String> {
    let mut merged: BTreeMap<String, String> = BTreeMap::new();
    let mut inherited_keys = Vec::new();
    let mut overridden_keys = Vec::new();

    if let Some(s_slug) = stack_slug {
        merged.insert("RUSTOPS_STACK".to_owned(), s_slug.to_owned());
        merged.insert("RUSTOPS_SERVICE_ALIAS".to_owned(), self_alias.to_owned());
    }

    for (k, v) in stack_secrets {
        if is_reserved_secret_key(k) {
            continue;
        }
        if project_secrets.contains_key(k) {
            overridden_keys.push(k.clone());
        } else {
            inherited_keys.push(k.clone());
        }
        merged.insert(k.clone(), v.clone());
    }

    for (k, v) in project_secrets {
        if is_reserved_secret_key(k) {
            continue;
        }
        merged.insert(k.clone(), v.clone());
    }

    let mut edge_props: BTreeMap<String, (String, String, String, BTreeSet<String>)> =
        BTreeMap::new();
    let mut resolved: Vec<(String, String)> = Vec::with_capacity(merged.len());
    let mut redaction_values: Vec<String> = Vec::new();

    for (key, raw_val) in &merged {
        let expanded = expand_single_pass(
            key,
            raw_val,
            self_project_id,
            stack_slug.is_some(),
            stack_secrets,
            same_stack_peers,
            &mut edge_props,
        )?;
        if !expanded.is_empty()
            && !matches!(key.as_str(), "RUSTOPS_STACK" | "RUSTOPS_SERVICE_ALIAS")
        {
            redaction_values.push(expanded.clone());
        }
        resolved.push((key.clone(), expanded));
    }

    let env_fingerprint = compute_env_fingerprint(&resolved);
    let detected_edges = edge_props
        .into_iter()
        .map(
            |(to_project_id, (to_slug, to_alias, _key, props))| DetectedTopologyEdge {
                from_project_id: self_project_id.to_owned(),
                from_slug: self_slug.to_owned(),
                to_project_id,
                to_slug,
                to_alias,
                properties: props.into_iter().collect(),
            },
        )
        .collect();

    Ok(ResolvedEnvOutput {
        env_vars: resolved,
        secret_values_for_redaction: redaction_values,
        env_fingerprint,
        inherited_keys,
        overridden_keys,
        detected_edges,
    })
}

/// Scans raw project secret values statically to extract `${{peer.PROP}}` topology edges
/// without failing if a referenced peer port/secret isn't configured yet (for UI display).
pub fn extract_topology_edges_best_effort(
    self_project_id: &str,
    self_slug: &str,
    project_secrets: &BTreeMap<String, String>,
    same_stack_peers: &[PeerContext],
) -> Vec<DetectedTopologyEdge> {
    let mut edge_props: BTreeMap<String, (String, String, BTreeSet<String>)> = BTreeMap::new();
    for (k, raw_val) in project_secrets {
        if is_reserved_secret_key(k) {
            continue;
        }
        for token in scan_reference_tokens(raw_val) {
            if let Some((ns, prop)) = token.split_once('.') {
                let ns_clean = ns.trim();
                let prop_clean = prop.trim();
                if ns_clean.eq_ignore_ascii_case("shared") || prop_clean.is_empty() {
                    continue;
                }
                if let Some(peer) = same_stack_peers.iter().find(|p| {
                    p.project_id != self_project_id && p.alias.eq_ignore_ascii_case(ns_clean)
                }) {
                    let entry = edge_props
                        .entry(peer.project_id.clone())
                        .or_insert_with(|| {
                            (peer.slug.clone(), peer.alias.clone(), BTreeSet::new())
                        });
                    entry.2.insert(prop_clean.to_owned());
                }
            }
        }
    }
    edge_props
        .into_iter()
        .map(
            |(to_project_id, (to_slug, to_alias, props))| DetectedTopologyEdge {
                from_project_id: self_project_id.to_owned(),
                from_slug: self_slug.to_owned(),
                to_project_id,
                to_slug,
                to_alias,
                properties: props.into_iter().collect(),
            },
        )
        .collect()
}

/// Builds 1-click reference chips for the Project → Environment UI.
pub fn build_available_reference_chips(
    self_project_id: &str,
    stack_secret_keys: &[String],
    same_stack_peers: &[PeerContext],
) -> Vec<AvailableReferenceChip> {
    let mut chips = Vec::new();

    for peer in same_stack_peers {
        if peer.project_id == self_project_id {
            continue;
        }
        if let Some(port) = peer.port {
            chips.push(AvailableReferenceChip {
                expression: format!("${{{{ {alias}.INTERNAL_URL }}}}", alias = peer.alias)
                    .replace(" ", ""),
                label: format!("{}.INTERNAL_URL", peer.alias),
                category: "network".to_owned(),
                target_alias: peer.alias.clone(),
                preview: Some(format!("http://{}:{port}", peer.alias)),
                is_secret: false,
            });
            chips.push(AvailableReferenceChip {
                expression: format!("${{{{{}.HOSTPORT}}}}", peer.alias),
                label: format!("{}.HOSTPORT", peer.alias),
                category: "network".to_owned(),
                target_alias: peer.alias.clone(),
                preview: Some(format!("{}:{port}", peer.alias)),
                is_secret: false,
            });
        } else {
            chips.push(AvailableReferenceChip {
                expression: format!("${{{{{}.HOST}}}}", peer.alias),
                label: format!("{}.HOST", peer.alias),
                category: "network".to_owned(),
                target_alias: peer.alias.clone(),
                preview: Some(peer.alias.clone()),
                is_secret: false,
            });
        }

        if let Some(pub_url) = &peer.public_url {
            chips.push(AvailableReferenceChip {
                expression: format!("${{{{{}.PUBLIC_URL}}}}", peer.alias),
                label: format!("{}.PUBLIC_URL", peer.alias),
                category: "domain".to_owned(),
                target_alias: peer.alias.clone(),
                preview: Some(pub_url.clone()),
                is_secret: false,
            });
        }

        for secret_key in peer.raw_secrets.keys() {
            if is_reserved_secret_key(secret_key) {
                continue;
            }
            if matches!(
                secret_key.as_str(),
                "DATABASE_URL" | "REDIS_URL" | "POSTGRES_URL" | "API_KEY" | "INTERNAL_API_KEY"
            ) || secret_key.ends_with("_URL")
            {
                chips.push(AvailableReferenceChip {
                    expression: format!("${{{{{}.{secret_key}}}}}", peer.alias),
                    label: format!("{}.{secret_key}", peer.alias),
                    category: "peer_secret".to_owned(),
                    target_alias: peer.alias.clone(),
                    preview: None,
                    is_secret: true,
                });
            }
        }
    }

    for key in stack_secret_keys {
        if is_reserved_secret_key(key) {
            continue;
        }
        chips.push(AvailableReferenceChip {
            expression: format!("${{{{shared.{key}}}}}"),
            label: format!("shared.{key}"),
            category: "shared".to_owned(),
            target_alias: "shared".to_owned(),
            preview: None,
            is_secret: true,
        });
    }

    chips
}

/// Loads stack context, sibling peers, domains, and encrypted secrets from SQLite
/// and resolves the effective environment for `project`.
pub async fn resolve_project_environment_from_db(
    pool: &SqlitePool,
    cipher: &SecretsCipher,
    project: &ProjectRecord,
) -> Result<(Option<StackRecord>, ResolvedEnvOutput, Vec<PeerContext>), String> {
    let raw_proj = SecretRepo::decrypt_all_for_project(pool, cipher, &project.id)
        .await
        .map_err(|e| format!("failed decrypting project secrets: {e}"))?;
    let proj_map: BTreeMap<String, String> = raw_proj.into_iter().collect();

    let (stack_opt, stack_secrets, peers) = load_stack_env_context(pool, cipher, project).await?;

    let self_alias = effective_project_alias(project);
    let resolved = resolve_project_env_pure(
        &project.id,
        &project.slug,
        &self_alias,
        stack_opt.as_ref().map(|s| s.slug.as_str()),
        &stack_secrets,
        &proj_map,
        &peers,
    )?;

    Ok((stack_opt, resolved, peers))
}

/// Loads the stack record, decrypted stack secrets, and peer contexts for a project.
pub async fn load_stack_env_context(
    pool: &SqlitePool,
    cipher: &SecretsCipher,
    project: &ProjectRecord,
) -> Result<
    (
        Option<StackRecord>,
        BTreeMap<String, String>,
        Vec<PeerContext>,
    ),
    String,
> {
    let Some(stack_id) = project.stack_id.as_deref() else {
        return Ok((None, BTreeMap::new(), Vec::new()));
    };
    let Some(stack) = StackRepo::get_by_id_or_slug(pool, stack_id)
        .await
        .map_err(|e| format!("failed loading stack '{stack_id}': {e}"))?
    else {
        return Ok((None, BTreeMap::new(), Vec::new()));
    };

    let stack_secrets_vec = StackRepo::decrypt_all_for_stack(pool, cipher, &stack.id)
        .await
        .map_err(|e| format!("failed decrypting stack secrets: {e}"))?;
    let stack_secrets: BTreeMap<String, String> = stack_secrets_vec.into_iter().collect();

    let members = StackRepo::list_members(pool, &stack.id)
        .await
        .map_err(|e| format!("failed loading stack members: {e}"))?;
    let all_domains = DomainRepo::list(pool)
        .await
        .map_err(|e| format!("failed loading domains: {e}"))?;

    let mut peers = Vec::with_capacity(members.len());
    for member in members {
        let member_secrets_vec = SecretRepo::decrypt_all_for_project(pool, cipher, &member.id)
            .await
            .map_err(|e| format!("failed decrypting peer secrets for '{}': {e}", member.slug))?;
        let raw_secrets: BTreeMap<String, String> = member_secrets_vec
            .into_iter()
            .filter(|(k, _)| !is_reserved_secret_key(k))
            .collect();

        let public_url = all_domains
            .iter()
            .find(|d| d.project_id.as_deref() == Some(member.id.as_str()))
            .map(|d| {
                let scheme = if d.ssl_enabled || d.ssl_mode != "http" {
                    "https"
                } else {
                    "http"
                };
                format!("{scheme}://{}", d.domain)
            });

        peers.push(PeerContext {
            alias: effective_project_alias(&member),
            project_id: member.id,
            slug: member.slug,
            port: member.port,
            public_url,
            raw_secrets,
        });
    }

    Ok((Some(stack), stack_secrets, peers))
}

fn scan_reference_tokens(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = input;
    while let Some(start) = rest.find("${{") {
        let after_open = &rest[start + 3..];
        let Some(end) = after_open.find("}}") else {
            break;
        };
        out.push(after_open[..end].trim());
        rest = &after_open[end + 2..];
    }
    out
}

fn expand_single_pass(
    env_key: &str,
    raw: &str,
    self_project_id: &str,
    in_stack: bool,
    stack_secrets: &BTreeMap<String, String>,
    same_stack_peers: &[PeerContext],
    edge_props: &mut BTreeMap<String, (String, String, String, BTreeSet<String>)>,
) -> Result<String, String> {
    if !raw.contains("${{") {
        return Ok(raw.to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;

    while let Some(start) = rest.find("${{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 3..];
        let Some(end) = after_open.find("}}") else {
            return Err(format!(
                "invalid reference syntax in env '{env_key}': unclosed '${{{{' expression"
            ));
        };
        let expr = after_open[..end].trim();
        let resolved_piece = resolve_single_token(
            env_key,
            expr,
            self_project_id,
            in_stack,
            stack_secrets,
            same_stack_peers,
            edge_props,
        )?;
        out.push_str(&resolved_piece);
        rest = &after_open[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn resolve_single_token(
    env_key: &str,
    expr: &str,
    self_project_id: &str,
    in_stack: bool,
    stack_secrets: &BTreeMap<String, String>,
    same_stack_peers: &[PeerContext],
    edge_props: &mut BTreeMap<String, (String, String, String, BTreeSet<String>)>,
) -> Result<String, String> {
    let Some((raw_ns, raw_prop)) = expr.split_once('.') else {
        return Err(format!(
            "invalid reference '${{{{{expr}}}}}' in env '{env_key}': expected '${{{{namespace.PROPERTY}}}}'"
        ));
    };
    let ns = raw_ns.trim();
    let prop = raw_prop.trim();
    if ns.is_empty() || prop.is_empty() || prop.contains('.') {
        return Err(format!(
            "invalid reference '${{{{{expr}}}}}' in env '{env_key}': expected single 'namespace.PROPERTY'"
        ));
    }
    if is_reserved_secret_key(prop) {
        return Err(format!(
            "reference '${{{{{expr}}}}}' in env '{env_key}' blocked: '{prop}' is a reserved credential"
        ));
    }
    if !in_stack {
        return Err(format!(
            "reference '${{{{{expr}}}}}' in env '{env_key}' requires the project to belong to a Stack"
        ));
    }

    if ns.eq_ignore_ascii_case("shared") {
        let val = stack_secrets.get(prop).ok_or_else(|| {
            format!(
                "unresolved reference '${{{{{expr}}}}}' in env '{env_key}': Stack Shared Env has no key '{prop}'"
            )
        })?;
        if val.contains("${{") {
            return Err(format!(
                "reference '${{{{{expr}}}}}' in env '{env_key}' blocked: nested/chained references are not permitted"
            ));
        }
        return Ok(val.clone());
    }

    let peer = same_stack_peers
        .iter()
        .find(|p| p.alias.eq_ignore_ascii_case(ns))
        .ok_or_else(|| {
            format!(
                "unresolved reference '${{{{{expr}}}}}' in env '{env_key}': no peer with alias '{ns}' in this Stack"
            )
        })?;

    if peer.project_id != self_project_id {
        let entry = edge_props
            .entry(peer.project_id.clone())
            .or_insert_with(|| {
                (
                    peer.slug.clone(),
                    peer.alias.clone(),
                    env_key.to_owned(),
                    BTreeSet::new(),
                )
            });
        entry.3.insert(prop.to_owned());
    }

    match prop {
        "HOST" => Ok(peer.alias.clone()),
        "PORT" => peer
            .port
            .map(|p| p.to_string())
            .ok_or_else(|| {
                format!(
                    "unresolved reference '${{{{{expr}}}}}' in env '{env_key}': peer '{}' has no port configured",
                    peer.alias
                )
            }),
        "HOSTPORT" => peer
            .port
            .map(|p| format!("{}:{p}", peer.alias))
            .ok_or_else(|| {
                format!(
                    "unresolved reference '${{{{{expr}}}}}' in env '{env_key}': peer '{}' has no port configured",
                    peer.alias
                )
            }),
        "INTERNAL_URL" => peer
            .port
            .map(|p| format!("http://{}:{p}", peer.alias))
            .ok_or_else(|| {
                format!(
                    "unresolved reference '${{{{{expr}}}}}' in env '{env_key}': peer '{}' has no port configured",
                    peer.alias
                )
            }),
        "PUBLIC_URL" => peer.public_url.clone().ok_or_else(|| {
            format!(
                "unresolved reference '${{{{{expr}}}}}' in env '{env_key}': peer '{}' has no attached public domain",
                peer.alias
            )
        }),
        secret_key => {
            if peer.project_id == self_project_id {
                return Err(format!(
                    "reference '${{{{{expr}}}}}' in env '{env_key}' blocked: cannot reference own secret '{secret_key}'"
                ));
            }
            let val = peer.raw_secrets.get(secret_key).ok_or_else(|| {
                format!(
                    "unresolved reference '${{{{{expr}}}}}' in env '{env_key}': peer '{}' has no secret '{secret_key}'",
                    peer.alias
                )
            })?;
            if val.contains("${{") {
                return Err(format!(
                    "reference '${{{{{expr}}}}}' in env '{env_key}' blocked: nested/chained references are not permitted"
                ));
            }
            Ok(val.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_peers() -> Vec<PeerContext> {
        let mut api_secrets = BTreeMap::new();
        api_secrets.insert(
            "DATABASE_URL".to_owned(),
            "postgresql://u:pass123@rustops-postgres:5432/shop".to_owned(),
        );
        api_secrets.insert("CHAINED".to_owned(), "${{shared.JWT_SECRET}}".to_owned());

        vec![
            PeerContext {
                project_id: "p-api".to_owned(),
                slug: "shop-api".to_owned(),
                alias: "api".to_owned(),
                port: Some(8080),
                public_url: Some("https://api.shop.example".to_owned()),
                raw_secrets: api_secrets,
            },
            PeerContext {
                project_id: "p-bot".to_owned(),
                slug: "shop-bot".to_owned(),
                alias: "bot".to_owned(),
                port: Some(3000),
                public_url: None,
                raw_secrets: BTreeMap::new(),
            },
        ]
    }

    #[test]
    fn resolves_shared_vars_overrides_and_peer_references() {
        let mut stack_secrets = BTreeMap::new();
        stack_secrets.insert("JWT_SECRET".to_owned(), "super-jwt-key".to_owned());
        stack_secrets.insert("LOG_LEVEL".to_owned(), "info".to_owned());

        let mut proj_secrets = BTreeMap::new();
        proj_secrets.insert("LOG_LEVEL".to_owned(), "debug".to_owned());
        proj_secrets.insert("API_URL".to_owned(), "${{api.INTERNAL_URL}}/v1".to_owned());
        proj_secrets.insert("PUBLIC_API".to_owned(), "${{api.PUBLIC_URL}}".to_owned());
        proj_secrets.insert("API_ADDR".to_owned(), "${{api.HOSTPORT}}".to_owned());
        proj_secrets.insert(
            "DATABASE_URL".to_owned(),
            "${{api.DATABASE_URL}}".to_owned(),
        );
        proj_secrets.insert(
            "COMBINED".to_owned(),
            "Bearer:${{shared.JWT_SECRET}}@${{api.HOST}}:${{api.PORT}}".to_owned(),
        );
        proj_secrets.insert("GIT_TOKEN".to_owned(), "ghp_secret".to_owned());

        let out = resolve_project_env_pure(
            "p-bot",
            "shop-bot",
            "bot",
            Some("shop-prod"),
            &stack_secrets,
            &proj_secrets,
            &sample_peers(),
        )
        .expect("resolution should succeed");

        let map: BTreeMap<String, String> = out.env_vars.into_iter().collect();
        assert_eq!(
            map.get("RUSTOPS_STACK").map(String::as_str),
            Some("shop-prod")
        );
        assert_eq!(
            map.get("RUSTOPS_SERVICE_ALIAS").map(String::as_str),
            Some("bot")
        );
        assert_eq!(
            map.get("JWT_SECRET").map(String::as_str),
            Some("super-jwt-key")
        );
        assert_eq!(map.get("LOG_LEVEL").map(String::as_str), Some("debug"));
        assert_eq!(
            map.get("API_URL").map(String::as_str),
            Some("http://api:8080/v1")
        );
        assert_eq!(
            map.get("PUBLIC_API").map(String::as_str),
            Some("https://api.shop.example")
        );
        assert_eq!(map.get("API_ADDR").map(String::as_str), Some("api:8080"));
        assert_eq!(
            map.get("DATABASE_URL").map(String::as_str),
            Some("postgresql://u:pass123@rustops-postgres:5432/shop")
        );
        assert_eq!(
            map.get("COMBINED").map(String::as_str),
            Some("Bearer:super-jwt-key@api:8080")
        );
        assert!(!map.contains_key("GIT_TOKEN"));
        assert_eq!(out.inherited_keys, vec!["JWT_SECRET".to_owned()]);
        assert_eq!(out.overridden_keys, vec!["LOG_LEVEL".to_owned()]);
        assert_eq!(out.detected_edges.len(), 1);
        assert_eq!(out.detected_edges[0].to_alias, "api");
        assert!(
            out.secret_values_for_redaction
                .iter()
                .any(|v| v.contains("pass123"))
        );
    }

    #[test]
    fn blocks_cross_stack_reserved_chained_and_self_secret_references() {
        let stack_secrets = BTreeMap::new();
        let peers = sample_peers();

        // Unknown / outside-stack peer
        let mut outside = BTreeMap::new();
        outside.insert("URL".to_owned(), "${{crm-api.INTERNAL_URL}}".to_owned());
        let err = resolve_project_env_pure(
            "p-bot",
            "shop-bot",
            "bot",
            Some("shop-prod"),
            &stack_secrets,
            &outside,
            &peers,
        )
        .unwrap_err();
        assert!(err.contains("no peer with alias 'crm-api'"));

        // Reserved secret key
        let mut reserved = BTreeMap::new();
        reserved.insert("LEAK".to_owned(), "${{api.GIT_TOKEN}}".to_owned());
        let err = resolve_project_env_pure(
            "p-bot",
            "shop-bot",
            "bot",
            Some("shop-prod"),
            &stack_secrets,
            &reserved,
            &peers,
        )
        .unwrap_err();
        assert!(err.contains("reserved credential"));

        // Chained / cyclic reference
        let mut chained = BTreeMap::new();
        chained.insert("LOOP".to_owned(), "${{api.CHAINED}}".to_owned());
        let err = resolve_project_env_pure(
            "p-bot",
            "shop-bot",
            "bot",
            Some("shop-prod"),
            &stack_secrets,
            &chained,
            &peers,
        )
        .unwrap_err();
        assert!(err.contains("nested/chained"));

        // Reference outside any stack
        let mut standalone = BTreeMap::new();
        standalone.insert("URL".to_owned(), "${{api.INTERNAL_URL}}".to_owned());
        let err = resolve_project_env_pure(
            "p-bot",
            "shop-bot",
            "bot",
            None,
            &stack_secrets,
            &standalone,
            &[],
        )
        .unwrap_err();
        assert!(err.contains("belong to a Stack"));
    }

    #[test]
    fn fingerprint_changes_deterministically_when_resolved_value_changes() {
        let a = compute_env_fingerprint(&[
            ("B".to_owned(), "2".to_owned()),
            ("A".to_owned(), "1".to_owned()),
        ]);
        let b = compute_env_fingerprint(&[
            ("A".to_owned(), "1".to_owned()),
            ("B".to_owned(), "2".to_owned()),
        ]);
        let c = compute_env_fingerprint(&[
            ("A".to_owned(), "1".to_owned()),
            ("B".to_owned(), "3".to_owned()),
        ]);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }
}
