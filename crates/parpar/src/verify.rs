//! Verification orchestration: scan the recovery set's files on disk,
//! build the block-presence map, and classify each target file as
//! complete/damaged/missing. Shared by verify-only operation and the
//! repair pipeline.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::packets::Par2Set;
use crate::scan::{BlockIndex, FoundBlock};

/// Presence state of one slice of a target file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliceState {
    /// Found at its natural location (correct file, correct offset).
    InPlace,
    /// Found elsewhere (wrong offset or different file); data usable.
    Displaced,
    /// Not found anywhere.
    Missing,
}

#[derive(Debug, Clone)]
/// Where one slice's data was found, and in what state.
pub struct SliceLocation {
    /// Presence classification of the slice.
    pub state: SliceState,
    /// Where the data was found (for InPlace/Displaced).
    pub source: PathBuf,
    /// Byte offset of the slice data within `source`.
    pub offset: u64,
    /// Length of the slice data in bytes.
    pub len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Per-file verification classification.
pub enum FileStatus {
    /// Every slice present in place; file hash verified.
    Complete,
    /// All slices found but some displaced, or file needs rewrite.
    Repairable,
    /// Some slices missing; recovery data needed.
    Damaged,
    /// File not found at all under any name.
    Missing,
}

#[derive(Debug)]
/// Verification outcome for one target file.
pub struct FileVerification {
    /// File ID from the recovery set.
    pub file_id: [u8; 16],
    /// Display name of the file.
    pub name: String,
    /// Classification of the file.
    pub status: FileStatus,
    /// A file exists at the recovery-set target path (regardless of whether
    /// its content matched).
    pub target_exists: bool,
    /// One entry per slice, in slice order.
    pub slices: Vec<SliceLocation>,
    /// Global slice offset of this file's first slice in the recovery set.
    pub first_slice: u64,
}

impl FileVerification {
    /// Number of slices not found anywhere.
    pub fn missing_count(&self) -> usize {
        self.slices
            .iter()
            .filter(|s| s.state == SliceState::Missing)
            .count()
    }

