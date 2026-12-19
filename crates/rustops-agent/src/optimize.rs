use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use rustops_protocol::{RpcError, RpcErrorCode, SystemOptimizeReport, SystemOptimizeRequest};
use tokio::process::Command;
use tokio::sync::Mutex;

use crate::host::collect_host_info;
use crate::policy_engine::PolicyEngine;

static OPTIMIZE_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();

const MIN_SWAP_MB: u32 = 512;
const MAX_SWAP_MB: u32 = 16_384;
const MIN_FREE_RAM_HEADROOM_BYTES: u64 = 128 * 1024 * 1024;
const MIN_FREE_DISK_RESERVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub fn validate_optimize_request(req: &SystemOptimizeRequest) -> Result<(), RpcError> {
    if let Some(mb) = req.target_swap_mb
        && mb != 0
        && !(MIN_SWAP_MB..=MAX_SWAP_MB).contains(&mb)
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: format!(
                "target_swap_mb must be 0 (disable) or between {MIN_SWAP_MB} and {MAX_SWAP_MB} MiB"
            ),
        });
    }
    if let Some(sw) = req.swappiness
        && sw > 100
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "swappiness must be between 0 and 100".to_owned(),
        });
    }
    if !req.drop_caches
        && !req.clear_swap
        && !req.vacuum_journal
        && !req.prune_docker_cache
        && !req.prune_unused_images
        && req.target_swap_mb.is_none()
        && req.swappiness.is_none()
    {
        return Err(RpcError {
            code: RpcErrorCode::InvalidRequest,
            message: "select at least one optimization action".to_owned(),
        });
    }
    Ok(())
}

/// Ensures flushing/disabling swap will NOT trigger the Linux OOM-killer:
/// requires free available RAM strictly above `swap_used + 128 MiB` and `swap_used < 85%` of available RAM.
pub fn can_safely_flush_swap(mem_available_bytes: u64, swap_used_bytes: u64) -> bool {
    if swap_used_bytes == 0 {
        return true;
    }
    let needed = swap_used_bytes.saturating_add(MIN_FREE_RAM_HEADROOM_BYTES);
    let safe_ratio_cap = (mem_available_bytes.saturating_mul(85)) / 100;
    mem_available_bytes > needed && swap_used_bytes < safe_ratio_cap
}

/// Ensures creating/resizing `/swapfile` always leaves at least 2 GiB free on `/`.
pub fn has_disk_headroom_for_swap(
    disk_total_bytes: u64,
    disk_used_bytes: u64,
    existing_swapfile_bytes: u64,
    target_swap_mb: u32,
) -> bool {
    let target_bytes = u64::from(target_swap_mb) * 1024 * 1024;
    let free_bytes = disk_total_bytes
        .saturating_sub(disk_used_bytes)
        .saturating_add(existing_swapfile_bytes);
    free_bytes >= target_bytes.saturating_add(MIN_FREE_DISK_RESERVE_BYTES)
}

pub fn read_current_swappiness() -> Option<u8> {
    fs::read_to_string("/proc/sys/vm/swappiness")
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
}

async fn run_host_sh(script: &str) -> Result<String, String> {
    let use_systemd_run = Path::new("/run/systemd/system").is_dir()
        && unsafe { libc::geteuid() } == 0
        && (Path::new("/usr/bin/systemd-run").is_file() || Path::new("/bin/systemd-run").is_file());

    let out = if use_systemd_run {
        Command::new("systemd-run")
            .args([
                "--pipe",
                "--wait",
                "--quiet",
                "--collect",
                "/bin/sh",
                "-c",
                script,
            ])
            .output()
            .await
    } else {
        Command::new("/bin/sh").args(["-c", script]).output().await
    }
    .map_err(|err| err.to_string())?;

    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        Err(if stderr.is_empty() { stdout } else { stderr })
    }
}

