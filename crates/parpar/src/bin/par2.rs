//! par2 - PAR2 verify/repair frontend, CLI-compatible with par2cmdline's
//! common usage: `par2 v file.par2` / `par2 r file.par2`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use parpar::packets;
use parpar::repair::{repair_set, RepairError};
use parpar::verify::{verify_set, FileStatus, VerificationResult};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        return ExitCode::from(1);
    }
    let mut idx = 0;
    let mut command = None;
    let mut quiet = false;
    let mut par2_file: Option<String> = None;
    while idx < args.len() {
        let a = &args[idx];
        match a.as_str() {
            "v" | "verify" | "r" | "repair" | "c" | "create" => {
                if command.is_none() {
                    command = Some(a.clone());
                }
            }
            "-q" | "--quiet" => quiet = true,
            "-qq" => quiet = true,
            _ if a.starts_with('-') => {
                // swallow other options for now (compat leniency)
            }
            _ => {
                if par2_file.is_none() {
                    par2_file = Some(a.clone());
                }
            }
        }
        idx += 1;
    }
    let (cmd, par2_file) = match (command, par2_file) {
        (Some(c), Some(f)) => (c, f),
        _ => {
            usage();
            return ExitCode::from(1);
        }
    };
    if cmd == "c" || cmd == "create" {
        eprintln!("create is not supported by this binary; use parpar");
        return ExitCode::from(1);
    }

    let par2_path = PathBuf::from(&par2_file);
    let base_dir = par2_path
        .parent()
        .map(|p| p.to_path_buf())
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from("."));

    // collect all par2 files of the volume set: the index file plus any
    // volume files sharing its stem in the same directory
    let set_files = gather_set_files(&par2_path);
    // repair validates recovery packet checksums so bitrotted slices are
    // excluded before inversion; verify-only skips that read
    let validate = cmd == "r" || cmd == "repair";
    let set = match packets::load_set_opt(&set_files, validate) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("failed to load {}: {}", par2_file, e);
            return ExitCode::from(1);
        }
    };

    // scan targets: all regular files in the base directory tree that are
    // not par2 files themselves
    let scan_extra = gather_scan_files(&base_dir, &set_files);

    let verification = match verify_set(&set, &base_dir, &scan_extra) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("scan failed: {}", e);
            return ExitCode::from(1);
        }
    };

    if cmd == "v" || cmd == "verify" {
        return report_verify(&verification, quiet);
    }

    // repair
    if !verification.repair_needed() {
        if !quiet {
            println!("All files are correct, repair is not required.");
        }
        return ExitCode::SUCCESS;
    }
    match repair_set(&set, &verification, &base_dir) {
        Ok(report) => {
            if !quiet {
                if report.files_repaired.is_empty() && verification.missing_slices > 0 {
                    println!("Repair could not complete: files still missing data.");
                    return ExitCode::from(1);
                }
                for f in &report.files_repaired {
                    println!("Repaired: {}", f);
                }
                println!(
                    "Repair complete: {} blocks reconstructed, {} blocks copied.",
                    report.blocks_reconstructed, report.blocks_copied
                );
            }
            ExitCode::SUCCESS
        }
        Err(RepairError::InsufficientRecovery { needed, available }) => {
            eprintln!(
                "Repair not possible: {} blocks missing but only {} recovery blocks available.",
                needed, available
            );
            ExitCode::from(1)
        }
        Err(e) => {
            eprintln!("Repair failed: {}", e);
            ExitCode::from(1)
        }
    }
}

fn report_verify(v: &VerificationResult, quiet: bool) -> ExitCode {
    let mut bad = false;
    for f in &v.files {
        let label = match f.status {
            FileStatus::Complete => "complete",
            FileStatus::Repairable => {
                bad = true;
                "misplaced"
            }
            FileStatus::Damaged => {
                bad = true;
                "damaged"
            }
            FileStatus::Missing => {
                bad = true;
                "missing"
            }
        };
        if !quiet || f.status != FileStatus::Complete {
            println!("{}: {}", f.name, label);
        }
    }
    if !quiet {
        if v.missing_slices == 0 && v.displaced_slices == 0 {
            println!("All files are correct.");
        } else {
            println!(
                "{} slice(s) missing, {} displaced.",
                v.missing_slices, v.displaced_slices
            );
        }
    }
    if bad {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// All par2 files belonging to the volume set: the given file plus volume
/// files in the same directory sharing the stem before `.par2` / `.volNN+MM`.
fn gather_set_files(par2_path: &Path) -> Vec<PathBuf> {
    let mut out = vec![par2_path.to_path_buf()];
    let dir = match par2_path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let dir = dir.as_path();
    let Some(stem) = par2_path.file_name().and_then(|n| n.to_str()) else {
        return out;
    };
    // stem base: strip .par2 and any .volXX+YY part
    let base = stem
        .strip_suffix(".par2")
        .or_else(|| stem.strip_suffix(".PAR2"))
        .unwrap_or(stem);
    let base = match base.find(".vol") {
        Some(pos) => &base[..pos],
        None => base,
    };
    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut vols: Vec<PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                    return false;
                };
                name != stem
                    && name.starts_with(base)
                    && (name.ends_with(".par2") || name.ends_with(".PAR2"))
                    && name.contains(".vol")
            })
            .collect();
        vols.sort();
        out.extend(vols);
    }
    out
}

/// Regular files under base_dir (one level, matching par2cmdline's default
/// scan scope) excluding the par2 files themselves.
fn gather_scan_files(base_dir: &Path, set_files: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(base_dir) {
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let is_par2 = p
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.ends_with(".par2") || n.ends_with(".PAR2"))
                .unwrap_or(false);
            if is_par2 {
                continue;
            }
            if set_files.iter().any(|s| s == &p) {
                continue;
            }
            out.push(p);
        }
    }
    out.sort();
    out
}

fn usage() {
    eprintln!("Usage: par2 v|verify [opts] file.par2");
    eprintln!("       par2 r|repair [opts] file.par2");
}
