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

fn adaptive_single_pass_opts<B: ComputeBackend>(
    cfg: &args::CliConfig,
    base: &crate::generate::GenOpts,
    gen: &crate::generate::Par2Gen<par2::SharedBackend<B>>,
    host: &mut dyn crate::generate::SolverInfo,
) -> Option<crate::generate::GenOpts>
where
    B::Proc: 'static,
    B::InputHasher: 'static,
    B::OutputHasher: 'static,
{
    if cfg.ppo.seq_read_size.is_some()
        || gen.opts.recovery_slices_res < 1.0
        || gen.opts.slice_size <= gen.opts.seq_read_size
        || gen.chunks * gen.passes <= 1.0
        || !gen.opencl_devices.is_empty()
    {
        return None;
    }

    let mut tuned = base.clone();
    tuned.seq_read_size = gen.opts.slice_size;
    let ml = gen.min_memory_limit;
    if ml == 0.0 {
        return Some(tuned);
    }
    if !ml.is_finite() || ml < 0.0 {
        return None;
    }

    let slice_size = gen.opts.slice_size;
    let spare = ml - gen.opts.recovery_slices_res * slice_size;
    let budget = (spare / slice_size).floor();
    if budget < 2.0 {
        return None;
    }

    if cfg.ppo.process_batch_size.is_none() {
        let grouping = gen
            .proc_cpu
            .as_ref()
            .and_then(|cpu| host.gf_info(cpu.method).ok())
            .map(|info| info.target_grouping.max(1) as f64)
            .unwrap_or(1.0);
        let mut max_pb = (budget / gen.staging_count as f64).floor().max(1.0);
        let grouped_pb = (max_pb / grouping).floor() * grouping;
        if grouped_pb >= grouping {
            max_pb = grouped_pb;
        }
        tuned.process_batch_size = Some(gen.process_batch_size.min(max_pb).max(1.0));
    }
    if cfg.ppo.hash_batch_size.is_none() {
        let max_hb = (budget / 1.5).floor().max(1.0);
        tuned.hash_batch_size = gen.opts.hash_batch_size.min(max_hb).max(1.0);
    }
    Some(tuned)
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
    if let Some(tuned) = adaptive_single_pass_opts(cfg, &base_opts, &gen, &mut shared) {
        if let Ok(tuned_gen) = crate::generate::Par2Gen::new(
            files,
            &slice_def,
            tuned,
            shared.clone(),
            &cfg.ascii_charset,
            &mut shared,
            &env,
        ) {
            if tuned_gen.chunks * tuned_gen.passes == 1.0 {
                gen = tuned_gen;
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