    /// Number of slices found (in place or displaced).
    pub fn found_count(&self) -> usize {
        self.slices.len().saturating_sub(self.missing_count())
    }
}

#[derive(Debug)]
/// Outcome of verifying a whole recovery set.
pub struct VerificationResult {
    /// Per-file outcomes, in main-packet order.
    pub files: Vec<FileVerification>,
    /// Total slices across the recovery set.
    pub total_slices: u64,
    /// Slices not found anywhere in the scan.
    pub missing_slices: u64,
    /// Slices found away from their natural location.
    pub displaced_slices: u64,
    /// Files that could not be scanned (IO errors). An unreadable file is
    /// not evidence of absence: missing-slice counts may overstate the
    /// true damage, and callers should surface these.
    pub scan_errors: Vec<(PathBuf, String)>,
}

impl VerificationResult {
    /// Whether any file needs repair.
    pub fn repair_needed(&self) -> bool {
        self.missing_slices > 0 || self.displaced_slices > 0
    }
}

/// Extract the filename portion of a par2-stored path. PAR2 tools store
/// either bare names or relative paths; lookup on disk tries both the
/// stored path and the bare filename.
fn candidate_paths(base: &Path, stored: &[u8], unicode: &Option<String>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let raw_names: Vec<String> = match unicode {
        Some(u) => vec![u.clone()],
        None => vec![String::from_utf8_lossy(stored).into_owned()],
    };
    for name in raw_names {
        // stored names become local paths only after sanitization - a
        // hostile set must neither scan nor write outside the base
        // directory (par2cmdline does the same percent-encoding)
        let name = crate::packets::sanitize_par2_name(&name);
        // as stored (may include directories)
        out.push(base.join(&name));
        // bare filename fallback
        let bare = name.rsplit(['/', '\\']).next().unwrap_or(&name);
        if bare != name {
            out.push(base.join(bare));
        }
    }
    out
}

/// Result of aligned verification: per-slice match flags. The whole-file
/// MD5 is deliberately not computed - when every slice hash matches, the
/// file content is determined exactly and the file MD5 is implied, so the
/// serial chain would only cap parallelism.
pub struct AlignedVerify {
    /// True per slice whose checksum matched.
    pub per_slice: Vec<bool>,
}

/// One file queued for aligned verification.
pub struct AlignedJob {
    id: [u8; 16],
    path: PathBuf,
}

/// Slice-parallel aligned verification of every job in one flat work
/// queue. Slices of all eligible files are chunked into units of CHUNK
/// slices and distributed across a capped worker pool, so even a single
/// large file uses every core - unlike hashing, slice verification has no
/// serial dependency: slices are independent by construction. Per slice the
/// worker checks MD5+CRC32 against the IFSC entries (zero-padded to the full
/// slice size, par2 semantics). A file comes back as None - meaning "fall
/// back to the sliding scan" - when its size on disk does not match the
/// recovery set or any unit hits an IO error, mirroring the streaming
/// verifier's all-or-nothing semantics.
fn verify_jobs_aligned(
    jobs: &[AlignedJob],
    set: &Par2Set,
    max_workers: Option<usize>,
    io_gate: Option<&crate::readers::IoGate>,
    progress: Option<&(dyn Fn(u64) + Sync)>,
) -> Vec<([u8; 16], PathBuf, Option<AlignedVerify>)> {
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

    // slices per work unit, adaptive: units should cover a few MB of
    // contiguous io for efficiency without multiplying memory by the worker
    // count for large-slice sets (16 workers x 4 x 32MB slices would pin
    // 2GB of read buffers; capping at ~16MB/unit keeps worst case bounded)
    const CHUNK: u64 = 4;
    const UNIT_BYTES_CAP: u64 = 16 << 20;

    struct JobState {
        desc_size: u64,
        n_slices: u64,
        chunk: u64,
        units_before: u64,
        /// 0 = unwritten, 1 = match, 2 = mismatch/error
        per_slice: Vec<AtomicU8>,
        io_error: AtomicUsize,
    }

    // probe eligibility and lay out the flat unit space
    let mut states: Vec<Option<JobState>> = Vec::with_capacity(jobs.len());
    let mut units_total = 0u64;
    for job in jobs {
        let desc = &set.files[&job.id];
        let empty = Vec::new();
        let ifsc = set.ifsc.get(&job.id).map(|e| &e.entries).unwrap_or(&empty);
        let n_slices = ifsc.len() as u64;
        let on_disk = std::fs::metadata(&job.path)
            .map(|m| m.len())
            .unwrap_or(u64::MAX);
        // slice_size 0 is possible in a malformed set and would divide by
        // zero below; such files fall back to the scan path
        if on_disk != desc.size || set.slice_size == 0 {
            states.push(None);
            continue;
        }
        let chunk = CHUNK.min((UNIT_BYTES_CAP / set.slice_size).max(1));
        let units = n_slices.div_ceil(chunk);
        states.push(Some(JobState {
            desc_size: desc.size,
            n_slices,
            chunk,
            units_before: units_total,
            per_slice: (0..n_slices).map(|_| AtomicU8::new(0)).collect(),
            io_error: AtomicUsize::new(0),
        }));
        units_total += units;
    }

    // dense unit layout over eligible jobs only: the sparse states array
    // is not monotonic (ineligible jobs own no units), so the binary
    // search runs on this index and maps back to the sparse position
    let dense: Vec<(usize, u64)> = states
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.as_ref().map(|st| (i, st.units_before)))
        .collect();
    let mut nworkers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(16)
        .min((units_total as usize).max(1));
    if let Some(cap) = max_workers {
        nworkers = nworkers.min(cap.max(1));
    }
    let next = AtomicUsize::new(0);
    let states = &states;
    let dense = &dense;
    let next = &next;
    let units_total = &units_total;

