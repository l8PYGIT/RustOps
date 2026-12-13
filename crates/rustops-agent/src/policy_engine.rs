use std::fs;
use std::path::{Component, Path, PathBuf};

use rustops_protocol::{PolicyConfig, PolicySummaryView, RpcError, RpcErrorCode, Runtime};

const IMMUTABLE_PROTECTED_SYSTEMD: &[&str] = &[
    "ssh.service",
    "sshd.service",
    "ssh.socket",
    "sshd.socket",
    "ssh@*",
    "sshd@*",
    "systemd-*",
    "dbus*",
    "ufw.service",
    "nftables.service",
    "iptables*",
    "docker.service",
    "docker.socket",
    "containerd.service",
    "rustops.service",
    "rustops-agent.service",
    "networking.service",
    "NetworkManager.service",
];

const IMMUTABLE_PROTECTED_DOCKER_PREFIXES: &[&str] = &["rustops-"];

#[derive(Debug, Clone)]
pub struct PolicyEngine {
    config: PolicyConfig,
    strict_deny_mode: bool,
    loaded_from: String,
}

impl PolicyEngine {
    pub fn new(config: PolicyConfig, strict_deny_mode: bool) -> Self {
        let loaded_from = if strict_deny_mode {
            "strict_deny_default".to_owned()
        } else {
            "inline".to_owned()
        };
        Self {
            config,
            strict_deny_mode,
            loaded_from,
        }
    }

    pub fn with_loaded_from(mut self, path: impl Into<String>) -> Self {
        self.loaded_from = path.into();
        self
    }

    pub fn config(&self) -> &PolicyConfig {
        &self.config
    }

    pub fn strict_deny_mode(&self) -> bool {
        self.strict_deny_mode
    }

    pub fn summary(&self) -> PolicySummaryView {
        PolicySummaryView {
            schema_version: self.config.schema_version,
            loaded_from: self.loaded_from.clone(),
            strict_deny_mode: self.strict_deny_mode,
            allow_systemd_count: self.config.adopt_boundaries.allow_systemd_patterns.len(),
            allow_compose_roots: self
                .config
                .adopt_boundaries
                .allow_compose_roots
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            build_enabled_on_host: self.config.build.enabled_on_host,
        }
    }

    pub fn evaluate_target(&self, runtime: Runtime, target: &str) -> Result<(), RpcError> {
        if target.is_empty() {
            return Err(invalid_request("target must not be empty"));
        }
        if target.contains('\0') || target.chars().any(|c| c.is_control()) {
            return Err(invalid_request(
                "target contains invalid control or NUL characters",
            ));
        }

        match runtime {
            Runtime::Systemd | Runtime::Docker | Runtime::Supervisor => {
                if target != target.trim() || target.contains(['/', '\\']) {
                    return Err(invalid_request(
                        "non-path runtime target must not contain slashes or surrounding whitespace",
                    ));
                }
                if target.contains("..") {
                    return Err(policy_denied("target must not contain '..'"));
                }
            }
            Runtime::Compose => {
                if Path::new(target)
                    .components()
                    .any(|c| matches!(c, Component::ParentDir))
                {
                    return Err(policy_denied("compose target must not contain '..'"));
                }
            }
            Runtime::Python | Runtime::Native => {
                if target.contains("..") {
                    return Err(policy_denied("target must not contain '..'"));
                }
            }
        }

        // Protected checks MUST run before strict_deny_mode and before allowlists.
        match runtime {
            Runtime::Systemd => {
                if self.is_protected_systemd(target) {
                    return Err(protected_service(format!(
                        "systemd unit '{target}' is protected by policy"
                    )));
                }
            }
            Runtime::Docker => {
                if self.is_protected_docker(target) {
                    return Err(protected_service(format!(
                        "docker target '{target}' matches protected prefix"
                    )));
                }
            }
            Runtime::Compose | Runtime::Supervisor | Runtime::Python | Runtime::Native => {}
        }

        if self.strict_deny_mode {
            return Err(policy_denied(
                "agent is running in strict-deny fallback mode",
            ));
        }

        match runtime {
            Runtime::Systemd => {
                if self
                    .config
                    .adopt_boundaries
                    .allow_systemd_patterns
                    .iter()
                    .any(|pat| !pat.is_empty() && glob_match(pat, target))
                {
                    Ok(())
                } else {
                    Err(policy_denied(format!(
                        "systemd unit '{target}' is not in allow_systemd_patterns"
                    )))
                }
            }
            Runtime::Compose => {
                self.validate_path_within_roots(
                    Path::new(target),
                    &self.config.adopt_boundaries.allow_compose_roots,
                )?;
                Ok(())
            }
            Runtime::Docker => {
                if self
                    .config
                    .adopt_boundaries
                    .allow_docker_names
                    .iter()
                    .any(|pat| !pat.is_empty() && glob_match(pat, target))
                {
                    Ok(())
                } else {
                    Err(policy_denied(format!(
                        "docker target '{target}' is not in allow_docker_names"
                    )))
                }
            }
            Runtime::Supervisor => {
                if self
                    .config
                    .adopt_boundaries
                    .allow_supervisor_programs
                    .iter()
                    .any(|pat| !pat.is_empty() && glob_match(pat, target))
                {
                    Ok(())
                } else {
                    Err(policy_denied(format!(
                        "supervisor program '{target}' is not in allow_supervisor_programs"
                    )))
                }
            }
            Runtime::Python | Runtime::Native => Err(policy_denied(format!(
                "runtime '{runtime}' adoption is denied by policy"
            ))),
        }
    }

