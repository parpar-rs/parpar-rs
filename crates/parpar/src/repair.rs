//! Repair orchestration: reconstruct missing slices via the inverted
//! recovery matrix and the gf16 engine in coefficient mode, rewrite target
//! files, and verify the result.
//!
//! IO strategy (correctness-first): phase 1 reads every needed input block
//! exactly once and feeds the engine; phase 2 writes reconstructed outputs
//! and copies displaced blocks into place. Since all reads finish before
//! any write lands, overwriting a damaged target file can never corrupt
//! pending reads of that same file.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use parpar_backend::{AddResult, CpuSpec, EventQueues, GfProc, ProcEvent, SliceBuf};
use parpar_gf16::inv::RecMatrix;
use parpar_gf16::proc::NativeGfProc;

use crate::packets::Par2Set;
use crate::readers::BufferPool;
use crate::verify::{FileStatus, SliceState, VerificationResult};

#[derive(Debug)]
/// Failure modes of repair.
pub enum RepairError {
    /// Underlying I/O error.
    Io(std::io::Error),
    /// Not enough recovery data for the missing slices.
    InsufficientRecovery {
        /// Slices that must be reconstructed.
        needed: u64,
        /// Recovery slices actually available.
        available: u64,
    },
    /// Recovery matrix failed to invert even after trying spare exponents.
    InversionFailed,
    /// Compute backend failure message.
    Backend(String),
    /// Repaired file content did not match the expected hash.
    VerifyFailed(String),
}

impl std::fmt::Display for RepairError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RepairError::Io(e) => write!(f, "io error: {}", e),
            RepairError::InsufficientRecovery { needed, available } => write!(
                f,
                "not enough recovery data: need {} blocks, have {}",
                needed, available
            ),
            RepairError::InversionFailed => write!(f, "recovery matrix inversion failed"),
            RepairError::Backend(m) => write!(f, "backend: {}", m),
            RepairError::VerifyFailed(n) => write!(f, "repaired file failed verification: {}", n),
        }
    }
}

impl std::error::Error for RepairError {}

impl From<std::io::Error> for RepairError {
    fn from(e: std::io::Error) -> Self {
        RepairError::Io(e)
    }
}

/// Progress notifications emitted by `repair_set_with_progress`. Processing
/// covers reconstruction-input slices (or copy input when no reconstruction
/// is needed); verification covers the post-write hash pass. Byte events are
/// relative to whichever phase was started most recently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairProgress {
    /// The reconstruction/copy phase started.
    StartProcessing {
        /// Total input bytes the phase will consume.
        total_bytes: u64,
        /// True when recovery data will be reconstructed (false = copy-only).
        reconstructing: bool,
    },
    /// The post-write verification phase started.
    StartVerify {
        /// Total bytes verification will hash.
        total_bytes: u64,
    },
    /// Bytes processed since the last event.
    Bytes(u64),
}

#[derive(Debug, Default)]
/// Outcome of a completed repair.
pub struct RepairReport {
    /// Files successfully rewritten and hash-verified.
    pub files_repaired: Vec<String>,
    /// Slices reconstructed from recovery data.
    pub blocks_reconstructed: u64,
    /// Slices copied back from displaced locations.
    pub blocks_copied: u64,
}

/// One input for the reconstruction feed: where to read and the
/// coefficient column to apply.
struct FeedInput {
    source: PathBuf,
    offset: u64,
    len: usize,
    coeffs: Vec<u16>,
}

/// Reconstruct all missing slices and rewrite damaged files.
///
/// `verification` must be the fresh result of verify_set for `set`.

/// Rename-only mode (-O): produce a verification copy in which any file
/// with truly missing slices is treated as untouchable - par2cmdline skips
/// such files entirely, only renaming/copying files whose data is fully
/// present somewhere. Files whose slices are all found keep their state,
/// so displaced-block copies (the rename fix) still happen.
pub fn filter_rename_only(v: &VerificationResult) -> VerificationResult {
    use crate::verify::{FileVerification, SliceLocation, SliceState};
    let mut files = Vec::new();
    let mut displaced_total = 0u64;
    for fv in &v.files {
        let has_missing = fv.slices.iter().any(|s| s.state == SliceState::Missing);
        let slices: Vec<SliceLocation> = fv
            .slices
            .iter()
            .map(|s| {
                if has_missing {
                    // frozen: neither reconstructed nor copied
                    SliceLocation {
                        state: SliceState::InPlace,
                        source: s.source.clone(),
                        offset: s.offset,
                        len: s.len,
                    }
                } else {
                    if s.state == SliceState::Displaced {
                        displaced_total += 1;
                    }
                    SliceLocation {
                        state: s.state,
                        source: s.source.clone(),
                        offset: s.offset,
                        len: s.len,
                    }
                }
            })
            .collect();
        files.push(FileVerification {
            file_id: fv.file_id,
            name: fv.name.clone(),
            status: fv.status,
            target_exists: fv.target_exists,
            slices,
            first_slice: fv.first_slice,
        });
    }
    VerificationResult {
        files,
        total_slices: v.total_slices,
        missing_slices: 0,
        displaced_slices: displaced_total,
        scan_errors: v.scan_errors.clone(),
    }
}