    std::thread::scope(|scope| {
        for _ in 0..nworkers {
            scope.spawn(move || {
                use std::io::{Read, Seek, SeekFrom};
                // per-worker file handle cache: consecutive units usually
                // belong to the same file, so one open per file per worker
                // amortizes the syscall cost of the chunked queue
                let mut cache: Option<(PathBuf, std::fs::File)> = None;
                let mut buf: Vec<u8> = Vec::new();
                const PROGRESS_BATCH: u64 = 1 << 20;
                let mut pending_progress = 0u64;
                loop {
                    let u = next.fetch_add(1, Ordering::Relaxed) as u64;
                    if u >= *units_total {
                        break;
                    }
                    // locate the job owning this unit: largest dense slot
                    // whose units_before <= u, then map back to the sparse
                    // job index
                    let mut lo = 0usize;
                    let mut hi = dense.len();
                    while lo + 1 < hi {
                        let mid = (lo + hi) / 2;
                        if dense[mid].1 <= u {
                            lo = mid;
                        } else {
                            hi = mid;
                        }
                    }
                    let (job_idx, units_before) = dense[lo];
                    let Some(st) = states[job_idx].as_ref() else {
                        continue;
                    };
                    if st.io_error.load(Ordering::Relaxed) != 0 {
                        continue;
                    }
                    let local = u - units_before;
                    let first = local * st.chunk;
                    let last = (first + st.chunk).min(st.n_slices);
                    let path = &jobs[job_idx].path;
                    let start_byte = first * set.slice_size;
                    // .max(start_byte): slice tables over-running the file
                    // size are impossible after load-time validation, but
                    // the subtraction below must not depend on that
                    let end_byte = (last * set.slice_size).min(st.desc_size).max(start_byte);

                    // the IO gate bounds open input positions: hashing of
                    // the previous unit proceeds ungated on every worker
                    // while reads serialize onto the profile's stream count
                    let _permit = io_gate.map(|g| g.acquire());
                    let need_open = !matches!(&cache, Some((p, _)) if p == path);
                    if need_open {
                        match std::fs::File::open(path) {
                            Ok(f) => cache = Some((path.clone(), f)),
                            Err(_) => {
                                st.io_error.fetch_add(1, Ordering::Relaxed);
                                continue;
                            }
                        }
                    }
                    let f = &mut cache.as_mut().unwrap().1;
                    let want = (end_byte - start_byte) as usize;
                    let io_ok = (|| {
                        if f.seek(SeekFrom::Start(start_byte)).is_err() {
                            return false;
                        }
                        buf.clear();
                        buf.resize(want, 0);
                        f.read_exact(&mut buf[..want]).is_ok()
                    })();
                    drop(_permit);
                    if !io_ok {
                        st.io_error.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    let empty = Vec::new();
                    let ifsc = set
                        .ifsc
                        .get(&jobs[job_idx].id)
                        .map(|e| &e.entries)
                        .unwrap_or(&empty);
                    let mut processed_bytes = 0u64;
                    for idx in first..last {
                        let off = (idx * set.slice_size).saturating_sub(start_byte) as usize;
                        let slice_off = idx * set.slice_size;
                        if slice_off >= st.desc_size {
                            // slice table overruns the file: malformed set,
                            // the content is definitionally not in place
                            st.per_slice[idx as usize].store(2, Ordering::Relaxed);
                            continue;
                        }
                        let avail = (st.desc_size - slice_off).min(set.slice_size) as usize;
                        let data = &buf[off..off + avail];
                        let (want_md5, want_crc) = ifsc[idx as usize];
                        // md5 with zero padding to full slice size
                        let mut h = parpar_hasher::md5::Md5Ctx::new();
                        h.update(data);
                        let pad = set.slice_size as usize - avail;
                        if pad > 0 {
                            const ZEROS: [u8; 4096] = [0u8; 4096];
                            let mut left = pad;
                            while left > 0 {
                                let take = left.min(4096);
                                h.update(&ZEROS[..take]);
                                left -= take;
                            }
                        }
                        let got_md5 = h.finish();
                        let got_crc = crate::scan::crc32_zero_padded(data, set.slice_size as usize);
                        processed_bytes += avail as u64;
                        let ok = got_md5 == want_md5 && got_crc == want_crc;
                        st.per_slice[idx as usize].store(if ok { 1 } else { 2 }, Ordering::Relaxed);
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

    jobs.iter()
        .enumerate()
        .map(|(i, job)| {
            let r = states[i].as_ref().and_then(|st| {
                if st.io_error.load(Ordering::Relaxed) != 0 {
                    return None;
                }
                Some(AlignedVerify {
                    per_slice: st
                        .per_slice
                        .iter()
                        .map(|a| a.load(Ordering::Relaxed) == 1)
                        .collect(),
                })
            });
            (job.id, job.path.clone(), r)
        })
        .collect()
}

/// Progress notifications emitted by `verify_set_with_progress`. Byte
/// counts are units of input-file coverage. Verification can make two real
/// passes over a damaged file - fast aligned verification followed by the
/// sliding search - so `Start` is emitted again when the second pass begins:
/// the amount of sliding-scan work is only known after aligned verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyProgress {
    /// A scan pass started.
    Start {
        /// Total bytes to scan in this pass.
        total_bytes: u64,
    },
    /// Bytes scanned since the last event.
    Bytes(u64),
}

/// Scan everything and build the verification result. `scan_extra` files
/// are additional paths to search for displaced blocks (par2cmdline scans
/// all files in the directory; callers pass the directory listing here).
/// `max_workers` caps every worker pool below (aligned verification
/// and the sliding scan). One worker means units and segments are
/// processed strictly in order - sequential, contiguous io per file,
/// the escape hatch for spinning disks or debugging. None means the
/// host default (cores, capped at 16).
pub fn verify_set(
    set: &Par2Set,
    base_dir: &Path,
    scan_extra: &[PathBuf],
    max_workers: Option<usize>,
) -> std::io::Result<VerificationResult> {
    verify_set_with_progress(
        set,
        base_dir,
        scan_extra,
        max_workers,
        crate::io_profile::IoProfile::Auto,
        None,
    )
}

/// Progress-reporting form of `verify_set`. `io_profile` bounds how many
/// input positions may be open at once - the hdd profile serializes reads
/// onto a single stream while workers keep hashing in parallel. The
/// callback is shared across worker threads, so it must be
/// synchronization-safe.
pub fn verify_set_with_progress(
    set: &Par2Set,
    base_dir: &Path,
    scan_extra: &[PathBuf],
    max_workers: Option<usize>,
    io_profile: crate::io_profile::IoProfile,
    progress: Option<&(dyn Fn(VerifyProgress) + Sync)>,
) -> std::io::Result<VerificationResult> {
    let timing = std::env::var("PAR2_TIME").is_ok();
    let t0 = std::time::Instant::now();
    let index = BlockIndex::from_set(set);

    // global slice offsets per file id, in main-packet order
    let mut first_slice: HashMap<[u8; 16], u64> = HashMap::new();
    let mut offset = 0u64;
    for id in &set.main_file_ids {
        first_slice.insert(*id, offset);
        if let Some(ifsc) = set.ifsc.get(id) {
            offset += ifsc.entries.len() as u64;
        }
    }
    let total_slices = offset;

    // phase 1: aligned fast-path verification of named files present at
    // their target location with correct size - slice-parallel across one
    // flat work queue, no sliding window. Files that fail any slice fall
    // back to the sliding scan in phase 2.
    let mut file_locations: HashMap<[u8; 16], PathBuf> = HashMap::new();
    let mut aligned_jobs: Vec<AlignedJob> = Vec::new();
    for id in &set.main_file_ids {
        let Some(desc) = set.files.get(id) else {
            continue;
        };
        for cand in candidate_paths(base_dir, &desc.name, &desc.unicode_name) {
            if cand.is_file() {
                file_locations.insert(*id, cand.clone());
                aligned_jobs.push(AlignedJob {
                    id: *id,
                    path: cand,
                });
                break;
            }
        }
    }

    let report_bytes = |n: u64| {
        if let Some(cb) = progress {
            cb(VerifyProgress::Bytes(n));
        }
    };
    let byte_progress: Option<&(dyn Fn(u64) + Sync)> = if progress.is_some() {
        Some(&report_bytes)
    } else {
        None
    };
    let source_total: u64 = aligned_jobs
        .iter()
        .map(|job| {
            let desc = &set.files[&job.id];
            let on_disk = std::fs::metadata(&job.path)
                .map(|m| m.len())
                .unwrap_or(u64::MAX);
            if on_disk == desc.size && set.slice_size != 0 {
                desc.size
            } else {
                0
            }
        })
        .sum();
    if let Some(cb) = progress {
        cb(VerifyProgress::Start {
            total_bytes: source_total,
        });
    }

    let mut assigned: HashMap<([u8; 16], u32), SliceLocation> = HashMap::new();
    let mut needs_scan: Vec<PathBuf> = Vec::new();
    // an Auto profile inspects the devices holding the input data; explicit
    // profiles pass through unchanged
    let mut detect_paths: Vec<&Path> = vec![base_dir];
    detect_paths.extend(scan_extra.iter().map(|p| p.as_path()));
    let io_profile = io_profile.resolve(&detect_paths);
    let io_gate_obj;
    let io_gate = match io_profile.verify_io_workers() {
        0 => None,
        n => {
            io_gate_obj = crate::readers::IoGate::new(n);
            Some(&io_gate_obj)
        }
    };
    let aligned_results: Vec<([u8; 16], PathBuf, Option<AlignedVerify>)> =
        verify_jobs_aligned(&aligned_jobs, set, max_workers, io_gate, byte_progress);

    // slices verified in the aligned pass plus per-file scan skip ranges.
    // fully-verified files are tracked explicitly: they alone may be
    // excluded from sliding scans, because a partially damaged file must
    // still be searched for its own misplaced blocks (and for other
    // files' displaced content)
    let mut fully_verified: Vec<PathBuf> = Vec::new();
    let mut scan_skip: HashMap<PathBuf, Vec<(u64, u64)>> = HashMap::new();
    for (id, path, result) in aligned_results {
        if let Some(av) = result {
            let desc = &set.files[&id];
            // assign matched slices in place and build contiguous skip
            // ranges over verified regions
            let mut range_start: Option<u64> = None;
            for (idx, &matched) in av.per_slice.iter().enumerate() {
                let slice_off = idx as u64 * set.slice_size;
                let slice_end =
                    slice_off + std::cmp::min(set.slice_size, desc.size.saturating_sub(slice_off));
                if matched {
                    assigned.insert(
                        (id, idx as u32),
                        SliceLocation {
                            state: SliceState::InPlace,
                            source: path.clone(),
                            offset: slice_off,
                            len: (slice_end - slice_off) as usize,
                        },
                    );
                    if range_start.is_none() {
                        range_start = Some(slice_off);
                    }
                } else if let Some(s) = range_start.take() {
                    scan_skip
                        .entry(path.clone())
                        .or_default()
                        .push((s, slice_off));
                }
            }
            if let Some(s) = range_start {
                scan_skip
                    .entry(path.clone())
                    .or_default()
                    .push((s, desc.size));
            }
            if av.per_slice.iter().all(|&m| m) {
                fully_verified.push(path);
            } else {
                needs_scan.push(path);
            }
        } else {
            // not aligned-verifiable: full sliding scan
            needs_scan.push(path);
        }
    }

    if timing {
        eprintln!("[time] aligned phase done: {:?}", t0.elapsed());
    }
    // phase 2: sliding scan for damaged/foreign/extra files, in parallel.
    // extras are only scanned when some target file is incomplete -
    // par2cmdline gates VerifyExtraFiles the same way, and with every
    // target file complete there are no missing blocks foreign data
    // could supply
    let any_incomplete = !needs_scan.is_empty()
        || set.main_file_ids.iter().any(|id| {
            let n_slices = set.ifsc.get(id).map(|i| i.entries.len()).unwrap_or(0);
            (0..n_slices).any(|idx| !assigned.contains_key(&(*id, idx as u32)))
        });
    let mut scan_targets: Vec<PathBuf> = needs_scan;
    if any_incomplete {
        for extra in scan_extra {
            let already = scan_targets.iter().any(|p| p == extra)
                || fully_verified.iter().any(|fv| paths_equal(fv, extra));
            if !already {
                scan_targets.push(extra.clone());
            }
        }
    }
    // exclude fully-verified files from extras by path - but never
    // partially damaged targets: their scan is what finds misplaced
    // blocks. the earlier any-in-place test here removed exactly the
    // files scanning matters most for
    scan_targets.retain(|p| !fully_verified.iter().any(|fv| paths_equal(fv, p)));

    let scan_total: u64 = scan_targets
        .iter()
        .map(|path| std::fs::metadata(path).map(|m| m.len()).unwrap_or(0))
        .sum();
    if scan_total > 0 {
        if let Some(cb) = progress {
            cb(VerifyProgress::Start {
                total_bytes: scan_total,
            });
        }
    }

    // flat work-queue scan scheduling: all files are cut into segments of
    // ~32MB and distributed over exactly ncores workers via an atomic
    // ticket. large foreign files no longer serialize on one thread, small
    // files don't waste worker slots, and there is no oversubscription
    // regardless of the file count/size mix
    let mut total_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(16);
    if let Some(cap) = max_workers {
        total_cores = total_cores.min(cap.max(1));
    }

    // build segment list: (file_index, pos_start, pos_end)
    let seg_size: u64 = 32 << 20;
    let mut segments: Vec<(usize, u64, u64)> = Vec::new();
    let mut sizes: Vec<u64> = Vec::new();
    for (fi, path) in scan_targets.iter().enumerate() {
        let sz = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        sizes.push(sz);
        if sz == 0 {
            continue;
        }
        let nsegs = sz.div_ceil(seg_size);
        for i in 0..nsegs {
            segments.push((fi, i * seg_size, ((i + 1) * seg_size).min(sz)));
        }
    }

    let mut scan_error_sink: Vec<(PathBuf, String)> = Vec::new();
    let per_source: Vec<(PathBuf, Vec<FoundBlock>)> = {
        use std::sync::atomic::{AtomicUsize, Ordering as AOrd};
        let next = AtomicUsize::new(0);
        let results: Vec<std::sync::Mutex<Vec<(usize, Vec<FoundBlock>)>>> = (0..total_cores)
            .map(|_| std::sync::Mutex::new(Vec::new()))
            .collect();
        let scan_errors: std::sync::Mutex<Vec<(PathBuf, String)>> =
            std::sync::Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for wi in 0..total_cores {
                let next = &next;
                let segments = &segments;
                let scan_targets = &scan_targets;
                let scan_skip = &scan_skip;
                let index_ref = &index;
                let out = &results[wi];
                let scan_errors = &scan_errors;
                let byte_progress = &byte_progress;
                scope.spawn(move || loop {
                    let i = next.fetch_add(1, AOrd::Relaxed);
                    if i >= segments.len() {
                        break;
                    }
                    let (fi, start, end) = segments[i];
                    let path = &scan_targets[fi];
                    let skip = scan_skip.get(path).cloned().unwrap_or_default();
                    match crate::scan::scan_file_segment_progress(
                        path,
                        index_ref,
                        skip,
                        start,
                        end,
                        *byte_progress,
                        io_gate,
                    ) {
                        Ok(o) => {
                            out.lock().unwrap().push((fi, o.found));
                        }
                        Err(e) => {
                            scan_errors
                                .lock()
                                .unwrap()
                                .push((path.clone(), e.to_string()));
                        }
                    }
                });
            }
        });
        // merge segments back into per-file results
        let mut merged: Vec<Vec<FoundBlock>> =
            (0..scan_targets.len()).map(|_| Vec::new()).collect();
        for m in &results {
            for (fi, found) in m.lock().unwrap().iter() {
                merged[*fi].extend(found.iter().cloned());
            }
        }
        let errs = scan_errors.into_inner().unwrap();
        scan_error_sink.extend(errs);
        scan_targets.iter().cloned().zip(merged).collect()
    };

    // assign scanned blocks: first finder wins. scanned files are ordered
    // damaged-named-targets first, extras after
    for (source, found) in &per_source {
        for f in found {
            let key = (f.file_id, f.slice_index);
            if assigned.contains_key(&key) {
                continue;
            }
            let in_place = match file_locations.get(&f.file_id) {
                Some(target_path) => {
                    paths_equal(source, target_path)
                        && f.offset == f.slice_index as u64 * set.slice_size
                }
                None => false,
            };
            assigned.insert(
                key,
                SliceLocation {
                    state: if in_place {
                        SliceState::InPlace
                    } else {
                        SliceState::Displaced
                    },
                    source: source.clone(),
                    offset: f.offset,
                    len: f.len,
                },
            );
        }
    }

    // build per-file results
    let mut files = Vec::new();
    let mut missing_slices = 0u64;
    let mut displaced_slices = 0u64;
    for id in &set.main_file_ids {
        let Some(desc) = set.files.get(id) else {
            continue;
        };
        let Some(ifsc) = set.ifsc.get(id) else {
            continue;
        };
        let mut slices = Vec::with_capacity(ifsc.entries.len());
        let mut missing = 0usize;
        let mut displaced = 0usize;
        for idx in 0..ifsc.entries.len() {
            let key = (*id, idx as u32);
            match assigned.get(&key) {
                Some(loc) => {
                    if loc.state == SliceState::Displaced {
                        displaced += 1;
                    }
                    slices.push(loc.clone());
                }
                None => {
                    missing += 1;
                    slices.push(SliceLocation {
                        state: SliceState::Missing,
                        source: PathBuf::new(),
                        offset: 0,
                        len: 0,
                    });
                }
            }
        }
        missing_slices += missing as u64;
        displaced_slices += displaced as u64;
        let status = if missing == 0 && displaced == 0 {
            FileStatus::Complete
        } else if missing == 0 {
            FileStatus::Repairable
        } else if !file_locations.contains_key(id) && missing == ifsc.entries.len() {
            FileStatus::Missing
        } else {
            FileStatus::Damaged
        };
        files.push(FileVerification {
            file_id: *id,
            name: desc.display_name(),
            status,
            target_exists: file_locations.contains_key(id),
            slices,
            first_slice: *first_slice.get(id).unwrap_or(&0),
        });
    }

    if timing {
        eprintln!("[time] verify_set total: {:?}", t0.elapsed());
    }

    Ok(VerificationResult {
        files,
        total_slices,
        missing_slices,
        displaced_slices,
        scan_errors: scan_error_sink,
    })
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    // lexical comparison is fragile with ./ and ..; canonicalize when
    // possible, fall back to lexical equality
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}
