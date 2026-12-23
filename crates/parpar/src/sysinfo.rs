//! System information used by the solver and CLI - ports of the `os`,
//! `process` and `path` facts par2gen/parpar.js read:
//! `os.totalmem`, `os.freemem`, `process.constrainedMemory`,
//! `os.cpus().length`, `os.cpus()[0].model`, `process.arch`,
//! `buffer.kMaxLength` and the path separator helpers.

use crate::compat;

/// `os.totalmem()` - libuv uses sysconf(_SC_PHYS_PAGES*_SC_PAGESIZE).
#[cfg(unix)]
pub fn total_mem() -> u64 {
    let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
    let psz = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if pages <= 0 || psz <= 0 {
        return 0;
    }
    pages as u64 * psz as u64
}

#[cfg(not(unix))]
pub fn total_mem() -> u64 {
    0
}

/// `os.freemem()` - libuv >=1.45 reads MemAvailable from /proc/meminfo on
/// Linux, falling back to sysinfo.freeram*mem_unit.
#[cfg(target_os = "linux")]
pub fn free_mem() -> u64 {
    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemAvailable:") {
                let kb: u64 = rest
                    .trim()
                    .trim_end_matches(" kB")
                    .trim()
                    .parse()
                    .unwrap_or(0);
                if kb > 0 {
                    return kb * 1024;
                }
            }
        }
    }
    let mut info: libc::sysinfo = unsafe { std::mem::zeroed() };
    if unsafe { libc::sysinfo(&mut info) } == 0 {
        return info.freeram as u64 * info.mem_unit as u64;
    }
    0
}

#[cfg(not(target_os = "linux"))]
pub fn free_mem() -> u64 {
    total_mem() / 4
}

fn parse_cgroup_memory_limit(text: &str) -> Option<u64> {
    let v = text.trim().parse::<u64>().ok()?;
    // cgroup v1 uses a huge PAGE_COUNTER_MAX-style value for "unlimited".
    // Real constraints are far below 1 EiB.
    if v > 0 && v < (1u64 << 60) {
        Some(v)
    } else {
        None
    }
}

fn cgroup_nested_limit(root: &str, file: &str, cgroup_path: &str) -> Option<u64> {
    let root = std::path::PathBuf::from(root);
    let mut cur = root.join(cgroup_path.trim_start_matches('/'));
    let mut best = None;
    loop {
        if let Ok(buf) = std::fs::read_to_string(cur.join(file)) {
            if let Some(v) = parse_cgroup_memory_limit(&buf) {
                best = Some(best.map_or(v, |old: u64| old.min(v)));
            }
        }
        if cur == root || !cur.pop() {
            break;
        }
    }
    best
}

#[cfg(unix)]
fn rlimit_max_memory() -> u64 {
    let mut best = 0u64;
    for resource in [libc::RLIMIT_AS, libc::RLIMIT_DATA] {
        let mut rl: libc::rlimit = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrlimit(resource, &mut rl) } == 0 && rl.rlim_cur != libc::RLIM_INFINITY
        {
            let v = rl.rlim_cur as u64;
            if best == 0 || v < best {
                best = v;
            }
        }
    }
    best
}

#[cfg(not(unix))]
fn rlimit_max_memory() -> u64 {
    0
}

/// `process.constrainedMemory()` - libuv's uv_get_constrained_memory:
/// cgroup v2 `memory.max`/`memory.high`, then v1
/// `memory/memory.limit_in_bytes`, combined with RLIMIT_AS/RLIMIT_DATA.
/// Returns `(uint64_t)-1` when no constraint is readable. Node passes the
/// sentinel through as a number (verified on Node 24), so we return it
/// verbatim - the solver treats any truthy value as constrained.
///
/// The cgroup constraint applies to the process' own cgroup and its ancestors,
/// not the cgroup root. systemd scopes, containers and systemd-run memory
/// limits otherwise look unconstrained on cgroup-v2 hosts.
pub fn constrained_memory() -> u64 {
    let mut cgroup_limit = 0;
    if let Ok(cgroups) = std::fs::read_to_string("/proc/self/cgroup") {
        for line in cgroups.lines() {
            if let Some(path) = line.strip_prefix("0::") {
                let max = cgroup_nested_limit("/sys/fs/cgroup", "memory.max", path);
                let high = cgroup_nested_limit("/sys/fs/cgroup", "memory.high", path);
                cgroup_limit = match (max, high) {
                    (Some(a), Some(b)) => a.min(b),
                    (Some(a), None) => a,
                    (None, Some(b)) => b,
                    (None, None) => 0,
                };
                break;
            }
        }
        if cgroup_limit == 0 {
            for line in cgroups.lines() {
                let mut parts = line.splitn(3, ':');
                let Some(_hierarchy) = parts.next() else {
                    continue;
                };
                let Some(controllers) = parts.next() else {
                    continue;
                };
                let Some(path) = parts.next() else {
                    continue;
                };
                if controllers.split(',').any(|c| c == "memory") {
                    if let Some(v) =
                        cgroup_nested_limit("/sys/fs/cgroup/memory", "memory.limit_in_bytes", path)
                    {
                        cgroup_limit = v;
                        break;
                    }
                }
            }
        }
    }
    let rlimit_limit = rlimit_max_memory();
    match (cgroup_limit, rlimit_limit) {
        (0, 0) => u64::MAX,
        (c, 0) => c,
        (0, r) => r,
        (c, r) => c.min(r),
    }
}

