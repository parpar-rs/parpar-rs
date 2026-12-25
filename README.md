# parpar-rs

Rust implementation of ParPar, the high-performance multi-threaded PAR2
recovery volume creator. The `parpar` binary is a drop-in replacement
for the original Node.js CLI: same arguments, same progress and JSON
output, `.par2` recovery files byte-identical to upstream except for
the creator packet, which names the producing implementation
(`[https://github.com/parpar-rs/parpar-rs]`) - with generation
performance at parity or faster across benchmarked workloads.

The repository also ships `par2`, a drop-in replacement for
[par2cmdline](https://github.com/Parchive/par2cmdline) /
[par2cmdline-turbo](https://github.com/animetosho/par2cmdline-turbo):
full verify/repair/create with the same command line, the same exit
codes, byte-interoperable recovery sets, and faster wall-clock
performance on every benchmarked workload (see below).

This repository contains only the Rust implementation. The original
project ([animetosho/ParPar](https://github.com/animetosho/parpar))
remains the upstream reference; its C++ compute engine is vendored
under `oracle/` solely as the differential test oracle.

## par2: drop-in replacement for par2cmdline-turbo

The `par2` binary implements the full par2cmdline command line -
verify, repair and create - and dispatches on argv[0] exactly like the
original, so the classic symlink layout works unchanged:

```
par2create  -> par2
par2verify  -> par2
par2repair  -> par2
```

Release tarballs already contain the three symlinks; to install as the
system `par2` put them ahead of `/usr/bin` in `PATH`, e.g.:

```sh
sudo tar -xJf parpar-vX.Y.Z-linux-musl-amd64.tar.xz -C /usr/local/bin
# /usr/local/bin precedes /usr/bin in the default PATH, so `par2`,
# `par2create`, `par2verify` and `par2repair` now resolve to parpar-rs
```

On Windows, copy `par2.exe` to `par2create.exe`/`par2verify.exe`/
`par2repair.exe` if you use those entry points (NTFS symlinks work
too).

### Compatibility

Validated against par2cmdline-turbo on a scenario matrix, byte-for-byte:

- exit codes 0/1/2/3/4/5/6 match exactly across intact, repairable,
  unrepairable and invalid-input scenarios
- sets created by parpar-rs verify and repair byte-perfect under
  par2cmdline-turbo, and vice versa - the implementations are
  interchangeable, not just self-consistent
- creation slice sizing (default block count 2000, `-b`/`-s` binary
  search, multiple-of-4 rounding, the 32768 source-block ceiling)
  matches par2cmdline exactly
- flags: `-a -b -s -r -rk -rm -rg -c -f -u -l -n -R` for creation,
  `-p -O -N -S` for verify/repair, `-B -v -q -qq -t -T -m` universally,
  `--` fencing, position-independent `@filelist` with whitespace
  trimming, `*`/`?` wildcard expansion in positional inputs
- `-p` purges recovery files after a successful repair exactly like the
  original
- as an additive extension, creation accepts `--auto-slice-size`: an
  explicitly small `-s` block size is then scaled up automatically if it
  would exceed the 32768 source-block ceiling
- hostile or corrupt `.par2` input is rejected with the same classes of
  validation errors instead of hanging or crashing; malicious stored
  paths (absolute, `..` traversal) are sanitized, with `..` replaced by
  `%2E%2E` like par2cmdline-turbo

Documented deliberate deviations:

- repairs patch damaged blocks in place instead of renaming the
  original file to `.1` first. Only slices already known-bad are
  written and the result is hash-verified before success is reported,
  so no good data can be lost; this also avoids the extra read/write
  round-trip
- scanning always covers the whole scan target (equivalent to running
  the original with `-N`); `-N`/`-S` are accepted but do not change
  behavior. This recovers strictly more data (misnamed and
  content-shifted files) at some scan cost on huge directory trees
- `-O` follows the current upstream spec (rename-only repair of files
  fully present under wrong names); older par2cmdline releases reject
  the flag entirely
- `-T` is accepted for script compatibility but advisory-only. `-m` is
  honored during creation as a memory/performance trade-off; automatic
  memory use remains conservative by default
- recovery volume filenames use two digit groups (`vol00+01`) where
  par2cmdline uses minimal width (`vol0+1`); both are valid per the
  PAR2 spec and parse interoperably
- recovery *slice counts* match par2cmdline exactly for every sizing
  flag combination (`-r`/`-rk`/`-rm`/`-rg`/`-c`, including the packet-
  overhead-aware absolute-size math), but the distribution of slices
  across volume files can differ from par2cmdline's exact pow2 series,
  and explicit `-n` file counts are approximated rather than exact.
  The resulting sets are valid PAR2 and repair byte-perfect under
  either implementation

### Performance

Verify and repair run several times faster than par2cmdline-turbo in
wall clock at equal cpu cost on every machine tested - the margin
widens with core count because turbo's paths are largely serial while
parpar-rs spreads work across the whole crew. Numbers change with
every release - current measurements, methodology and the
self-contained reproduction harness (`scripts/bench.py`) live in
[BENCHMARKS.md](BENCHMARKS.md).

turbo verifies single files strictly single-threaded - cpu time equals
wall time - so its single-file verify time cannot improve on any
machine. parpar-rs verifies slices in parallel across all cores with
near-linear scaling; `-t` controls verification threads, and `-t1`
restores sequential io for spinning disks. The verify/repair pipeline
hashes with the same stitched SIMD techniques as turbo (lane-parallel
MD5 + carry-less-multiply CRC32), assigns aligned-verified slices in
place instead of re-scanning them, parallelises the sliding scan both
across files and within large files, and verifies repaired slices in
parallel.

## Install

From [crates.io](https://crates.io/crates/parpar) - installs both the
`parpar` and `par2` binaries:

```sh
cargo install parpar
```

From [npm](https://www.npmjs.com/package/@parpar-rs/parpar) - prebuilt
binaries for linux x64/arm64, macOS x64/arm64 and windows x64, including
the `par2create` / `par2verify` / `par2repair` entry points:

```sh
npm install -g @parpar-rs/parpar
```

For Debian-based systems there is an APT repository with packages for
amd64 and arm64, published for `buster`, `bullseye`, `bookworm` and
`trixie` (the static musl build serves every distro) - the package
provides `par2`, so sabnzbd-style dependencies resolve.
`software-properties-common` is not needed (and is unavailable in
trixie); write the source file directly in deb822 format:

```sh
sudo apt-get update
sudo apt-get install -y ca-certificates wget
sudo install -d -m 0755 /etc/apt/keyrings
sudo wget -qO /etc/apt/keyrings/parpar-rs.asc \
  https://parpar-rs.github.io/parpar-rs/public.key
sudo tee /etc/apt/sources.list.d/parpar-rs.sources >/dev/null <<'EOF'
Types: deb
URIs: https://parpar-rs.github.io/parpar-rs/repo
Suites: trixie
Components: main
Signed-By: /etc/apt/keyrings/parpar-rs.asc
EOF
sudo apt-get update
sudo apt-get install parpar-rs
```

Replace `trixie` with your release codename.

## Build

```sh
cargo build --release -p parpar
```

The build is pure Rust - no C++ toolchain or runtime needed. The
vendored reference implementation (`oracle/`, via `parpar-sys` +
cmake) is compiled only for the differential test suite, never for
the shipped binaries.

## Backend selection (environment variables)

| Variable | Effect |
| --- | --- |
| `PARPAR_OCL_LIBRARY=/path/libOpenCL.so` | Override the OpenCL runtime soname (custom ICD; a bogus path simulates an absent runtime) |
| `PARPAR_DUMP_ARGS=1` | Dump parsed CLI arguments as JSON (debug) |
| `PARPAR_NO_PACKED=1` | Disable interleaved packed staging; forces the legacy per-input path (benchmarking/debug) |
| `PARPAR_DIRECT_STAGE=0` | Disable direct interleaved staging for non-identity kernels (benchmarking/debug) |
| `PARPAR_CTRL_PREFETCH=1` | Re-enable controller-driven prefetch hints (off by default; costs ~20% crew cpu on Zen 4) |
| `PARPAR_EXPANDED_INPUT=0` | Disable the expanded-plane input layout (on by default on aarch64) |

## OpenCL

OpenCL is loaded at runtime, never linked: `libOpenCL.so`,
`libOpenCL.so.1`, `libOpenCL.so.1.0.0` on POSIX and `OpenCL.dll` on
Windows, mirroring the C++ loader. No runtime or no suitable device
means CPU-only processing with the same diagnostics as the reference
implementation.

## Method selection

`--method` accepts the same GF16 kernel names as the reference CLI.

Kernel coverage:

| Methods | Kernels | Verification |
| --- | --- | --- |
| 1-3 | Lookup (+ labelled variants) | native |
| 4, 28, 29 | NEON Shuffle, CLMul NEON, CLMul SHA3 | QEMU aarch64, e2e |
| 10-12 | SSSE3/AVX/AVX2 Shuffle | native, e2e |
| 13, 14, 16, 20 | AVX512 Shuffle, VBMI, Shuffle2x, static Xor-Jit | Intel SDE + FFI differential, e2e |
| 15 | Shuffle2x AVX2 | native, e2e |
| 17-19 | Xor SSE2 + static Xor-Jit SSE2/AVX2 | native, e2e |
| 21-26 | GFNI/AVX2/AVX512 Affine + Affine2x | Intel SDE + FFI differential, e2e |
| 5-9, 27, 30, 31 | SVE/SVE2/RVV, AVX512-BMM | unimplemented: no stable-Rust intrinsics (BMM: ISA cancelled upstream) |

Explicitly requested unsupported methods error cleanly
(`GF16 method not supported on this CPU`); the reference build crashes
with SIGILL in that situation. Auto selection mirrors the C++ priority
order (GFNI affine > VBMI > AVX512 > AVX2 > SSE). The C++ XOR-Jit
methods are served by static bit-plane kernels computing the identical
transform; auto still prefers Shuffle AVX2 over the static XOR path
since the JIT speed advantage does not exist in a static port.

## Platforms

| Target | Status |
| --- | --- |
| `x86_64-unknown-linux-gnu` | Full suite incl. C++ oracle; SSE2/AVX2/PCLMUL kernels + x86 asm MD5 |
| `aarch64-unknown-linux-gnu` | `cargo check` + CI-verified; NEON/CLMul/SHA3 kernels verified under QEMU e2e |
| `x86_64-pc-windows-msvc` | `cargo check` + CI-verified (`seek_read`/`seek_write` I/O paths) |
| `x86_64-apple-darwin`, `aarch64-apple-darwin` | `cargo check` + CI-verified |
| `riscv64gc-unknown-linux-musl` | scalar Lookup verified under QEMU e2e (RVV unimplementable on stable Rust) |

CI (`.github/workflows/test-rust.yml`) runs the differential suite on
Linux, native-crate tests plus release builds on macOS/Windows/ARM64,
qemu aarch64/riscv64 cross-architecture tests, Intel SDE coverage of
the AVX512/VBMI/GFNI kernels, and a no-C++-linkage check.

## Performance

Creation is competitive with upstream ParPar - ahead on AVX2-only x86
and aarch64 hardware, behind on GFNI machines and single-file inputs
where the reference's fused read/hash/prepare pass still wins - and
well ahead of par2cmdline-turbo in both wall clock and cpu cost.
Because recovery computation overlaps the input pipeline, wall clock
barely moves between 0% and 50% redundancy - redundancy is effectively
free at typical levels. Numbers move with every release; current
measurements, methodology and the reproduction harness
(`scripts/bench.py`) live in [BENCHMARKS.md](BENCHMARKS.md). An
interactive dashboard generated from the curated controlled-hardware
benchmark data is published at
[parpar-rs.github.io/parpar-rs/benchmarks/](https://parpar-rs.github.io/parpar-rs/benchmarks/).
The pipeline uses parallel per-file MD5 lane
workers, zero-copy slice handoff to the compute backend, a persistent
worker crew with atomic work-stealing tile distribution, and
tile-major scheduling so input tiles stay cache-hot across recovery
outputs. Input hashing uses a port of the reference x86 MD5x2
assembly. On non-x86 targets the NEON GF16 kernels and scalar hasher
fallbacks are used.

Large-slice archival creation avoids repeated input reads adaptively.
When `--seq-read-size` is not explicit, parpar-rs chooses the coarsest
strip layout that fits a conservative process-memory estimate. Automatic
selection is capped at 1/8 of effective memory and half of available
memory, so the same binary remains safe on small machines; memory-limited
systems automatically use finer partial passes or the original upstream
layout. `--io-profile=hdd` and `--io-profile=ssd` relax the automatic
layout budget to half of effective/available memory to prefer fewer
physical input passes, and apply storage-specific read queue defaults.
The `par2` verify and repair commands accept the same option:
`--io-profile=hdd` serializes input reads behind a single disk
position while hashing and recovery computation stay parallel, so a
rotational device sees one sequential read stream.
An explicit `-m` opts into larger layouts (for example full-slice
single-pass creation on a large host), while `--seq-read-size` preserves
the upstream behavior exactly. The estimator includes solver, read-buffer
and in-flight write memory but is still not a hard RSS cap. Measured
memory/pass trade-offs are documented in
[BENCHMARKS.md](BENCHMARKS.md#large-slice-archival-creation-skylake-sp).

## Layout

- `crates/parpar` - `parpar` creation CLI, `par2` verify/repair/
  create drop-in binary, solver, pipeline, file info, backend routing
- `crates/parpar-backend` - shared traits (`GfProc`, `ComputeBackend`,
  composite CPU/GPU proc)
- `crates/parpar-gf16` - GF(2^16) math, CPU kernels, `NativeGfProc`
- `crates/parpar-hasher` - MD5 (x86 asm kernel, multi-buffer), CRC32
- `crates/parpar-ocl` - runtime OpenCL loader + host backend
- `crates/parpar-ffi`, `crates/parpar-sys` - reference oracle bindings
  (test-only dev-dependency of the differential suite)
- `crates/parpar-e2e-native` - cross-platform e2e tests against the
  native pipeline only (no FFI, no C++ toolchain)
- `oracle/` - vendored reference C++ compute engine (gf16/hasher),
  built only for the differential test oracle; nothing shipped links
  or includes it

## Tests

```sh
cargo test --workspace --all-targets
```

Differential tests compare native and FFI output byte-for-byte; OpenCL
tests run when a device is present and skip cleanly otherwise;
`e2e_gen` compares against the FFI oracle binary (`PARPAR_FFI_BIN`)
or, opt-in, the original JavaScript implementation via `PARPAR_JS`.

Performance is gated in two layers. Release-mode `perf_gate` tests enforce
architecture-independent catastrophe floors (broken SIMD dispatch, scalar
fallbacks, accidentally serial pipelines). Percent-level regressions are
caught by `.github/workflows/perf-regression.yml`, which builds the merge
base/parent and candidate, then runs `scripts/perf_regress.py` on the same
runner: paired interleaved create/verify/repair/scan workloads (including a
memory-limited multi-pass creation shape) plus forced GF-method creation
shapes. The check fails when best-of-N and paired-median ratios regress by
10% or more in either wall time or cpu time (cpu time exposes regressions
hidden by excess host parallelism). To run the same comparison locally:

```sh
python3 scripts/perf_regress.py --base "$(git merge-base origin/master HEAD)" --candidate HEAD
```

The harness reuses build artifacts under `target/perf-regression-*`; pass
`--help` for workload sizes, repetition counts, thresholds, and comparing
prebuilt binary directories.

## Releasing

Publishing a GitHub release runs two independent pipelines:
`build-rust.yml` builds the binary for every matrix target, uploads
the assets, repackages the linux-musl builds into `.deb` files,
publishes them to the APT repository on the `gh-pages` branch
(via [apt-repo-action](https://github.com/smeinecke/apt-repo-action))
and publishes the npm platform packages plus the main
`@parpar-rs/parpar` package. `publish-crates.yml` publishes the five workspace crates to
crates.io in dependency order. All three channels are idempotent -
versions already present are skipped, so a re-run resumes partial
failures - and both refuse tags that do not match the crate versions.

Auth is two repository secrets: `CARGO_REGISTRY_TOKEN` for crates.io
and the `APT_SIGNING_KEY` / `APT_SIGNING_PUBKEY` /
`APT_SIGNING_KEY_PASSPHRASE` triple for APT repository signing. npm uses
[trusted publishing](https://docs.npmjs.com/trusted-publishers/) - the
workflow mints a GitHub OIDC token that npm exchanges for a short-lived
publish credential, so no npm token is stored at all and provenance
attestations are generated automatically. Before
tagging, verify the matrix compiles - the `build-rust.yml`
`workflow_dispatch` trigger does a dry-run build (including the deb and
npm assembly, but no publishing) with no upload:

```sh
gh workflow run build-rust.yml
gh run watch
```

or cross-check locally (same command CI uses, per target):

```sh
for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl \
         riscv64gc-unknown-linux-musl; do
  cargo build --release --target "$t" -p parpar
done
```

Version bumps touch the `version` field of all five publishable
crates (`crates/parpar*/Cargo.toml`, kept in lockstep) plus the
inter-crate dependency requirements - the publish pipeline's preflight
check enforces consistency. Creator strings need no attention: they
derive from `CARGO_PKG_VERSION` at build time.
