use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretFinding {
    pub path: String,
    pub rule: String,
    pub line: usize,
}

/// Scans a staging directory for leaked credentials/private keys/unignored `.env` files
/// without printing or persisting the secret values themselves.
pub fn scan_directory_for_secrets(root: &Path) -> Vec<SecretFinding> {
    let mut findings = Vec::new();
    walk_scan(root, root, 0, &mut findings);
    findings
}

fn walk_scan(base: &Path, dir: &Path, depth: usize, findings: &mut Vec<SecretFinding>) {
    if depth > 6 || findings.len() >= 100 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if findings.len() >= 100 {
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
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = path
            .strip_prefix(base)
            .unwrap_or(&path)
            .display()
            .to_string();

        if meta.is_dir() {
            walk_scan(base, &path, depth + 1, findings);
            continue;
        }
        if !meta.is_file() {
            continue;
        }

        if (name == ".env" || (name.starts_with(".env.") && name != ".env.example"))
            || name.ends_with(".pem")
            || name.ends_with(".key")
        {
            findings.push(SecretFinding {
                path: rel,
                rule: "forbidden_secret_filename".to_owned(),
                line: 1,
            });
            continue;
        }

        if meta.len() > 256 * 1024 {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        for (idx, line) in content.lines().enumerate() {
            if line.contains("BEGIN") && line.contains("PRIVATE KEY") {
                findings.push(SecretFinding {
                    path: rel.clone(),
                    rule: "private_key_block".to_owned(),
                    line: idx + 1,
                });
            } else if line.contains("AKIA") && has_aws_key_shape(line) {
                findings.push(SecretFinding {
                    path: rel.clone(),
                    rule: "aws_access_key".to_owned(),
                    line: idx + 1,
                });
            } else if line.contains("ghp_") || line.contains("gho_") || line.contains("github_pat_")
            {
                findings.push(SecretFinding {
                    path: rel.clone(),
                    rule: "github_token".to_owned(),
                    line: idx + 1,
                });
            }
        }
    }
}

fn has_aws_key_shape(line: &str) -> bool {
    if let Some(pos) = line.find("AKIA") {
        let slice = &line[pos..];
        slice.len() >= 20
            && slice[..20]
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn detects_dotenv_private_keys_and_tokens_while_allowing_env_example() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join(".env.example"), "PORT=8000\n").unwrap();
        fs::write(dir.path().join(".env"), "SECRET=abc\n").unwrap();
        fs::write(
            dir.path().join("app.py"),
            "TOKEN = 'ghp_1234567890abcdef1234567890'\n",
        )
        .unwrap();

        let findings = scan_directory_for_secrets(dir.path());
        assert_eq!(findings.len(), 2);
        assert!(
            findings
                .iter()
                .any(|f| f.rule == "forbidden_secret_filename")
        );
        assert!(findings.iter().any(|f| f.rule == "github_token"));
    }
}
