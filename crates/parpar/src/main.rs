//! parpar - high performance PAR2 creation tool (Rust port).
//!
//! Phase 1a: the full argument parser + option post-processing is wired in;
//! help/version/opencl-list and all parse errors match the JS CLI. The
//! generation pipeline lands in Phase 1f. `parpar selftest` exercises the
//! FFI backend end-to-end (GF round-trip + hashers).

// mimalloc consistently outperforms both musl's malloc (which routes big
// allocations through mmap/munmap syscalls, re-zeroing pages every time) and
// glibc's for this workload's large-buffer churn in the staging and output
// paths.
// mimalloc relies on lock-free internals that deadlock under the libatomic
// emulated-atomic path on cores without native 64-bit atomics (ARMv5:
// mi_process_init's once-lock is never released). Fall back to the system
// allocator there.
#[cfg(target_has_atomic = "64")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use parpar::args::{self, EarlyExit};
use parpar::compat;
use parpar_backend::*;
use std::io::IsTerminal;
use std::io::Write;

const HELP_SHORT: &str = include_str!("../help.txt");
const HELP_FULL: &str = include_str!("../help-full.txt");

/// JS `console.error` writes the message + '\n' to stderr.
fn stderr_line(s: &str) {
    let mut e = std::io::stderr().lock();
    parpar::present::note_write_failure(e.write_all(s.as_bytes()).and_then(|_| e.write_all(b"\n")));
}

/// Process exit funnel for success paths. If any stdout/stderr write
/// failed (EPIPE from a closed pipe reader), Node surfaces an uncaught
/// `Error: write EPIPE` that always exits 1; the exact crash timing - and
/// hence how much generation completes upstream - is inherently racy. Rust
/// completes the work deterministically, then adopts Node's invariant exit
/// code and the error's message body.
fn exit_out(code: i32) -> ! {
    if code == 0 && parpar::present::output_write_failed() {
        stderr_line("Error: write EPIPE");
        std::process::exit(1);
    }
    std::process::exit(code);
}

/// cliFormat: `code` styling only when stderr is a TTY.
fn cli_format(code: &str, msg: &str) -> String {
    if std::io::stderr().is_terminal() {
        format!("\x1b[{}m{}\x1b[0m", code, msg)
    } else {
        msg.to_string()
    }
}

/// JS `error()` - message, usage hint, exit 1.
fn cli_error(msg: &str) -> ! {
    stderr_line(msg);
    stderr_line(&format!(
        "Enter `{}` or `{}` for usage information",
        cli_format("1", "parpar --help"),
        cli_format("1", "parpar --help-full")
    ));
    std::process::exit(1);
}

/// JSON.stringify(obj, null, 2) - serde_json's pretty printer uses the same
/// 2-space layout; `preserve_order` keeps JS insertion order in objects.
fn json_pretty(v: serde_json::Value) -> String {
    serde_json::to_string_pretty(&v).unwrap()
}

/// JS number -> string, covering the cases needed for our payload dumps.
fn js_num_string(n: f64) -> String {
    if n.is_nan() || n.is_infinite() {
        return "null".into();
    }
    if n.fract() == 0.0 && n.abs() < i64::MAX as f64 {
        format!("{}", n as i64)
    } else {
        format!("{}", n)
    }
}

fn os_arg(s: &std::ffi::OsString) -> String {
    // Node decodes argv as UTF-8 with U+FFFD replacement - lossy conversion
    // is the closest equivalent
    s.to_string_lossy().into_owned()
}

/// Node.js raises the soft RLIMIT_NOFILE at process startup (binary-searching
/// when the hard limit is unlimited). The CLI inherits dozens to thousands of
/// concurrently open recovery volumes from the reference design, so mirror
/// that initialization exactly on POSIX targets.
#[cfg(unix)]
fn raise_fd_limit() {
    unsafe {
        let mut lim: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) != 0 || lim.rlim_cur == lim.rlim_max {
            return;
        }
        let mut min = lim.rlim_cur;
        let mut max: libc::rlim_t = 1 << 20;
        if lim.rlim_max != libc::RLIM_INFINITY {
            min = lim.rlim_max;
            max = lim.rlim_max;
        }
        loop {
            lim.rlim_cur = min + (max - min) / 2;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &lim) != 0 {
                max = lim.rlim_cur;
            } else {
                min = lim.rlim_cur;
            }
            if min + 1 >= max {
                break;
            }
        }
    }
}

/// Node ignores SIGXFSZ during platform init (libuv/src/unix/process.c
/// uv__process_init or node::PlatformInit) so that hitting RLIMIT_FSIZE
/// surfaces as write errors instead of killing the process. Mirror it:
/// the default disposition terminates the process mid-write with no
/// diagnostic at all.
#[cfg(unix)]
fn ignore_sigxfsz() {
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = libc::SIG_IGN;
        libc::sigaction(libc::SIGXFSZ, &sa, std::ptr::null_mut());
    }
}