    pub fn validate_path_within_roots(
        &self,
        path: &Path,
        roots: &[PathBuf],
    ) -> Result<PathBuf, RpcError> {
        if roots.is_empty() {
            return Err(policy_denied("no policy roots are configured"));
        }
        if path.as_os_str().is_empty() {
            return Err(policy_denied("target path is empty"));
        }
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(policy_denied("path traversal '..' is forbidden"));
        }

        let clean_path = normalize_cur_dirs(path);
        let mut any_valid_root = false;

        for root in roots {
            if root.as_os_str().is_empty() {
                continue;
            }
            let clean_root = normalize_cur_dirs(root);
            let Ok(canonical_root) = fs::canonicalize(&clean_root) else {
                continue;
            };
            any_valid_root = true;

            let matched_root = if clean_path.starts_with(&clean_root) {
                &clean_root
            } else if clean_path.starts_with(&canonical_root) {
                &canonical_root
            } else {
                continue;
            };

            // Reject if the configured root itself is a symlink (even when target uses canonical path).
            let clean_root_meta = fs::symlink_metadata(&clean_root)
                .map_err(|_| policy_denied("target root is inaccessible"))?;
            if clean_root_meta.file_type().is_symlink() {
                return Err(policy_denied("symlinks are not allowed in policy roots"));
            }

            let root_meta = fs::symlink_metadata(matched_root)
                .map_err(|_| policy_denied("target root is inaccessible"))?;
            if root_meta.file_type().is_symlink() {
                return Err(policy_denied("symlinks are not allowed in policy roots"));
            }

            let rel = clean_path
                .strip_prefix(matched_root)
                .map_err(|_| policy_denied("path is outside allowed root"))?;

            let mut cur = matched_root.to_path_buf();
            for comp in rel.components() {
                cur.push(comp);
                let meta = fs::symlink_metadata(&cur)
                    .map_err(|_| policy_denied("target path component does not exist"))?;
                if meta.file_type().is_symlink() {
                    return Err(policy_denied(
                        "symlinks are forbidden within allowed policy roots",
                    ));
                }
            }

            let canonical_path = fs::canonicalize(&clean_path)
                .map_err(|_| policy_denied("failed to canonicalize target path"))?;
            if canonical_path.starts_with(&canonical_root) {
                return Ok(canonical_path);
            }
        }

        if !any_valid_root {
            return Err(policy_denied("no configured policy root exists on disk"));
        }