/// Repair the recovery set using a prior verification result.
pub fn repair_set(
    set: &Par2Set,
    verification: &VerificationResult,
    base_dir: &Path,
    max_workers: Option<usize>,
) -> Result<RepairReport, RepairError> {
    repair_set_with_progress(
        set,
        verification,
        base_dir,
        max_workers,
        crate::io_profile::IoProfile::Auto,
        None,
    )
}

/// Progress-reporting form of `repair_set`. `io_profile` bounds input
/// read positions: the hdd profile feeds reconstruction through a single
/// sequential reader and serializes post-repair verification reads while
/// GF compute and hashing stay parallel. Verification workers share the
/// callback across threads, so it must be synchronization-safe.
pub fn repair_set_with_progress(
    set: &Par2Set,
    verification: &VerificationResult,
    base_dir: &Path,
    max_workers: Option<usize>,
    io_profile: crate::io_profile::IoProfile,
    progress: Option<&(dyn Fn(RepairProgress) + Sync)>,
) -> Result<RepairReport, RepairError> {
    let mut report = RepairReport::default();
    let slice_size = set.slice_size as usize;
    let missing_total = verification.missing_slices;
    let needs_write: bool = verification.repair_needed();
    if !needs_write {
        return Ok(report);
    }

    let report_bytes = |n: u64| {
        if let Some(cb) = progress {
            cb(RepairProgress::Bytes(n));
        }
    };
    let byte_progress: Option<&(dyn Fn(u64) + Sync)> = if progress.is_some() {
        Some(&report_bytes)
    } else {
        None
    };
    // an Auto profile inspects the devices holding the input data; slice
    // sources may live outside base_dir via extra scan paths
    let mut detect: Vec<&Path> = vec![base_dir];
    let mut seen = std::collections::HashSet::from([base_dir]);
    for f in &verification.files {
        for s in &f.slices {
            if s.state != crate::verify::SliceState::Missing && seen.insert(s.source.as_path()) {
                detect.push(s.source.as_path());
            }
        }
    }
    let io_profile = io_profile.resolve(&detect);
    let io_gate_obj;
    let io_gate = match io_profile.verify_io_workers() {
        0 => None,
        n => {
            io_gate_obj = crate::readers::IoGate::new(n);
            Some(&io_gate_obj)
        }
    };

    // ---- phase 0: inversion inputs ----
    // global input ordering: main packet file order, slices in order -
    // this is exactly the ordering the coefficients were generated with
    let mut input_valid = vec![false; verification.total_slices as usize];
    let mut missing_positions: Vec<usize> = Vec::new(); // global positions
                                                        // per-file slice bookkeeping for output placement
                                                        // map global position -> (file_id, slice_index, len, target_name)
    let mut pos_info: HashMap<usize, ([u8; 16], u32, usize)> = HashMap::new();
    // map global position -> present block location (for feed + copies)
    let mut present_loc: HashMap<usize, (PathBuf, u64, usize)> = HashMap::new();

    for fv in &verification.files {
        let desc = &set.files[&fv.file_id];
        let file_len = desc.size;
        for (idx, slice) in fv.slices.iter().enumerate() {
            let global = (fv.first_slice + idx as u64) as usize;
            let len = std::cmp::min(
                slice_size as u64,
                file_len.saturating_sub(idx as u64 * slice_size as u64),
            ) as usize;
            pos_info.insert(global, (fv.file_id, idx as u32, len));
            match slice.state {
                SliceState::Missing => {
                    missing_positions.push(global);
                }
                _ => {
                    input_valid[global] = true;
                    present_loc.insert(global, (slice.source.clone(), slice.offset, slice.len));
                }
            }
        }
    }

    let num_missing = missing_positions.len();
    if num_missing as u64 != missing_total {
        return Err(RepairError::Backend("inconsistent missing count".into()));
    }

    // Reconstruction input is not the only read work: copy repairs (and the
    // copy side of reconstruction repairs) read validated present blocks
    // again when assembling target files. Account for both up front so the
    // processing meter does not reach 100% before that copy IO starts.
    let mut copy_read_total = 0u64;
    for fv in &verification.files {
        if fv.status == FileStatus::Complete
            || !fv.slices.iter().any(|s| s.state != SliceState::InPlace)
        {
            continue;
        }
        let desc = &set.files[&fv.file_id];
        let target = target_path(base_dir, desc);
        let target_is_source = target.is_file()
            && std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0) == desc.size
            && fv.slices.iter().any(|s| s.state == SliceState::InPlace);
        for (idx, slice) in fv.slices.iter().enumerate() {
            let global = (fv.first_slice + idx as u64) as usize;
            let (_, _, len) = pos_info[&global];
            match slice.state {
                SliceState::Displaced => copy_read_total += len as u64,
                SliceState::InPlace if !target_is_source => copy_read_total += len as u64,
                _ => {}
            }
        }
    }

    // ---- phase 1: reconstruction (only when blocks are missing) ----
    // reconstructed outputs keyed by global position
    let mut reconstructed: HashMap<usize, Vec<u8>> = HashMap::new();

    if num_missing > 0 {
        // gather distinct recovery exponents, sorted
        let mut exponents: Vec<u16> = Vec::new();
        for r in &set.recovery {
            if !exponents.contains(&r.exponent) {
                exponents.push(r.exponent);
            }
        }
        exponents.sort_unstable();
        if exponents.len() < num_missing {
            return Err(RepairError::InsufficientRecovery {
                needed: num_missing as u64,
                available: exponents.len() as u64,
            });
        }

        // invert, retrying with spare exponents when a pivot is degenerate.
        // compute() sorts the exponents internally, so BadRecoveryRow's row
        // indexes the SORTED chosen order - resolve the bad exponent by
        // value before swapping it out, because substitutions can leave
        // `chosen` unsorted and a positional swap would then evict the
        // wrong (good) exponent while the degenerate one stayed in
        let mut chosen: Vec<u16> = exponents[..num_missing].to_vec();
        let mut spare_idx = num_missing;
        let matrix = loop {
            match RecMatrix::compute(&input_valid, &chosen) {
                Ok(m) => break m,
                Err(parpar_gf16::inv::InvertError::BadRecoveryRow(row)) => {
                    if spare_idx >= exponents.len() {
                        return Err(RepairError::InversionFailed);
                    }
                    let mut sorted = chosen.clone();
                    sorted.sort_unstable();
                    let bad = sorted[row as usize];
                    let pos = chosen.iter().position(|&e| e == bad).unwrap();
                    chosen[pos] = exponents[spare_idx];
                    spare_idx += 1;
                }
                Err(_) => return Err(RepairError::InversionFailed),
            }
        };

        // recovery inputs fed after all valid source inputs: the first
        // num_missing chosen exponents in sorted order
        let mut rec_sorted = chosen[..num_missing].to_vec();
        rec_sorted.sort_unstable();
        // map exponent -> recovery slice location
        let mut rec_by_exp: HashMap<u16, &crate::packets::RecoverySliceInfo> = HashMap::new();
        for r in &set.recovery {
            rec_by_exp.entry(r.exponent).or_insert(r);
        }

        // ---- build feed list in valid-first input order ----
        let valid_count = input_valid.iter().filter(|&&v| v).count();
        let mut feeds: Vec<FeedInput> = Vec::new();
        {
            let mut valid_col = 0usize;
            for global in 0..input_valid.len() {
                if !input_valid[global] {
                    continue;
                }
                let (source, offset, len) = present_loc[&global].clone();
                let coeffs = (0..num_missing)
                    .map(|row| matrix.get_factor(valid_col as u16, row as u16))
                    .collect();
                feeds.push(FeedInput {
                    source,
                    offset,
                    len,
                    coeffs,
                });
                valid_col += 1;
            }
            debug_assert_eq!(valid_count, valid_col);
            for (i, &exp) in rec_sorted.iter().enumerate() {
                let Some(rec) = rec_by_exp.get(&exp) else {
                    return Err(RepairError::Backend(format!(
                        "recovery exponent {} missing",
                        exp
                    )));
                };
                let col = valid_count + i;
                let coeffs = (0..num_missing)
                    .map(|row| matrix.get_factor(col as u16, row as u16))
                    .collect();
                feeds.push(FeedInput {
                    source: rec.file.clone(),
                    offset: rec.data_offset,
                    len: rec.data_len as usize,
                    coeffs,
                });
            }
        }

        if let Some(cb) = progress {
            cb(RepairProgress::StartProcessing {
                total_bytes: set
                    .slice_size
                    .saturating_mul(verification.total_slices)
                    .saturating_add(copy_read_total),
                reconstructing: true,
            });
        }

        // ---- run the engine ----
        let queues: EventQueues = Default::default();
        // reconstruction feeds are cheap cached reads while the multiply
        // dominates - batch inputs deeply (fewer output passes) and declare
        // the compute-heavy shape so flush parallelism is not capped by the
        // creation-tuned output-count heuristic
        let cpu = CpuSpec {
            method: 0,
            input_batchsize: 24,
            input_minbatchsize: 1,
            chunk_size: 0,
            slice_offset: 0,
            slice_size: 0,
            flush_threads: max_workers
                .map(|c| c.max(1) as u32)
                .or_else(|| {
                    std::thread::available_parallelism()
                        .map(|n| n.get() as u32)
                        .ok()
                })
                .unwrap_or(0),
        };
        // bound in-flight feed staging by bytes, not input count: a fixed
        // area count scales with slice size (8*24 slices = ~1.9GiB at
        // 10MiB, ~24GiB at 128MiB) and drove multi-GiB repair RSS
        let staging_areas =
            (((512u64 << 20) / (24 * slice_size as u64).max(1)) as usize).clamp(1, 8);
        let mut proc = NativeGfProc::new(
            0,
            queues,
            slice_size as u64,
            Some(&cpu),
            staging_areas as i32,
        )
        .map_err(|e| RepairError::Backend(e.message))?;
        if let Some(cap) = max_workers {
            // the -t contract bounds the whole repair, engine crew included
            proc.set_num_threads(cap.max(1) as i32)
                .map_err(|e| RepairError::Backend(e.message))?;
        }
        proc.set_recovery_slices(None, num_missing)
            .map_err(|e| RepairError::Backend(e.message))?;

        // feed inputs, respecting staging backpressure. reads run on a
        // pool of reader threads (ticket + bounded channel) because the
        // feed is the reconstruction bottleneck: 2 GiB of input slices
        // read serially costs over a second on tmpfs while the gf16
        // compute behind it is a fraction of that. submission itself
        // stays on this thread - the proc takes &mut self - but it is
        // cheap next to the reads it no longer performs. mathematical
        // correctness is input-order independent (each input carries
        // its own coefficient column), so out-of-order completion is fine
        let timing = std::env::var("PAR2_TIME").is_ok();
        let feed_start = std::time::Instant::now();
        let nfeeds = feeds.len();
        let profile_readers = io_profile.verify_io_workers();
        let nreaders = if profile_readers > 0 {
            // rotational profile: one reader keeps feed order strictly
            // sequential; the channel still decouples reads from the gf
            // engine, so only the disk stream is serialized
            profile_readers.min(nfeeds.max(1))
        } else {
            max_workers
                .unwrap_or_else(|| {
                    std::thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(4)
                })
                .max(1)
                .min(16)
                .min(nfeeds.max(1))
        };
        {
            use std::sync::atomic::{AtomicUsize, Ordering as AOrd};
            use std::sync::mpsc::sync_channel;
            let next = AtomicUsize::new(0);
            let feeds = &feeds;
            // readers may run ahead of submission by at most this many
            // slices, additionally byte-bounded: slice_count*size grows
            // with the slice size while the channel is only read-ahead
            let bound = (nreaders * 2 + 4).min(((256usize << 20) / slice_size.max(1)).max(4));
            let (tx, rx) = sync_channel::<(usize, SliceBuf, Vec<u16>)>(bound);
            // pooled feed buffers: fresh vec! per input was alloc/free-churned
            // across reader and pack threads, which fragments glibc's
            // per-thread arenas into ~0.7x the input size. Reclaim hands the
            // storage back here once the backend has consumed it.
            let pool_bufs = ((768usize << 20) / slice_size.max(1)).clamp(4, 256);
            let feed_pool = BufferPool::new(Vec::new(), slice_size, pool_bufs);
            let io_error = std::sync::Mutex::new(None::<std::io::Error>);
            let io_error_ref = &io_error;
            let feed_pool = &feed_pool;
            std::thread::scope(|scope| -> std::result::Result<(), RepairError> {
                for _ in 0..nreaders {
                    let next = &next;
                    let tx = tx.clone();
                    scope.spawn(move || {
                        let mut cache: Option<(PathBuf, File)> = None;
                        loop {
                            if io_error_ref.lock().unwrap().is_some() {
                                return;
                            }
                            let i = next.fetch_add(1, AOrd::Relaxed);
                            if i >= nfeeds {
                                return;
                            }
                            let feed = &feeds[i];
                            let need_open = !matches!(&cache, Some((p, _)) if *p == feed.source);
                            if need_open {
                                match File::open(&feed.source) {
                                    Ok(f) => cache = Some((feed.source.clone(), f)),
                                    Err(e) => {
                                        *io_error_ref.lock().unwrap() = Some(e);
                                        return;
                                    }
                                }
                            }
                            let f = &mut cache.as_mut().unwrap().1;
                            let mut data = feed_pool.get();
                            // a parked get() can wake after another reader
                            // already failed - hand the buffer back and exit
                            if io_error_ref.lock().unwrap().is_some() {
                                feed_pool.put(data);
                                return;
                            }
                            let read_len = feed.len.min(slice_size);
                            let io_ok = (|| {
                                if f.seek(SeekFrom::Start(feed.offset)).is_err() {
                                    return false;
                                }
                                f.read_exact(&mut data[..read_len]).is_ok()
                            })();
                            if !io_ok {
                                *io_error_ref.lock().unwrap() = Some(std::io::Error::new(
                                    std::io::ErrorKind::Other,
                                    "feed read failed",
                                ));
                                return;
                            }
                            // pooled storage is recycled - the unread tail of
                            // a partial slice must be zeros, not stale bytes
                            data[read_len..slice_size].fill(0);
                            let reclaim = feed_pool.clone();
                            // token = feed index + 1: unique regardless of
                            // completion order
                            if tx
                                .send((
                                    i,
                                    SliceBuf::new(data.into_boxed_slice(), slice_size)
                                        .with_reclaim(move |v| reclaim.put(v)),
                                    feed.coeffs.clone(),
                                ))
                                .is_err()
                            {
                                return;
                            }
                        }
                    });
                }
                drop(tx);
                // whatever the submit loop returns, queued buffers must
                // still reclaim to the pool: readers parked inside
                // pool.get() otherwise wait on storage that never comes
                // back, and the scope join below hangs
                struct RxDrain<'a>(&'a std::sync::mpsc::Receiver<(usize, SliceBuf, Vec<u16>)>);
                impl Drop for RxDrain<'_> {
                    fn drop(&mut self) {
                        while self.0.try_recv().is_ok() {}
                    }
                }
                let _rx_drain = RxDrain(&rx);
                let mut submitted = 0usize;
                let scope_result: std::result::Result<(), RepairError> = (|| {
                    while submitted < nfeeds {
                        let (i, buf, coeffs) = match rx.recv() {
                            Ok(x) => x,
                            Err(_) => {
                                // channel closed early: a reader hit an io error
                                if let Some(e) = io_error_ref.lock().unwrap().take() {
                                    return Err(RepairError::Io(e));
                                }
                                return Err(RepairError::Backend(
                                    "feed channel closed early".into(),
                                ));
                            }
                        };
                        let token = (i + 1) as u64;
                        let mut buf = buf;
                        loop {
                            // coeffs are tiny (one u16 per output) - clone per attempt
                            // since Full consumes the submission
                            match proc
                                .add_input_coeffs(buf, coeffs.clone(), token)
                                .map_err(|e| RepairError::Backend(e.message))?
                            {
                                AddResult::Accepted => {
                                    break;
                                }
                                AddResult::Full(returned) => {
                                    // staging full: drain one event and retry
                                    buf = returned;
                                    if wait_progress(&mut proc).is_none() {
                                        return Err(RepairError::Backend("proc stalled".into()));
                                    }
                                }
                            }
                        }
                        submitted += 1;
                        report_bytes(slice_size as u64);
                    }
                    Ok(())
                })();
                scope_result
            })?;
        }
        if timing {
            eprintln!("[time] feed phase: {:?}", feed_start.elapsed());
        }
        let compute_start = std::time::Instant::now();
        proc.end_input(nfeeds as u64 + 1)
            .map_err(|e| RepairError::Backend(e.message))?;

        // collect outputs in matrix row order = missing_positions order
        for row in 0..num_missing {
            let out = SliceBuf::new(vec![0u8; slice_size].into_boxed_slice(), slice_size);
            proc.get_output(row as i32, out, 1000 + row as u64)
                .map_err(|e| RepairError::Backend(e.message))?;
        }
        let mut outputs_done = 0usize;
        let deadline = std::time::Instant::now() + Duration::from_secs(600);
        while outputs_done < num_missing {
            if std::time::Instant::now() > deadline {
                return Err(RepairError::Backend("output timeout".into()));
            }
            match proc.wait_own_event(Duration::from_millis(100)) {
                Some(ProcEvent::OutputDone { token, buf, .. }) => {
                    let row = (token - 1000) as usize;
                    let global = missing_positions[row];
                    reconstructed.insert(global, buf.data[..buf.len].to_vec());
                    outputs_done += 1;
                }
                Some(ProcEvent::Error { message, .. }) => {
                    return Err(RepairError::Backend(message));
                }
                _ => {}
            }
        }
        if timing {
            eprintln!(
                "[time] compute+collect phase: {:?}",
                compute_start.elapsed()
            );
        }
        proc.close().ok();
    }
    let write_start = std::time::Instant::now();
    let _ = write_start;

    // Copy-only repairs do not feed the reconstruction engine, so their
    // progress total is just the validated input data read for copying.
    if num_missing == 0 {
        if let Some(cb) = progress {
            cb(RepairProgress::StartProcessing {
                total_bytes: copy_read_total,
                reconstructing: false,
            });
        }
    }

    // Pre-buffer every displaced copy before ANY writes land. Unlike
    // in-place blocks (whose bytes sit at their final positions in files
    // that are buffered per-file before truncation), a displaced block's
    // validated bytes can live inside ANOTHER target file's rewrite
    // region - repairing that file first destroys the copy source, so a
    // live read during this file's write would copy post-repair bytes.
    // Keyed by global slice position; memory is bounded by the volume of
    // displaced data, which has to be written out anyway.
    let mut displaced_data: HashMap<usize, Vec<u8>> = HashMap::new();
    for fv in &verification.files {
        if fv.status == FileStatus::Complete {
            continue;
        }
        for (idx, slice) in fv.slices.iter().enumerate() {
            if slice.state != SliceState::Displaced {
                continue;
            }
            let global = (fv.first_slice + idx as u64) as usize;
            let (_, _, len) = pos_info[&global];
            let data = read_block_padded(&slice.source, slice.offset, slice.len, len)?;
            report_bytes(len as u64);
            displaced_data.insert(global, data);
        }
    }

    let verify_total: u64 = verification
        .files
        .iter()
        .filter_map(|fv| {
            if fv.status == FileStatus::Complete {
                return None;
            }
            let has_displaced = fv.slices.iter().any(|s| s.state == SliceState::Displaced);
            let has_missing = fv.slices.iter().any(|s| s.state == SliceState::Missing);
            if !has_displaced && !has_missing {
                return None;
            }
            let unresolved = fv.slices.iter().enumerate().any(|(idx, s)| {
                s.state == SliceState::Missing
                    && !reconstructed.contains_key(&((fv.first_slice + idx as u64) as usize))
            });
            if unresolved {
                None
            } else {
                Some(set.files[&fv.file_id].size)
            }
        })
        .sum();
    let mut verify_started = false;

    // Paths a rewrite temp file may never clobber: every declared target and
    // every validated copy source (a displaced source can live in any file
    // the scanner found it in, not just declared members). The temp cleanup
    // below removes leftovers - colliding with a real set file would
    // silently destroy input data.
    let protected: std::collections::HashSet<PathBuf> = verification
        .files
        .iter()
        .flat_map(|fv| {
            let desc = &set.files[&fv.file_id];
            let target = target_path(base_dir, desc);
            fv.slices
                .iter()
                .filter(|s| s.state != SliceState::Missing)
                .map(|s| s.source.clone())
                .chain(std::iter::once(target))
                .collect::<Vec<_>>()
        })
        .collect();

    // ---- phase 2: write target files ----
    for fv in &verification.files {
        if fv.status == FileStatus::Complete {
            continue;
        }
        // does this file need any write?
        let file_missing: Vec<usize> = fv
            .slices
            .iter()
            .enumerate()
            .filter(|(_, s)| s.state == SliceState::Missing)
            .map(|(i, _)| i)
            .collect();
        let file_displaced: Vec<usize> = fv
            .slices
            .iter()
            .enumerate()
            .filter(|(_, s)| s.state == SliceState::Displaced)
            .map(|(i, _)| i)
            .collect();
        if file_missing.is_empty() && file_displaced.is_empty() {
            continue;
        }
        // if any slice is still missing (no reconstruction available), skip
        if file_missing
            .iter()
            .any(|&idx| !reconstructed.contains_key(&((fv.first_slice + idx as u64) as usize)))
        {
            continue;
        }

        let desc = &set.files[&fv.file_id];
        let target = target_path(base_dir, desc);
        // nested stored paths need their parent directories - a fully
        // missing file in a missing subdirectory is unwriteable otherwise
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent)?;
            }
        }
        // Decide the write plan before touching the file. Two safe shapes:
        //
        // A) file exists at target with correct size and its in-place
        //    blocks: open read-write WITHOUT truncating and only overwrite
        //    missing/displaced positions. In-place data is already correct
        //    on disk and is never re-read, so nothing can be clobbered.
        // B) file absent or wrong size: full rewrite into a temp file in the
        //    same directory, then rename over the target. In-place data
        //    lives in the target itself (InPlace requires source == target
        //    at the aligned offset), and the target stays intact until the
        //    rename - so blocks stream from live reads instead of a
        //    whole-file memory buffer, and an interrupted repair loses no
        //    already-correct data. Displaced copies are still pre-buffered
        //    above because a different target's rename could clobber their
        //    source before its own write pass reads it.
        let target_is_source = target.is_file()
            && std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0) == desc.size
            && fv.slices.iter().any(|s| s.state == SliceState::InPlace);
        let mut wrote_any = false;
        if target_is_source {
            let mut out = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&target)?;
            // buffer displaced-copy reads before any write: their sources
            // could in principle overlap positions we overwrite
            let mut pending_writes: Vec<(u64, Vec<u8>)> = Vec::new();
            for (idx, slice) in fv.slices.iter().enumerate() {
                let global = (fv.first_slice + idx as u64) as usize;
                let (_, _, len) = pos_info[&global];
                let out_off = idx as u64 * slice_size as u64;
                match slice.state {
                    SliceState::InPlace => {}
                    SliceState::Displaced => {
                        pending_writes.push((out_off, displaced_data[&global].clone()));
                        report.blocks_copied += 1;
                    }
                    SliceState::Missing => {
                        if let Some(data) = reconstructed.get(&global) {
                            pending_writes.push((out_off, data[..len].to_vec()));
                        }
                    }
                }
            }
            for (off, data) in pending_writes {
                out.seek(SeekFrom::Start(off))?;
                out.write_all(&data)?;
                wrote_any = true;
            }
        } else {
            // full rewrite: stream blocks into a temp sibling and rename
            let mut tmp = {
                let mut os = target.clone().into_os_string();
                os.push(".parpar-tmp");
                PathBuf::from(os)
            };
            // a set member or copy source may legitimately carry the temp
            // name - deleting it would destroy input data, so take another
            // suffix instead
            for suffix in 1u32.. {
                if !protected.contains(&tmp) {
                    break;
                }
                let mut os = target.clone().into_os_string();
                os.push(format!(".parpar-tmp.{suffix}"));
                tmp = PathBuf::from(os);
            }
            let _ = std::fs::remove_file(&tmp); // leftover from a dead run
            let write_result: std::io::Result<()> = (|| {
                let mut out = File::create(&tmp)?;
                out.set_len(desc.size)?;
                // InPlace sources are always the target itself, kept intact
                // until the rename, so reads can run live in write order
                let mut source_cache: Option<(PathBuf, File)> = None;
                let mut buf: Vec<u8> = Vec::new();
                for (idx, slice) in fv.slices.iter().enumerate() {
                    let global = (fv.first_slice + idx as u64) as usize;
                    let (_, _, len) = pos_info[&global];
                    let out_off = idx as u64 * slice_size as u64;
                    match slice.state {
                        SliceState::InPlace => {
                            let need_open =
                                !matches!(&source_cache, Some((p, _)) if p == &slice.source);
                            if need_open {
                                source_cache =
                                    Some((slice.source.clone(), File::open(&slice.source)?));
                            }
                            let f = &mut source_cache.as_mut().unwrap().1;
                            let take = slice.len.min(len);
                            buf.resize(len, 0);
                            f.seek(SeekFrom::Start(slice.offset))?;
                            // the scan confirmed `take` bytes exist - a short
                            // read means the source changed under us, which
                            // must abort rather than write zeroes
                            f.read_exact(&mut buf[..take])?;
                            buf[take..len].fill(0);
                            out.seek(SeekFrom::Start(out_off))?;
                            out.write_all(&buf[..len])?;
                            report_bytes(len as u64);
                            report.blocks_copied += 1;
                            wrote_any = true;
                        }
                        SliceState::Displaced => {
                            let data = &displaced_data[&global];
                            out.seek(SeekFrom::Start(out_off))?;
                            out.write_all(&data[..len])?;
                            report.blocks_copied += 1;
                            wrote_any = true;
                        }
                        SliceState::Missing => {
                            if let Some(data) = reconstructed.get(&global) {
                                out.seek(SeekFrom::Start(out_off))?;
                                out.write_all(&data[..len])?;
                                wrote_any = true;
                            }
                        }
                    }
                }
                Ok(())
            })();
            if let Err(e) = write_result {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
            // rename over the target atomically; Windows refuses to replace
            // an existing destination, so fall back to remove+rename there
            if std::fs::rename(&tmp, &target).is_err() {
                std::fs::remove_file(&target)?;
                std::fs::rename(&tmp, &target)?;
            }
        }
        if wrote_any {
            if !verify_started {
                if let Some(cb) = progress {
                    cb(RepairProgress::StartVerify {
                        total_bytes: verify_total,
                    });
                }
                verify_started = true;
            }
            // verify the rewritten file per-slice in parallel: same coverage
            // as the whole-file hash (slices tile the file zero-padded) but
            // multi-core, plus it localizes any corruption to a slice
            let ok = match set.ifsc.get(&fv.file_id) {
                Some(ifsc) => verify_file_slices_parallel(
                    &target,
                    desc.size,
                    slice_size as u64,
                    &ifsc.entries,
                    max_workers,
                    io_gate,
                    byte_progress,
                )?,
                None => verify_file_hash(&target, desc.size, &desc.md5)?,
            };
            if ok {
                report.files_repaired.push(fv.name.clone());
                report.blocks_reconstructed += file_missing.len() as u64;
            } else {
                return Err(RepairError::VerifyFailed(fv.name.clone()));
            }
        }
    }

    if std::env::var("PAR2_TIME").is_ok() {
        eprintln!("[time] write phase: {:?}", write_start.elapsed());
    }
    Ok(report)
}

