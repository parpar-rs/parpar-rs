//! Storage IO profiles.
//!
//! A profile supplies defaults for IO scheduling knobs. Explicit low-level
//! options continue to win over the profile; `Auto` inspects the block
//! devices backing the input data and resolves to `Hdd` (all leaves
//! rotational), `Ssd` (all confidently non-rotational) or `Balanced`
//! (virtual, mixed or uninspectable storage).

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
/// I/O tuning profile selection.
pub enum IoProfile {
    #[default]
    /// Resolve from storage characteristics (Linux sysfs) or fall back to balanced.
    Auto,
    /// Middle ground: moderate readahead and concurrency.
    Balanced,
    /// Rotational-media tuning: serialized feed reads, deep readahead.
    Hdd,
    /// Solid-state tuning: maximal concurrency, shallow queues.
    Ssd,
}

impl IoProfile {
    /// Accepted names in CLI order.
    pub const NAMES: &'static [&'static str] = &["auto", "balanced", "hdd", "ssd"];

    /// Parse a profile name; None when unrecognized.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "balanced" => Some(Self::Balanced),
            "hdd" => Some(Self::Hdd),
            "ssd" => Some(Self::Ssd),
            _ => None,
        }
    }

    /// Resolve `Auto` without consulting storage. Callers that know their
    /// input paths should prefer `resolve()` so `Auto` can detect.
    pub fn effective(self) -> Self {
        match self {
            Self::Auto => Self::Balanced,
            p => p,
        }
    }

    /// HDD and SSD runs both benefit from spending available memory on a
    /// coarser input layout instead of rereading source data.
    pub fn prefers_fewer_input_passes(self) -> bool {
        matches!(self.effective(), Self::Hdd | Self::Ssd)
    }

    /// The original adaptive tuning is deliberately retained only for the
    /// balanced policy; concrete profiles keep their own queue/staging values.
    pub fn uses_balanced_adaptive_tuning(self) -> bool {
        self.effective() == Self::Balanced
    }

    /// Open input positions allowed at once during verification and repair.
    /// Rotational storage wants a single sequential read stream while
    /// hashing and GF compute stay parallel; 0 keeps the fused
    /// reader-hasher workers where every worker owns a read position.
    pub fn verify_io_workers(self) -> usize {
        match self.effective() {
            Self::Hdd => 1,
            _ => 0,
        }
    }

    /// Resolve `Auto` by probing the block devices backing `paths`. Explicit
    /// profiles pass through unchanged; `Auto` maps to the detected storage
    /// class, or `Balanced` when the backing device cannot be classified.
    pub fn resolve<P: AsRef<std::path::Path>>(self, paths: &[P]) -> Self {
        match self {
            Self::Auto => detect(paths),
            p => p,
        }
    }

    /// Automatic layout budget for this profile. The balanced policy keeps
    /// the existing 1/8-of-RAM ceiling; concrete storage profiles may use up
    /// to half of RAM when that avoids another physical input pass.
    pub fn adaptive_memory_budget(
        self,
        solver_limit: f64,
        total_mem: u64,
        free_mem: u64,
        constrained_mem: u64,
    ) -> f64 {
        let mut total = total_mem;
        let mut available = free_mem;
        if constrained_mem != 0 && constrained_mem != u64::MAX {
            total = total.min(constrained_mem);
            available = available.min(constrained_mem);
        }
        let total_divisor = if self.prefers_fewer_input_passes() {
            2.0
        } else {
            8.0
        };
        let mut budget = solver_limit;
        if total > 0 {
            budget = budget.min(total as f64 / total_divisor);
        }
        if available > 0 {
            budget = budget.min(available as f64 / 2.0);
        }
        budget
    }

    fn creation_defaults(self) -> CreationIoTuning {
        match self.effective() {
            Self::Balanced => CreationIoTuning {
                chunk_read_threads: 2.0,
                read_buffers: 8.0,
                read_hash_queue: 5.0,
                rec_data_size: None,
                sequential_input: false,
            },
            Self::Hdd => CreationIoTuning {
                chunk_read_threads: 1.0,
                read_buffers: 4.0,
                read_hash_queue: 3.0,
                rec_data_size: Some(12.0),
                sequential_input: true,
            },
            Self::Ssd => CreationIoTuning {
                chunk_read_threads: 4.0,
                read_buffers: 16.0,
                read_hash_queue: 5.0,
                rec_data_size: Some(16.0),
                sequential_input: false,
            },
            Self::Auto => unreachable!(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
/// Creation-side tuning values a profile supplies.
pub struct CreationIoTuning {
    /// Chunked-reader thread count.
    pub chunk_read_threads: f64,
    /// Read buffer count.
    pub read_buffers: f64,
    /// Read-ahead hash queue depth.
    pub read_hash_queue: f64,
    /// Recovery-buffer pool size override; None = derived default.
    pub rec_data_size: Option<f64>,
    /// Serialize first-pass reads across files so rotational storage follows
    /// one file position instead of interleaving several open files.
    pub sequential_input: bool,
}

/// Resolve profile defaults and explicit option overrides. If the profile's
/// buffer count is too small for an explicit queue depth, the explicit queue
/// wins by increasing the implicit buffer count. An explicit buffer count
/// instead caps profile-derived queue depths.
pub fn resolve_creation_tuning(
    profile: Option<IoProfile>,
    chunk_read_threads: Option<i32>,
    read_buffers: Option<i32>,
    read_hash_queue: Option<i32>,
    rec_data_size: Option<i32>,
) -> CreationIoTuning {
    let defaults = profile.unwrap_or_default().creation_defaults();
    let chunk_threads = chunk_read_threads
        .map(|v| v as f64)
        .unwrap_or(defaults.chunk_read_threads);
    let hash_queue = read_hash_queue
        .map(|v| v as f64)
        .unwrap_or(defaults.read_hash_queue);
    let buffers = match read_buffers {
        Some(v) => v as f64,
        None => defaults.read_buffers.max(chunk_threads).max(hash_queue),
    };
    CreationIoTuning {
        chunk_read_threads: if chunk_read_threads.is_some() {
            chunk_threads
        } else {
            chunk_threads.min(buffers)
        },
        read_buffers: buffers,
        read_hash_queue: if read_hash_queue.is_some() {
            hash_queue
        } else {
            hash_queue.min(buffers)
        },
        rec_data_size: rec_data_size.map(|v| v as f64).or(defaults.rec_data_size),
        sequential_input: defaults.sequential_input,
    }
}

/// What a leaf block device reports about its medium.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskClass {
    Rotational,
    NonRotational,
    /// Virtual, stacked-empty, network or uninspectable devices land here:
    /// hypervisors are known to lie about `queue/rotational` (a virtio or
    /// QEMU disk can report 0 while backed by a spindle), so virtual media
    /// never resolves to a concrete profile.
    Unknown,
}

/// Detect the storage class for `Auto` from the devices backing `paths`.
/// All leaves rotational => `Hdd`; all confidently non-rotational => `Ssd`;
/// anything virtual/mixed/unknown => `Balanced`.
pub fn detect<P: AsRef<std::path::Path>>(paths: &[P]) -> IoProfile {
    detect_impl(paths)
}

#[cfg(target_os = "linux")]
fn detect_impl<P: AsRef<std::path::Path>>(paths: &[P]) -> IoProfile {
    use std::os::unix::fs::MetadataExt;
    let devs: Vec<(u64, u64)> = paths
        .iter()
        .filter_map(|p| {
            std::fs::metadata(p.as_ref())
                .ok()
                .map(|m| gnu_dev_split(m.dev()))
        })
        .collect();
    detect_devs(std::path::Path::new("/sys"), &devs)
}

#[cfg(not(target_os = "linux"))]
fn detect_impl<P: AsRef<std::path::Path>>(_paths: &[P]) -> IoProfile {
    IoProfile::Balanced
}

/// glibc dev_t encoding: major in bits 8-19 and 32+, minor in bits 0-7 and
/// 12-31. Matches the `major()`/`minor()` macros without a libc dependency.
#[cfg(target_os = "linux")]
fn gnu_dev_split(dev: u64) -> (u64, u64) {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    (major, minor)
}

/// Classify each `(major, minor)` filesystem device under `sys_root` and
/// merge the leaf verdicts. Kept separate from path resolution so tests can
/// feed a synthetic sysfs tree and device numbers.
#[cfg(target_os = "linux")]
fn detect_devs(sys_root: &std::path::Path, devs: &[(u64, u64)]) -> IoProfile {
    use std::collections::HashSet;
    let mut classes = Vec::new();
    let mut visited = HashSet::new();
    for &(maj, min) in devs {
        classify_dev(sys_root, maj, min, &mut classes, &mut visited);
    }
    if classes.is_empty() {
        return IoProfile::Balanced;
    }
    if classes.iter().all(|c| *c == DiskClass::Rotational) {
        IoProfile::Hdd
    } else if classes.iter().all(|c| *c == DiskClass::NonRotational) {
        IoProfile::Ssd
    } else {
        IoProfile::Balanced
    }
}

/// Resolve `/sys/dev/block/maj:min` to its whole-disk node and classify it.
#[cfg(target_os = "linux")]
fn classify_dev(
    sys_root: &std::path::Path,
    maj: u64,
    min: u64,
    out: &mut Vec<DiskClass>,
    visited: &mut std::collections::HashSet<std::path::PathBuf>,
) {
    let link = sys_root.join("dev/block").join(format!("{maj}:{min}"));
    let devpath = match std::fs::canonicalize(&link) {
        Ok(p) => p,
        Err(_) => {
            out.push(DiskClass::Unknown);
            return;
        }
    };
    match disk_node(&devpath, sys_root) {
        Some(node) => classify_node(sys_root, &node, 0, out, visited),
        None => out.push(DiskClass::Unknown),
    }
}

/// Classify a resolved disk node: recurse through `slaves/` for stacked
/// devices (md, dm, bcache) or take the leaf verdict. `visited` guards the
/// cycle md allows between members.
#[cfg(target_os = "linux")]
fn classify_node(
    sys_root: &std::path::Path,
    node: &std::path::Path,
    depth: u8,
    out: &mut Vec<DiskClass>,
    visited: &mut std::collections::HashSet<std::path::PathBuf>,
) {
    if depth > 8 || !visited.insert(node.to_path_buf()) {
        return;
    }
    let members: Vec<std::path::PathBuf> = std::fs::read_dir(node.join("slaves"))
        .map(|rd| {
            rd.filter_map(|e| std::fs::canonicalize(e.unwrap().path()).ok())
                .collect()
        })
        .unwrap_or_default();
    if members.is_empty() {
        out.push(classify_leaf(node));
        return;
    }
    for m in members {
        match disk_node(&m, sys_root) {
            Some(member) => classify_node(sys_root, &member, depth + 1, out, visited),
            None => out.push(DiskClass::Unknown),
        }
    }
}

/// Walk a device path upward to the ancestor that owns a `queue/` directory
/// (the whole-disk node; partitions don't have one). Stops at `sys_root`.
#[cfg(target_os = "linux")]
fn disk_node(devpath: &std::path::Path, sys_root: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut cur = Some(devpath);
    while let Some(p) = cur {
        if p.join("queue").is_dir() {
            return Some(p.to_path_buf());
        }
        if p == sys_root || p == std::path::Path::new("/") {
            return None;
        }
        cur = p.parent();
    }
    None
}

/// Leaf verdict for a whole-disk sysfs node. Virtual devices are always
/// `Unknown`: hypervisors misreport `queue/rotational`.
#[cfg(target_os = "linux")]
fn classify_leaf(node: &std::path::Path) -> DiskClass {
    let name = node
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path = node.to_string_lossy();
    if path.contains("/virtio")
        || path.contains("/vmbus")
        || name.starts_with("vd")
        || name.starts_with("xvd")
        || name.starts_with("nbd")
        || name.starts_with("rbd")
        || name.starts_with("zram")
        || name.starts_with("loop")
        || name.starts_with("sr")
    {
        return DiskClass::Unknown;
    }
    for attr in ["device/vendor", "device/model"] {
        if let Ok(s) = std::fs::read_to_string(node.join(attr)) {
            let s = s.to_ascii_uppercase();
            if s.contains("QEMU")
                || s.contains("VBOX")
                || s.contains("VMWARE")
                || s.contains("VIRTUAL")
                || s.contains("MSFT")
            {
                return DiskClass::Unknown;
            }
        }
    }
    match std::fs::read_to_string(node.join("queue/rotational"))
        .map(|s| s.trim().to_string())
        .as_deref()
    {
        Ok("1") => DiskClass::Rotational,
        Ok("0") => DiskClass::NonRotational,
        _ => DiskClass::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_profiles() {
        assert_eq!(IoProfile::parse("auto"), Some(IoProfile::Auto));
        assert_eq!(IoProfile::parse("balanced"), Some(IoProfile::Balanced));
        assert_eq!(IoProfile::parse("hdd"), Some(IoProfile::Hdd));
        assert_eq!(IoProfile::parse("ssd"), Some(IoProfile::Ssd));
        assert_eq!(IoProfile::parse("nvme"), None);
        assert_eq!(IoProfile::Auto.effective(), IoProfile::Balanced);
    }

    #[test]
    fn adaptive_memory_budgets() {
        let gib = 1024_u64 * 1024 * 1024;
        let solver = 8.0 * gib as f64;
        assert_eq!(
            IoProfile::Balanced.adaptive_memory_budget(solver, 16 * gib, 12 * gib, 0),
            2.0 * gib as f64
        );
        assert_eq!(
            IoProfile::Hdd.adaptive_memory_budget(solver, 16 * gib, 12 * gib, 0),
            6.0 * gib as f64
        );
        assert_eq!(
            IoProfile::Ssd.adaptive_memory_budget(solver, 16 * gib, 12 * gib, 4 * gib),
            2.0 * gib as f64
        );
        assert_eq!(
            IoProfile::Auto.adaptive_memory_budget(solver, 16 * gib, 12 * gib, 0),
            IoProfile::Balanced.adaptive_memory_budget(solver, 16 * gib, 12 * gib, 0)
        );
    }

    #[test]
    fn creation_profile_defaults() {
        let balanced = resolve_creation_tuning(Some(IoProfile::Balanced), None, None, None, None);
        assert!(!balanced.sequential_input);

        let hdd = resolve_creation_tuning(Some(IoProfile::Hdd), None, None, None, None);
        assert_eq!(hdd.chunk_read_threads, 1.0);
        assert_eq!(hdd.read_buffers, 4.0);
        assert_eq!(hdd.read_hash_queue, 3.0);
        assert_eq!(hdd.rec_data_size, Some(12.0));
        assert!(hdd.sequential_input);

        let ssd = resolve_creation_tuning(Some(IoProfile::Ssd), None, None, None, None);
        assert_eq!(ssd.chunk_read_threads, 4.0);
        assert_eq!(ssd.read_buffers, 16.0);
        assert_eq!(ssd.read_hash_queue, 5.0);
        assert_eq!(ssd.rec_data_size, Some(16.0));
        assert!(!ssd.sequential_input);
    }

    #[test]
    fn explicit_creation_tuning_wins() {
        let tuned =
            resolve_creation_tuning(Some(IoProfile::Hdd), Some(8), None, Some(10), Some(24));
        assert_eq!(tuned.chunk_read_threads, 8.0);
        assert_eq!(tuned.read_buffers, 10.0);
        assert_eq!(tuned.read_hash_queue, 10.0);
        assert_eq!(tuned.rec_data_size, Some(24.0));

        let tuned = resolve_creation_tuning(Some(IoProfile::Ssd), None, Some(2), None, None);
        assert_eq!(tuned.chunk_read_threads, 2.0);
        assert_eq!(tuned.read_buffers, 2.0);
        assert_eq!(tuned.read_hash_queue, 2.0);
    }

    #[cfg(target_os = "linux")]
    mod detect {
        use super::super::*;
        use std::os::unix::fs::symlink;
        use std::path::{Path, PathBuf};

        /// Minimal sysfs layout: devices tree plus /dev/block links whose
        /// relative targets resolve inside the fixture.
        struct FakeSys {
            root: PathBuf,
        }

        impl FakeSys {
            fn new(tag: &str) -> Self {
                let root = std::env::temp_dir().join(format!(
                    "ioprofile_sys_{}_{}",
                    tag,
                    std::process::id()
                ));
                let _ = std::fs::remove_dir_all(&root);
                std::fs::create_dir_all(root.join("dev/block")).unwrap();
                FakeSys { root }
            }

            /// A whole-disk node under devices/, returning its devices-path.
            fn disk(&self, at: &str, rotational: Option<u8>) -> PathBuf {
                let p = self.root.join("devices").join(at);
                std::fs::create_dir_all(p.join("queue")).unwrap();
                if let Some(r) = rotational {
                    std::fs::write(p.join("queue/rotational"), format!("{r}\n")).unwrap();
                }
                p
            }

            /// Partition node: lives under the disk path, has no queue dir.
            fn partition(&self, disk: &Path, name: &str) -> PathBuf {
                let p = disk.join(name);
                std::fs::create_dir_all(&p).unwrap();
                p
            }

            /// `dev/block/<maj>:<min>` symlink pointing at a devices path.
            fn dev(&self, maj: u64, min: u64, target: &Path) {
                let rel = pathdiff(target, &self.root.join("dev/block"));
                symlink(rel, self.root.join(format!("dev/block/{maj}:{min}"))).unwrap();
            }

            fn slave(&self, disk: &Path, name: &str, target: &Path) {
                let slaves = disk.join("slaves");
                std::fs::create_dir_all(&slaves).unwrap();
                symlink(pathdiff(target, &slaves), slaves.join(name)).unwrap();
            }

            fn detect(&self, devs: &[(u64, u64)]) -> IoProfile {
                detect_devs(&self.root, devs)
            }
        }

        impl Drop for FakeSys {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        /// Relative symlink target from `link_dir` to `target` (fixture paths
        /// share the tempdir root, so `..` segments are sufficient).
        fn pathdiff(target: &Path, link_dir: &Path) -> PathBuf {
            let t: Vec<_> = target.components().collect();
            let l: Vec<_> = link_dir.components().collect();
            let common = t.iter().zip(l.iter()).take_while(|(a, b)| a == b).count();
            let mut out = PathBuf::new();
            for _ in common..l.len() {
                out.push("..");
            }
            for c in &t[common..] {
                out.push(c);
            }
            out
        }

        #[test]
        fn rotational_disk_is_hdd() {
            let sys = FakeSys::new("hdd");
            let sda = sys.disk("pci/ata1/block/sda", Some(1));
            let sda1 = sys.partition(&sda, "sda1");
            sys.dev(8, 1, &sda1);
            assert_eq!(sys.detect(&[(8, 1)]), IoProfile::Hdd);
        }

        #[test]
        fn nonrotational_disk_is_ssd() {
            let sys = FakeSys::new("ssd");
            let nvme = sys.disk("pci/nvme0/nvme0n1", Some(0));
            let p1 = sys.partition(&nvme, "nvme0n1p1");
            sys.dev(259, 1, &p1);
            assert_eq!(sys.detect(&[(259, 1)]), IoProfile::Ssd);
        }

        #[test]
        fn raid_over_nonrotational_members_is_ssd() {
            let sys = FakeSys::new("mdssd");
            let n1 = sys.disk("pci/nvme0/nvme0n1", Some(0));
            let n2 = sys.disk("pci/nvme1/nvme1n1", Some(0));
            let p1 = sys.partition(&n1, "nvme0n1p2");
            let p2 = sys.partition(&n2, "nvme1n1p2");
            let md = sys.disk("virtual/block/md1", Some(0));
            sys.slave(&md, "nvme0n1p2", &p1);
            sys.slave(&md, "nvme1n1p2", &p2);
            sys.dev(9, 1, &md);
            assert_eq!(sys.detect(&[(9, 1)]), IoProfile::Ssd);
        }

        #[test]
        fn raid_mixed_members_is_balanced() {
            let sys = FakeSys::new("mdmix");
            let ssd = sys.disk("pci/nvme0/nvme0n1", Some(0));
            let hdd = sys.disk("pci/ata1/block/sda", Some(1));
            let p1 = sys.partition(&ssd, "nvme0n1p2");
            let p2 = sys.partition(&hdd, "sda2");
            let md = sys.disk("virtual/block/md1", None);
            sys.slave(&md, "nvme0n1p2", &p1);
            sys.slave(&md, "sda2", &p2);
            sys.dev(9, 1, &md);
            assert_eq!(sys.detect(&[(9, 1)]), IoProfile::Balanced);
        }

        #[test]
        fn virtual_devices_are_never_concrete() {
            let sys = FakeSys::new("virt");
            // virtio reports rotational=0 even when host-backed by a spindle
            let vda = sys.disk("pci/virtio0/block/vda", Some(0));
            sys.dev(254, 0, &vda);
            assert_eq!(sys.detect(&[(254, 0)]), IoProfile::Balanced);
        }

        #[test]
        fn qemu_disk_vendor_is_virtual() {
            let sys = FakeSys::new("qemu");
            let sda = sys.disk("pci/host0/target0/block/sda", Some(0));
            std::fs::create_dir_all(sda.join("device")).unwrap();
            std::fs::write(sda.join("device/model"), "QEMU HARDDISK   \n").unwrap();
            sys.dev(8, 0, &sda);
            assert_eq!(sys.detect(&[(8, 0)]), IoProfile::Balanced);
        }

        #[test]
        fn unknown_and_empty_devs_are_balanced() {
            let sys = FakeSys::new("unk");
            assert_eq!(sys.detect(&[]), IoProfile::Balanced);
            assert_eq!(sys.detect(&[(250, 7)]), IoProfile::Balanced);
        }

        #[test]
        fn multiple_hdd_devs_stay_hdd() {
            let sys = FakeSys::new("twohdd");
            let a = sys.disk("pci/ata1/block/sda", Some(1));
            let b = sys.disk("pci/ata2/block/sdb", Some(1));
            sys.dev(8, 0, &a);
            sys.dev(8, 16, &b);
            assert_eq!(sys.detect(&[(8, 0), (8, 16)]), IoProfile::Hdd);
        }
    }
}
