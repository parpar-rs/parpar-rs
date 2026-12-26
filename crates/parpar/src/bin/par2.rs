//! par2 - drop-in compatible replacement for par2cmdline / par2cmdline-turbo.
//!
//! Implements the c/v/r command surface with `argv[0]` dispatch
//! (par2create/par2verify/par2repair), par2cmdline option semantics and exit
//! codes. Creation is driven through the shared parpar generation pipeline;
//! verification and repair use the native scan/repair engine.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use parpar::cli_compat::{
    effective_basepath, op_from_argv0, parse, CompatArgs, Noise, Operation, ParseOutcome,
    RecoveryScheme,
};
use parpar::packets;
use parpar::repair::{repair_set_with_progress, RepairError, RepairProgress};
use parpar::verify::{
    verify_set_with_progress, FileStatus, FileVerification, VerificationResult, VerifyProgress,
};

// par2cmdline exit codes (libpar2.h Result enum)
const E_REPAIR_POSSIBLE: u8 = 1;
const E_REPAIR_NOT_POSSIBLE: u8 = 2;
const E_INVALID_ARGS: u8 = 3;
const E_INSUFFICIENT_CRITICAL: u8 = 4;
const E_REPAIR_FAILED: u8 = 5;
const E_FILE_IO_ERROR: u8 = 6;

fn main() -> ExitCode {
    // standard Unix CLI semantics: die silently on SIGPIPE instead of the
    // Rust-default ignore-and-panic-on-EPIPE (`par2 -h | head` must not
    // panic - par2cmdline/turbo die quietly like every other filter tool)
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let argv: Vec<String> = std::env::args().collect();
    let argv0 = argv.first().cloned().unwrap_or_else(|| "par2".into());
    let args: Vec<String> = argv.into_iter().skip(1).collect();

    let op0 = op_from_argv0(&argv0);
    match parse(op0, &args) {
        ParseOutcome::Help(text) => {
            println!("{}", text);
            ExitCode::SUCCESS
        }
        // downstream consumers feature-detect the binary through -V: sabnzbd
        // greps for "par2cmdline-turbo" (its turbo capability check), and
        // version parsers key off the first x.y.z - leading with the emulated
        // turbo version makes both correct, the parenthetical stays honest
        // about the real implementation
        ParseOutcome::Version => {
            println!(
                "par2cmdline-turbo version 1.5.0 compatible (par2-rs {})",
                env!("CARGO_PKG_VERSION")
            );
            ExitCode::SUCCESS
        }
        ParseOutcome::VersionFull => {
            println!(
                "par2cmdline-turbo version 1.5.0 compatible (par2-rs {})",
                env!("CARGO_PKG_VERSION")
            );
            println!("Copyright (C) 2024-2026 parpar-rs contributors.");
            println!();
            println!("par2-rs comes with ABSOLUTELY NO WARRANTY.");
            println!();
            println!("This is free software, and you are welcome to redistribute it");
            println!("under the terms of the GNU General Public License.");
            ExitCode::SUCCESS
        }
        ParseOutcome::Error(msg) => {
            eprintln!("{}", msg);
            println!();
            print!("{}", parpar::cli_compat::usage_text());
            ExitCode::from(E_INVALID_ARGS)
        }
        ParseOutcome::Run(args) => run(*args),
    }
}

fn run(args: CompatArgs) -> ExitCode {
    match args.operation {
        Operation::Create => run_create(&args),
        Operation::Verify => run_verify(&args, false),
        Operation::Repair => run_verify(&args, true),
    }
}

// ---------------- progress display ----------------

/// Thread-safe par2cmdline-style single-line progress meter. Scan workers
/// only add byte counts; throttling and stdout serialization live here so
/// the hot scan loop never locks unless a visible update is due.
struct CliProgress {
    enabled: bool,
    label: Mutex<String>,
    total: AtomicU64,
    current: AtomicU64,
    last_fraction: AtomicU32,
    last_print_ns: AtomicU64,
    phase_start_ns: AtomicU64,
    start: Instant,
    output: Mutex<()>,
}