fn read_block(source: &Path, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
    let mut f = File::open(source)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut data = vec![0u8; len];
    f.read_exact(&mut data)?;
    Ok(data)
}

/// Read up to `avail` bytes of validated block data and zero-pad to
/// `want` - the scan confirms exactly `avail` bytes (truncated at the
/// source file's end) with the remainder matching the target slice's
/// zero padding, so reading past `avail` would pull unrelated foreign
/// bytes or fail outright at EOF.
fn read_block_padded(
    source: &Path,
    offset: u64,
    avail: usize,
    want: usize,
) -> std::io::Result<Vec<u8>> {
    let take = avail.min(want);
    let mut data = read_block(source, offset, take)?;
    data.resize(want, 0);
    Ok(data)
}

/// md5 of the whole file, streaming, through the hardware-ported Md5Ctx.
/// Parallel per-slice verification of a repaired file: slices hash
/// independently, so a multi-hundred-MB file verifies across all cores in
/// a fraction of the time a serial whole-file MD5 pass would take.
/// Semantics match IFSC verification exactly: slice N covers
/// [N*slice_size, min((N+1)*slice_size, size)) with the tail zero-padded.
/// Returns false on any mismatch or unexpected file size.
fn verify_file_slices_parallel(
    path: &Path,
    size: u64,
    slice_size: u64,
    entries: &[([u8; 16], u32)],
    max_workers: Option<usize>,
    io_gate: Option<&crate::readers::IoGate>,
    progress: Option<&(dyn Fn(u64) + Sync)>,
) -> std::io::Result<bool> {
    let n_slices = entries.len() as u64;
    if n_slices == 0 {
        return Ok(size == 0);
    }
    // size must be consistent with the slice count: ceil(size/slice)
    // slices exactly, otherwise the file cannot be the described content
    if size.div_ceil(slice_size) != n_slices {
        return Ok(false);
    }
    let mut workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(16);
    if let Some(cap) = max_workers {
        workers = workers.min(cap.max(1));
    }
    let failed = std::sync::atomic::AtomicUsize::new(0);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let chunk = 4u64; // slices per work unit - balances io size vs scheduling
    let units = n_slices.div_ceil(chunk);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                const PROGRESS_BATCH: u64 = 1 << 20;
                let mut pending_progress = 0u64;
                loop {
                    let u = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as u64;
                    if u >= units {
                        break;
                    }
                    let first = u * chunk;
                    let last = (first + chunk).min(n_slices);
                    // read the contiguous byte run covering these slices in one go
                    let start_byte = first * slice_size;
                    let end_byte = (last * slice_size).min(size);
                    let _permit = io_gate.map(|g| g.acquire());
                    let mut f = match File::open(path) {
                        Ok(f) => f,
                        Err(_) => {
                            failed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            continue;
                        }
                    };
                    if f.seek(SeekFrom::Start(start_byte)).is_err() {
                        failed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        continue;
                    }
                    let want = (end_byte - start_byte) as usize;
                    let mut buf = vec![0u8; want];
                    if f.read_exact(&mut buf).is_err() {
                        failed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        continue;
                    }
                    drop(_permit);
                    let mut processed_bytes = 0u64;
                    for idx in first..last {
                        let off = (idx * slice_size - start_byte) as usize;
                        let avail = (size - idx * slice_size).min(slice_size) as usize;
                        let data = &buf[off..off + avail];
                        processed_bytes += avail as u64;
                        let mut h = parpar_hasher::md5::Md5Ctx::new();
                        h.update(data);
                        let pad = slice_size as usize - avail;
                        if pad > 0 {
                            const ZEROS: [u8; 4096] = [0u8; 4096];
                            let mut left = pad;
                            while left > 0 {
                                let take = left.min(4096);
                                h.update(&ZEROS[..take]);
                                left -= take;
                            }
                        }
                        if &h.finish() != &entries[idx as usize].0 {
                            failed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            break;
                        }
                    }
                    if processed_bytes > 0 {
                        pending_progress += processed_bytes;
                        if pending_progress >= PROGRESS_BATCH {
                            if let Some(cb) = progress {
                                cb(pending_progress);
                            }
                            pending_progress = 0;
                        }
                    }
                }
                if pending_progress > 0 {
                    if let Some(cb) = progress {
                        cb(pending_progress);
                    }
                }
            });
        }
    });
    Ok(failed.load(std::sync::atomic::Ordering::Relaxed) == 0)
}