pub async fn optimize_system(
    policy: &PolicyEngine,
    req: &SystemOptimizeRequest,
) -> Result<SystemOptimizeReport, RpcError> {
    if policy.strict_deny_mode() {
        return Err(RpcError {
            code: RpcErrorCode::PolicyDenied,
            message: "system optimization denied in strict-deny fallback mode".to_owned(),
        });
    }
    validate_optimize_request(req)?;

    let _guard = OPTIMIZE_MUTEX.get_or_init(|| Mutex::new(())).lock().await;

    let before = tokio::task::spawn_blocking(collect_host_info)
        .await
        .map_err(|err| RpcError {
            code: RpcErrorCode::RuntimeError,
            message: format!("failed collecting host info: {err}"),
        })?;

    let mut actions = Vec::new();
    let mut warnings = Vec::new();

    // 1. Sync & drop clean page cache, dentries, and inodes (safe, non-destructive).
    if req.drop_caches {
        match run_host_sh("sync && printf '3\\n' > /proc/sys/vm/drop_caches").await {
            Ok(_) => actions.push("Synced disk buffers and reclaimed RAM page cache".to_owned()),
            Err(err) => warnings.push(format!("RAM cache drop skipped: {err}")),
        }
    }

    // 2. Optional swappiness tuning (live + persisted in /etc/sysctl.d/99-rustops-vm.conf).
    if let Some(sw) = req.swappiness {
        let script = format!(
            "sysctl -w vm.swappiness={sw} >/dev/null && mkdir -p /etc/sysctl.d && printf 'vm.swappiness={sw}\\n' > /etc/sysctl.d/99-rustops-vm.conf"
        );
        match run_host_sh(&script).await {
            Ok(_) => actions.push(format!("Set vm.swappiness={sw} (live & persistent)")),
            Err(err) => warnings.push(format!("Failed setting vm.swappiness={sw}: {err}")),
        }
    }

    // 3. Optional create / resize / disable managed `/swapfile`.
    if let Some(target_mb) = req.target_swap_mb {
        let mid = tokio::task::spawn_blocking(collect_host_info)
            .await
            .unwrap_or_else(|_| before.clone());
        let existing_swapfile_bytes = fs::metadata("/swapfile").map(|m| m.len()).unwrap_or(0);

        if target_mb == 0 {
            if !can_safely_flush_swap(mid.mem_available_bytes, mid.swap_used_bytes) {
                warnings.push(
                    "Skipped disabling swap: insufficient free RAM headroom to drain active swap safely"
                        .to_owned(),
                );
            } else {
                let script = "swapoff /swapfile 2>/dev/null || true; rm -f /swapfile; if [ -f /etc/fstab ]; then sed -i '\\|^/swapfile[[:space:]]|d' /etc/fstab; fi";
                match run_host_sh(script).await {
                    Ok(_) => actions.push("Disabled and removed managed /swapfile".to_owned()),
                    Err(err) => warnings.push(format!("Failed disabling /swapfile: {err}")),
                }
            }
        } else if !has_disk_headroom_for_swap(
            mid.disk_root_total_bytes,
            mid.disk_root_used_bytes,
            existing_swapfile_bytes,
            target_mb,
        ) {
            warnings.push(format!(
                "Skipped creating {target_mb} MiB swapfile: root disk needs at least 2 GiB free reserve"
            ));
        } else if existing_swapfile_bytes > 0
            && !can_safely_flush_swap(mid.mem_available_bytes, mid.swap_used_bytes)
        {
            warnings.push(
                "Skipped resizing existing /swapfile: insufficient free RAM headroom to turn off active swap safely"
                    .to_owned(),
            );
        } else {
            let script = format!(
                "set -e; \
                 if swapon --show=NAME --noheadings 2>/dev/null | grep -qx '/swapfile'; then swapoff /swapfile; fi; \
                 rm -f /swapfile; \
                 (fallocate -l {target_mb}M /swapfile 2>/dev/null || dd if=/dev/zero of=/swapfile bs=1M count={target_mb} status=none); \
                 chmod 600 /swapfile; \
                 mkswap /swapfile >/dev/null; \
                 swapon /swapfile; \
                 if [ -f /etc/fstab ] && ! grep -qE '^/swapfile[[:space:]]' /etc/fstab; then printf '/swapfile none swap sw 0 0\\n' >> /etc/fstab; fi"
            );
            match run_host_sh(&script).await {
                Ok(_) => actions.push(format!(
                    "Activated {target_mb} MiB /swapfile and persisted in /etc/fstab"
                )),
                Err(err) => warnings.push(format!("Failed configuring /swapfile: {err}")),
            }
        }
    } else if req.clear_swap {
        // 4. Safely flush swap back into RAM (only when headroom is guaranteed OOM-safe).
        let mid = tokio::task::spawn_blocking(collect_host_info)
            .await
            .unwrap_or_else(|_| before.clone());
        if mid.swap_used_bytes == 0 {
            actions.push("Swap already clean (0 B used)".to_owned());
        } else if !can_safely_flush_swap(mid.mem_available_bytes, mid.swap_used_bytes) {
            warnings.push(format!(
                "Skipped swap flush ({} MiB used) to protect running services from OOM",
                mid.swap_used_bytes / (1024 * 1024)
            ));
        } else {
            match run_host_sh("swapoff -a && swapon -a").await {
                Ok(_) => {
                    actions.push("Flushed active swap back into RAM (swapoff/swapon)".to_owned())
                }
                Err(err) => warnings.push(format!("Swap flush failed: {err}")),
            }
        }
    }

    // 5. Optional systemd journal vacuum to reclaim disk space safely.
    if req.vacuum_journal {
        match run_host_sh("if command -v journalctl >/dev/null 2>&1; then journalctl --vacuum-size=100M 2>&1 | tail -n 1; fi").await {
            Ok(out) if !out.is_empty() => actions.push(format!("Journal cleanup: {out}")),
            Ok(_) => actions.push("Journal cleanup completed (100 MiB cap)".to_owned()),
            Err(err) => warnings.push(format!("Journal vacuum skipped: {err}")),
        }
    }

    // 6. Optional Docker build cache & dangling image cleanup (never touches containers or volumes).
    if req.prune_docker_cache {
        match crate::deploy::run_docker_cmd_output(&["builder", "prune", "-af"], 120).await {
            Ok(out) => {
                let summary = crate::deploy::extract_reclaimed_line(&out)
                    .unwrap_or_else(|| "done".to_owned());
                actions.push(format!("Docker build cache pruned: {summary}"));
            }
            Err(err) => warnings.push(format!("Docker build cache prune skipped: {err}")),
        }
        match crate::deploy::run_docker_cmd_output(&["image", "prune", "-f"], 60).await {
            Ok(out) => {
                let summary = crate::deploy::extract_reclaimed_line(&out)
                    .unwrap_or_else(|| "done".to_owned());
                actions.push(format!("Docker dangling images pruned: {summary}"));
            }
            Err(err) => warnings.push(format!("Docker dangling image prune skipped: {err}")),
        }
    }

    // 7. Optional unused Docker image cleanup (explicit opt-in; preserves images used by any
    // container, all running services, all volumes, and all databases).
    if req.prune_unused_images {
        match crate::deploy::run_docker_cmd_output(&["image", "prune", "-af"], 120).await {
            Ok(out) => {
                let summary = crate::deploy::extract_reclaimed_line(&out)
                    .unwrap_or_else(|| "done".to_owned());
                actions.push(format!("Docker unused images pruned: {summary}"));
            }
            Err(err) => warnings.push(format!("Docker unused image prune skipped: {err}")),
        }
    }

    let after = tokio::task::spawn_blocking(collect_host_info)
        .await
        .unwrap_or_else(|_| before.clone());
    let swappiness = read_current_swappiness();

    Ok(SystemOptimizeReport {
        before,
        after,
        actions,
        warnings,
        swappiness,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_swap_bounds_and_swappiness() {
        let ok = SystemOptimizeRequest {
            drop_caches: true,
            clear_swap: true,
            vacuum_journal: false,
            target_swap_mb: Some(2048),
            swappiness: Some(10),
            prune_docker_cache: false,
            prune_unused_images: false,
        };
        assert!(validate_optimize_request(&ok).is_ok());

        let too_small = SystemOptimizeRequest {
            target_swap_mb: Some(64),
            ..ok.clone()
        };
        assert!(validate_optimize_request(&too_small).is_err());

        let too_large = SystemOptimizeRequest {
            target_swap_mb: Some(32_768),
            ..ok.clone()
        };
        assert!(validate_optimize_request(&too_large).is_err());

        let bad_swappiness = SystemOptimizeRequest {
            swappiness: Some(150),
            ..ok.clone()
        };
        assert!(validate_optimize_request(&bad_swappiness).is_err());

        let empty = SystemOptimizeRequest {
            drop_caches: false,
            clear_swap: false,
            vacuum_journal: false,
            target_swap_mb: None,
            swappiness: None,
            prune_docker_cache: false,
            prune_unused_images: false,
        };
        assert!(validate_optimize_request(&empty).is_err());

        let docker_only = SystemOptimizeRequest {
            prune_docker_cache: true,
            ..empty.clone()
        };
        assert!(validate_optimize_request(&docker_only).is_ok());

        let images_only = SystemOptimizeRequest {
            prune_unused_images: true,
            ..empty
        };
        assert!(validate_optimize_request(&images_only).is_ok());
    }

    #[test]
    fn oom_guard_blocks_unsafe_swap_flush_and_allows_safe_headroom() {
        let gib = 1024 * 1024 * 1024;
        // 2 GiB free RAM, 512 MiB swap used -> safe
        assert!(can_safely_flush_swap(2 * gib, gib / 2));
        // 512 MiB free RAM, 480 MiB swap used -> unsafe (would risk OOM!)
        assert!(!can_safely_flush_swap(512 * 1024 * 1024, 480 * 1024 * 1024));
        // 0 swap used -> trivially safe
        assert!(can_safely_flush_swap(100 * 1024 * 1024, 0));
    }

    #[test]
    fn disk_headroom_enforces_2gib_reserve() {
        let gib = 1024 * 1024 * 1024;
        // 20 GiB total, 15 GiB used (5 GiB free) -> 2 GiB swap fits with 3 GiB reserve
        assert!(has_disk_headroom_for_swap(20 * gib, 15 * gib, 0, 2048));
        // 20 GiB total, 17 GiB used (3 GiB free) -> 2 GiB swap leaves only 1 GiB (< 2 GiB reserve)
        assert!(!has_disk_headroom_for_swap(20 * gib, 17 * gib, 0, 2048));
        // Existing 2 GiB swapfile reclaimed counts toward headroom when resizing to 2 GiB
        assert!(has_disk_headroom_for_swap(
            20 * gib,
            17 * gib,
            2 * gib,
            2048
        ));
    }
}
