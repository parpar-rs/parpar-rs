# Changelog

Notable user-facing changes per release, curated from git history.
Releases are tagged `vX.Y.Z`; the crate version in `crates/parpar/Cargo.toml`
is authoritative.

## v0.8.8 (2026-12-27)

### Added
- `--io-profile` (create/verify/repair): I/O tuning profiles `hdd`, `balanced`,
  `ssd` plus `auto` detection from Linux sysfs queue attributes
- ETA display on create, verify and repair progress output (`eta_seconds` in
  JSON progress events)

### Performance
- Apple Silicon creation: real SHA3/CLMUL multiply with paired width-64 output
  passes, paired-file x4 input hashing, lockstep MD5 x2 kernel and
  Apple-specific batching/work-stealing. M4 create-multi 4.17s -> 2.09s,
  M3 1.86s - roughly 2x faster, and ~1.6-2.2x ahead of upstream Node.js
  ParPar on both machines

### Fixed
- Repair memory usage: a 21G repair set that previously exceeded 15G RSS now
  peaks around 1.9G (buffer pooling + byte-bounded staging + streaming
  full-file rewrites)
- Repair temp-file naming could collide with real files; feed readers could
  hang on error paths; 32-bit overflow in staging arithmetic

## v0.8.7 (2026-12-25)

### Added
- Progress output during `par2` verify and repair
- Create progress now reports throughput and the current input file
- Automated benchmark charts published to the project site

### Fixed
- Debian APT repository instructions (deb822 format)

## v0.8.6 (2026-12-23)

### Fixed
- Recursive par2 sizing and auto-slice opt-in behavior

## v0.8.5 (2026-12-23)

### Added
- Memory-conservative adaptive creation: partial-pass creation for large slice
  sizes, honoring nested cgroup and rlimit memory constraints

### Performance
- xorjit codegen rewrite: register residency, aligned moves, pair-shared CSE;
  prefer xorjit over shuffle on SSSE3-without-AVX cores (large win on Core 2,
  Atom and similar)
- Vectorized XOR finish, parallel output on x86, slice-by-8 CRC32

### Fixed
- Windows x64 ABI in the xorjit codegen; VirtualAlloc for Windows JIT memory

## v0.8.4 (2026-12-20)

### Added
- armv5te support (Kirkwood/Feroceon cores, no 64-bit atomics)
- CLMul (NEON) kernel selectable on all aarch64, enabling crypto-less ARM cores

### Fixed
- aarch64 crash and output race in the multiply crew partitioning; worker
  stack overflow
- Auto-select Shuffle (SSSE3) on pre-AVX2 x86 hosts
- Recovery crew sizing on small hosts (nproc-1 on <=8 cores, full crew on 2 cores)

## v0.8.3 (2026-12-19)

### Performance
- AVX-512 MD5 kernels (vpternlogd/vprold x1+x2, 16/32-lane multi-block)
- arm64/Apple MD5 dispatch refinements

### Fixed
- Progress tickers no longer linger in their 200ms sleep on stop

## v0.8.2 (2026-12-17)

### Performance
- Fused packed multiply for Shuffle AVX512/VBMI and AVX2; fused multi-input
  packed multiply for x86 affine kernels
- ARM packed multiply fast paths, direct input staging on ARM, output checksum
  fused into gather
- Direct interleaved staging for non-identity kernels on x86

## v0.8.1 (2026-12-16)

### Fixed
- FFI teardown race: stop the transfer thread before ending workers
- Project moved to the parpar-rs organization

## v0.8.0 (2026-12-16)

### Added
- `-t` wired into verification as the sequential-I/O escape hatch
- Parallelized aligned verification across slices within files
- End-to-end coverage of the scan/verify/repair engine

## v0.7.4 (2026-12-14)

### Added
- Distribution channels: crates.io, npm (esbuild-style platform packages),
  Debian packaging with APT repository

## v0.7.3 (2026-12-14)

### Fixed
- Die silently on SIGPIPE in the par2 binary (matches par2cmdline behavior)

## v0.7.2 (2026-12-14)

### Changed
- `-V` reports a turbo-compatible identity so downstream consumers
  (e.g. sabnzbd) feature-detect the binary correctly

## v0.7.1 (2026-12-14)

### Fixed
- Match par2cmdline absolute-size redundancy calculation and `-f` edge semantics

## v0.7.0 (2026-12-14)

### Added
- **Verify and repair**: PAR2 packet reading/parsing, sliding-window block
  scanner, recovery-matrix inversion, verify/repair orchestration, and a
  par2cmdline-compatible `par2` binary with create/verify/repair
- Parallelized verification - repair speed at parity with par2cmdline-turbo
- Rename-only repair mode; wildcard/filelist expansion fidelity
- Load extra `.par2` files as packet sources

### Fixed
- Hardening against hostile or malformed input: inconsistent slice sizes,
  scan short reads, path sanitization for nested repairs, cross-file
  clobbering of displaced copies, foreign-set recovery packet filtering

## v0.6.0 (2026-12-13)

### Changed
- Repository flattened to the standalone Rust-only layout

### Performance
- Persistent compute crew across flushes; multiply tiles distributed by atomic
  work stealing; fan-out scales to full cores at high redundancy
- Parallel per-file MD5 chains across lane workers; zero-copy slice views into
  multi-slice read buffers

### Fixed
- Numerous scan/error/validation behaviors aligned with the JS reference
  implementation; stdout EPIPE tolerance; SIGXFSZ handling like Node

## v0.5.4 (2026-12-11)

### Fixed
- Stale recovery data on inputless chunk passes; <64B tail panic
- OpenCL enumeration and local-memory sizing guards
- Non-x86_64 build fixes carried further; Windows errno parity

### Performance
- Overlap recovery writes with recovery-data production
- Fused multi-source CLMul NEON with interleaved staging

## v0.5.3 (2026-11-05)

### Fixed
- Non-x86_64 builds

## v0.5.2 (2026-11-05)

### Performance
- Parallel chunk reads with zero-copy buffers; overlapped read+hash
- GF(2^16) kernel parity with the C++ implementation (runner inlining, SIMD
  table generation)

## v0.5.1 (2026-11-04)

### Fixed
- `-r` specification crash; 2GB event-mailbox retention; silent test skips

## v0.5.0 (2026-11-04)

First tagged release of the Rust implementation.

- PAR2 recovery volume creation, byte-compatible with the Node.js reference
  implementation (whose git history this repository builds upon)
- SIMD GF(2^16) kernels for x86 (SSE2 through AVX-512, GFNI) and aarch64 NEON
- OpenCL support; C FFI used by the Node.js native addon
