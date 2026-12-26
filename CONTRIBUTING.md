# Contributing

## Repository layout

The project is a single Cargo workspace. `crates/parpar` is the main crate
(both the library and the two binaries `parpar` and `par2`); the others are
supporting crates:

- `parpar-gf16` - GF(2^16) arithmetic, SIMD kernel dispatch, recovery-matrix
  inversion and the multiply crew
- `parpar-hasher` - MD5/CRC32 implementations, including multi-lane SIMD variants
- `parpar-backend` - creation backends behind a common trait
- `parpar-ffi` - C ABI used by the Node.js native addon and the e2e oracle
- `parpar-sys` - small platform abstractions (memory, threads)
- `parpar-ocl` - OpenCL device enumeration and host setup
- `parpar-e2e-native` - shared helpers for the e2e test suites

## Building and testing

```sh
cargo build --release
cargo test -p parpar          # main test suite
cargo test --workspace        # everything
```

Useful environment hooks while testing (undocumented but intentional - grep
`PARPAR_` / `PAR2_` in the sources for the full set):

- `PARPAR_FORCE_METHOD=<id>` - override automatic GF kernel selection
  (`1` = the arch-independent Lookup kernel). Required for any test that
  asserts pass counts, buffer counts or kernel names: GitHub's runner pool
  includes GFNI+AVX512 machines and kernel dispatch is CPU-dependent, so
  unpinned layout assertions flake by CPU lottery.
- `PAR2_TIME=1` - phase timing output for verify/repair.
- `PARPAR_DUMP_ARGS` - print resolved creation tuning.

## Formatting: do not run bare `cargo fmt`

The repository has pre-existing rustfmt drift. A plain `cargo fmt` rewrites
unrelated files and pollutes commits. Instead: run `cargo fmt --check` after
editing, and if your files are flagged, hand-format only your own hunks.
Verify with `git diff --check`. Never commit unrelated format churn.

## Compatibility constraints

These invariants shape almost every change - read them before touching output
formats or CLI behavior:

- The Node.js ParPar implementation (https://github.com/animetosho/parpar) is
  the behavioral spec. Comments referencing JS files/lines ("mirrors
  lib/fileseqreader.js") are deliberate - preserve parity unless the change is
  intentionally divergent.
- Generated `.par2` output must stay byte-compatible with the reference; the
  differential and e2e suites compare byte-for-byte.
- CLI stdout/stderr formats are pinned by tests and parsed by downstream
  consumers: sabnzbd feature-detects the binary via `-V` output, so the
  "par2cmdline-turbo version x.y.z compatible" line and exit codes 0-6 are
  contractual.
- JS number semantics are deliberate (`js_num`, `jnum`): integral floats print
  without decimals. Do not "fix" them into Rust formatting.

## Benchmarks

- Create benchmarks: the only valid reference is upstream Node.js ParPar at
  its latest master commit. Never use par2cmdline-turbo as a create reference.
- Verify/repair/scan benchmarks use par2cmdline-turbo as the reference.
- Benchmark datasets must be RAM/tmpfs-backed so numbers are CPU/pipeline-bound,
  never disk-bound.

See `AGENTS.md` for the full operational details (CI realities, perf-regression
gates, workflow quirks) - it is binding for automated agents and recommended
reading for humans.

## Pull requests

- PRs merge with merge commits.
- CI takes ~35-40 minutes end to end. The long tail is the qemu cross-arch
  test job, which is not a required check; the three perf-regression gates
  (linux-x64, linux-arm64, macos-arm64) are.
- "Implements #N" in a PR body does not auto-close the issue - close it
  manually after merging.
