//! par2cmdline-compatible command line parsing.
//!
//! Faithful port of the option semantics in par2cmdline-turbo's
//! commandline.cpp: c/v/r commands or `argv[0]` dispatch, combined-value
//! flags (-s16384, -r10), @filelist expansion, `--` filename fencing, and
//! the same validation errors. Verbatim behavior matters because this
//! binary is a drop-in replacement driven by existing scripts.

use crate::io_profile::IoProfile;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// par2cmdline operation mode.
pub enum Operation {
    /// Create recovery volumes (par2 c).
    Create,
    /// Verify files against a recovery set (par2 v).
    Verify,
    /// Verify and repair files (par2 r).
    Repair,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
/// Output verbosity level (-q/-v flags).
pub enum Noise {
    /// No output at all (-qq).
    Silent,
    /// Errors and summary only (-q).
    Quiet,
    /// Default output level.
    Normal,
    /// Verbose output (-v).
    Verbose,
    /// Debug output (-vv).
    Debug,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Volume size distribution scheme.
pub enum RecoveryScheme {
    /// Variable pow2-ish increasing volume sizes (default).
    Variable, // default: pow2-ish increasing volume sizes
    /// Uniform recovery file sizes (-u).
    Uniform, // -u
    /// Limit size of recovery files (-l).
    Limited, // -l
}

#[derive(Debug, Clone)]
/// Parsed par2cmdline-compatible command line.
pub struct CompatArgs {
    /// Operation mode.
    pub operation: Operation,
    /// Output verbosity.
    pub noise: Noise,
    /// Path of the main .par2 file.
    pub parfilename: String,
    /// Additional input files/directories given positionally.
    pub extrafiles: Vec<String>,
    /// Base directory override (-B).
    pub basepath: Option<String>,
    /// Memory limit in MiB (-m).
    pub memory_mb: u64,
    /// Number of threads used for main processing (-t); None when not given.
    pub threads: Option<u32>,
    /// Number of files hashed in parallel (-T); None when not given.
    pub filethreads: Option<u32>,
    // verify/repair
    /// Purge backup files and par files on successful recovery or when no recovery is needed (-p).
    pub purge: bool,
    /// Rename-only mode: skip files that are not perfect matches (-O).
    pub rename_only: bool,
    /// Data skipping: find badly mispositioned data blocks (-N).
    pub skip_data: bool,
    /// Skip leeway: distance +/- from the expected block position (-S, default 64).
    pub skip_leaway: u64,
    // create
    /// Requested block count (-b).
    pub blockcount: u32,
    /// Whether -b was explicitly given.
    pub blockcount_set: bool,
    /// Override block size in bytes (-s).
    pub blocksize: u64,
    /// Redundancy percent (-r).
    pub redundancy: u32,
    /// Absolute redundancy size in bytes (-r with size suffix).
    pub redundancysize: u64,
    /// Whether any -r form was explicitly given.
    pub redundancy_set: bool,
    /// Exact recovery block count (-c).
    pub recoveryblockcount: u32,
    /// Whether -c was explicitly given.
    pub recoveryblockcount_set: bool,
    /// First recovery block number (-f, default 0).
    pub firstblock: u32,
    /// Volume size distribution scheme.
    pub scheme: RecoveryScheme,
    /// Exact recovery file count (-n, 1-31); 0 = automatic.
    pub recoveryfilecount: u32,
    /// Recurse into subdirectories (-R).
    pub recurse: bool,
    /// parpar-rs extension: allow the slice size to scale up automatically
    /// when an explicitly small block size would exceed the 32768-block ceiling.
    pub auto_slice_size: bool,
    /// parpar-rs extension: storage IO policy; `auto` detects the storage
    /// backing the input data.
    pub io_profile: IoProfile,
}

/// Determine the operation from the invocation program name
/// (par2create/par2verify/par2repair), matching commandline.cpp's
/// case-insensitive comparison with .exe stripping.
pub fn op_from_argv0(argv0: &str) -> Option<Operation> {
    let name = Path::new(argv0)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| argv0.to_string());
    let mut name = name.as_str();
    if name.len() > 4 && name.to_ascii_lowercase().ends_with(".exe") {
        name = &name[..name.len() - 4];
    }
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "par2create" => Some(Operation::Create),
        "par2verify" => Some(Operation::Verify),
        "par2repair" => Some(Operation::Repair),
        _ => None,
    }
}

/// Result of parsing the command line.
pub enum ParseOutcome {
    /// Parse succeeded; run the operation.
    Run(Box<CompatArgs>),
    /// Print help text and exit 0.
    Help(String),
    /// Print short version banner and exit 0.
    Version,
    /// Print full version info and exit 0.
    VersionFull,
    /// Print the error and exit nonzero.
    Error(String),
}