impl CliProgress {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            label: Mutex::new(String::new()),
            total: AtomicU64::new(0),
            current: AtomicU64::new(0),
            last_fraction: AtomicU32::new(u32::MAX),
            last_print_ns: AtomicU64::new(0),
            phase_start_ns: AtomicU64::new(0),
            start: Instant::now(),
            output: Mutex::new(()),
        }
    }

    fn start_phase(&self, label: &str, total: u64) {
        self.current.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
        self.last_fraction.store(u32::MAX, Ordering::Relaxed);
        let now = self.start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        self.last_print_ns.store(now, Ordering::Relaxed);
        self.phase_start_ns.store(now, Ordering::Relaxed);
        *self.label.lock().unwrap() = label.to_string();
        self.print(true);
    }

    fn add(&self, n: u64) {
        self.current.fetch_add(n, Ordering::Relaxed);
        self.print(false);
    }

    fn finish(&self) {
        self.print(true);
    }

    fn fraction(&self) -> Option<u32> {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 {
            return None;
        }
        let current = self.current.load(Ordering::Relaxed).min(total);
        let frac = ((current as u128 * 1000) / total as u128).min(1000) as u32;
        Some(frac)
    }

    fn print(&self, force: bool) {
        if !self.enabled {
            return;
        }
        let Some(frac) = self.fraction() else { return };
        if self.last_fraction.load(Ordering::Relaxed) == frac {
            return;
        }
        let now = self.start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        let last = self.last_print_ns.load(Ordering::Relaxed);
        if !force && frac < 1000 && now.saturating_sub(last) < 50_000_000 {
            return;
        }
        let _guard = self.output.lock().unwrap();
        // Re-check under the output lock: several workers can pass the time
        // test together at a phase boundary.
        let Some(frac) = self.fraction() else { return };
        if self.last_fraction.load(Ordering::Relaxed) == frac {
            return;
        }
        let now = self.start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        let last = self.last_print_ns.load(Ordering::Relaxed);
        if !force && frac < 1000 && now.saturating_sub(last) < 50_000_000 {
            return;
        }
        // ETA from elapsed time in this phase vs the fraction done - cheap
        // enough for the throttled tick and never touched by the hot path.
        let eta_str = if frac > 0 && frac < 1000 {
            let elapsed_ns = now.saturating_sub(self.phase_start_ns.load(Ordering::Relaxed));
            let eta_ns = (elapsed_ns as u128 * (1000 - frac) as u128 / frac as u128) as u64;
            format!("  ETA {}", parpar::present::format_eta(eta_ns as f64 / 1e9))
        } else {
            String::new()
        };
        let label = self.label.lock().unwrap().clone();
        let mut out = std::io::stdout().lock();
        use std::io::Write;
        if out
            .write_all(format!("{}{}.{}%{}\r", label, frac / 10, frac % 10, eta_str).as_bytes())
            .and_then(|_| out.flush())
            .is_ok()
        {
            self.last_fraction.store(frac, Ordering::Relaxed);
            self.last_print_ns.store(now, Ordering::Relaxed);
        }
    }

    fn verify_event(&self, ev: VerifyProgress) {
        match ev {
            VerifyProgress::Start { total_bytes } => self.start_phase("Scanning: ", total_bytes),
            VerifyProgress::Bytes(n) => self.add(n),
        }
    }
}

// ---------------- creation ----------------

/// Sizes of the actual input files par2cmdline would use for block sizing.
/// Directory arguments contribute the sizes of their recursive file contents,
/// not the filesystem-dependent size of the directory entries themselves.
/// This is a metadata-only pre-scan; generation performs the authoritative
/// scan later and still reports any permission/type errors itself.
fn creation_input_sizes(inputs: &[String], recurse: bool) -> Vec<u64> {
    let mut sizes = Vec::new();
    let mut stack: Vec<PathBuf> = inputs.iter().map(PathBuf::from).collect();
    while let Some(path) = stack.pop() {
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_file() {
            if meta.len() > 0 {
                sizes.push(meta.len());
            }
            continue;
        }
        if !recurse || !meta.is_dir() {
            continue;
        }
        let rd = match std::fs::read_dir(&path) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        for ent in rd.flatten() {
            stack.push(ent.path());
        }
    }
    sizes
}

