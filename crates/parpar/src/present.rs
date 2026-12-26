//! CLI presentation: `bin/parpar.js`'s scanning/processing info text,
//! progress ticker, JSON event output and compute-info block.

use std::io::IsTerminal;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::compat;
use crate::pipeline::Progress;

/// f64 -> JSON value using JS number semantics (integral -> int).
pub fn jnum(n: f64) -> serde_json::Value {
    if n.fract() == 0.0 && n.abs() < 9.0e15 {
        serde_json::json!(n as i64)
    } else {
        serde_json::json!(n)
    }
}

/// Set when any write to stdout/stderr fails (EPIPE from a closed pipe).
/// Node surfaces this as an uncaught `Error: write EPIPE` which always
/// terminates the process with exit code 1 - but only after the async
/// stream error reaches the event loop, so output-file completion upstream
/// is timing-dependent. Rust completes generation deterministically and
/// reports the failure at exit, matching Node's invariant exit code.
static OUTPUT_WRITE_FAILED: AtomicBool = AtomicBool::new(false);

/// Whether any stdout/stderr write has failed (EPIPE) - decides the exit code.
pub fn output_write_failed() -> bool {
    OUTPUT_WRITE_FAILED.load(Ordering::Relaxed)
}

/// Record an output write result, flagging failure for the exit-code path.
pub fn note_write_failure<T>(r: std::io::Result<T>) {
    if r.is_err() {
        OUTPUT_WRITE_FAILED.store(true, Ordering::Relaxed);
    }
}

/// Write one line to stdout; unlike `println!` this never panics on EPIPE.
pub fn stdout_line(s: &str) {
    let mut h = std::io::stdout().lock();
    note_write_failure(h.write_all(s.as_bytes()).and_then(|_| h.write_all(b"\n")));
}

/// `print_json` - `{type, ...obj}` pretty printed to stdout.
pub fn print_json(t: &str, obj: serde_json::Map<String, serde_json::Value>) {
    let mut o = serde_json::Map::new();
    o.insert("type".into(), serde_json::json!(t));
    for (k, v) in obj {
        o.insert(k, v);
    }
    stdout_line(&serde_json::to_string_pretty(&serde_json::Value::Object(o)).unwrap());
}

/// `cliFormat(code, msg)` - ANSI only when stderr is a TTY.
pub fn cli_format(code: &str, msg: &str) -> String {
    if std::io::stderr().is_terminal() {
        format!("\x1b[{}m{}\x1b[0m", code, msg)
    } else {
        msg.to_string()
    }
}

/// `pluralDisp(n, unit, suffix)`.
fn plural_disp(n: f64, unit: &str, suffix: &str) -> String {
    if n == 1.0 {
        format!("{} {}", cli_format("1", "1"), unit)
    } else {
        format!("{} {}{}", cli_format("1", &js_num(n)), unit, suffix)
    }
}

fn size_disp(val: f64) -> String {
    cli_format("1", &friendly_size(val))
}

/// `friendlySize` from cliUtil.
pub fn friendly_size(mut s: f64) -> String {
    const UNITS: [&str; 7] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let mut i = 0;
    while i < UNITS.len() && s >= 10000.0 {
        s /= 1024.0;
        i += 1;
    }
    format!(
        "{} {}",
        js_num(compat::js_math_round(s * 100.0) / 100.0),
        // i can reach UNITS.len() on huge/inf inputs (JS prints
        // 'undefined'); clamp rather than index out of bounds
        UNITS[i.min(UNITS.len() - 1)]
    )
}

/// Estimated time remaining, compact form: `42s`, `2m05s`, `1h03m`.
pub fn format_eta(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}s", s)
    }
}

/// JS number -> display string (integer text when integral).
pub fn js_num(n: f64) -> String {
    // `n as i64` saturates for |n| > i64::MAX (integral f64 up to 1e21
    // still prints full digits in JS, and Rust's {} does the same)
    if n.fract() == 0.0 && n.abs() < i64::MAX as f64 {
        format!("{}", n as i64)
    } else {
        format!("{}", n)
    }
}

fn stderr_write(s: &str) {
    note_write_failure(std::io::stderr().lock().write_all(s.as_bytes()));
}

