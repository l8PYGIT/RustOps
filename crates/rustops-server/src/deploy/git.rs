use std::fs;
use std::path::Path;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::redact::redact_log_line;

const GIT_CLONE_TIMEOUT_SECS: u64 = 180;

#[derive(Debug, Clone)]
pub struct GitCloneResult {
    pub commit_sha: String,
    pub log: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitCloneError {
    Cancelled,
    Failed(String),
}

/// Validates a Git repository URL to block option injection (`--upload-pack`) and dangerous remote helpers (`ext::`).
pub fn validate_git_url(raw: &str) -> Result<String, String> {
    let url = raw.trim();
    if url.is_empty() || url.len() > 1024 {
        return Err("repository_url must be non-empty and <= 1024 characters".to_owned());
    }
    if url.starts_with('-') || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(
            "repository_url contains invalid leading '-' or whitespace/control chars".to_owned(),
        );
    }
    let lower = url.to_ascii_lowercase();
    if lower.contains("ext::") || lower.contains("fd::") {
        return Err("git remote helper protocols (ext::, fd::) are forbidden".to_owned());
    }
    let allowed = lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("file://")
        || url.starts_with('/');
    if !allowed {
        return Err(
            "repository_url must start with https://, http://, or file:// (for local repos)"
                .to_owned(),
        );
    }
    Ok(url.to_owned())
}

/// Validates a Git branch/ref name against option injection and path traversal.
pub fn validate_git_branch(raw: &str) -> Result<String, String> {
    let branch = raw.trim();
    if branch.is_empty() || branch.len() > 128 {
        return Err("branch must be non-empty and <= 128 characters".to_owned());
    }
    if branch.starts_with('-')
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.contains("..")
        || !branch
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
    {
        return Err(format!("invalid git branch name '{branch}'"));
    }
    Ok(branch.to_owned())
}

/// Clones a Git repository shallowly into `target_dir` using argv-only `git` invocation.
/// Optional `git_auth` (`(username, token)`) is passed strictly via environment (`GIT_CONFIG_*`),
/// never CLI args or URLs.
pub async fn clone_repository(
    repo_url: &str,
    branch: &str,
    git_auth: Option<(&str, &str)>,
    target_dir: &Path,
) -> Result<GitCloneResult, String> {
    clone_repository_cancellable(repo_url, branch, git_auth, target_dir, None)
        .await
        .map_err(|err| match err {
            GitCloneError::Cancelled => "git clone cancelled".to_owned(),
            GitCloneError::Failed(msg) => msg,
        })
}