fn main() {
    #[cfg(unix)]
    raise_fd_limit();
    #[cfg(unix)]
    ignore_sigxfsz();
    let args: Vec<String> = std::env::args_os().skip(1).map(|s| os_arg(&s)).collect();
    // dev-only scaffold until the pipeline lands
    if args.first().map(|s| s.as_str()) == Some("selftest") {
        std::process::exit(selftest());
    }
    let cfg = match args::parse_cli(&args) {
        Ok(c) => c,
        Err(e) => cli_error(&e),
    };
    match &cfg.early {
        Some(EarlyExit::Help { full }) => {
            let help_text = if *full { HELP_FULL } else { HELP_SHORT };
            // `ParPar\n` -> `ParPar vX.Y.Z\n` on the first line only;
            // console.error appends its own \n after the text's trailing \n
            let ver = args::PARPAR_VERSION;
            let replaced = help_text.replacen("ParPar", &format!("ParPar v{}", ver), 1);
            stderr_line(&replaced);
            exit_out(0);
        }
        Some(EarlyExit::Version) => {
            let json = cfg.argv.get("json").map(|v| v.truthy()).unwrap_or(false);
            if json {
                parpar::present::stdout_line(&json_pretty(serde_json::json!({
                    "type": "client_info",
                    "version": args::PARPAR_VERSION,
                    "creator": args::creator_string(),
                })));
            } else {
                stderr_line(args::PARPAR_VERSION);
            }
            exit_out(0);
        }
        Some(EarlyExit::OpenclList(filter)) => {
            let json = cfg.argv.get("json").map(|v| v.truthy()).unwrap_or(false);
            exit_out(opencl_list(filter, json));
        }
        None => {}
    }

    if let Err(e) = parpar::creation::run(cfg) {
        cli_error(&e);
    }
    exit_out(0);
}

/// `--opencl-list` output - text mode mirrors bin/parpar.js exactly.
fn opencl_list(filter: &str, json: bool) -> i32 {
    let mut backend = parpar::native_backend::NativeBackend::new();
    let platforms = match backend.opencl_platforms() {
        Ok(p) => p,
        Err(e) => {
            cli_error(&e.to_string());
        }
    };
    if json {
        let plats: Vec<serde_json::Value> = platforms
            .iter()
            .map(|p| {
                serde_json::json!({
                    "id": p.id,
                    "name": &p.name,
                    "devices": p.devices.iter().map(ocl_device_json).collect::<Vec<_>>(),
                })
            })
            .collect();
        parpar::present::stdout_line(&json_pretty(serde_json::json!({
            "type": "opencl_list",
            "platforms": plats,
        })));
        return 0;
    }
    if platforms.is_empty() {
        stderr_line("No OpenCL platforms found");
        return 0;
    }
    // JS `opencl_device_info()` -> default platform + first available GPU
    let default_plat = backend.opencl_default_platform();
    let default_dev = if default_plat >= 0 {
        backend.opencl_default_device(default_plat)
    } else {
        -1
    };
    let show_all = filter.eq_ignore_ascii_case("all");
    let mut plat_blocks: Vec<String> = Vec::new();
    for p in &platforms {
        let default_label = if p.id == default_plat {
            " [default]"
        } else {
            ""
        };
        let mut dev_lines: Vec<String> = Vec::new();
        for d in &p.devices {
            if !(show_all
                || (d.device_type.eq_ignore_ascii_case("gpu") && d.available && d.supported))
            {
                continue;
            }
            let mut out = vec![
                format!(
                    "  - Device #{}: {}{}",
                    d.id,
                    d.name,
                    if d.id == default_dev {
                        default_label
                    } else {
                        ""
                    }
                ),
                format!("    Type: {}", d.device_type),
                format!(
                    "    Memory: {}{}",
                    friendly_size(d.memory_global as f64),
                    if d.memory_unified { " (shared)" } else { "" }
                ),
            ];
            if !d.supported {
                out.insert(1, "    Supported: no".into());
            }
            if !d.available {
                out.insert(1, "    Available: no".into());
            }
            dev_lines.push(out.join("\n"));
        }
        let device_str = dev_lines.join("\n");
        if !device_str.is_empty() || show_all {
            plat_blocks.push(
                format!("Platform #{}: {}{}", p.id, p.name, default_label)
                    + if device_str.is_empty() { "" } else { "\n" }
                    + &device_str,
            );
        }
    }
    let body = plat_blocks.join("\n\n");
    if body.is_empty() {
        stderr_line(&format!(
            "No available devices found; try `{}` to see all platforms/devices",
            cli_format("1", "--opencl-list=all")
        ));
    } else {
        stderr_line(&body);
    }
    0
}