/// The `processing_info` text block printed before generation starts.
pub struct InfoFields {
    /// Slice size in bytes.
    pub slice_size: f64,
    /// Total input size in bytes.
    pub total_size: f64,
    /// Total input slice count.
    pub input_slices: f64,
    /// Number of input files.
    pub input_files: usize,
    /// Recovery slice count.
    pub recovery_slices: f64,
    /// Number of chunk passes.
    pub chunks: f64,
    /// Number of passes.
    pub passes: f64,
    /// Slices processed per pass.
    pub slices_per_pass: f64,
    /// Chunk size in bytes.
    pub chunk_size: f64,
    /// Read size per pass in bytes.
    pub read_size: f64,
    /// Read buffer count.
    pub read_buffers: f64,
    /// Recovery-buffer pool size.
    pub rec_data_size: f64,
    /// Total input chunks across all passes.
    pub input_chunks_total: f64,
    /// Input hasher method name.
    pub hash_in: String,
    /// Output hasher method name.
    pub hash_out: String,
    /// Output volume summaries.
    pub recovery_files: Vec<RecoveryFileInfo>,
}

/// One output volume in the processing-info display.
pub struct RecoveryFileInfo {
    /// Volume file name.
    pub name: String,
    /// Recovery slices carried by this volume.
    pub recovery_slices: i64,
    /// First recovery exponent in this volume.
    pub recovery_offset: i64,
    /// Volume size in bytes.
    pub total_size: f64,
}

/// `processing_info` JSON object.
pub fn print_processing_info_json(f: &InfoFields) {
    let mut o = serde_json::Map::new();
    o.insert("input_size".into(), jnum(f.total_size));
    o.insert("input_slices".into(), jnum(f.input_slices));
    o.insert("input_chunks".into(), jnum(f.input_chunks_total));
    o.insert("input_files".into(), jnum(f.input_files as f64));
    o.insert("recovery_slices".into(), jnum(f.recovery_slices));
    o.insert("slice_size".into(), jnum(f.slice_size));
    o.insert("passes".into(), jnum(f.passes));
    o.insert("subpasses".into(), jnum(f.chunks));
    o.insert("pass_slices".into(), jnum(f.slices_per_pass));
    o.insert("subpass_chunk_size".into(), jnum(f.chunk_size));
    o.insert("read_buffer_size".into(), jnum(f.read_size));
    o.insert("read_buffers".into(), jnum(f.read_buffers));
    o.insert("recovery_buffers".into(), jnum(f.rec_data_size));
    // JS rf.recoveryOffset is always undefined -> the key is omitted
    let rfs: Vec<serde_json::Value> = f
        .recovery_files
        .iter()
        .map(|rf| {
            serde_json::json!({
                "name": rf.name,
                "recovery_slices": rf.recovery_slices,
                "size": jnum(rf.total_size),
            })
        })
        .collect();
    o.insert("recovery_files".into(), serde_json::Value::Array(rfs));
    o.insert("hash_input_method".into(), serde_json::json!(f.hash_in));
    o.insert("hash_recovery_method".into(), serde_json::json!(f.hash_out));
    print_json("processing_info", o);
}

