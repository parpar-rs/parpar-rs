//! Programmatic PAR2 creation entry points.
//!
//! These functions are the generation pipeline driver lifted verbatim from
//! the parpar binary's main.rs so that both the parpar CLI and the
//! par2cmdline-compatible `par2` binary share one implementation.

use crate::args::{self};
use crate::dump;
use crate::par2;
use crate::present;
use parpar_backend::*;
use std::io::Write;

/// cliFormat: `code` styling only when stderr is a TTY.
fn cli_format(code: &str, msg: &str) -> String {
    use std::io::IsTerminal;
    if std::io::stderr().is_terminal() {
        format!("\x1b[{}m{}\x1b[0m", code, msg)
    } else {
        msg.to_string()
    }
}

/// JS `console.error` writes the message + '\n' to stderr.
fn stderr_line(s: &str) {
    let mut e = std::io::stderr().lock();
    crate::present::note_write_failure(e.write_all(s.as_bytes()).and_then(|_| e.write_all(b"\n")));
}

pub fn run(mut cfg: args::CliConfig) -> std::result::Result<(), String> {
    // hash/md5 method validation ordering: JS validates these at CLI startup
    // (bin/parpar.js lines 441-446), before input lists are loaded or files
    // are scanned, so an unknown method is reported even when the inputs
    // would also fail. The actual setter calls stay in run_generate; only
    // the fallible lookup is hoisted. (In JS these throws are uncaught and
    // print crash chrome - Rust keeps its clean error format.)
    if let Some(h) = &cfg.hash_method {
        par2::method_num(par2::INHASH_METHODS, h)?;
    }
    if let Some(m) = &cfg.md5_method {
        par2::method_num(par2::OUTHASH_METHODS, m)?;
    }
    // JS validates recovery-exponents conflicts after the hash methods but
    // before input-file lists load (bin/parpar.js line 448)
    if let Some(e) = cfg.expo_conflict_error.take() {
        return Err(e);
    }
    // resolve --input-file/--input-file0 sources (stdin read once, on demand)
    let mut stdin_read = false;
    cfg.resolve_input_files(|| {
        if stdin_read {
            return Err("stdin was specified as input for multiple sources".into());
        }
        stdin_read = true;
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin().lock(), &mut buf)
            .map_err(|e| e.to_string())?;
        Ok(buf)
    })?;
    // numeric spec validation (slice/recovery spec parsing) happens in JS
    // inside the continuation after the input lists are read, so these
    // errors are emitted only now (bin/parpar.js line 525+)
    if let Some(e) = cfg.deferred_spec_error.take() {
        return Err(e);
    }

    // deferred OpenCL device-name resolution (JS does this inside ppo
    // construction, after the input lists). The platform list is only
    // loaded when a non-numeric device name appears, mirroring the lazy
    // opencl_devices() call in openclMap.
    let needs_lookup = std::iter::once(&cfg.opencl_global)
        .chain(cfg.ppo.opencl_devices.iter().flatten())
        .any(|s| {
            s.device_raw
                .as_ref()
                .map(|r| !args::is_numeric_device_spec(r))
                .unwrap_or(false)
        });
    if needs_lookup || cfg.ppo.opencl_devices.is_some() {
        let platforms = if needs_lookup {
            let mut backend = crate::native_backend::NativeBackend::new();
            backend
                .opencl_platforms()
                .map_err(|e| e.to_string())?
                .iter()
                .map(|p| args::OclPlatformInfo {
                    id: p.id,
                    devices: p
                        .devices
                        .iter()
                        .map(|d| args::OclDeviceInfo {
                            id: d.id,
                            name: d.name.clone(),
                        })
                        .collect(),
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut global = cfg.opencl_global.clone();
        let mut devs = cfg.ppo.opencl_devices.take().unwrap_or_default();
        args::resolve_opencl_devices(&mut global, &mut devs, &platforms)?;
        cfg.opencl_global = global;
        if !devs.is_empty() {
            cfg.ppo.opencl_devices = Some(devs);
        }
    }

    if std::env::var_os("PARPAR_DUMP_ARGS").is_some() {
        crate::present::stdout_line(&dump::dump_json(&cfg));
        return Ok(());
    }

    let json = cfg.json;
    let quiet = cfg.quiet;

    // scanning phase (JS: 'Scanning input file(s)...\r' + 200ms counter)
    if !quiet {
        if json {
            present::print_json("scanning_input", serde_json::Map::new());
        } else {
            let _ = std::io::stderr()
                .lock()
                .write_all(b"Scanning input file(s)...\r");
        }
    }
    let scan_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let scan_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // wakes the scan ticker out of its 200ms sleep so join() doesn't add
    // up to 200ms to every create (see Ticker for the same pattern)
    let scan_wake = std::sync::Arc::new((std::sync::Mutex::new(()), std::sync::Condvar::new()));
    let scan_thread = if !quiet {
        let c = scan_count.clone();
        let stop = scan_stop.clone();
        let wake = scan_wake.clone();
        Some(std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let (lock, cv) = &*wake;
                let g = lock.lock().unwrap();
                let _ = cv
                    .wait_timeout(g, std::time::Duration::from_millis(200))
                    .unwrap();
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let n = c.load(std::sync::atomic::Ordering::Relaxed);
                if n < 1 {
                    continue;
                }
                if json {
                    present::print_json(
                        "scanning_progress",
                        serde_json::json!({"num_scanned": n})
                            .as_object()
                            .unwrap()
                            .clone(),
                    );
                } else {
                    let _ = std::io::stderr().lock().write_all(
                        format!("Scanning input file(s)... ({} scanned)\r", n).as_bytes(),
                    );
                }
            }
        }))
    } else {
        None
    };
    let stop_scan = |scan_thread: Option<std::thread::JoinHandle<()>>| {
        scan_stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _g = scan_wake.0.lock().unwrap();
        scan_wake.1.notify_one();
        drop(_g);
        if let Some(t) = scan_thread {
            let _ = t.join();
        }
    };
    let mut files = match crate::fileinfo::file_info(
        &cfg.input_files,
        cfg.recurse,
        cfg.skip_symlinks,
        cfg.ppo.chunk_read_threads.unwrap_or(0).max(0) as usize,
        Some(scan_count),
    ) {
        Ok(f) => f,
        Err(e) => {
            stop_scan(scan_thread);
            stderr_line(&e); // JS console.error(err); process.exit(1)
            std::process::exit(1);
        }
    };
    stop_scan(scan_thread);
    if files.is_empty() {
        stderr_line("No input files found."); // JS console.error path
        std::process::exit(1);
    }

    // solver (JS: try{new PAR2Gen} catch -> error(x.message))
    let slice_def = cfg.input_slice_def.clone().unwrap_or(args::SpecTerm {
        unit: args::SpecUnit::Count,
        value: 0.0,
        scale: 1.0,
    });
    let o = crate::generate::GenOpts::from_cli(&cfg);
    let env = crate::generate::SysEnv {
        total_mem: crate::sysinfo::total_mem(),
        free_mem: crate::sysinfo::free_mem(),
        constrained_mem: crate::sysinfo::constrained_memory(),
        is_64b: crate::sysinfo::is_64b_platform(),
        k_max_length: crate::sysinfo::max_buffer_size(),
    };
    let backend = crate::native_backend::NativeBackend::new();
    // the pure-Rust backend IS native: route hashers + procs through the
    // shared native registries (matches the e2e-native harness) and
    // enable lane-split producer hashing
    let mut shared = par2::SharedBackend::new(backend);
    shared.set_native_hashers(true);
    shared.set_native_proc(true);
    run_generate(&cfg, &mut files, slice_def, o, env, shared)
}

