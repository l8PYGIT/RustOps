use std::fs;
use std::path::Path;

use rustops_protocol::{ProjectDirSummary, RpcError};

use crate::policy_engine::PolicyEngine;

const COMPOSE_FILENAMES: &[&str] = &[
    "docker-compose.yml",
    "docker-compose.yaml",
    "compose.yml",
    "compose.yaml",
];

/// Bounded read-only project directory scanner that never follows symlinks or reads secrets (`.env`, `*.key`, `*.pem`).
pub fn scan_project_dirs(policy: &PolicyEngine) -> (Vec<ProjectDirSummary>, Vec<String>) {
    let cfg = &policy.config().discovery;
    let roots = &cfg.allow_scan_roots;
    let max_depth = cfg.max_depth as usize;
    let max_entries = cfg.max_entries;

    let mut found = Vec::new();
    let mut warnings = Vec::new();
    let mut visited = 0usize;

    for root in roots {
        let lower = root.to_string_lossy().to_ascii_lowercase();
        if lower.contains("nginx") || lower.contains("systemd") {
            continue;
        }
        let Ok(canonical_root) = policy.validate_path_within_roots(root, roots) else {
            continue;
        };
        walk_dir(
            &canonical_root,
            0,
            max_depth,
            max_entries,
            &mut visited,
            &mut found,
            &mut warnings,
        );
    }

    (found, warnings)
}

pub fn inspect_project_dir(
    policy: &PolicyEngine,
    path: &Path,
) -> Result<ProjectDirSummary, RpcError> {
    let roots = &policy.config().discovery.allow_scan_roots;
    let canonical = policy.validate_path_within_roots(path, roots)?;
    Ok(summarize_dir(&canonical))
}

fn walk_dir(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    max_entries: usize,
    visited: &mut usize,
    found: &mut Vec<ProjectDirSummary>,
    warnings: &mut Vec<String>,
) {
    if depth > max_depth || *visited >= max_entries {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }

    *visited += 1;
    let summary = summarize_dir(dir);
    if is_interesting_project(&summary) {
        found.push(summary);
    }

    if depth == max_depth {
        return;
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        if *visited >= max_entries {
            warnings.push(format!(
                "directory scan hit max_entries ({max_entries}) cap"
            ));
            break;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if matches!(
            name,
            ".git" | ".venv" | "venv" | "node_modules" | "target" | "__pycache__"
        ) {
            continue;
        }
        let Ok(child_meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if child_meta.file_type().is_symlink() || !child_meta.is_dir() {
            continue;
        }
        walk_dir(
            &path,
            depth + 1,
            max_depth,
            max_entries,
            visited,
            found,
            warnings,
        );
    }
}

fn is_interesting_project(s: &ProjectDirSummary) -> bool {
    s.has_git || s.has_pyproject || s.has_requirements || s.has_venv || !s.compose_files.is_empty()
}

pub fn summarize_dir(dir: &Path) -> ProjectDirSummary {
    let git_dir = dir.join(".git");
    let has_git = fs::symlink_metadata(&git_dir)
        .map(|m| !m.file_type().is_symlink() && m.is_dir())
        .unwrap_or(false);
    let (git_branch, git_commit) = if has_git {
        read_git_head_info(&git_dir)
    } else {
        (None, None)
    };

    let has_pyproject = is_regular_file(&dir.join("pyproject.toml"));
    let has_requirements = is_regular_file(&dir.join("requirements.txt"));
    let has_venv = is_real_dir(&dir.join(".venv")) || is_real_dir(&dir.join("venv"));
    let compose_files = COMPOSE_FILENAMES
        .iter()
        .filter(|name| is_regular_file(&dir.join(name)))
        .map(|name| (*name).to_owned())
        .collect();

    ProjectDirSummary {
        path: dir.display().to_string(),
        has_git,
        git_branch,
        git_commit,
        has_pyproject,
        has_requirements,
        has_venv,
        compose_files,
    }
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.is_file())
        .unwrap_or(false)
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.is_dir())
        .unwrap_or(false)
}

fn read_git_head_info(git_dir: &Path) -> (Option<String>, Option<String>) {
    let head_path = git_dir.join("HEAD");
    if !is_regular_file(&head_path) {
        return (None, None);
    }
    let Ok(head) = fs::read_to_string(&head_path) else {
        return (None, None);
    };
    let head = head.trim();
    if let Some(ref_path) = head.strip_prefix("ref: ") {
        let branch = ref_path
            .strip_prefix("refs/heads/")
            .unwrap_or(ref_path)
            .to_owned();
        let ref_file = git_dir.join(ref_path);
        let commit = if is_regular_file(&ref_file) {
            fs::read_to_string(ref_file)
                .ok()
                .map(|s| s.trim().chars().take(40).collect())
        } else {
            None
        };
        (Some(branch), commit)
    } else if head.len() >= 7 && head.chars().all(|c| c.is_ascii_hexdigit()) {
        (None, Some(head.chars().take(40).collect()))
    } else {
        (None, None)
    }
}