/// The text info block (JS lines ~788-813).
pub fn print_processing_info_text(f: &InfoFields) {
    if f.slice_size > 1024.0 * 1048576.0 {
        stderr_write(&format!(
            "{}: selected slice size ({}) is larger than 1GB, which is beyond what a number of PAR2 clients support. Consider increasing the number of slices or reducing the slice size so that it is under 1GB\n",
            cli_format("33", "Warning"),
            friendly_size(f.slice_size)
        ));
    } else if f.slice_size > 100.0 * 1e6 && f.total_size <= 32768.0 * 100.0 * 1e6 {
        stderr_write(&format!(
            "{}: selected slice size ({}) may be too large to be compatible with QuickPar\n",
            cli_format("33", "Warning"),
            friendly_size(f.slice_size)
        ));
    }
    stderr_write(&format!(
        "Input data        : {} ({} from {})\n",
        size_disp(f.total_size),
        plural_disp(f.input_slices, "slice", "s"),
        plural_disp(f.input_files as f64, "file", "s")
    ));
    if f.recovery_slices != 0.0 {
        stderr_write(&format!(
            "Recovery data     : {} ({})\n",
            size_disp(f.recovery_slices * f.slice_size),
            plural_disp(
                f.recovery_slices,
                &format!("* {} slice", size_disp(f.slice_size)),
                "s"
            )
        ));
        stderr_write(&format!(
            "Input pass(es)    : {}, processing {} per pass\n",
            cli_format("1", &js_num(f.chunks * f.passes)),
            plural_disp(
                f.slices_per_pass,
                &format!("* {} chunk", size_disp(f.chunk_size)),
                "s"
            )
        ));
    }
    stderr_write(&format!(
        "Read buffer size  : {} * max {}\n",
        size_disp(f.read_size),
        plural_disp(f.read_buffers, "buffer", "s")
    ));
    stderr_write(&format!(
        "Hash method       : {} (input){}\n",
        cli_format("1", &f.hash_in),
        if f.recovery_slices != 0.0 {
            format!(", {} (recovery)", cli_format("1", &f.hash_out))
        } else {
            String::new()
        }
    ));
}

/// `compute_info` (JSON) - printed on first 'begin_chunk_pass'.
pub fn print_compute_info_json(info: &parpar_backend::GfInfo, cpu_name: &str) {
    let cpu = match &info.cpu {
        Some(c) => serde_json::json!({
            "device_name": cpu_name.trim(),
            "threads": c.threads,
            "method": c.method_desc,
            "tile_size": c.chunk_size,
            "batch_slices": c.staging_size,
            "batches": c.staging_count,
            "slice_size": c.slice_mem,
            "recovery_slices": c.num_output_slices,
        }),
        None => serde_json::json!(null),
    };
    let ocl: Vec<serde_json::Value> = info
        .ocl
        .iter()
        .map(|d| {
            serde_json::json!({
                "device_name": d.device_name.trim(),
                "method": d.method_desc,
                "output_grouping": d.output_chunks,
                "tile_size": d.chunk_size,
                "batch_slices": d.staging_size,
                "batches": d.staging_count,
                "slice_size": d.slice_mem,
                "recovery_slices": d.num_output_slices,
            })
        })
        .collect();
    print_json(
        "compute_info",
        serde_json::json!({"cpu": cpu, "opencl": ocl})
            .as_object()
            .unwrap()
            .clone(),
    );
}

/// compute_info text block (JS lines ~898-917).
pub fn print_compute_info_text(
    info: &parpar_backend::GfInfo,
    cpu_name: &str,
    rec_data_size: f64,
    chunk_size: f64,
    proc_in_staging_buffer_count: f64,
) {
    if let Some(c) = &info.cpu {
        if c.threads != 0 {
            let mut name = cpu_name.trim().to_string();
            if name == "unknown" {
                name = "CPU".into();
            }
            stderr_write(&format!("\n{}\n", cli_format("4", &name)));
            stderr_write(&format!(
                "  Multiply method : {} with {} loop tiling, {}\n",
                cli_format("1", &c.method_desc),
                size_disp(c.chunk_size as f64),
                plural_disp(c.threads as f64, "thread", "s")
            ));
            stderr_write(&format!(
                "  Input batching  : {}, {}\n",
                plural_disp(c.staging_size as f64, "chunk", "s"),
                plural_disp(c.staging_count as f64, "batch", "es")
            ));
            let trans_mem =
                (rec_data_size * chunk_size).max(c.slice_mem as f64 * proc_in_staging_buffer_count);
            stderr_write(&format!(
                "  Memory Usage    : {} ({} + {} transfer buffer)\n",
                size_disp(c.slice_mem as f64 * c.num_output_slices as f64 + trans_mem),
                plural_disp(
                    c.num_output_slices as f64,
                    &format!("* {} chunk", size_disp(c.slice_mem as f64)),
                    "s"
                ),
                size_disp(trans_mem)
            ));
        } else {
            stderr_write(&format!(
                "Transfer Buffer   : {}\n",
                size_disp(rec_data_size * chunk_size)
            ));
        }
    } else {
        stderr_write(&format!(
            "Transfer Buffer   : {}\n",
            size_disp(rec_data_size * chunk_size)
        ));
    }
    for d in &info.ocl {
        stderr_write(&format!("\n{}\n", cli_format("4", d.device_name.trim())));
        stderr_write(&format!(
            "  Multiply method : {}, split into {} * {} workgroups\n",
            cli_format("1", &d.method_desc),
            cli_format("1", &js_num(d.output_chunks as f64)),
            size_disp(d.chunk_size as f64)
        ));
        stderr_write(&format!(
            "  Input batching  : {}, {}\n",
            plural_disp(d.staging_size as f64, "chunk", "s"),
            plural_disp(d.staging_count as f64, "batch", "es")
        ));
        stderr_write(&format!(
            "  Memory Usage    : {} ({})\n",
            size_disp(d.slice_mem as f64 * d.num_output_slices as f64),
            plural_disp(
                d.num_output_slices as f64,
                &format!("* {} chunk", size_disp(d.slice_mem as f64)),
                "s"
            )
        ));
    }
    stderr_write("\n");
}