// Conservative memory model for adaptive read-layout selection. The solver's
// memory print covers recovery output chunks plus the larger of input staging
// and recovery-fetch buffers. It does not cover read buffers or write jobs
// still carrying copied recovery chunks. The write queue holds four jobs plus
// the active write; recovery jobs are chunk-sized in this layout. Add those
// five chunks, then apply 15% allocator/layout slack. The remaining fixed
// reserve is thread-dependent: reader/lane/crew control structures and
// allocator arenas cost roughly 24MiB plus 5MiB per configured worker. This
// model reproduces the 319GiB high-memory probe (11.81GiB peak), the
// conservative two-position probe (5.71GiB peak), and the 1/16-scale p2/p4
// memory measurements within a few percent.
const ADAPTIVE_WRITE_INFLIGHT: f64 = 5.0;
const ADAPTIVE_MEMORY_SLACK: f64 = 1.15;

fn adaptive_fixed_memory(num_threads: Option<i32>) -> f64 {
    let threads = num_threads
        .map(|t| t.max(1) as usize)
        .unwrap_or_else(crate::sysinfo::num_cpus) as f64;
    (24.0 + 5.0 * threads) * 1048576.0
}

fn adaptive_memory_estimate(
    output_slices: f64,
    chunk_size: f64,
    transfer_slots: f64,
    read_buffers: f64,
    num_threads: Option<i32>,
) -> f64 {
    let solver = (output_slices + transfer_slots) * chunk_size;
    let write_inflight = ADAPTIVE_WRITE_INFLIGHT.min(output_slices.max(1.0));
    let outside_solver = (read_buffers + write_inflight) * chunk_size;
    (solver + outside_solver) * ADAPTIVE_MEMORY_SLACK + adaptive_fixed_memory(num_threads)
}

