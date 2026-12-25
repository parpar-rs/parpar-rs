//! Storage IO profiles.
//!
//! A profile supplies defaults for IO scheduling knobs. Explicit low-level
//! options continue to win over the profile; `Auto` is intentionally the
//! current balanced behavior until storage detection is added.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IoProfile {
    #[default]
    Auto,
    Balanced,
    Hdd,
    Ssd,
}

impl IoProfile {
    pub const NAMES: &'static [&'static str] = &["auto", "balanced", "hdd", "ssd"];

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "balanced" => Some(Self::Balanced),
            "hdd" => Some(Self::Hdd),
            "ssd" => Some(Self::Ssd),
            _ => None,
        }
    }

    /// Profiles whose automatic behavior is not implemented yet resolve to
    /// their closest concrete policy.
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
pub struct CreationIoTuning {
    pub chunk_read_threads: f64,
    pub read_buffers: f64,
    pub read_hash_queue: f64,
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
}
