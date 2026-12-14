//! End-to-end generation differential: the reference C++ engine
//! (in-process FFI backend) vs the pure-Rust pipeline (Par2Gen +
//! GenDriver over SharedBackend<NativeBackend>, the wiring the shipped
//! binary uses) over realistic chunked/multi-pass shapes driven from
//! on-disk inputs.
//!
//! x86_64-gnu only - the parpar-ffi dev-dep is target-gated to where
//! the C++ oracle builds. Broader randomized differentials live in
//! e2e_differential.rs; this file pins the memory-limit/multi-pass
//! shapes end to end.

#![cfg(all(target_env = "gnu", target_arch = "x86_64"))]

mod common;
use common::*;

use parpar::args::{MethodRef, SpecTerm, SpecUnit};
use parpar::generate::{GenOpts, Par2Gen, SysEnv};
use parpar::par2::SharedBackend;
use parpar::pipeline::GenDriver;
use parpar_backend::ComputeBackend;
use std::collections::BTreeMap;
use std::path::Path;

/// Run one generation through `shared` exactly like the production
/// pipeline does; returns produced files keyed by basename plus the
/// (slice_offset, recovery_slices_res) structural invariant pair.
#[allow(clippy::too_many_arguments)]
fn run_pipeline<B>(
    shared: SharedBackend<B>,
    files: &mut Vec<parpar::fileinfo::FileInfo>,
    out_base: &Path,
    slice_def: &SpecTerm,
    configure: impl FnOnce(&mut GenOpts),
) -> (BTreeMap<String, Vec<u8>>, f64, f64)
where
    B: ComputeBackend,
    B::InputHasher: 'static,
    B::OutputHasher: 'static,
    B::Proc: 'static,
{
    let mut o = GenOpts::default();
    o.gf_method = Some(MethodRef::Name("".into()));
    o.output_base = out_base.to_string_lossy().into_owned();
    o.output_overwrite = true;
    o.creator = parpar::args::creator_string();
    configure(&mut o);

    let env = SysEnv {
        total_mem: u64::MAX,
        free_mem: u64::MAX,
        constrained_mem: u64::MAX,
        is_64b: true,
        k_max_length: u64::MAX,
    };
    let mut shared = shared;
    let mut gen = Par2Gen::new(files, slice_def, o, shared.clone(), "utf-8", &mut shared, &env)
        .unwrap();
    let mut drv = GenDriver::new(&mut gen).unwrap();
    drv.run(&mut |_| {}).unwrap();

    let mut out = BTreeMap::new();
    for rf in &drv.out_files {
        let base = Path::new(&rf.name)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        out.insert(base, std::fs::read(&rf.name).unwrap());
    }
    (
        out,
        drv.slice_offset as f64,
        gen.opts.recovery_slices_res,
    )
}

/// One case: identical inputs and options through the C++ oracle and
/// the native pipeline; outputs must be byte-identical and the native
/// structural invariants must hold.
fn run_case(
    case: &str,
    files_fn: impl Fn() -> Vec<parpar::fileinfo::FileInfo>,
    dir: &Path,
    slice: f64,
    configure: impl Fn(&mut GenOpts) + Clone,
    expected_vols: usize,
) {
    let slice_def = SpecTerm {
        unit: SpecUnit::Bytes,
        value: slice,
        scale: 1.0,
    };
    for d in ["ffi", "nat"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    let (ffi, _, _) = run_pipeline(
        ffi_shared(false, false),
        &mut files_fn(),
        &dir.join("ffi/o"),
        &slice_def,
        configure.clone(),
    );
    let (nat, slice_offset, rec_res) = run_pipeline(
        native_shared(),
        &mut files_fn(),
        &dir.join("nat/o"),
        &slice_def,
        configure,
    );

    assert_eq!(
        ffi.len(),
        expected_vols,
        "{case}: oracle volume count (test miscalibrated?)"
    );
    assert_eq!(nat.len(), ffi.len(), "{case}: volume count differs");
    for (name, fb) in ffi.iter() {
        let nb = nat
            .get(name)
            .unwrap_or_else(|| panic!("{case}: {name} missing in native output"));
        if fb != nb {
            let off = fb
                .iter()
                .zip(nb.iter())
                .position(|(x, y)| x != y)
                .unwrap_or(usize::MAX);
            panic!(
                "{case}: {name} differs at byte {off} (ffi len {} nat len {})",
                fb.len(),
                nb.len()
            );
        }
    }
    assert_eq!(
        slice_offset, rec_res,
        "{case}: slice_offset vs recovery_slices_res invariant"
    );
}

fn slices(n: f64) -> impl Fn(&mut GenOpts) + Clone {
    move |o: &mut GenOpts| {
        o.recovery_slices = vec![SpecTerm {
            unit: SpecUnit::Slices,
            value: n,
            scale: 1.0,
        }];
    }
}

#[test]
fn e2e_gen_matches_oracle() {
    let dir = std::env::temp_dir().join("e2e_gen_inprocess");
    let _ = std::fs::remove_dir_all(&dir);
    let in_dir = dir.join("in");
    std::fs::create_dir_all(&in_dir).unwrap();
    std::fs::write(
        in_dir.join("a.bin"),
        (0..=255u8).cycle().take(2048).collect::<Vec<u8>>(),
    )
    .unwrap();
    std::fs::write(in_dir.join("b.bin"), vec![b'x'; 1000]).unwrap();

    let small = || file_info_for(&in_dir, &["a.bin", "b.bin"]);

    // simple shape: 512B slices, 3 recovery slices
    run_case("out", small, &dir.join("c1"), 512.0, slices(3.0), 3);

    // chunked path: 64K slices, 64K memory limit, 1K min chunk ->
    // multiple passes of small chunks
    run_case(
        "outc",
        small,
        &dir.join("c2"),
        65536.0,
        |o| {
            slices(3.0)(o);
            o.memory_limit = Some(65536.0);
            o.min_chunk_size = 1024.0;
        },
        3,
    );

    // larger multi-slice inputs
    let in2 = dir.join("in2");
    std::fs::create_dir_all(&in2).unwrap();
    let mut rng = 0x2au32;
    let mut next = move || {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        (rng >> 16) as u8
    };
    std::fs::write(
        in2.join("big.bin"),
        (0..400 * 1024).map(|_| next()).collect::<Vec<u8>>(),
    )
    .unwrap();
    std::fs::write(
        in2.join("med.bin"),
        (0..150 * 1024)
            .map(|i| (i * 7 & 0xff) as u8)
            .collect::<Vec<u8>>(),
    )
    .unwrap();

    let big = || file_info_for(&in2, &["big.bin", "med.bin"]);

    // multi-slice chunked: 9 slices x 5 chunks, 5 recovery
    run_case(
        "big",
        big,
        &dir.join("c3"),
        65536.0,
        |o| {
            slices(5.0)(o);
            o.memory_limit = Some(131072.0);
            o.min_chunk_size = 4096.0;
        },
        4,
    );

    // multi recovery-pass chunked: 4 slices, 10 rec slices over batches
    run_case(
        "mp",
        big,
        &dir.join("c4"),
        262144.0,
        |o| {
            slices(10.0)(o);
            o.memory_limit = Some(1638400.0);
            o.min_chunk_size = 65536.0;
        },
        5,
    );
}