fn adaptive_gen_memory_estimate<C: par2::GfCtx>(gen: &crate::generate::Par2Gen<C>) -> f64 {
    adaptive_memory_estimate(
        gen.slices_per_pass,
        gen.chunk_size,
        gen.rec_data_size.max(gen.proc_in_staging_buffer_count),
        gen.opts.read_buffers,
        gen.opts.num_threads,
    )
}

fn adaptive_memory_budget(
    cfg: &args::CliConfig,
    gen: &crate::generate::Par2Gen<impl par2::GfCtx>,
    env: &crate::generate::SysEnv,
) -> f64 {
    let ml = gen.min_memory_limit;
    if ml == 0.0 {
        // An explicit zero memory limit means unlimited. Treat that as opt-in
        // to the largest layout rather than inventing another limit.
        return f64::INFINITY;
    }
    if !ml.is_finite() || ml < 0.0 {
        return f64::NAN;
    }
    if cfg.ppo.memory_limit.is_some() {
        return ml;
    }
    adaptive_automatic_memory_budget(ml, env.total_mem, env.free_mem, env.constrained_mem)
}

// The automatic solver memory limit is not a conservative process-RSS
// budget: on large machines it can sit at its 8GiB cap even when 8GiB is
// a large fraction of total or currently available memory. For automatic
// operation follow the par2cmdline-turbo convention of at most 1/8 of
// physical memory, and additionally stay below half of MemAvailable. An
// explicit -m remains the opt-in for a larger memory-for-IO trade.
fn adaptive_automatic_memory_budget(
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
    let mut budget = solver_limit;
    if total > 0 {
        budget = budget.min(total as f64 / 8.0);
    }
    if available > 0 {
        budget = budget.min(available as f64 / 2.0);
    }
    budget
}