/// Progress state updated by generation events (JS g.run callback's
/// counters) and sampled by the 200ms ticker.
#[derive(Default, Clone)]
pub struct ProgressState {
    /// Current generation phase label ("Calculating"/"Writing"/"Finalizing").
    pub current_state: String,
    /// Input slices processed, cumulative across the run.
    pub current_slice: f64,
    /// Fractional progress within the current input slice.
    pub current_slice_frac: f64,
    /// Slices processed in the current chunk pass.
    pub cur_pass_slice: u64,
    /// Recovery slices written so far.
    pub rec_slices_written: f64,
    /// Slice count of the most recently started recovery file.
    pub prg_last_rec_file_slices: f64,
    /// Write progress within the current recovery file, in slice units.
    pub rec_slices_written_frac: f64,
    /// last WritingFile's (recoverySlices, totalSize) for the pos frac
    pub cur_rf_slices: f64,
    /// Total byte size of the current recovery file.
    pub cur_rf_total: f64,
    /// Current pass index.
    pub pass: u32,
    /// Current chunk subpass index.
    pub subpass: u32,
    /// Whether the processing-info block has been printed.
    pub info_shown: bool,
    /// Input bytes handed to the processing pipeline, cumulative across
    /// passes. Sampled only by the ticker to calculate its displayed rate.
    pub input_bytes: u64,
    /// Index of the input file for the most recently processed slice.
    pub current_input_file: Option<usize>,
}

/// `Progress` event -> state counters (mirrors the JS callback).
impl ProgressState {
    /// Apply one generation event to the counters (mirrors the JS callback).
    pub fn on_event(&mut self, ev: &Progress) {
        match ev {
            Progress::BeginChunkPass(p, c, _) => {
                self.current_state = "Calculating".into();
                self.pass = *p;
                self.subpass = *c;
                self.current_input_file = None;
            }
            Progress::BeginPass(p) => {
                self.pass = *p;
            }
            Progress::ProcessingSlice(fidx, _, len) => {
                self.current_slice += 1.0;
                self.cur_pass_slice += 1;
                self.current_slice_frac = 0.0;
                self.input_bytes += len;
                self.current_input_file = Some(*fidx);
            }
            Progress::ProcessingSlicePart(frac) => {
                self.current_slice_frac = *frac;
            }
            Progress::ChunkPassWrite(_, _) | Progress::PassWrite(_) => {
                self.current_state = "Writing".into();
                self.current_input_file = None;
            }
            Progress::InputData(fidx, len) => {
                self.input_bytes += len;
                self.current_input_file = Some(*fidx);
            }
            Progress::WritingFile(_, _, rsl, ts) => {
                self.rec_slices_written += self.prg_last_rec_file_slices;
                self.prg_last_rec_file_slices = *rsl as f64;
                self.cur_rf_slices = *rsl as f64;
                self.cur_rf_total = *ts as f64;
                self.rec_slices_written_frac = 0.0;
            }
            Progress::WritingFilePos(_, pos) => {
                self.rec_slices_written_frac = if self.cur_rf_total != 0.0 {
                    (*pos as f64 / self.cur_rf_total) * self.cur_rf_slices
                } else {
                    0.0
                };
            }
            Progress::ChunkPassComplete(_, _) => {
                self.rec_slices_written += self.prg_last_rec_file_slices;
                self.prg_last_rec_file_slices = 0.0;
                self.rec_slices_written_frac = 0.0;
                self.cur_pass_slice = 0;
            }
            Progress::ClosingFiles => {
                self.current_state = "Finalizing".into();
                self.current_input_file = None;
            }
            _ => {}
        }
    }
}

