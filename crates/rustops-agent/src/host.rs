use std::ffi::CStr;
use std::fs;
use std::mem::MaybeUninit;

use rustops_protocol::HostInfoSnapshot;

pub fn collect_host_info() -> HostInfoSnapshot {
    let hostname = read_hostname();
    let os_pretty = read_os_pretty();
    let (kernel, arch) = read_uname();
    let cpu_count = std::thread::available_parallelism()
        .map(|n| u32::try_from(n.get()).unwrap_or(u32::MAX))
        .unwrap_or(1);
    let mem = read_meminfo();
    let (disk_root_total_bytes, disk_root_used_bytes) = read_root_disk_bytes();

    HostInfoSnapshot {
        hostname,
        os_pretty,
        kernel,
        arch,
        cpu_count,
        mem_total_bytes: mem.mem_total_bytes,
        mem_available_bytes: mem.mem_available_bytes,
        swap_total_bytes: mem.swap_total_bytes,
        swap_used_bytes: mem.swap_used_bytes,
        disk_root_total_bytes,
        disk_root_used_bytes,
    }
}

fn read_hostname() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast::<libc::c_char>(), buf.len()) };
    if rc == 0 {
        buf[buf.len() - 1] = 0;
        if let Ok(cstr) = CStr::from_bytes_until_nul(&buf) {
            let s = cstr.to_string_lossy().trim().to_owned();
            if !s.is_empty() {
                return s;
            }
        }
    }

    if let Ok(contents) = fs::read_to_string("/proc/sys/kernel/hostname") {
        let trimmed = contents.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }

    "unknown".to_owned()
}

fn read_os_pretty() -> String {
    if let Ok(contents) = fs::read_to_string("/etc/os-release") {
        for line in contents.lines() {
            let line = line.trim();
            if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
                let unquoted = val
                    .trim()
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .or_else(|| {
                        val.trim()
                            .strip_prefix('\'')
                            .and_then(|s| s.strip_suffix('\''))
                    })
                    .unwrap_or_else(|| val.trim());
                if !unquoted.is_empty() {
                    return unquoted.to_owned();
                }
            }
        }
    }
    "Linux".to_owned()
}

fn read_uname() -> (String, String) {
    let mut uts = MaybeUninit::<libc::utsname>::uninit();
    let rc = unsafe { libc::uname(uts.as_mut_ptr()) };
    if rc == 0 {
        let uts = unsafe { uts.assume_init() };
        let release = unsafe { CStr::from_ptr(uts.release.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let machine = unsafe { CStr::from_ptr(uts.machine.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        return (
            if release.is_empty() {
                read_osrelease_fallback()
            } else {
                release
            },
            if machine.is_empty() {
                std::env::consts::ARCH.to_owned()
            } else {
                machine
            },
        );
    }

    (read_osrelease_fallback(), std::env::consts::ARCH.to_owned())
}

fn read_osrelease_fallback() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_owned())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

struct MemStats {
    mem_total_bytes: u64,
    mem_available_bytes: u64,
    swap_total_bytes: u64,
    swap_used_bytes: u64,
}

fn read_meminfo() -> MemStats {
    let Ok(contents) = fs::read_to_string("/proc/meminfo") else {
        return MemStats {
            mem_total_bytes: 0,
            mem_available_bytes: 0,
            swap_total_bytes: 0,
            swap_used_bytes: 0,
        };
    };

    let mut mem_total_kb = 0u64;
    let mut mem_available_kb: Option<u64> = None;
    let mut mem_free_kb = 0u64;
    let mut swap_total_kb = 0u64;
    let mut swap_free_kb = 0u64;

    for line in contents.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let value_kb = rest
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        match key {
            "MemTotal" => mem_total_kb = value_kb,
            "MemAvailable" => mem_available_kb = Some(value_kb),
            "MemFree" => mem_free_kb = value_kb,
            "SwapTotal" => swap_total_kb = value_kb,
            "SwapFree" => swap_free_kb = value_kb,
            _ => {}
        }
    }

    let mem_avail = mem_available_kb.unwrap_or(mem_free_kb);
    let swap_total_bytes = swap_total_kb.saturating_mul(1024);
    let swap_free_bytes = swap_free_kb.saturating_mul(1024);
    MemStats {
        mem_total_bytes: mem_total_kb.saturating_mul(1024),
        mem_available_bytes: mem_avail.saturating_mul(1024),
        swap_total_bytes,
        swap_used_bytes: swap_total_bytes.saturating_sub(swap_free_bytes),
    }
}

#[allow(clippy::useless_conversion)]
fn read_root_disk_bytes() -> (u64, u64) {
    let mut vfs = MaybeUninit::<libc::statvfs>::uninit();
    let rc = unsafe { libc::statvfs(c"/".as_ptr(), vfs.as_mut_ptr()) };
    if rc != 0 {
        return (0, 0);
    }
    let vfs = unsafe { vfs.assume_init() };
    let frsize = if vfs.f_frsize > 0 {
        u64::from(vfs.f_frsize)
    } else {
        u64::from(vfs.f_bsize)
    };
    let blocks = u64::from(vfs.f_blocks);
    let bfree = u64::from(vfs.f_bfree);
    let total = blocks.saturating_mul(frsize);
    let used = blocks.saturating_sub(bfree).saturating_mul(frsize);
    (total, used)
}