fn adaptive_layout_opts<B: ComputeBackend>(
    cfg: &args::CliConfig,
    base: &crate::generate::GenOpts,
    gen: &crate::generate::Par2Gen<par2::SharedBackend<B>>,
    host: &mut dyn crate::generate::SolverInfo,
    env: &crate::generate::SysEnv,
) -> Vec<crate::generate::GenOpts>
where
    B::Proc: 'static,
    B::InputHasher: 'static,
    B::OutputHasher: 'static,
{
    let base_positions = gen.chunks * gen.passes;
    if cfg.ppo.seq_read_size.is_some()
        || gen.opts.recovery_slices_res < 1.0
        || gen.opts.slice_size <= gen.opts.seq_read_size
        || base_positions <= 1.0
        || !gen.opencl_devices.is_empty()
    {
        return Vec::new();
    }
    let budget = adaptive_memory_budget(cfg, gen, env);
    if budget.is_nan() {
        return Vec::new();
    }

    let grouping = gen
        .proc_cpu
        .as_ref()
        .and_then(|cpu| host.gf_info(cpu.method).ok())
        .map(|info| info.target_grouping.max(1) as f64)
        .unwrap_or(1.0);
    let recovery_slices = gen.opts.recovery_slices_res;
    let slice_size = gen.opts.slice_size;
    let mut out = Vec::new();

    // Prefer large chunks, but examine fine enough steps to make use of
    // middle-memory machines. Every integer up to eight covers the steep
    // part of the traffic curve (2 - 1/p); beyond that only powers of two
    // are worth the solver-probe cost because the incremental IO win is small.
    let mut target = 1.0f64;
    while target < base_positions {
        let mut chunk = (slice_size / target).ceil();
        chunk = (chunk / 4.0).ceil() * 4.0;
        if chunk <= gen.opts.seq_read_size {
            break;
        }

        let mut tuned = base.clone();
        tuned.seq_read_size = chunk;
        if cfg.ppo.process_batch_size.is_none() {
            // One kernel grouping is the smallest efficient input batch.
            // Larger batches mostly buy tmpfs throughput while costing memory
            // the rotational-disk workload cannot use.
            tuned.process_batch_size = Some(grouping.min(gen.process_batch_size).max(1.0));
        }
        if cfg.ppo.hash_batch_size.is_none() {
            tuned.hash_batch_size = gen
                .opts
                .hash_batch_size
                .min(6.0)
                .min(recovery_slices)
                .max(1.0);
        }
        if cfg.ppo.read_buffers.is_none() {
            tuned.read_buffers = gen.opts.read_buffers.min(4.0).max(1.0);
        }
        if cfg.ppo.read_hash_queue.is_none() {
            tuned.read_hash_queue = gen.opts.read_hash_queue.min(tuned.read_buffers).max(1.0);
        }

        let pb = tuned
            .process_batch_size
            .unwrap_or(gen.process_batch_size)
            .max(1.0);
        let rec_slots = tuned
            .rec_data_size
            .unwrap_or((tuned.hash_batch_size * 1.5).ceil())
            .min(recovery_slices)
            .max(1.0);
        let transfer_slots = (pb * gen.staging_count as f64).max(rec_slots);
        let estimate = adaptive_memory_estimate(
            recovery_slices,
            chunk,
            transfer_slots,
            tuned.read_buffers,
            tuned.num_threads,
        );
        if budget.is_infinite() || estimate <= budget {
            out.push(tuned);
        }

        target = if target < 8.0 {
            target + 1.0
        } else {
            target * 2.0
        };
    }
    out
}