/// Extra input-side information sampled by the normal progress tick. The
/// worker pipeline only updates counters; formatting and rate calculation
/// happen here, never in the read/compute hot path.
struct ProgressDetails<'a> {
    mb_per_sec: Option<f64>,
    file_name: Option<&'a str>,
}

const INPUT_RATE_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// Rolling window for the progress-rate used by the ETA estimate: longer
/// than the input-rate window since pass/write boundaries stall progress
/// briefly and a short window would zero the estimate out.
const ETA_RATE_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// Shared progress-ticker state.
pub struct Ticker {
    /// Counters shared with the generation driver.
    pub state: Arc<Mutex<ProgressState>>,
    /// Shutdown flag the ticker polls between ticks.
    pub stop: Arc<AtomicBool>,
    /// wakes the ticker out of its 200ms sleep so `stop` joins promptly
    /// (joining a sleeping ticker would otherwise add up to 200ms to
    /// every run; JS clearInterval has no such shutdown latency)
    wake: Arc<(Mutex<()>, std::sync::Condvar)>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Ticker {
    /// Start the 200ms ticker; `total_progress`/`hash_factor`/
    /// `write_factor_per_pass`/`input_slices` are the JS formula terms.
    /// `sink` is 'stderr'|'stdout'|'none' (JS --progress).
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        sink: String,
        json: bool,
        total_progress: f64,
        write_factor_per_pass: f64,
        hash_factor: f64,
        input_slices: f64,
        state: Arc<Mutex<ProgressState>>,
        input_files: Arc<Vec<String>>,
    ) -> Ticker {
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(()), std::sync::Condvar::new()));
        let st2 = state.clone();
        let stop2 = stop.clone();
        let wake2 = wake.clone();
        let handle = std::thread::spawn(move || {
            let mut input_samples = std::collections::VecDeque::with_capacity(32);
            input_samples.push_back((std::time::Instant::now(), 0u64));
            let mut progress_samples = std::collections::VecDeque::with_capacity(64);
            while !stop2.load(Ordering::Relaxed) {
                let (lock, cv) = &*wake2;
                let g = lock.lock().unwrap();
                let _ = cv
                    .wait_timeout(g, std::time::Duration::from_millis(200))
                    .unwrap();
                if stop2.load(Ordering::Relaxed) {
                    break;
                }
                // Snapshot under the lock, then format and write outside it.
                // Slow terminals/pipes must not block the processing thread
                // that updates these counters.
                let s = st2.lock().unwrap().clone();
                let mut current_progress = s.current_slice
                    + s.current_slice_frac
                    + (s.rec_slices_written + s.rec_slices_written_frac) * write_factor_per_pass;
                if s.pass == 0 && s.subpass == 0 {
                    current_progress += hash_factor * (s.current_slice + s.current_slice_frac);
                } else {
                    current_progress += hash_factor * input_slices;
                }
                let perc = (current_progress / total_progress * 10000.0).floor() / 100.0;
                let now = std::time::Instant::now();
                let input_bytes = s.input_bytes;
                input_samples.push_back((now, input_bytes));
                // Backend input batching can be coarse; a short rolling
                // window smooths those bursts without adding work outside
                // this ticker thread.
                while input_samples.len() > 1 {
                    let too_old = input_samples
                        .front()
                        .map(|(t, _)| now.duration_since(*t) > INPUT_RATE_WINDOW)
                        .unwrap_or(false);
                    if !too_old {
                        break;
                    }
                    input_samples.pop_front();
                }
                let (first_tick, first_bytes) = input_samples.front().copied().unwrap();
                let elapsed = now.duration_since(first_tick).as_secs_f64();
                let mb_per_sec = if elapsed > 0.0 {
                    input_bytes.saturating_sub(first_bytes) as f64 / elapsed / 1_000_000.0
                } else {
                    0.0
                };
                // ETA from the progress rate over a rolling window:
                // remaining work units / units-per-second. Computed here on
                // the tick only - the pipeline just updates counters.
                progress_samples.push_back((now, current_progress));
                while progress_samples.len() > 1 {
                    let too_old = progress_samples
                        .front()
                        .map(|(t, _)| now.duration_since(*t) > ETA_RATE_WINDOW)
                        .unwrap_or(false);
                    if !too_old {
                        break;
                    }
                    progress_samples.pop_front();
                }
                let eta_secs = progress_samples.front().and_then(|(t0, p0)| {
                    let span = now.duration_since(*t0).as_secs_f64();
                    let rate = (current_progress - p0) / span;
                    (span >= 1.0 && rate > 0.0)
                        .then(|| (total_progress - current_progress).max(0.0) / rate)
                });
                let details = if s.current_state == "Calculating" {
                    let file_name = s
                        .current_input_file
                        .and_then(|idx| input_files.get(idx).map(String::as_str));
                    Some(ProgressDetails {
                        mb_per_sec: Some(mb_per_sec),
                        file_name,
                    })
                } else {
                    None
                };
                write_progress_detail(
                    &sink,
                    json,
                    &s.current_state,
                    perc.min(99.99),
                    Some((s.pass, s.subpass, s.cur_pass_slice)),
                    details,
                    eta_secs,
                );
                drop(s);
            }
        });
        Ticker {
            state,
            stop,
            wake,
            handle: Some(handle),
        }
    }

    /// Signal shutdown and join the ticker thread.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _g = self.wake.0.lock().unwrap();
        self.wake.1.notify_one();
        drop(_g);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn format_progress_text(
    state: &str,
    percent: f64,
    details: Option<ProgressDetails<'_>>,
    eta_secs: Option<f64>,
    is_tty: bool,
) -> String {
    // JS: parts = pct.toLocaleString().match(/^([0-9]+)([.,][0-9]+)?$/);
    // parts[1]=lpad(int,3,' '), parts[2]=rpad(frac||'.',3,'0'),
    // state=rpad(state,18,' ')
    let pct_str = js_num(percent);
    let (int_part, frac_part) = match pct_str.split_once('.') {
        Some((i, f)) => (i.to_string(), format!(".{}", f)),
        None => (pct_str, ".".to_string()),
    };
    let int_part = format!("{:>3}", int_part);
    let frac_part = frac_part
        .chars()
        .chain(std::iter::repeat('0'))
        .take(3)
        .collect::<String>();
    let state = format!("{:<18}", state);
    let pct = format!("{}{}", int_part, frac_part);

    let mut suffix = String::new();
    if let Some(details) = details {
        if let Some(rate) = details.mb_per_sec {
            if rate.is_finite() {
                suffix.push_str(&format!("  {:.1} MB/s", rate.max(0.0)));
            }
        }
        if let Some(file_name) = details.file_name {
            if !file_name.is_empty() {
                suffix.push_str("  ");
                suffix.push_str(file_name);
            }
        }
    }
    if let Some(eta) = eta_secs {
        if eta.is_finite() {
            suffix.push_str(&format!("  ETA {}", format_eta(eta)));
        }
    }

    if is_tty {
        // Variable-length rate/file text needs an explicit erase, unlike
        // the original fixed-width percentage-only line.
        format!("\x1b[0G\x1b[0K{}: \x1b[1m{}%\x1b[0m{}", state, pct, suffix)
    } else {
        format!("{}: {}%{}\r", state, pct, suffix)
    }
}