fn run_create(args: &CompatArgs) -> ExitCode {
    // translate par2cmdline creation semantics into a parpar argv vector and
    // drive the shared generation pipeline through its own CLI parser. Using
    // the real parser guarantees the CliConfig is internally consistent in
    // the same way hand-construction never could be.
    let mut pargv: Vec<String> = Vec::new();

    // output name: strip a trailing .par2 - parpar appends it
    let mut out = args.parfilename.clone();
    if out.to_ascii_lowercase().ends_with(".par2") {
        out.truncate(out.len() - 5);
    }
    pargv.push("-o".into());
    pargv.push(out);

    // slice sizing is computed after input resolution (see below) because
    // par2cmdline derives it from actual file sizes

    if args.firstblock > 0 {
        pargv.push("-e".into());
        pargv.push(format!("{}", args.firstblock));
    }

    // volume distribution scheme
    match args.scheme {
        RecoveryScheme::Uniform => {
            pargv.push("-d".into());
            pargv.push("equal".into());
        }
        RecoveryScheme::Limited | RecoveryScheme::Variable => {
            pargv.push("-d".into());
            pargv.push("pow2".into());
        }
    }

    if args.recurse {
        pargv.push("-R".into());
    }
    if args.auto_slice_size {
        pargv.push("--auto-slice-size".into());
    }
    if args.io_profile != parpar::io_profile::IoProfile::Auto {
        pargv.push(format!(
            "--io-profile={}",
            match args.io_profile {
                parpar::io_profile::IoProfile::Balanced => "balanced",
                parpar::io_profile::IoProfile::Hdd => "hdd",
                parpar::io_profile::IoProfile::Ssd => "ssd",
                parpar::io_profile::IoProfile::Auto => unreachable!(),
            }
        ));
    }
    if let Some(t) = args.threads {
        pargv.push("-t".into());
        pargv.push(format!("{}", t));
    }
    if args.memory_mb > 0 {
        pargv.push("-m".into());
        pargv.push(format!("{}M", args.memory_mb));
    }
    if args.noise <= Noise::Quiet {
        pargv.push("-q".into());
        pargv.push("--progress".into());
        pargv.push("none".into());
    }

    // input files: expand wildcards (par2cmdline's FindFiles behavior),
    // skip non-existent, zero-byte and duplicate paths, resolving relative
    // to the basepath
    let base = effective_basepath(args);
    let mut files: Vec<String> = Vec::new();
    let mut expanded_inputs: Vec<String> = Vec::new();
    for f in &args.extrafiles {
        if f.contains('*') || f.contains('?') {
            expanded_inputs.extend(expand_wildcard(&base, f));
        } else {
            expanded_inputs.push(f.clone());
        }
    }
    for f in &expanded_inputs {
        let p = resolve_in_base(&base, f);
        match std::fs::metadata(&p) {
            Ok(md) => {
                if !md.is_file() {
                    if args.recurse && md.is_dir() {
                        files.push(p.to_string_lossy().into_owned());
                    }
                    continue;
                }
                if md.len() == 0 {
                    if args.noise >= Noise::Normal {
                        println!("Skipping 0 byte file: {}", f);
                    }
                    continue;
                }
                let s = p.to_string_lossy().into_owned();
                if files.contains(&s) {
                    if args.noise >= Noise::Normal {
                        println!("Skipping duplicate filename: {}", f);
                    }
                    continue;
                }
                files.push(s);
            }
            Err(_) => {
                if args.noise >= Noise::Normal {
                    println!("Ignoring non-existent source file: {}", f);
                }
            }
        }
    }
    if files.is_empty() {
        eprintln!("No input files specified.");
        return ExitCode::from(E_INVALID_ARGS);
    }

    // slice sizing, faithful to par2cmdline's commandline.cpp: explicit -s
    // passes through; otherwise derive a size from the real input sizes -
    // the default targets ~2000 blocks over total size, an explicit -b
    // binary-searches the size best approximating the count. parpar's own
    // exact-count mode is never used here: it hard-errors on small inputs
    // where par2cmdline simply degrades toward its 4-byte minimum.
    let sizes: Vec<u64> = creation_input_sizes(&files, args.recurse);
    let blocksize = if args.blocksize > 0 {
        args.blocksize
    } else if !args.blockcount_set {
        // default: totalsize/2000, clamped to [ceil(totalsize/32768), ...],
        // minimum 4, multiple of 4
        let totalsize: u64 = sizes.iter().sum();
        let mut bs = (totalsize + 1999) / 2000;
        bs = bs.max(4);
        bs = (bs + 3) & !3;
        let mut minbs = (totalsize + 32767) / 32768;
        minbs = minbs.max(4);
        minbs = (minbs + 3) & !3;
        bs.max(minbs)
    } else {
        turbo_blocksize_for_count(&sizes, args.blockcount as u64)
    };
    pargv.push("-s".into());
    pargv.push(format!("{}B", blocksize.max(4)));

    // recovery amount - computed after input resolution because the
    // redundancysize path needs the real source block count and slice size
    let blocksize = blocksize.max(4);
    let mut resolved_count: Option<u32> = None;
    // par2cmdline errors when the redundancy spec resolves to nothing:
    // explicit -r0 (or -rk0 etc.) without -c means zero recovery blocks
    // requested through the size/percent paths
    if !args.recoveryblockcount_set
        && args.redundancy_set
        && args.redundancy == 0
        && args.redundancysize == 0
    {
        eprintln!("Redundancy and Redundancysize not set.");
        return ExitCode::from(E_INVALID_ARGS);
    }
    if args.recoveryblockcount_set {
        resolved_count = Some(args.recoveryblockcount);
    } else if args.redundancysize > 0 {
        // exact port of par2cmdline's ComputeRecoveryBlockCount for the
        // absolute-size form: the packet overhead of every recovery file
        // (21 bytes per source block) eats into the size budget, and the
        // file count is derived from the pow2 series unless -n fixes it
        let sourceblockcount: u64 = sizes.iter().map(|sz| sz.div_ceil(blocksize)).sum();
        let largestfilesize: u64 = sizes.iter().copied().max().unwrap_or(0);
        let overhead_per_file = sourceblockcount * 21;
        let packet_size = blocksize + 70;
        let filecount = if args.recoveryfilecount > 0 {
            args.recoveryfilecount
        } else {
            let est_overhead = 15u64.saturating_mul(overhead_per_file);
            let est = if est_overhead > args.redundancysize {
                1u64
            } else {
                (args.redundancysize - est_overhead) / packet_size
            };
            match turbo_recovery_filecount(args.scheme, est, largestfilesize, blocksize) {
                Ok(fc) => fc,
                Err(msg) => {
                    eprintln!("{}", msg);
                    return ExitCode::from(E_INVALID_ARGS);
                }
            }
        };
        let overhead = u64::from(filecount).saturating_mul(overhead_per_file);
        let count = if overhead > args.redundancysize {
            1u64
        } else {
            (args.redundancysize - overhead) / packet_size
        };
        if count > 65536 {
            eprintln!("Too many recovery blocks requested.");
            return ExitCode::from(E_INVALID_ARGS);
        }
        if u64::from(args.firstblock) + count >= 65536 {
            eprintln!("First recovery block number is too high.");
            return ExitCode::from(E_INVALID_ARGS);
        }
        resolved_count = Some(count as u32);
        // the filecount turbo derives also shapes the volume layout
        if args.recoveryfilecount == 0 && count > 0 {
            let per_file = (count as u32).div_ceil(filecount).max(1);
            pargv.push("-p".into());
            pargv.push(format!("{}", per_file));
        }
    }
    if let Some(count) = resolved_count {
        pargv.push("-r".into());
        pargv.push(format!("{}", count));
    } else {
        // explicit or default percent redundancy (par2cmdline default 5%)
        let pct = if args.redundancy_set {
            args.redundancy
        } else {
            5
        };
        pargv.push("-r".into());
        pargv.push(format!("{}%", pct));
    }

    // file count limiting: approximate via slices-per-file whenever the
    // exact recovery count is known (explicit -c or resolved -rk/-rm/-rg)
    if args.recoveryfilecount > 0 {
        if let Some(count) = resolved_count {
            let per_file = count.div_ceil(args.recoveryfilecount).max(1);
            pargv.push("-p".into());
            pargv.push(format!("{}", per_file));
        }
    }

    pargv.push("--".into());
    pargv.extend(files);

    let cfg = match parpar::args::parse_cli(&pargv) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", e);
            return ExitCode::from(E_INVALID_ARGS);
        }
    };
    if cfg.early.is_some() {
        return ExitCode::from(E_INVALID_ARGS);
    }
    match parpar::creation::run(cfg) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", e);
            ExitCode::from(E_FILE_IO_ERROR)
        }
    }
}