pub fn run_generate<B: ComputeBackend>(
    cfg: &args::CliConfig,
    files: &mut Vec<crate::fileinfo::FileInfo>,
    slice_def: args::SpecTerm,
    o: crate::generate::GenOpts,
    env: crate::generate::SysEnv,
    shared: par2::SharedBackend<B>,
) -> std::result::Result<(), String>
where
    B::Proc: 'static,
    B::InputHasher: 'static,
    B::OutputHasher: 'static,
{
    // hash/md5 method selection (JS lines 441-446; getMethodNum throws
    // for unknown names).
    if let Some(h) = &cfg.hash_method {
        let idx = par2::method_num(par2::INHASH_METHODS, h)?;
        B::set_inhash_method(idx);
    }
    if let Some(m) = &cfg.md5_method {
        let idx = par2::method_num(par2::OUTHASH_METHODS, m)?;
        B::set_outhash_method(idx);
    }
    let json = cfg.json;
    let quiet = cfg.quiet;
    let progress_sink = cfg.progress.clone();
    let mut shared = shared;
    let base_opts = o;
    let mut gen = crate::generate::Par2Gen::new(
        files,
        &slice_def,
        base_opts.clone(),
        shared.clone(),
        &cfg.ascii_charset,
        &mut shared,
        &env,
    )?;
    let base_positions = gen.chunks * gen.passes;
    let memory_budget = adaptive_memory_budget(cfg, &gen, &env);
    for tuned in adaptive_layout_opts(cfg, &base_opts, &gen, &mut shared, &env) {
        if let Ok(tuned_gen) = crate::generate::Par2Gen::new(
            files,
            &slice_def,
            tuned,
            shared.clone(),
            &cfg.ascii_charset,
            &mut shared,
            &env,
        ) {
            let positions = tuned_gen.chunks * tuned_gen.passes;
            if positions < base_positions
                && (memory_budget.is_infinite()
                    || adaptive_gen_memory_estimate(&tuned_gen) <= memory_budget)
            {
                gen = tuned_gen;
                break;
            }
        }
    }

    // processing info
    let (hash_in, hash_out) = if shared.native_hashers() {
        (
            parpar_hasher::inhash_method_name().to_string(),
            parpar_hasher::outhash_method_name().to_string(),
        )
    } else {
        (
            B::inhash_method_name().to_string(),
            B::outhash_method_name().to_string(),
        )
    };
    if !quiet {
        let info = present::InfoFields {
            slice_size: gen.opts.slice_size,
            total_size: gen.total_size,
            input_slices: gen.input_slices,
            input_files: files.len(),
            recovery_slices: gen.opts.recovery_slices_res,
            chunks: gen.chunks,
            passes: gen.passes,
            slices_per_pass: gen.slices_per_pass,
            chunk_size: gen.chunk_size,
            read_size: gen.read_size,
            read_buffers: gen.opts.read_buffers,
            rec_data_size: gen.rec_data_size,
            input_chunks_total: gen.total_num_input_chunks(),
            hash_in: hash_in.clone(),
            hash_out: hash_out.clone(),
            recovery_files: gen
                .recovery_files
                .iter()
                .map(|rf| present::RecoveryFileInfo {
                    name: rf.name.clone(),
                    recovery_slices: rf.recovery_slices,
                    recovery_offset: rf.recovery_index,
                    total_size: rf.total_size as f64,
                })
                .collect(),
        };
        if json {
            present::print_processing_info_json(&info);
        } else {
            present::print_processing_info_text(&info);
        }
    }

    // progress model constants (JS lines ~818-826)
    let rec_slices = gen.opts.recovery_slices_res;
    let progress_write_factor = if rec_slices != 0.0 {
        rec_slices.powf(-0.3)
    } else {
        0.0
    };
    let mut total_progress =
        gen.total_num_input_chunks() * gen.passes + gen.chunks * rec_slices * progress_write_factor;
    let write_factor_per_pass = progress_write_factor / gen.passes.max(1.0);
    let hash_factor = gen.chunks * progress_write_factor;
    total_progress += hash_factor * gen.input_slices;

    let start = std::time::Instant::now();
    let gen_rec_data_size = gen.rec_data_size;
    let gen_chunk_size = gen.chunk_size;
    let gen_staging_buf_count = gen.proc_in_staging_buffer_count;
    let gen_input_slices = gen.input_slices;
    let cpu_name = crate::sysinfo::cpu_model();
    let input_file_names = std::sync::Arc::new(
        gen.par2
            .files
            .iter()
            .map(|f| f.display_name.clone())
            .collect::<Vec<_>>(),
    );
    let mut drv = crate::pipeline::GenDriver::new(&mut gen).map_err(|e| e.to_string())?;

    let state = std::sync::Arc::new(std::sync::Mutex::new(present::ProgressState {
        current_state: "Initializing".into(),
        ..Default::default()
    }));
    let mut ticker = if progress_sink != "none" && total_progress != 0.0 {
        Some(present::Ticker::start(
            progress_sink.clone(),
            json,
            total_progress,
            write_factor_per_pass,
            hash_factor,
            gen_input_slices,
            state.clone(),
            input_file_names,
        ))
    } else {
        None
    };
    let run_res = {
        let state = state.clone();
        drv.run(&mut |ev| {
            match &ev {
                crate::pipeline::Progress::ComputeInfo(info) => {
                    if !quiet {
                        if json {
                            present::print_compute_info_json(info, &cpu_name);
                        } else {
                            present::print_compute_info_text(
                                info,
                                &cpu_name,
                                gen_rec_data_size,
                                gen_chunk_size,
                                gen_staging_buf_count,
                            );
                        }
                    }
                }
                crate::pipeline::Progress::BeginChunkPass(p, c, n) => {
                    if json {
                        present::print_json(
                            "begin_subpass",
                            serde_json::json!({
                                "pass": p, "subpass": c, "input_chunks": n
                            })
                            .as_object()
                            .unwrap()
                            .clone(),
                        );
                    }
                }
                crate::pipeline::Progress::ChunkPassComplete(p, c) => {
                    if json {
                        present::print_json(
                            "end_subpass",
                            serde_json::json!({"pass": p, "subpass": c})
                                .as_object()
                                .unwrap()
                                .clone(),
                        );
                    }
                }
                crate::pipeline::Progress::ChunkPassWrite(p, c) => {
                    if json {
                        present::print_json(
                            "subpass_write",
                            serde_json::json!({"pass": p, "subpass": c})
                                .as_object()
                                .unwrap()
                                .clone(),
                        );
                    }
                }
                crate::pipeline::Progress::PassWrite(p) => {
                    if json {
                        present::print_json(
                            "pass_write",
                            serde_json::json!({"pass": p}).as_object().unwrap().clone(),
                        );
                    }
                }
                crate::pipeline::Progress::WritingFile(_, name, _, _) => {
                    if json {
                        present::print_json(
                            "writing_data",
                            serde_json::json!({"file_name": name})
                                .as_object()
                                .unwrap()
                                .clone(),
                        );
                    }
                }
                crate::pipeline::Progress::ClosingFiles => {
                    if json {
                        present::print_json("closing_files", serde_json::Map::new());
                    }
                }
                _ => {}
            }
            state.lock().unwrap().on_event(&ev);
        })
    };

    if let Some(t) = ticker.as_mut() {
        t.stop();
    }
    if let Err(e) = run_res {
        return Err(e.to_string());
    }

    if progress_sink != "none" && !json {
        // JS writeProgress({state:'Finished', progress_percent:100})
        present::write_progress(&progress_sink, false, "Finished", 100.0, None);
    }
    if !quiet {
        let secs = (start.elapsed().as_millis() as f64) / 1000.0;
        if json {
            present::print_json(
                "process_complete",
                serde_json::json!({"duration_seconds": secs})
                    .as_object()
                    .unwrap()
                    .clone(),
            );
        } else {
            let _ = std::io::stderr().lock().write_all(
                format!(
                    "\nProcessing time   : {}\n",
                    cli_format("1", &format!("{} s", present::js_num(secs)))
                )
                .as_bytes(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::adaptive_automatic_memory_budget;

    const MIB: f64 = 1048576.0;
    const GIB: f64 = 1024.0 * MIB;

    #[test]
    fn adaptive_automatic_budget_is_conservative() {
        let solver = 8.0 * GIB;
        assert_eq!(
            adaptive_automatic_memory_budget(
                solver,
                (2.0 * GIB) as u64,
                (1.8 * GIB) as u64,
                u64::MAX
            ),
            256.0 * MIB
        );
        assert_eq!(
            adaptive_automatic_memory_budget(
                solver,
                (64.0 * GIB) as u64,
                (60.0 * GIB) as u64,
                u64::MAX
            ),
            solver
        );
        assert_eq!(
            adaptive_automatic_memory_budget(
                solver,
                (64.0 * GIB) as u64,
                (4.0 * GIB) as u64,
                u64::MAX
            ),
            2.0 * GIB
        );
        assert_eq!(
            adaptive_automatic_memory_budget(
                solver,
                (64.0 * GIB) as u64,
                (60.0 * GIB) as u64,
                (2.0 * GIB) as u64
            ),
            256.0 * MIB
        );
    }
}