pub async fn clone_repository_cancellable(
    repo_url: &str,
    branch: &str,
    git_auth: Option<(&str, &str)>,
    target_dir: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<GitCloneResult, GitCloneError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(GitCloneError::Cancelled);
    }

    let clean_url = validate_git_url(repo_url).map_err(GitCloneError::Failed)?;
    let clean_branch = validate_git_branch(branch).map_err(GitCloneError::Failed)?;

    if target_dir.exists() {
        let _ = fs::remove_dir_all(target_dir);
    }
    if let Some(parent) = target_dir.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            GitCloneError::Failed(format!(
                "failed creating staging dir '{}': {err}",
                parent.display()
            ))
        })?;
    }

    let mut cmd = Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GIT_ALLOW_PROTOCOL", "https:http:file");

    let mut extra_secrets: Vec<String> = Vec::new();
    if let Some((user, tok)) = git_auth.and_then(|(u, t)| {
        let t = t.trim();
        let u = u.trim();
        if t.is_empty() {
            None
        } else {
            Some((if u.is_empty() { "x-access-token" } else { u }, t))
        }
    }) {
        extra_secrets.push(tok.to_owned());
        let encoded = BASE64_STD.encode(format!("{user}:{tok}"));
        extra_secrets.push(encoded.clone());
        cmd.env("GIT_CONFIG_COUNT", "1");
        cmd.env("GIT_CONFIG_KEY_0", "http.extraheader");
        cmd.env(
            "GIT_CONFIG_VALUE_0",
            format!("AUTHORIZATION: basic {encoded}"),
        );
    }

    cmd.args([
        "clone",
        "--depth",
        "1",
        "--branch",
        &clean_branch,
        "--single-branch",
        "--",
        &clean_url,
        &target_dir.display().to_string(),
    ]);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|err| {
        GitCloneError::Failed(format!(
            "failed executing git binary (is git installed?): {err}"
        ))
    })?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut out) = stdout_pipe {
            let _ = out.read_to_end(&mut buf).await;
        }
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut err) = stderr_pipe {
            let _ = err.read_to_end(&mut buf).await;
        }
        buf
    });

    let timeout_sleep = tokio::time::sleep(Duration::from_secs(GIT_CLONE_TIMEOUT_SECS));
    tokio::pin!(timeout_sleep);

    let status = if let Some(tok) = cancel {
        tokio::select! {
            biased;
            _ = tok.cancelled() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stdout_task.abort();
                stderr_task.abort();
                let _ = fs::remove_dir_all(target_dir);
                return Err(GitCloneError::Cancelled);
            }
            _ = &mut timeout_sleep => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stdout_task.abort();
                stderr_task.abort();
                let _ = fs::remove_dir_all(target_dir);
                return Err(GitCloneError::Failed(format!(
                    "git clone timed out after {GIT_CLONE_TIMEOUT_SECS}s"
                )));
            }
            res = child.wait() => res.map_err(|err| {
                GitCloneError::Failed(format!("failed waiting on git clone: {err}"))
            })?,
        }
    } else {
        tokio::select! {
            _ = &mut timeout_sleep => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stdout_task.abort();
                stderr_task.abort();
                let _ = fs::remove_dir_all(target_dir);
                return Err(GitCloneError::Failed(format!(
                    "git clone timed out after {GIT_CLONE_TIMEOUT_SECS}s"
                )));
            }
            res = child.wait() => res.map_err(|err| {
                GitCloneError::Failed(format!("failed waiting on git clone: {err}"))
            })?,
        }
    };

    let stdout_bytes = stdout_task.await.unwrap_or_default();
    let stderr_bytes = stderr_task.await.unwrap_or_default();
    let stderr = redact_log_line(&String::from_utf8_lossy(&stderr_bytes), &extra_secrets);
    let stdout = redact_log_line(&String::from_utf8_lossy(&stdout_bytes), &extra_secrets);

    if !status.success() {
        let _ = fs::remove_dir_all(target_dir);
        return Err(GitCloneError::Failed(format!(
            "git clone failed (exit {:?}): {}",
            status.code(),
            stderr.trim()
        )));
    }

    let rev = Command::new("git")
        .args([
            "-C",
            &target_dir.display().to_string(),
            "rev-parse",
            "--short=12",
            "HEAD",
        ])
        .output()
        .await
        .map_err(|err| GitCloneError::Failed(format!("failed reading git HEAD commit: {err}")))?;

    let commit_sha = if rev.status.success() {
        String::from_utf8_lossy(&rev.stdout).trim().to_owned()
    } else {
        "unknown".to_owned()
    };

    let mut log_lines = vec![format!(
        "[git] cloned {clean_url} (branch={clean_branch}, commit={commit_sha})"
    )];
    if !stdout.trim().is_empty() {
        log_lines.push(stdout.trim().to_owned());
    }
    if !stderr.trim().is_empty() {
        log_lines.push(stderr.trim().to_owned());
    }

    Ok(GitCloneResult {
        commit_sha,
        log: log_lines.join("\n"),
    })
}

const GIT_LS_REMOTE_TIMEOUT_SECS: u64 = 20;