/// Port of par2cmdline's ComputeRecoveryFileCount (libpar2.cpp): how many
/// recovery volumes a given recovery block count is spread over, per scheme.
fn turbo_recovery_filecount(
    scheme: RecoveryScheme,
    recoveryblockcount: u64,
    largestfilesize: u64,
    blocksize: u64,
) -> Result<u32, String> {
    if recoveryblockcount == 0 {
        return Ok(0);
    }
    match scheme {
        RecoveryScheme::Uniform | RecoveryScheme::Variable => {
            // roughly log2(blockcount): one file per bit
            let mut fc: u32 = 0;
            let mut blocks = recoveryblockcount;
            while blocks > 0 {
                fc += 1;
                blocks >>= 1;
            }
            if u64::from(fc) > recoveryblockcount {
                return Err("Too many recovery files specified.".into());
            }
            Ok(fc)
        }
        RecoveryScheme::Limited => {
            // no file holds more blocks than reconstructing the largest
            // source file takes; the rest is distributed exponentially
            let largest = largestfilesize.div_ceil(blocksize).max(1);
            let mut whole = recoveryblockcount / largest;
            whole = if whole >= 1 { whole - 1 } else { 0 };
            let extra = recoveryblockcount - whole * largest;
            let mut fc = whole as u32;
            let mut blocks = extra;
            while blocks > 0 {
                fc += 1;
                blocks >>= 1;
            }
            Ok(fc)
        }
    }
}

