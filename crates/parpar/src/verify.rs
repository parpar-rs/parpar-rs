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
pub struct SliceLocation {
    pub state: SliceState,
    /// Where the data was found (for InPlace/Displaced).
    pub source: PathBuf,
    pub offset: u64,
    pub len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
pub struct FileVerification {
    pub file_id: [u8; 16],
    pub name: String,
    pub status: FileStatus,
    /// One entry per slice, in slice order.
    pub slices: Vec<SliceLocation>,
    /// Global slice offset of this file's first slice in the recovery set.
    pub first_slice: u64,
}

#[derive(Debug)]
pub struct VerificationResult {
    pub files: Vec<FileVerification>,
    /// Total slices across the recovery set.
    pub total_slices: u64,
    pub missing_slices: u64,
    pub displaced_slices: u64,
    /// Files that could not be scanned (IO errors). An unreadable file is
    /// not evidence of absence: missing-slice counts may overstate the
    /// true damage, and callers should surface these.
    pub scan_errors: Vec<(PathBuf, String)>,
}

impl VerificationResult {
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

/// Result of aligned verification: per-slice match flags plus whether
/// the whole-file MD5 matched.
pub struct AlignedVerify {
    pub per_slice: Vec<bool>,
    pub file_md5_match: bool,
}

/// Fast path: verify a file that exists at its target location with the
/// correct size, using aligned per-slice hashing through the SIMD lane
/// hasher (Md5X2 + clmul CRC) - no sliding window. Returns None when the
/// file cannot be processed this way (wrong size etc).
pub fn verify_file_aligned(
    path: &Path,
    slice_size: u64,
    ifsc_entries: &[([u8; 16], u32)],
    file_len: u64,
    expect_md5: &[u8; 16],
) -> std::io::Result<Option<AlignedVerify>> {
    use parpar_backend::HasherInput;
    use parpar_hasher::NativeHasherInput;

    let actual_len = std::fs::metadata(path)?.len();
    if actual_len != file_len {
        return Ok(None);
    }
    let num_slices = ifsc_entries.len();
    let block_out = vec![0u8; num_slices * 20].into_boxed_slice();
    let mut hasher = NativeHasherInput::new(slice_size, block_out);
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0u8; 4 << 20];
    loop {
        let n = std::io::Read::read(&mut file, &mut buf)?;
        if n == 0 {
            break;
        }
        hasher
            .update(&buf[..n])
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.message))?;
    }
    let mut file_md5 = [0u8; 16];
    let block_out = hasher
        .end(&mut file_md5)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.message))?;
    let mut per_slice = Vec::with_capacity(num_slices);
    for (i, &(md5, crc)) in ifsc_entries.iter().enumerate() {
        let rec = &block_out[i * 20..i * 20 + 20];
        let got_md5: [u8; 16] = rec[..16].try_into().unwrap();
        let got_crc = u32::from_le_bytes(rec[16..20].try_into().unwrap());
        per_slice.push(got_md5 == md5 && got_crc == crc);
    }
    Ok(Some(AlignedVerify {
        per_slice,
        file_md5_match: &file_md5 == expect_md5,
    }))
}

/// Scan everything and build the verification result. `scan_extra` files
/// are additional paths to search for displaced blocks (par2cmdline scans
/// all files in the directory; callers pass the directory listing here).
pub fn verify_set(
    set: &Par2Set,
    base_dir: &Path,
    scan_extra: &[PathBuf],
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
    // their target location with correct size - parallel across files,
    // SIMD lane hashing, no sliding window. Files that fail any slice fall
    // back to the sliding scan in phase 2.
    let mut file_locations: HashMap<[u8; 16], PathBuf> = HashMap::new();
    struct AlignedJob {
        id: [u8; 16],
        path: PathBuf,
    }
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

    let mut assigned: HashMap<([u8; 16], u32), SliceLocation> = HashMap::new();
    let mut needs_scan: Vec<PathBuf> = Vec::new();
    // parallel aligned verification: one thread per file (file counts are
    // small; IO is the shared bottleneck anyway)
    let aligned_results: Vec<([u8; 16], PathBuf, Option<AlignedVerify>)> = {
        // flat work queue over a capped worker pool: one thread per file
        // explodes on large-filecount sets (hundreds of threads with
        // multi-MB IO buffers each thrashing the same disks)
        let nworkers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(16)
            .min(aligned_jobs.len().max(1));
        let next = std::sync::atomic::AtomicUsize::new(0);
        let results: Vec<std::sync::Mutex<Vec<([u8; 16], PathBuf, Option<AlignedVerify>)>>> = (0
            ..nworkers)
            .map(|_| std::sync::Mutex::new(Vec::new()))
            .collect();
        std::thread::scope(|scope| {
            for wi in 0..nworkers {
                let next = &next;
                let out = &results[wi];
                let jobs = &aligned_jobs;
                scope.spawn(move || loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= jobs.len() {
                        break;
                    }
                    let job = &jobs[i];
                    let desc = &set.files[&job.id];
                    let empty = Vec::new();
                    let ifsc = set.ifsc.get(&job.id).map(|e| &e.entries).unwrap_or(&empty);
                    let r =
                        verify_file_aligned(&job.path, set.slice_size, ifsc, desc.size, &desc.md5)
                            .ok()
                            .flatten();
                    out.lock().unwrap().push((job.id, job.path.clone(), r));
                });
            }
        });
        let mut merged = Vec::new();
        for m in results {
            merged.extend(m.into_inner().unwrap());
        }
        merged
    };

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

    // flat work-queue scan scheduling: all files are cut into segments of
    // ~32MB and distributed over exactly ncores workers via an atomic
    // ticket. large foreign files no longer serialize on one thread, small
    // files don't waste worker slots, and there is no oversubscription
    // regardless of the file count/size mix
    let total_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(16);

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
                scope.spawn(move || loop {
                    let i = next.fetch_add(1, AOrd::Relaxed);
                    if i >= segments.len() {
                        break;
                    }
                    let (fi, start, end) = segments[i];
                    let path = &scan_targets[fi];
                    let skip = scan_skip.get(path).cloned().unwrap_or_default();
                    match crate::scan::scan_file_segment(path, index_ref, skip, start, end) {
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