/// Parse par2cmdline-style arguments. `args` excludes `argv[0]`; the operation
/// may already be fixed by `argv[0]` dispatch.
pub fn parse(argv0_op: Option<Operation>, args: &[String]) -> ParseOutcome {
    let mut args: Vec<String> = args.to_vec();
    // early -h/-V/-VV only when it is the first argument (par2cmdline quirk)
    if let Some(first) = args.first() {
        match first.as_str() {
            "-h" | "--help" => return ParseOutcome::Help(usage_text()),
            "-V" | "--version" => return ParseOutcome::Version,
            "-VV" => return ParseOutcome::VersionFull,
            _ => {}
        }
    }

    let mut operation = argv0_op;
    if operation.is_none() {
        if args.is_empty() {
            return ParseOutcome::Error("Not enough command line arguments.".into());
        }
        let first = args[0].clone();
        let lower = first.to_ascii_lowercase();
        let op = match lower.as_str() {
            "c" | "create" => Some(Operation::Create),
            "v" | "verify" => Some(Operation::Verify),
            "r" | "repair" => Some(Operation::Repair),
            _ => None,
        };
        match op {
            Some(o) => {
                operation = Some(o);
                args.remove(0);
            }
            None => return ParseOutcome::Error(format!("Invalid operation specified: {}", first)),
        }
    }
    let operation = operation.unwrap();

    let mut out = CompatArgs {
        operation,
        noise: Noise::Normal,
        parfilename: String::new(),
        extrafiles: Vec::new(),
        basepath: None,
        memory_mb: 0,
        threads: None,
        filethreads: None,
        purge: false,
        rename_only: false,
        skip_data: false,
        skip_leaway: 64,
        blockcount: 2000,
        blockcount_set: false,
        blocksize: 0,
        redundancy: 0,
        redundancysize: 0,
        redundancy_set: false,
        recoveryblockcount: 0,
        recoveryblockcount_set: false,
        firstblock: 0,
        scheme: RecoveryScheme::Variable,
        recoveryfilecount: 0,
        recurse: false,
        auto_slice_size: false,
        io_profile: IoProfile::Auto,
    };

    let mut blockcount_set = false;
    let mut noise_adj: i32 = 0;
    let mut options = true;
    let mut idx = 0;
    // expand @filelist arguments inline first; par2cmdline handles them
    // position-independently, and every listed entry is a source file
    let mut expanded: Vec<String> = Vec::new();
    for a in &args {
        if a.starts_with('@') && !a.starts_with("-@") {
            match read_filelist(&a[1..]) {
                Ok(list) => expanded.extend(list),
                Err(e) => return ParseOutcome::Error(e),
            }
        } else {
            expanded.push(a.clone());
        }
    }
    let args = expanded;

    while idx < args.len() {
        let a = args[idx].clone();
        if options && a == "--" {
            options = false;
            idx += 1;
            continue;
        }
        if options && a == "--auto-slice-size" {
            if operation != Operation::Create {
                return ParseOutcome::Error(
                    "Cannot specify auto slice sizing unless creating.".into(),
                );
            }
            out.auto_slice_size = true;
            idx += 1;
            continue;
        }
        if options && (a == "--io-profile" || a.starts_with("--io-profile=")) {
            let val = if let Some(v) = a.strip_prefix("--io-profile=") {
                v.to_string()
            } else {
                idx += 1;
                if idx >= args.len() {
                    return ParseOutcome::Error("Invalid io-profile option: --io-profile".into());
                }
                args[idx].clone()
            };
            match IoProfile::parse(&val) {
                Some(p) => out.io_profile = p,
                None => return ParseOutcome::Error(format!("Invalid io-profile option: {}", val)),
            }
            idx += 1;
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 {
            let body = &a[1..];
            let flag = body.chars().next().unwrap();
            let val = &body[flag.len_utf8()..];
            match flag {
                'a' => {
                    if val.is_empty() {
                        idx += 1;
                        if idx >= args.len() {
                            return ParseOutcome::Error("failed to set the main par file".into());
                        }
                        out.parfilename = args[idx].clone();
                    } else {
                        out.parfilename = val.to_string();
                    }
                }
                'B' => {
                    if val.is_empty() {
                        idx += 1;
                        if idx >= args.len() {
                            return ParseOutcome::Error(format!("Invalid option: {}", a));
                        }
                        out.basepath = Some(args[idx].clone());
                    } else {
                        out.basepath = Some(val.to_string());
                    }
                }
                'b' => {
                    if operation != Operation::Create {
                        return ParseOutcome::Error(
                            "Cannot specify block count unless creating.".into(),
                        );
                    }
                    if blockcount_set {
                        return ParseOutcome::Error("Cannot specify block count twice.".into());
                    }
                    if out.blocksize > 0 {
                        return ParseOutcome::Error(
                            "Cannot specify both block count and block size.".into(),
                        );
                    }
                    match parse_u32_strict(val) {
                        Some(n) if n > 0 && n <= 32768 => {
                            out.blockcount = n;
                            out.blockcount_set = true;
                            blockcount_set = true;
                        }
                        _ => {
                            return ParseOutcome::Error(format!(
                                "Invalid block count option: {}",
                                a
                            ))
                        }
                    }
                }
                's' => {
                    if operation != Operation::Create {
                        return ParseOutcome::Error(
                            "Cannot specify block size unless creating.".into(),
                        );
                    }
                    if out.blocksize > 0 {
                        return ParseOutcome::Error("Cannot specify block size twice.".into());
                    }
                    if blockcount_set {
                        return ParseOutcome::Error(
                            "Cannot specify both block count and block size.".into(),
                        );
                    }
                    match parse_u64_strict(val) {
                        Some(n) if n > 0 => {
                            if n % 4 != 0 {
                                return ParseOutcome::Error(
                                    "Block size must be a multiple of 4.".into(),
                                );
                            }
                            out.blocksize = n;
                        }
                        _ => {
                            return ParseOutcome::Error(format!("Invalid block size option: {}", a))
                        }
                    }
                }
                't' => match parse_u32_strict(val) {
                    Some(n) if n > 0 => out.threads = Some(n),
                    _ => return ParseOutcome::Error(format!("Invalid thread option: {}", a)),
                },
                'T' => match parse_u32_strict(val) {
                    Some(n) if n > 0 => out.filethreads = Some(n),
                    _ => return ParseOutcome::Error(format!("Invalid file-thread option: {}", a)),
                },
                'm' => match parse_u64_strict(val) {
                    Some(n) => out.memory_mb = n,
                    _ => return ParseOutcome::Error(format!("Invalid memory option: {}", a)),
                },
                'r' => {
                    if operation != Operation::Create {
                        return ParseOutcome::Error(
                            "Cannot specify redundancy unless creating.".into(),
                        );
                    }
                    if out.redundancy_set {
                        return ParseOutcome::Error("Cannot specify redundancy twice.".into());
                    }
                    if out.recoveryblockcount_set {
                        return ParseOutcome::Error(
                            "Cannot specify both redundancy and recovery block count.".into(),
                        );
                    }
                    if val.starts_with('k') || val.starts_with('m') || val.starts_with('g') {
                        let (mult, digits) = match val.chars().next().unwrap() {
                            'g' => (1024u64 * 1024 * 1024, &val[1..]),
                            'm' => (1024u64 * 1024, &val[1..]),
                            _ => (1024u64, &val[1..]),
                        };
                        match parse_u64_strict(digits) {
                            Some(n) => out.redundancysize = n.saturating_mul(mult),
                            None => {
                                return ParseOutcome::Error(format!(
                                    "Invalid redundancy option: {}",
                                    a
                                ))
                            }
                        }
                    } else {
                        match parse_u32_strict(val) {
                            Some(n) => {
                                if n == 0 && out.recoveryfilecount > 0 {
                                    return ParseOutcome::Error(
                                        "Cannot set redundancy to 0 and file count > 0".into(),
                                    );
                                }
                                out.redundancy = n;
                            }
                            None => {
                                return ParseOutcome::Error(format!(
                                    "Invalid redundancy option: {}",
                                    a
                                ))
                            }
                        }
                    }
                    out.redundancy_set = true;
                }
                'c' => {
                    if operation != Operation::Create {
                        return ParseOutcome::Error(
                            "Cannot specify recovery block count unless creating.".into(),
                        );
                    }
                    if out.recoveryblockcount_set {
                        return ParseOutcome::Error(
                            "Cannot specify recovery block count twice.".into(),
                        );
                    }
                    if out.redundancy_set {
                        return ParseOutcome::Error(
                            "Cannot specify both redundancy and recovery block count.".into(),
                        );
                    }
                    match parse_u32_strict(val) {
                        Some(n) if n <= 32768 => {
                            if n == 0 && out.recoveryfilecount > 0 {
                                return ParseOutcome::Error(
                                    "Cannot set recoveryblockcount to 0 and file count > 0".into(),
                                );
                            }
                            out.recoveryblockcount = n;
                            out.recoveryblockcount_set = true;
                        }
                        _ => {
                            return ParseOutcome::Error(format!(
                                "Invalid recoveryblockcount option: {}",
                                a
                            ))
                        }
                    }
                }
                'f' => {
                    if operation != Operation::Create {
                        return ParseOutcome::Error(
                            "Cannot specify first block number unless creating.".into(),
                        );
                    }
                    // par2cmdline treats bare `-f` as `-f0` (its digit loop
                    // simply never runs) and only rejects a second -f when the
                    // first was nonzero
                    if out.firstblock > 0 {
                        return ParseOutcome::Error(
                            "Cannot specify first block twice.".into(),
                        );
                    }
                    if val.is_empty() {
                        out.firstblock = 0;
                    } else {
                        match parse_u32_strict(val) {
                            Some(n) if n <= 32768 => out.firstblock = n,
                            _ => {
                                return ParseOutcome::Error(format!(
                                    "Invalid first block option: {}",
                                    a
                                ))
                            }
                        }
                    }
                }
                'u' => {
                    if operation != Operation::Create {
                        return ParseOutcome::Error(
                            "Cannot specify uniform files unless creating.".into(),
                        );
                    }
                    if !val.is_empty() {
                        return ParseOutcome::Error(format!("Invalid option: {}", a));
                    }
                    if out.scheme == RecoveryScheme::Limited {
                        return ParseOutcome::Error(
                            "Cannot specify both uniform and limited schemes.".into(),
                        );
                    }
                    out.scheme = RecoveryScheme::Uniform;
                }
                'l' => {
                    if operation != Operation::Create {
                        return ParseOutcome::Error(
                            "Cannot specify limited files unless creating.".into(),
                        );
                    }
                    if !val.is_empty() {
                        return ParseOutcome::Error(format!("Invalid option: {}", a));
                    }
                    if out.scheme == RecoveryScheme::Uniform {
                        return ParseOutcome::Error(
                            "Cannot specify both uniform and limited schemes.".into(),
                        );
                    }
                    out.scheme = RecoveryScheme::Limited;
                }
                'n' => {
                    if operation != Operation::Create {
                        return ParseOutcome::Error(
                            "Cannot specify recovery file count unless creating.".into(),
                        );
                    }
                    match parse_u32_strict(val) {
                        Some(n) if n >= 1 && n <= 31 => out.recoveryfilecount = n,
                        _ => {
                            return ParseOutcome::Error(format!(
                                "Invalid recovery file count option: {}",
                                a
                            ))
                        }
                    }
                }
                'R' => {
                    if operation != Operation::Create {
                        return ParseOutcome::Error(
                            "Cannot specify recursion unless creating.".into(),
                        );
                    }
                    if !val.is_empty() {
                        return ParseOutcome::Error(format!("Invalid option: {}", a));
                    }
                    out.recurse = true;
                }
                'p' => {
                    if operation == Operation::Create {
                        return ParseOutcome::Error(
                            "Cannot specify purge unless repairing or verifying.".into(),
                        );
                    }
                    out.purge = true;
                }
                'O' => {
                    if operation == Operation::Create {
                        return ParseOutcome::Error(
                            "Cannot specify rename-only unless repairing.".into(),
                        );
                    }
                    out.rename_only = true;
                }
                'N' => {
                    if operation == Operation::Create {
                        return ParseOutcome::Error(
                            "Cannot specify data skipping unless repairing.".into(),
                        );
                    }
                    out.skip_data = true;
                }
                'S' => match parse_u64_strict(val) {
                    Some(n) => out.skip_leaway = n,
                    _ => return ParseOutcome::Error(format!("Invalid skip leaway option: {}", a)),
                },
                'v' => {
                    if val.is_empty() || val == "v" {
                        noise_adj += 1;
                    } else {
                        return ParseOutcome::Error(format!("Invalid option: {}", a));
                    }
                }
                'q' => {
                    if val.is_empty() || val == "q" {
                        noise_adj -= 1;
                    } else {
                        return ParseOutcome::Error(format!("Invalid option: {}", a));
                    }
                }
                _ => {
                    return ParseOutcome::Error(format!("Invalid option specified: {}", a));
                }
            }
        } else if a == "--" {
            // lone -- after options mode ended is just a filename boundary;
            // treat as no-op like par2cmdline does when already in file mode
        } else {
            if out.parfilename.is_empty() {
                out.parfilename = a.clone();
            } else {
                out.extrafiles.push(a.clone());
            }
        }
        idx += 1;
    }

    // noise level resolution: -q -q = silent, -q = quiet, -v = verbose, -vv = debug
    out.noise = match noise_adj {
        i32::MIN..=-2 => Noise::Silent,
        -1 => Noise::Quiet,
        0 => Noise::Normal,
        1 => Noise::Verbose,
        _ => Noise::Debug,
    };

    if out.parfilename.is_empty() {
        return ParseOutcome::Error("You must specify a Recovery file.".into());
    }
    ParseOutcome::Run(Box::new(out))
}

fn parse_u32_strict(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn parse_u64_strict(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// @filelist expansion: LF-separated paths, one per line; bare `@` reads stdin.
fn read_filelist(spec: &str) -> Result<Vec<String>, String> {
    let content = if spec.is_empty() {
        let mut buf = String::new();
        use std::io::Read;
        std::io::stdin()
            .lock()
            .read_to_string(&mut buf)
            .map_err(|e| format!("Cannot read file list from stdin: {}", e))?;
        buf
    } else {
        std::fs::read_to_string(spec)
            .map_err(|e| format!("Cannot read file list {}: {}", spec, e))?
    };
    Ok(content
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

/// par2cmdline-compatible help text.
pub fn usage_text() -> String {
    "Usage:\n\
     \x20 par2 -h  : show this help\n\
     \x20 par2 -V  : show version\n\
     \x20 par2 -VV : show version and copyright\n\
     \n\
     \x20 par2 c(reate) [options] <PAR2 file> [files] : Create PAR2 files\n\
     \x20 par2 v(erify) [options] <PAR2 file> [files] : Verify files using PAR2 file\n\
     \x20 par2 r(epair) [options] <PAR2 file> [files] : Repair files using PAR2 files\n\
     \n\
     You may also leave out the \"c\", \"v\", and \"r\" commands by using \"par2create\",\n\
     \"par2verify\", or \"par2repair\" instead.\n\
     \n\
     Options: (all uses)\n\
     \x20 -a<file> : Set the main PAR2 archive name\n\
     \x20 -B<path> : Set the basepath to use as reference for the datafiles\n\
     \x20 -v [-v]  : Be more verbose\n\
     \x20 -q [-q]  : Be more quiet (-q -q gives silence)\n\
     \x20 -m<n>    : Memory (in MB) to use\n\
     \x20 -t<n>    : Number of threads used for main processing\n\
     \x20 -T<n>    : Number of files hashed in parallel\n\
     \x20 --io-profile=<auto|balanced|hdd|ssd>\n\
     \x20            : Storage IO policy (extension; auto = detect)\n\
     \x20 --       : Treat all following arguments as filenames\n\
     Options: (verify or repair)\n\
     \x20 -p       : Purge backup files and par files on successful recovery or\n\
     \x20            when no recovery is needed\n\
     \x20 -O       : Rename-only mode (skip files that are not perfect matches)\n\
     \x20 -N       : Data skipping (find badly mispositioned data blocks)\n\
     \x20 -S<n>    : Skip leaway (distance +/- from expected block position, default 64)\n\
     Options: (create)\n\
     \x20 -b<n>    : Set the Block-Count (default 2000)\n\
     \x20 -s<n>    : Set the Block-Size (don't use both -b and -s)\n\
     \x20 -r<n>    : Level of redundancy (%, default 5%)\n\
     \x20 -r<c><n> : Redundancy target size, <c>=g(iga),m(ega),k(ilo) bytes\n\
     \x20 -c<n>    : Recovery Block-Count (don't use both -r and -c)\n\
     \x20 -f<n>    : First Recovery-Block-Number (default 0)\n\
     \x20 -u       : Uniform recovery file sizes (default is variable)\n\
     \x20 -l       : Limit size of recovery files (don't use both -u and -l)\n\
     \x20 -n<n>    : Number of recovery files (max 31) (don't use both -n and -l)\n\
     \x20 -R       : Recurse into subdirectories\n\
     \x20 --auto-slice-size\n\
     \x20            : Automatically scale up a too-small block size (extension)\n\
     \x20  @       : Process a listing of files specified in text (file) input\n\
     \n\
     Example:\n\
     \x20  par2 repair *.par2\n"
        .to_string()
}

/// Resolve the effective base directory: explicit -B or the par2 file's parent.
pub fn effective_basepath(args: &CompatArgs) -> PathBuf {
    if let Some(b) = &args.basepath {
        let p = PathBuf::from(b);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    let parent = Path::new(&args.parfilename)
        .parent()
        .map(|p| p.to_path_buf())
        .filter(|p| !p.as_os_str().is_empty());
    parent.unwrap_or_else(|| PathBuf::from("."))
}