fn resolve_in_base(base: &Path, f: &str) -> PathBuf {
    let p = PathBuf::from(f);
    if p.is_absolute() {
        p
    } else {
        base.join(p)
    }
}

// ---------------- verify / repair ----------------

fn run_verify(args: &CompatArgs, repair: bool) -> ExitCode {
    let quiet = args.noise <= Noise::Quiet;
    let silent = args.noise == Noise::Silent;
    let par2_path = PathBuf::from(&args.parfilename);
    let base_dir = effective_basepath(args);

    let mut set_files = gather_set_files(&par2_path);
    // canonical `par2 repair *.par2` usage: any extra file with .par2 in
    // its name is an additional packet source, exactly like par2cmdline's
    // LoadPacketsFromExtraFiles
    let base_for_extras = effective_basepath(args);
    for f in &args.extrafiles {
        if f.contains(".par2") || f.contains(".PAR2") {
            let p = resolve_in_base(&base_for_extras, f);
            if p.exists() && !set_files.contains(&p) {
                set_files.push(p);
            }
        }
    }
    if !par2_path.exists() {
        eprintln!("Cannot open {}", args.parfilename);
        return ExitCode::from(E_FILE_IO_ERROR);
    }
    let progress = Arc::new(CliProgress::new(!quiet));
    let mut load_cb = {
        let progress = Arc::clone(&progress);
        move |ev| match ev {
            packets::LoadProgress::FileStart { path, total_bytes } => {
                if !silent {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.to_string_lossy().into_owned());
                    println!("Loading \"{}\".", name);
                }
                progress.start_phase("Loading: ", total_bytes);
            }
            packets::LoadProgress::Bytes(n) => progress.add(n),
            packets::LoadProgress::FileDone {
                packets,
                recovery_packets,
                ..
            } => {
                progress.finish();
                if !quiet {
                    if packets > 0 {
                        print!("Loaded {} new packets", packets);
                        if recovery_packets > 0 {
                            print!(" including {} recovery blocks", recovery_packets);
                        }
                        println!();
                    } else {
                        println!("No new packets found");
                    }
                }
            }
        }
    };
    // repair validates recovery packet checksums so bitrotted slices are
    // excluded before inversion; verify-only skips that read
    let set = match packets::load_set_opt_with_progress(&set_files, repair, Some(&mut load_cb)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("failed to load {}: {}", args.parfilename, e);
            return ExitCode::from(E_INSUFFICIENT_CRITICAL);
        }
    };

    // scan targets: explicitly listed extra files plus everything in the
    // base directory tree that is not a par2 file
    let mut scan_extra = gather_scan_files(&base_dir, &set_files);
    for f in &args.extrafiles {
        if f.contains(".par2") || f.contains(".PAR2") {
            continue;
        }
        let p = resolve_in_base(&base_dir, f);
        if p.exists() && !scan_extra.contains(&p) {
            scan_extra.push(p);
        }
    }

    if !quiet {
        let data_blocks: usize = set
            .main_file_ids
            .iter()
            .filter_map(|id| set.ifsc.get(id))
            .map(|ifsc| ifsc.entries.len())
            .sum();
        let data_size: u64 = set
            .main_file_ids
            .iter()
            .filter_map(|id| set.files.get(id))
            .map(|desc| desc.size)
            .sum();
        println!(
            "\nThere are {} recoverable files and 0 other files.",
            set.main_file_ids.len()
        );
        println!("The block size used was {} bytes.", set.slice_size);
        println!("There are a total of {} data blocks.", data_blocks);
        println!("The total size of the data files is {} bytes.", data_size);
    }

    if !quiet {
        println!("\nVerifying source files:");
        if args.noise >= Noise::Verbose {
            println!(
                "Data hash method: {}\nMD5/CRC32 method: {}",
                parpar_hasher::inhash_method_name(),
                parpar_hasher::scanhash_method_name()
            );
        }
        println!();
    }
    let progress_cb = {
        let progress = Arc::clone(&progress);
        move |ev| progress.verify_event(ev)
    };
    let max_workers = args.threads.map(|t| t as usize);
    let verify_progress: Option<&(dyn Fn(VerifyProgress) + Sync)> =
        if quiet { None } else { Some(&progress_cb) };
    let verification_result = verify_set_with_progress(
        &set,
        &base_dir,
        &scan_extra,
        max_workers,
        args.io_profile,
        verify_progress,
    );
    progress.finish();
    let verification = match verification_result {
        Ok(v) => v,
        Err(e) => {
            eprintln!("scan failed: {}", e);
            return ExitCode::from(E_FILE_IO_ERROR);
        }
    };
    if !silent {
        for name in &set.inconsistent_files {
            eprintln!(
                "{} discarded: inconsistent with the recovery set, repair will not be possible.",
                name
            );
        }
        for (path, err) in &verification.scan_errors {
            eprintln!("Could not scan {}: {}", path.display(), err);
        }
    }

    if !silent {
        for fv in &verification.files {
            print_target_status(fv);
        }
    }

    if !repair {
        return report_verify(&verification, &set, silent, &set_files, args.purge);
    }

    // repair
    if !verification.repair_needed() {
        if !silent {
            println!("All files are correct, repair is not required.");
        }
        if args.purge {
            purge_files(&set_files);
        }
        return ExitCode::SUCCESS;
    }
    let verification_owned;
    let verification = if args.rename_only {
        // rename-only mode: files whose data is fully present somewhere get
        // their displaced blocks copied back into place; files with truly
        // missing slices are skipped entirely (no reconstruction)
        verification_owned = parpar::repair::filter_rename_only(&verification);
        &verification_owned
    } else {
        &verification
    };
    if args.rename_only && !verification.repair_needed() {
        if !quiet {
            println!("Nothing to rename.");
        }
        return ExitCode::SUCCESS;
    }
    let repair_cb = {
        let progress = Arc::clone(&progress);
        move |ev| match ev {
            RepairProgress::StartProcessing {
                total_bytes,
                reconstructing,
            } => {
                if !silent {
                    println!();
                }
                progress.start_phase(
                    if reconstructing {
                        "Repairing: "
                    } else {
                        "Processing: "
                    },
                    total_bytes,
                );
            }
            RepairProgress::StartVerify { total_bytes } => {
                progress.finish();
                if !silent {
                    println!("\nVerifying repaired files:\n");
                }
                progress.start_phase("Scanning: ", total_bytes);
            }
            RepairProgress::Bytes(n) => progress.add(n),
        }
    };
    // Repair phase transitions also carry status output ("Verifying
    // repaired files"), so this callback stays connected even when the
    // byte meter itself is hidden in quiet mode.
    let repair_result = repair_set_with_progress(
        &set,
        verification,
        &base_dir,
        max_workers,
        args.io_profile,
        Some(&repair_cb),
    );
    progress.finish();
    match repair_result {
        Ok(report) => {
            if report.files_repaired.is_empty() && verification.missing_slices > 0 {
                if !silent {
                    eprintln!("Repair could not complete: files still missing data.");
                }
                return ExitCode::from(E_REPAIR_FAILED);
            }
            if !quiet {
                for f in &report.files_repaired {
                    println!("Repaired: {}", f);
                }
            }
            if !silent {
                println!(
                    "Repair complete: {} blocks reconstructed, {} blocks copied.",
                    report.blocks_reconstructed, report.blocks_copied
                );
            }
            if args.purge {
                purge_files(&set_files);
            }
            ExitCode::SUCCESS
        }
        Err(RepairError::InsufficientRecovery { needed, available }) => {
            if !silent {
                eprintln!(
                    "Repair not possible: {} blocks missing but only {} recovery blocks available.",
                    needed, available
                );
            }
            ExitCode::from(E_REPAIR_NOT_POSSIBLE)
        }
        Err(e) => {
            if !silent {
                eprintln!("Repair failed: {}", e);
            }
            ExitCode::from(E_REPAIR_FAILED)
        }
    }
}