/// `os.cpus().length`.
pub fn num_cpus() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

/// `os.cpus()[0].model` - first `model name` in /proc/cpuinfo, trimmed.
/// Returns "unknown" when no model string is found (JS callers map
/// 'unknown' to 'CPU' for display).
#[cfg(target_os = "linux")]
pub fn cpu_model() -> String {
    if let Ok(cpuinfo) = std::fs::read_to_string("/proc/cpuinfo") {
        for line in cpuinfo.lines() {
            if let Some(rest) = line.strip_prefix("model name") {
                if let Some((_, v)) = rest.split_once(':') {
                    return v.trim().to_string();
                }
            }
        }
        // ARM-style fields
        for key in ["Hardware", "Processor"] {
            for line in cpuinfo.lines() {
                if let Some(rest) = line.strip_prefix(key) {
                    if let Some((_, v)) = rest.split_once(':') {
                        return v.trim().to_string();
                    }
                }
            }
        }
    }
    "unknown".to_string()
}

#[cfg(not(target_os = "linux"))]
pub fn cpu_model() -> String {
    "unknown".to_string()
}

/// par2gen's `is64bPlatform` - `['arm64','ppc64','x64']` on process.arch.
/// Note riscv64 deliberately takes the non-64-bit branch.
pub fn is_64b_platform() -> bool {
    matches!(compat::node_arch(), "arm64" | "ppc64" | "x64")
}

/// `buffer.kMaxLength` (MAX_BUFFER_SIZE subtracts 1024+68 at the use
/// site). 64-bit Node reports 2^53-1; 32-bit Node reports 2^30-1.
pub const K_MAX_LENGTH: u64 = if cfg!(target_pointer_width = "64") {
    9007199254740991
} else {
    1073741823
};

/// `MAX_BUFFER_SIZE` from par2gen.js - kMaxLength with headroom for
/// alignment padding + the recovery header.
pub fn max_buffer_size() -> u64 {
    K_MAX_LENGTH - 1024 - 68
}

/// `pathToPar2` - converts native separators to '/' for display names.
/// Identity on unix.
pub fn path_to_par2(p: &str) -> String {
    if cfg!(windows) {
        p.replace('\\', "/")
    } else {
        p.to_string()
    }
}

/// `pathNormalize` - lowercase + backslash on Windows; identity on unix.
pub fn path_normalize(p: &str) -> String {
    if cfg!(windows) {
        p.replace('/', "\\").to_lowercase()
    } else {
        p.to_string()
    }
}

/// `path.sep` value used by the JS platform check.
pub fn path_sep() -> char {
    if cfg!(windows) {
        '\\'
    } else {
        '/'
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cgroup_nested_limit_uses_minimum_ancestor_limit() {
        let root = std::env::temp_dir().join(format!("parpar-cgroup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("parent/child")).unwrap();
        std::fs::write(root.join("memory.max"), "max\n").unwrap();
        std::fs::write(root.join("parent/memory.max"), "4294967296\n").unwrap();
        std::fs::write(root.join("parent/child/memory.max"), "max\n").unwrap();
        assert_eq!(
            cgroup_nested_limit(root.to_str().unwrap(), "memory.max", "/parent/child"),
            Some(4294967296)
        );
        std::fs::write(root.join("parent/child/memory.max"), "2147483648\n").unwrap();
        assert_eq!(
            cgroup_nested_limit(root.to_str().unwrap(), "memory.max", "/parent/child"),
            Some(2147483648)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cgroup_unlimited_sentinels_are_not_limits() {
        assert_eq!(parse_cgroup_memory_limit("max"), None);
        assert_eq!(parse_cgroup_memory_limit("9223372036854771712"), None);
        assert_eq!(parse_cgroup_memory_limit("18446744073709551615"), None);
    }
}