fn ocl_device_json(d: &OclDevice) -> serde_json::Value {
    let mut dev = serde_json::json!({
        "id": d.id,
        "name": &d.name,
        "vendor_id": d.vendor_id,
        "available": d.available,
        "supported": d.supported,
        "type": &d.device_type,
        "memory_global": d.memory_global,
        "cache_global": d.cache_global,
        "memory_unified": d.memory_unified,
        "memory_constant": d.memory_constant,
    });
    // JS sets memory_local only when the driver reports a distinct local size
    if let Some(l) = d.memory_local {
        dev["memory_local"] = serde_json::json!(l);
    }
    dev["memory_max_alloc"] = serde_json::json!(d.memory_max_alloc);
    dev["workgroup_limit"] = serde_json::json!(d.workgroup_limit);
    dev["workgroup_multiple"] = serde_json::json!(d.workgroup_multiple);
    dev["compute_units"] = serde_json::json!(d.compute_units);
    dev
}

/// cliUtil.friendlySize
fn friendly_size(mut s: f64) -> String {
    const UNITS: [&str; 7] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let mut i = 0;
    while i < UNITS.len() && s >= 10000.0 {
        s /= 1024.0;
        i += 1;
    }
    format!(
        "{} {}",
        js_num_string(compat::js_math_round(s * 100.0) / 100.0),
        UNITS[i.min(UNITS.len() - 1)]
    )
}

// method-name -> id mapping (GF_METHODS / INHASH_METHODS / OUTHASH_METHODS
// tables in lib/par2.js) is ported with the pipeline work