fn print_target_status(fv: &FileVerification) {
    if fv.status == FileStatus::Complete {
        println!("Target: \"{}\" - found.", fv.name);
    } else if !fv.target_exists {
        println!("Target: \"{}\" - missing.", fv.name);
    } else {
        println!(
            "Target: \"{}\" - damaged. Found {} of {} data blocks.",
            fv.name,
            fv.found_count(),
            fv.slices.len()
        );
    }
}

/// Verify reporting with par2cmdline exit codes: 0 when correct, 1 when
/// repairable damage exists, 2 when damage exceeds available recovery.
fn report_verify(
    v: &VerificationResult,
    set: &packets::Par2Set,
    silent: bool,
    set_files: &[PathBuf],
    purge: bool,
) -> ExitCode {
    let damaged = v.files.iter().any(|f| f.status != FileStatus::Complete);
    if !damaged {
        if !silent {
            println!("All files are correct, repair is not required.");
        }
        if purge {
            purge_files(set_files);
        }
        return ExitCode::SUCCESS;
    }
    // repairability: distinct recovery exponents vs missing, matching the
    // repair engine - duplicate packets of the same exponent across volumes
    // are redundant copies, not additional reconstruction power. displaced
    // slices never need reconstruction.
    let available = {
        let mut exps: Vec<u16> = set.recovery.iter().map(|r| r.exponent).collect();
        exps.sort_unstable();
        exps.dedup();
        exps.len() as u64
    };
    if !silent {
        println!(
            "{} slice(s) missing, {} displaced, {} recovery slice(s) available.",
            v.missing_slices, v.displaced_slices, available
        );
    }
    if v.missing_slices <= available {
        ExitCode::from(E_REPAIR_POSSIBLE)
    } else {
        ExitCode::from(E_REPAIR_NOT_POSSIBLE)
    }
}