        Err(policy_denied(format!(
            "path '{}' is outside all allowed roots",
            path.display()
        )))
    }

    fn is_protected_systemd(&self, target: &str) -> bool {
        let target_lower = target.to_ascii_lowercase();
        let candidates = systemd_unit_candidates(&target_lower);
        IMMUTABLE_PROTECTED_SYSTEMD
            .iter()
            .copied()
            .chain(
                self.config
                    .protected
                    .extra_deny_systemd
                    .iter()
                    .map(String::as_str),
            )
            .filter(|pat| !pat.is_empty())
            .any(|pat| {
                let pat_lower = pat.to_ascii_lowercase();
                let pat_variants = systemd_pattern_variants(&pat_lower);
                candidates
                    .iter()
                    .any(|cand| pat_variants.iter().any(|pat_var| glob_match(pat_var, cand)))
            })
    }

    fn is_protected_docker(&self, target: &str) -> bool {
        let target_lower = target.to_ascii_lowercase();
        IMMUTABLE_PROTECTED_DOCKER_PREFIXES
            .iter()
            .copied()
            .chain(
                self.config
                    .protected
                    .extra_deny_docker_prefixes
                    .iter()
                    .map(String::as_str),
            )
            .filter(|prefix| !prefix.is_empty())
            .any(|prefix| target_lower.starts_with(&prefix.to_ascii_lowercase()))
    }
}

fn systemd_unit_candidates(target: &str) -> Vec<String> {
    let mut out = vec![target.to_owned()];
    if let Some(stripped) = target.strip_suffix(".service") {
        if !stripped.is_empty() {
            out.push(stripped.to_owned());
        }
    } else if !target.contains('.') {
        out.push(format!("{target}.service"));
    }
    out
}

fn systemd_pattern_variants(pattern: &str) -> Vec<String> {
    let mut out = vec![pattern.to_owned()];
    if let Some(stripped) = pattern.strip_suffix(".service")
        && !stripped.is_empty()
    {
        out.push(stripped.to_owned());
    }
    out
}

fn normalize_cur_dirs(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        if !matches!(comp, Component::CurDir) {
            out.push(comp);
        }
    }
    out
}

pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut match_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            match_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            match_ti += 1;
            ti = match_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}

fn invalid_request(msg: impl Into<String>) -> RpcError {
    RpcError {
        code: RpcErrorCode::InvalidRequest,
        message: msg.into(),
    }
}

fn policy_denied(msg: impl Into<String>) -> RpcError {
    RpcError {
        code: RpcErrorCode::PolicyDenied,
        message: msg.into(),
    }
}

fn protected_service(msg: impl Into<String>) -> RpcError {
    RpcError {
        code: RpcErrorCode::ProtectedService,
        message: msg.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matches_expected_patterns() {
        assert!(glob_match("app-*", "app-web.service"));
        assert!(glob_match("app-?.service", "app-1.service"));
        assert!(!glob_match("app-?.service", "app-12.service"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("exact.service", "exact.service"));
        assert!(!glob_match("exact.service", "other.service"));
    }

    #[test]
    fn protected_systemd_cannot_be_bypassed_without_service_suffix() {
        let mut cfg = PolicyConfig::strict_deny_default();
        cfg.adopt_boundaries.allow_systemd_patterns = vec!["*".into()];
        let engine = PolicyEngine::new(cfg, false);

        for unit in [
            "ssh",
            "ssh.service",
            "sshd",
            "sshd.service",
            "systemd-journald",
            "systemd-journald.service",
            "dbus",
            "dbus.socket",
            "ufw",
            "ufw.service",
            "nftables",
            "iptables",
            "docker",
            "docker.service",
            "docker.socket",
            "containerd",
            "rustops",
            "rustops-agent",
            "networking",
            "NetworkManager",
        ] {
            let err = engine.evaluate_target(Runtime::Systemd, unit).unwrap_err();
            assert_eq!(err.code, RpcErrorCode::ProtectedService, "unit: {unit}");
        }
    }
}