fn write_progress_detail(
    sink: &str,
    json: bool,
    state: &str,
    percent: f64,
    extra: Option<(u32, u32, u64)>,
    details: Option<ProgressDetails<'_>>,
    eta_secs: Option<f64>,
) {
    if json {
        let mut o = serde_json::Map::new();
        o.insert("state".into(), serde_json::json!(state));
        o.insert("progress_percent".into(), jnum(percent));
        if let Some((pass, subpass, slice)) = extra {
            o.insert("pass".into(), serde_json::json!(pass));
            o.insert("subpass".into(), serde_json::json!(subpass));
            o.insert("slice".into(), serde_json::json!(slice));
        }
        if let Some(details) = details {
            if let Some(rate) = details.mb_per_sec {
                if rate.is_finite() {
                    o.insert(
                        "input_mb_per_sec".into(),
                        jnum((rate * 1000.0).round() / 1000.0),
                    );
                }
            }
            if let Some(file_name) = details.file_name {
                o.insert("file_name".into(), serde_json::json!(file_name));
            }
        }
        if let Some(eta) = eta_secs {
            if eta.is_finite() {
                o.insert("eta_seconds".into(), jnum((eta * 10.0).round() / 10.0));
            }
        }
        print_json("progress", o);
        return;
    }
    if sink != "stdout" && sink != "stderr" {
        return;
    }
    let is_tty = match sink {
        "stdout" => std::io::stdout().is_terminal(),
        _ => std::io::stderr().is_terminal(),
    };
    let line = format_progress_text(state, percent, details, eta_secs, is_tty);
    if sink == "stdout" {
        let mut h = std::io::stdout().lock();
        note_write_failure(h.write_all(line.as_bytes()).and_then(|_| h.flush()));
        return;
    }
    let mut h = std::io::stderr().lock();
    note_write_failure(h.write_all(line.as_bytes()).and_then(|_| h.flush()));
}