/// par2cmdline -p: remove the PAR2 files after successful verification or
/// repair. Backup files (.1/.bak style) are a par2cmdline-legacy concept we
/// never create, so only the recovery set itself is purged.
fn purge_files(set_files: &[PathBuf]) {
    for f in set_files {
        let _ = std::fs::remove_file(f);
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

/// All regular files under `dir` (non-recursive for the top level plus one
/// level of subdirectories, matching typical par2 scan expectations) that do
/// not belong to the par2 set itself.
fn gather_scan_files(dir: &Path, set_files: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let canonical_set: Vec<PathBuf> = set_files
        .iter()
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .collect();
    scan_dir_recursive(dir, 0, &canonical_set, &mut out);
    out.sort();
    out
}

fn scan_dir_recursive(d: &Path, depth: u32, canonical_set: &[PathBuf], out: &mut Vec<PathBuf>) {
    if let Ok(rd) = std::fs::read_dir(d) {
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() && depth < 8 {
                scan_dir_recursive(&p, depth + 1, canonical_set, out);
            } else if md.is_file() {
                let is_par2 = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.ends_with(".par2") || n.ends_with(".PAR2"))
                    .unwrap_or(false);
                if is_par2 {
                    continue;
                }
                if let Ok(c) = std::fs::canonicalize(&p) {
                    if canonical_set.contains(&c) {
                        continue;
                    }
                }
                out.push(p);
            }
        }
    }
}

