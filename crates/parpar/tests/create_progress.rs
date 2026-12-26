//! Regression coverage for create-progress input rate and filename reporting.

mod common;

use parpar::args::{MethodRef, SpecTerm, SpecUnit};
use parpar::generate::{GenOpts, Par2Gen};
use parpar::pipeline::{GenDriver, Progress};
use std::path::PathBuf;

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn build(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "parpar_create_progress_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn run_events(
    dir: &std::path::Path,
    slice_size: f64,
    configure: impl FnOnce(&mut GenOpts),
) -> (Vec<Progress>, usize) {
    common::write_inputs(dir);
    let mut files = common::file_info_for(dir, &["f1.bin", "f2.bin"]);

    let mut opts = GenOpts::default();
    opts.gf_method = Some(MethodRef::Name("".into()));
    opts.output_base = dir.join("out").to_string_lossy().into_owned();
    opts.output_overwrite = true;
    opts.creator = parpar::args::creator_string();
    configure(&mut opts);

    let env = common::sys_env();
    let mut shared = common::native_shared();
    let mut gen = Par2Gen::new(
        &mut files,
        &SpecTerm {
            unit: SpecUnit::Bytes,
            value: slice_size,
            scale: 1.0,
        },
        opts,
        shared.clone(),
        "utf-8",
        &mut shared,
        &env,
    )
    .unwrap();
    let mut drv = GenDriver::new(&mut gen).unwrap();
    let mut events = Vec::new();
    drv.run(&mut |ev| events.push(ev.clone())).unwrap();
    (events, files.len())
}

fn recovery_slices(n: f64) -> Vec<SpecTerm> {
    vec![SpecTerm {
        unit: SpecUnit::Slices,
        value: n,
        scale: 1.0,
    }]
}

#[test]
fn processing_slice_events_carry_input_lengths() {
    let fx = Fixture::build("events");
    let (events, file_count) = run_events(&fx.dir, 4096.0, |opts| {
        opts.recovery_slices = recovery_slices(4.0);
    });

    let mut slice_bytes = 0u64;
    let mut hash_pass_bytes = 0u64;
    let mut slice_events = 0usize;
    for ev in &events {
        match ev {
            Progress::ProcessingSlice(fidx, _, len) => {
                assert!(*fidx < file_count, "file index out of range");
                assert!(*len > 0, "recovery input slice carried no length");
                slice_bytes += len;
                slice_events += 1;
            }
            Progress::InputData(_, len) => {
                hash_pass_bytes += len;
            }
            _ => {}
        }
    }

    assert!(slice_events > 0, "no processing slice events emitted");
    assert_eq!(hash_pass_bytes, 0, "unexpected hash-only input events");
    assert_eq!(
        slice_bytes,
        70000 + 20000,
        "input byte accounting does not match the fixture size"
    );
}

#[test]
fn chunked_first_pass_accounts_for_whole_input_slices() {
    let fx = Fixture::build("chunked-events");
    let (events, _) = run_events(&fx.dir, 65536.0, |opts| {
        opts.recovery_slices = recovery_slices(3.0);
        opts.memory_limit = Some(131072.0);
        opts.min_chunk_size = 4096.0;
    });

    let mut in_first_chunk_pass = false;
    let mut first_pass_bytes = 0u64;
    let mut all_bytes = 0u64;
    for ev in &events {
        match ev {
            Progress::BeginChunkPass(pass, chunk, _) => {
                in_first_chunk_pass = *pass == 0 && *chunk == 0;
            }
            Progress::ProcessingSlice(_, _, len) => {
                all_bytes += len;
                if in_first_chunk_pass {
                    first_pass_bytes += len;
                }
            }
            Progress::InputData(_, len) => {
                all_bytes += len;
                if in_first_chunk_pass {
                    first_pass_bytes += len;
                }
            }
            _ => {}
        }
    }

    assert_eq!(
        first_pass_bytes,
        70000 + 20000,
        "first pass should account for full input slices, not only recovery chunks"
    );
    assert!(
        all_bytes > first_pass_bytes,
        "later chunk passes should add their reread input bytes"
    );
}

#[test]
fn throttled_create_reports_rate_and_filename_on_ticks() {
    let fx = Fixture::build("ticks");
    let data = vec![0x5au8; 1024 * 1024];
    std::fs::write(fx.dir.join("data.bin"), &data).unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_parpar"))
        .args([
            "-s8k",
            "-r4",
            "-o",
            "test.par2",
            "--seq-read-size",
            "32k",
            "--seq-read-throttle",
            "256k/1s",
            "data.bin",
        ])
        .current_dir(&fx.dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "create failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(" MB/s  data.bin"),
        "progress tick lacked rate and filename: {err:?}"
    );
    assert!(
        err.contains("  ETA "),
        "progress tick lacked an ETA estimate: {err:?}"
    );
}