fn verify_file_hash(path: &Path, size: u64, expect: &[u8; 16]) -> std::io::Result<bool> {
    let mut f = File::open(path)?;
    let mut h = parpar_hasher::md5::Md5Ctx::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut remaining = size;
    while remaining > 0 {
        let take = remaining.min(buf.len() as u64) as usize;
        let n = f.read(&mut buf[..take])?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        remaining -= n as u64;
    }
    Ok(&h.finish() == expect)
}

/// Choose the output path for a target file: unicode name preferred,
/// directories in the stored path are preserved relative to base_dir.
fn target_path(base_dir: &Path, desc: &crate::packets::FileDescEntry) -> PathBuf {
    let name = match &desc.unicode_name {
        Some(u) => u.clone(),
        None => String::from_utf8_lossy(&desc.name).into_owned(),
    };
    // sanitize before joining: a raw "../x" or absolute stored name would
    // otherwise write reconstructed data outside the base directory
    base_dir.join(crate::packets::sanitize_par2_name(&name))
}

fn wait_progress(proc: &mut NativeGfProc) -> Option<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        if let Some(ev) = proc.wait_own_event(Duration::from_millis(100)) {
            match ev {
                ProcEvent::InputDone { .. } => return Some(()),
                ProcEvent::Error { .. } => return None,
                _ => {}
            }
        }
    }
    None
}
