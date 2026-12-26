# Architecture

A map of the codebase for developers. Every module carries a more detailed
`//!` header - this document explains how they fit together and where the
non-obvious design constraints live.

## The two binaries and the spec

The crate `parpar` builds two binaries from the same library:

- `parpar` - the modern CLI, output-compatible with the Node.js reference
  implementation (https://github.com/animetosho/parpar). **The JS
  implementation is the behavioral spec**: comments throughout the tree
  reference JS files and line numbers, and `.par2` output must remain
  byte-identical.
- `par2` - a par2cmdline-turbo drop-in replacement (`src/bin/par2.rs`,
  `cli_compat.rs`). Its stdout/stderr formats and exit codes 0-6 are a
  contract: downstream consumers like sabnzbd parse them and feature-detect
  via `-V`.

Both creation and verify/repair live in the same pipeline machinery; the
binaries differ in argument parsing and presentation.

## Crate graph

```
parpar            orchestration, CLI, pipeline, verify/repair engine
 |- parpar-backend    backend trait contracts (no deps on parpar!)
 |- parpar-gf16       GF(2^16) arithmetic, kernels, multiply crew, inversion
 |- parpar-hasher     MD5/CRC32 incl. multi-lane SIMD variants
 |- parpar-sys        platform bits (memory, threads)
 |- parpar-ocl        OpenCL enumeration/host setup
parpar-ffi        C ABI: Node.js addon + e2e oracle
parpar-e2e-native   shared e2e test helpers
```

`parpar-backend` exists so backend crates never depend on the orchestration
crate. Buffer ownership mirrors the JS addon: submitted buffers are captured
by the backend and returned through completion events, preserving zero-copy
behavior across the async boundary.

## Creation pipeline

Modules: `pipeline.rs` (driver, port of `lib/par2gen.js` lines ~1140-1565),
`generate.rs` (solver/layout half: slice sizing, memory limits, pass layout),
`readers.rs` (buffer pool, chunk/sequential readers), `outfile.rs` (recovery
volume writing), `creation.rs` (orchestration entry).

The pipeline is synchronous Rust where the JS version was callback-based.
Conceptually data flows:

```
input files -> readers (FileSeqReader/FileChunkReader)
            -> input hashing (whole-file MD5 + per-slice MD5/CRC32 lanes)
            -> staging -> multiply crew (GF(2^16) coefficients)
            -> output checksums -> recovery volume files
```

Key design points:

- **BufferPool** (`readers.rs`): all large buffers come from a pool with a
  blocking `get` and reclaim-on-drop semantics. This is load-bearing: repair
  once allocated fresh `vec!` per slice on reader threads while worker
  threads freed them, and glibc per-thread arenas fragmented into ~15G of
  retained RSS. Pool-backed zero-churn allocation brought this to ~1.9G.
  Never allocate input-sized buffers outside a pool in hot paths.
- **Passes and chunking** (`generate.rs`): when inputs do not fit memory,
  creation splits work into passes and chunk passes. The layout math depends
  on the GF kernel's grouping/chunk parameters, which are CPU-dependent -
  this is why layout-asserting tests must pin `PARPAR_FORCE_METHOD=1`.
- **Progress**: a 200ms ticker thread (`present.rs`) renders throughput and
  ETA from atomic counters; nothing in the hot path computes presentation.

## GF(2^16) kernels and the multiply crew

`parpar-gf16` auto-selects a kernel at runtime based on CPU features:
Lookup (portable), Shuffle variants (SSSE3/AVX2/AVX-512/VBMI), affine GFNI
kernels, CLMul/PMULL on aarch64, plus a JIT-compiled XOR kernel for ancient
x86. The kernel choice affects not just speed but *grouping parameters*,
which feed back into pass layout - kernel selection is therefore observable
in test output.

The multiply crew is a persistent pool of worker threads kept alive across
flushes, with tiles distributed by atomic work stealing. Sizing is
nproc-sensitive (nproc-1 on <=8-core hosts, full crew on 2 cores).

`PARPAR_FORCE_METHOD=<id>` overrides auto-selection and is the canonical way
to make kernel-dependent behavior deterministic in tests.

## Verify/repair engine

Modules: `scan.rs` (sliding-window scanner), `verify.rs` (presence map and
file classification), `repair.rs` (reconstruction), `packets.rs` (PAR2 wire
format parsing).

- **Scanning** (`scan.rs`): a rolling CRC32 window of slice_size bytes slides
  over each disk file; CRC hits confirm with MD5; confirmed matches jump
  past the block. This finds slices even in misnamed, concatenated or
  byte-shifted files. A bitmap prefilter accelerates the bulk loop.
- **Verification** (`verify.rs`): builds the block-presence map and
  classifies each target file complete/damaged/missing. Aligned fast path
  verifies intact runs in parallel across slices within files.
- **Repair** (`repair.rs`): two phases - read every needed input block once
  and feed the engine in coefficient mode (inverted recovery matrix), then
  write reconstructed outputs and copy displaced blocks into place. Since
  all reads finish before any write lands, overwriting a damaged target can
  never corrupt pending reads. Full-file rewrites stream through a
  `<target>.parpar-tmp` file and rename into place; the temp name is chosen
  to never collide with any set member.
- **I/O profiles** (`io_profile.rs`): `--io-profile` tunes readahead,
  concurrency and staging for hdd/balanced/ssd, with `auto` resolving from
  Linux sysfs queue attributes. Virtual media intentionally resolve to
  `balanced`.

## Hashing

`parpar-hasher` carries the MD5 multi-buffer machinery: scalar, SSE/AVX
lanes, AVX-512 x1/x2 kernels, aarch64 asm ports. Whole-file MD5 chains are
parallelized across lane workers; the reader streams chunk bytes through
paired x2 kernels so bytes are hashed once for two lanes at ~the cost of one.

## Testing infrastructure

- `crates/parpar/tests/` - the main suites. `e2e_integration` exercises the
  binaries end to end; tests share `CLI_TEST_MUTEX`, so one panic cascades
  `PoisonError` failures - only the first non-poison failure is real.
- `oracle/` - the C++ oracle used by the e2e suite for byte-for-byte output
  comparison.
- `fuzz/` - fuzz targets for the packet parsers.
- The perf-regression CI gates reuse `target/perf-regression-worktree` -
  never delete it.

See `CONTRIBUTING.md` for build/test commands and `AGENTS.md` for CI
realities and benchmark policy.