/// Simple glob expansion for `*` and `?` in the final path component,
/// matching par2cmdline's FindFiles within the basepath directory.
fn expand_wildcard(base: &Path, pattern: &str) -> Vec<String> {
    let mut out = Vec::new();
    let p = PathBuf::from(pattern);
    let (dir_part, name_pat) = match p.file_name() {
        Some(n) => {
            let parent = p.parent().map(|x| x.to_path_buf()).unwrap_or_default();
            (parent, n.to_string_lossy().into_owned())
        }
        None => return out,
    };
    let scan = if dir_part.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(&dir_part)
    };
    let Ok(rd) = std::fs::read_dir(&scan) else {
        return out;
    };
    for e in rd.filter_map(|x| x.ok()) {
        let name = e.file_name().to_string_lossy().into_owned();
        if glob_match(&name_pat, &name) {
            if dir_part.as_os_str().is_empty() {
                out.push(name);
            } else {
                out.push(format!("{}/{}", dir_part.display(), name));
            }
        }
    }
    out.sort();
    out
}

fn glob_match(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = s.chars().collect();
    let (mut pi, mut si) = (0usize, 0usize);
    let (mut star, mut ss) = (usize::MAX, 0usize);
    while si < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = pi;
            ss = si;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            ss += 1;
            si = ss;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// par2cmdline's ComputeBlockSize for an explicit block count: sizes are
/// quantized to 4-byte units and binary-searched so the total block count
/// best approximates the target; degenerate cases fall back to 4 bytes.
fn turbo_blocksize_for_count(sizes: &[u64], blockcount: u64) -> u64 {
    let nfiles = sizes.len() as u64;
    if blockcount <= nfiles {
        // count cannot exceed one-block-per-file granularity: largest file
        // rounded up (par2cmdline uses this for blockcount == file count;
        // for smaller counts it errors, but the parser already rejects
        // blockcount < file count only loosely - clamp to the same shape)
        return (sizes.iter().copied().max().unwrap_or(0) + 3) & !3;
    }
    let totalsize: u64 = sizes.iter().map(|s| (s + 3) / 4).sum();
    if blockcount > totalsize {
        return 4;
    }
    let mut lower = totalsize / blockcount;
    let mut upper = (totalsize + blockcount - nfiles - 1) / (blockcount - nfiles);
    let units = |size: u64| -> u64 {
        sizes
            .iter()
            .map(|s| ((s + 3) / 4 + size.saturating_sub(1)) / size.max(1))
            .sum()
    };
    let mut count;
    // initial value never read: the loop's first statement always
    // overwrites it; kept for parity with the par2cmdline control flow
    #[allow(unused_assignments)]
    let mut size = lower;
    loop {
        size = (lower + upper) / 2;
        count = units(size);
        if count > blockcount {
            lower = size + 1;
            if lower >= upper {
                size = lower;
                count = units(size);
            }
        } else {
            upper = size;
        }
        if lower >= upper {
            break;
        }
    }
    let _ = count;
    (size.max(1)) * 4
}