fn selftest() -> i32 {
    use parpar::native_backend::NativeBackend;
    eprintln!("== parpar selftest (native backend) ==");

    // method info
    for m in [0i32, 1, 19, 22, 27] {
        match NativeBackend::gf_info(m) {
            Ok(i) => eprintln!(
                "gf_info({}) -> id={} name={:?} align={} stride={} chunk={} grouping={}",
                m, i.id, i.name, i.alignment, i.stride, i.target_chunk, i.target_grouping
            ),
            Err(e) => eprintln!("gf_info({}) -> err {}", m, e),
        }
    }
    eprintln!("inhash method: {}", NativeBackend::inhash_method_name());
    eprintln!("outhash method: {}", NativeBackend::outhash_method_name());

    let mut backend = NativeBackend::new();

    // opencl enumeration
    match backend.opencl_platforms() {
        Ok(plats) => {
            eprintln!(
                "opencl: {} platform(s), default={}",
                plats.len(),
                backend.opencl_default_platform()
            );
            for p in &plats {
                eprintln!("  platform {}: {}", p.id, p.name);
                for d in &p.devices {
                    eprintln!(
                        "    dev {}: {:?} type={} supported={} mem={}",
                        d.id, d.name, d.device_type, d.supported, d.memory_global
                    );
                }
            }
        }
        Err(e) => eprintln!("opencl: {}", e),
    }

    // --- GF round trip ---
    let slice_size: u64 = 4096;
    let n_inputs = 10usize;
    let n_recovery = 4usize;

    let cpu = CpuSpec {
        method: 0, // auto
        input_batchsize: 0,
        input_minbatchsize: 0,
        chunk_size: 0,
        slice_offset: 0,
        slice_size: 0, // full slice
        flush_threads: 0,
    };
    let mut proc = match backend.new_proc(slice_size, Some(&cpu), &[], 0) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("new_proc failed: {}", e);
            return 1;
        }
    };
    let exps: Vec<u16> = (0..n_recovery as u16).collect();
    if let Err(e) = proc.set_recovery_slices(Some(&exps), n_recovery) {
        eprintln!("set_recovery_slices: {}", e);
        return 1;
    }
    match proc.set_num_threads(4) {
        Ok(t) => eprintln!("threads: {}", t),
        Err(e) => eprintln!("set_num_threads: {}", e),
    }
    let _ = proc.set_progress(true);
    if let Ok(info) = proc.info() {
        if let Some(c) = &info.cpu {
            eprintln!(
                "cpu method={:?} chunk={} staging={}x{} align={} stride={} slice_mem={} outs={}",
                c.method_desc,
                c.chunk_size,
                c.staging_count,
                c.staging_size,
                c.alignment,
                c.stride,
                c.slice_mem,
                c.num_output_slices
            );
        }
    }

    // deterministic inputs
    let mut token = 1u64;
    let mut _pending = 0usize;
    for i in 0..n_inputs {
        let mut v = vec![0u8; slice_size as usize];
        for (j, b) in v.iter_mut().enumerate() {
            *b = ((i * 131 + j) % 251) as u8;
        }
        let len = v.len();
        let buf = SliceBuf::new(v.into_boxed_slice(), len);
        match proc.add_input(buf, i as i32, token) {
            Ok(AddResult::Accepted) => {
                token += 1;
                _pending += 1;
            }
            Ok(AddResult::Full(b)) => {
                eprintln!("add {}: staging full ({} bytes back)", i, b.len);
            }
            Err(e) => {
                eprintln!("add {}: {}", i, e);
                return 1;
            }
        }
    }
    let end_tok = token;
    if let Err(e) = proc.end_input(token) {
        eprintln!("end_input: {}", e);
        return 1;
    }
    token += 1;

    // drain until ENDED (input-done events recycle the buffers)
    let mut inputs_done = 0usize;
    loop {
        let (_id, ev) = backend.wait_event(-1).expect("event stream closed");
        match ev {
            ProcEvent::InputDone { input_index, .. } => {
                inputs_done += 1;
                eprintln!("  input {} consumed", input_index);
            }
            ProcEvent::Ended { .. } => break,
            ProcEvent::Progress { num_inputs } => eprintln!("  progress: {} staged", num_inputs),
            ProcEvent::Error { message, .. } => {
                eprintln!("  async error: {}", message);
                return 1;
            }
            _ => {}
        }
    }
    let _ = inputs_done;
    let _ = end_tok;

    // fetch recovery outputs
    let mut rec: Vec<Vec<u8>> = vec![vec![]; n_recovery];
    let mut fetched = 0usize;
    for i in 0..n_recovery {
        let v = vec![0u8; slice_size as usize];
        let buf = SliceBuf::new(v.into_boxed_slice(), slice_size as usize);
        if let Err(e) = proc.get_output(i as i32, buf, token) {
            eprintln!("get_output {}: {}", i, e);
            return 1;
        }
        token += 1;
    }
    while fetched < n_recovery {
        let (_id, ev) = backend.wait_event(-1).expect("event stream closed");
        if let ProcEvent::OutputDone {
            cksum_valid, buf, ..
        } = ev
        {
            let idx = fetched;
            let md = md5_like_sum(&buf.data[..]);
            eprintln!(
                "  output {}: {} bytes cksum_valid={} sum={:08x}",
                idx, buf.len, cksum_valid, md
            );
            rec[idx] = buf.into_vec();
            fetched += 1;
        }
    }
    // NOTE: output order isn't guaranteed to be 0..n-1; for the smoke test we
    // only check bytes exist. Ordered checks happen in the conformance suite.

    if let Err(e) = proc.close() {
        eprintln!("close: {}", e);
        return 1;
    }

    // --- hashers ---
    {
        let slices = 3usize;
        let hsize = slice_size as usize;
        let block_out = vec![0u8; (slices + 1) * 20].into_boxed_slice();
        let mut hin = match backend.new_input_hasher(slice_size, block_out) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("hin new: {}", e);
                return 1;
            }
        };
        let data = vec![0xabu8; hsize * slices + 17];
        if let Err(e) = hin.update(&data) {
            eprintln!("hin update: {}", e);
            return 1;
        }
        let mut md5 = [0u8; 16];
        match hin.end(&mut md5) {
            Ok(blocks) => {
                eprintln!(
                    "hin end: file md5={} blockrecs={}B",
                    hex(&md5),
                    blocks.len()
                );
            }
            Err(e) => {
                eprintln!("hin end: {}", e);
                return 1;
            }
        }
    }
    {
        let regions = 4u32;
        let mut hout = match backend.new_output_hasher(regions) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("hout new: {}", e);
                return 1;
            }
        };
        let bufs: Vec<Vec<u8>> = (0..regions).map(|i| vec![i as u8; 333]).collect();
        let refs: Vec<&[u8]> = bufs.iter().map(|b| b.as_slice()).collect();
        if let Err(e) = hout.update(&refs) {
            eprintln!("hout update: {}", e);
            return 1;
        }
        let mut out = vec![0u8; regions as usize * 16];
        if let Err(e) = hout.get(&mut out) {
            eprintln!("hout get: {}", e);
            return 1;
        }
        for r in 0..regions as usize {
            eprintln!("  region {} md5={}", r, hex(&out[r * 16..r * 16 + 16]));
        }
    }

    drop(proc);
    eprintln!("== selftest OK ==");
    0
}

fn md5_like_sum(b: &[u8]) -> u32 {
    b.iter()
        .fold(0u32, |a, &x| a.wrapping_mul(31).wrapping_add(x as u32))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}