/// Queries the remote Git repository's branch HEAD short SHA (12 chars) using `git ls-remote`
/// without cloning, reusing the exact same secure `GIT_CONFIG_*` environment authentication.
pub async fn remote_head_sha(
    repo_url: &str,
    branch: &str,
    git_auth: Option<(&str, &str)>,
) -> Result<Option<String>, String> {
    let clean_url = validate_git_url(repo_url)?;
    let clean_branch = validate_git_branch(branch)?;

    let mut cmd = Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GIT_ALLOW_PROTOCOL", "https:http:file");

    let mut extra_secrets: Vec<String> = Vec::new();
    if let Some((user, tok)) = git_auth.and_then(|(u, t)| {
        let t = t.trim();
        let u = u.trim();
        if t.is_empty() {
            None
        } else {
            Some((if u.is_empty() { "x-access-token" } else { u }, t))
        }
    }) {
        extra_secrets.push(tok.to_owned());
        let encoded = BASE64_STD.encode(format!("{user}:{tok}"));
        extra_secrets.push(encoded.clone());
        cmd.env("GIT_CONFIG_COUNT", "1");
        cmd.env("GIT_CONFIG_KEY_0", "http.extraheader");
        cmd.env(
            "GIT_CONFIG_VALUE_0",
            format!("AUTHORIZATION: basic {encoded}"),
        );
    }

    let ref_name = format!("refs/heads/{clean_branch}");
    cmd.args(["ls-remote", "--heads", "--", &clean_url, &ref_name]);

    let out = tokio::time::timeout(
        Duration::from_secs(GIT_LS_REMOTE_TIMEOUT_SECS),
        cmd.output(),
    )
    .await
    .map_err(|_| format!("git ls-remote timed out after {GIT_LS_REMOTE_TIMEOUT_SECS}s"))?
    .map_err(|err| format!("failed executing git binary: {err}"))?;

    if !out.status.success() {
        let stderr = redact_log_line(&String::from_utf8_lossy(&out.stderr), &extra_secrets);
        return Err(format!(
            "git ls-remote failed (exit {:?}): {}",
            out.status.code(),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let sha = stdout
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
        .map(|full| full.chars().take(12).collect::<String>())
        .filter(|s| !s.is_empty());
    Ok(sha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_git_urls_and_branches() {
        assert!(validate_git_url("https://github.com/l8PYGIT/RustOps.git").is_ok());
        assert!(validate_git_url("--upload-pack=sh").is_err());
        assert!(validate_git_url("ext::sh -c id").is_err());
        assert!(validate_git_url("ssh://git@github.com/a/b.git").is_err());

        assert!(validate_git_branch("main").is_ok());
        assert!(validate_git_branch("release/v1.1").is_ok());
        assert!(validate_git_branch("-bad").is_err());
        assert!(validate_git_branch("main..evil").is_err());
    }

    #[tokio::test]
    async fn clones_real_local_git_repository_and_reads_commit_sha() {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        let staging = tmp.path().join("staging");
        fs::create_dir_all(&origin).unwrap();

        let status = Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(&origin)
            .status()
            .await
            .unwrap();
        assert!(status.success());

        fs::write(origin.join("index.html"), "<h1>Hello RustOps</h1>\n").unwrap();
        for args in [
            vec!["config", "user.name", "Test"],
            vec!["config", "user.email", "test@example.com"],
            vec!["add", "."],
            vec!["commit", "-m", "initial"],
        ] {
            let s = Command::new("git")
                .args(&args)
                .current_dir(&origin)
                .status()
                .await
                .unwrap();
            assert!(s.success());
        }

        let repo_url = format!("file://{}", origin.display());
        let res = clone_repository(&repo_url, "main", None, &staging)
            .await
            .expect("real git clone must succeed");
        assert!(res.commit_sha.len() >= 7);
        assert!(staging.join("index.html").is_file());

        let remote_sha = remote_head_sha(&repo_url, "main", None)
            .await
            .expect("git ls-remote should succeed")
            .expect("branch ref should exist");
        assert_eq!(remote_sha, res.commit_sha);
    }
}
