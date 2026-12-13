use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use crate::db::{BackupRecord, CleanupItem, new_id};

/// Performs a WAL-safe online SQLite backup via `VACUUM INTO ?` and returns `(path, size_bytes, sha256_hex)`.
pub async fn create_sqlite_online_backup(
    pool: &SqlitePool,
    backup_dir: &Path,
    label: &str,
) -> Result<(PathBuf, i64, String), String> {
    fs::create_dir_all(backup_dir).map_err(|e| format!("failed creating backup dir: {e}"))?;
    let safe_label: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    let filename = format!(
        "{}-{}.sqlite",
        if safe_label.is_empty() {
            "rustops"
        } else {
            &safe_label
        },
        new_id()
    );
    let dest = backup_dir.join(filename);
    if dest.exists() {
        let _ = fs::remove_file(&dest);
    }

    // Online WAL-safe snapshot using SQLite VACUUM INTO (never raw file copy while WAL active!).
    let escaped = dest.display().to_string().replace('\'', "''");
    let sql = format!("VACUUM INTO '{escaped}'");
    sqlx::query(&sql)
        .execute(pool)
        .await
        .map_err(|e| format!("VACUUM INTO failed: {e}"))?;

    let bytes = fs::read(&dest).map_err(|e| format!("failed reading backup artifact: {e}"))?;
    let size_bytes = bytes.len() as i64;
    let sha256_hex = sha256_hex_bytes(&bytes);
    Ok((dest, size_bytes, sha256_hex))
}

/// Runs an isolated restore verification drill: verifies SHA-256 checksum, opens the snapshot
/// in read-only mode, runs `PRAGMA integrity_check`, and verifies core tables exist.
pub async fn verify_sqlite_backup_restore(backup: &BackupRecord) -> Result<String, String> {
    let path = Path::new(&backup.artifact_path);
    if !path.is_file() {
        return Err(format!("backup artifact '{}' not found", path.display()));
    }
    let bytes = fs::read(path).map_err(|e| format!("failed reading backup artifact: {e}"))?;
    let actual_sha = sha256_hex_bytes(&bytes);
    if actual_sha != backup.sha256_hex {
        return Err(format!(
            "checksum mismatch: expected {}, got {}",
            backup.sha256_hex, actual_sha
        ));
    }

    let opts = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .create_if_missing(false);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .map_err(|e| format!("failed opening backup snapshot: {e}"))?;

    let integrity: (String,) = sqlx::query_as("PRAGMA integrity_check")
        .fetch_one(&pool)
        .await
        .map_err(|e| format!("integrity_check failed: {e}"))?;
    if integrity.0 != "ok" {
        pool.close().await;
        return Err(format!("SQLite integrity_check returned '{}'", integrity.0));
    }

    let table_count: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('users', 'projects', 'jobs', 'audit_logs')",
    )
    .fetch_one(&pool)
    .await
    .map_err(|e| format!("schema probe failed: {e}"))?;
    pool.close().await;

    if table_count.0 < 4 {
        return Err(format!(
            "restored snapshot missing core tables (found {}/4)",
            table_count.0
        ));
    }

    Ok(format!(
        "verified sha256 ({}) + PRAGMA integrity_check=ok + core schema intact",
        &actual_sha[..12]
    ))
}

/// Inspects candidate stale backup artifacts older than the retention count (never active volumes or databases).
pub fn build_safe_cleanup_candidates(backup_dir: &Path, keep_latest: usize) -> Vec<CleanupItem> {
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    if let Ok(entries) = fs::read_dir(backup_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(meta) = fs::symlink_metadata(&path)
                && !meta.file_type().is_symlink()
                && meta.is_file()
                && path.extension().and_then(|e| e.to_str()) == Some("sqlite")
            {
                let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                files.push((path, meta.len(), mtime));
            }
        }
    }
    files.sort_by_key(|a| std::cmp::Reverse(a.2));

    files
        .into_iter()
        .skip(keep_latest)
        .map(|(path, size, _)| CleanupItem {
            id: new_id(),
            kind: "old_backup".to_owned(),
            path_or_target: path.display().to_string(),
            estimated_bytes: size,
            risk: "low".to_owned(),
            reason: format!("exceeds retention keep_latest={keep_latest}"),
            protected: false,
        })
        .collect()
}

pub fn is_protected_cleanup_kind(kind: &str) -> bool {
    matches!(
        kind.to_ascii_lowercase().as_str(),
        "volume" | "docker_volume" | "database" | "db" | "active_data"
    )
}

pub fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
