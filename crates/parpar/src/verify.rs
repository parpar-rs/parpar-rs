//! Verification orchestration: scan the recovery set's files on disk,
//! build the block-presence map, and classify each target file as
//! complete/damaged/missing. Shared by verify-only operation and the
//! repair pipeline.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::packets::Par2Set;
use crate::scan::{scan_file, BlockIndex, FoundBlock};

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

/// Scan everything and build the verification result. `scan_extra` files
/// are additional paths to search for displaced blocks (par2cmdline scans
/// all files in the directory; callers pass the directory listing here).
pub fn verify_set(
    set: &Par2Set,
    base_dir: &Path,
    scan_extra: &[PathBuf],
) -> std::io::Result<VerificationResult> {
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

    // partition scan targets: named files first (cheap chaining when
    // intact), then extras for displaced data
    let mut scan_jobs: Vec<(PathBuf, bool)> = Vec::new(); // (path, is_named_target)
    let mut file_locations: HashMap<[u8; 16], PathBuf> = HashMap::new();
    for id in &set.main_file_ids {
        let Some(desc) = set.files.get(id) else { continue };
        let mut found_path = None;
        for cand in candidate_paths(base_dir, &desc.name, &desc.unicode_name) {
            if cand.is_file() {
                found_path = Some(cand);
                break;
            }
        }
        if let Some(p) = found_path {
            file_locations.insert(*id, p.clone());
            scan_jobs.push((p, true));
        }
    }
    // extra scan sources, skipping ones already queued
    for extra in scan_extra {
        if !scan_jobs.iter().any(|(p, _)| p == extra) {
            scan_jobs.push((extra.clone(), false));
        }
    }

    // scan each file once, keeping the source path for in-place tests
    let mut per_source: Vec<(PathBuf, Vec<FoundBlock>)> = Vec::new();
    for (path, _) in &scan_jobs {
        if let Ok(outcome) = scan_file(path, &index) {
            per_source.push((path.clone(), outcome.found));
        }
    }

    // assign blocks to slices: first finder wins. Named targets scan first,
    // so in-place data beats displaced copies; within one file the scan
    // order is positional
    let mut assigned: HashMap<([u8; 16], u32), SliceLocation> = HashMap::new();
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
        let Some(desc) = set.files.get(id) else { continue };
        let Some(ifsc) = set.ifsc.get(id) else { continue };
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

    Ok(VerificationResult {
        files,
        total_slices,
        missing_slices,
        displaced_slices,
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