/// `writeProgress` - JSON event or 'State: NN.NN%\r'.
pub fn write_progress(
    sink: &str,
    json: bool,
    state: &str,
    percent: f64,
    extra: Option<(u32, u32, u64)>,
) {
    write_progress_detail(sink, json, state, percent, extra, None, None);
}

#[cfg(test)]
mod tests {
    use super::{format_progress_text, ProgressDetails, ProgressState};
    use crate::pipeline::Progress;

    #[test]
    fn progress_text_preserves_legacy_format_without_details() {
        assert_eq!(
            format_progress_text("Calculating", 71.87, None, None, false),
            "Calculating       :  71.87%\r"
        );
        assert_eq!(
            format_progress_text("Finished", 100.0, None, None, false),
            "Finished          : 100.00%\r"
        );
    }

    #[test]
    fn progress_text_appends_rate_and_filename() {
        let details = ProgressDetails {
            mb_per_sec: Some(123.44),
            file_name: Some("dir/data.bin"),
        };
        assert_eq!(
            format_progress_text("Calculating", 71.87, Some(details), None, false),
            "Calculating       :  71.87%  123.4 MB/s  dir/data.bin\r"
        );
    }

    #[test]
    fn progress_text_appends_eta() {
        assert_eq!(
            format_progress_text("Writing", 42.0, None, Some(83.0), false),
            "Writing           :  42.00%  ETA 1m23s\r"
        );
        assert_eq!(
            format_progress_text("Calculating", 10.0, None, Some(3723.4), false),
            "Calculating       :  10.00%  ETA 1h02m\r"
        );
        // unknown / non-finite estimates stay hidden
        assert_eq!(
            format_progress_text("Calculating", 0.0, None, Some(f64::INFINITY), false),
            "Calculating       :   0.00%\r"
        );
    }

    #[test]
    fn format_eta_compact_units() {
        assert_eq!(super::format_eta(45.4), "45s");
        assert_eq!(super::format_eta(83.0), "1m23s");
        assert_eq!(super::format_eta(3723.0), "1h02m");
        assert_eq!(super::format_eta(-3.0), "0s");
    }

    #[test]
    fn slice_events_update_input_rate_counters_and_current_file() {
        let mut state = ProgressState::default();
        state.on_event(&Progress::ProcessingSlice(2, 7, 4096));
        assert_eq!(state.input_bytes, 4096);
        assert_eq!(state.current_input_file, Some(2));
        state.on_event(&Progress::InputData(1, 128));
        assert_eq!(state.input_bytes, 4224);
        assert_eq!(state.current_input_file, Some(1));
        state.on_event(&Progress::PassWrite(0));
        assert_eq!(state.current_input_file, None);
    }
}
