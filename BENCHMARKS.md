# Benchmarks

Methodology, reproduction instructions, and results for parpar-rs
performance measurements.

Software under test: **parpar-rs** (musl static build with mimalloc)
vs **ParPar** (the upstream project parpar-rs ports, and the fastest
PAR2 creator - creation only, it has no verify/repair) vs
**par2cmdline-turbo 1.5.0** (the fastest par2-compatible
verify/repair implementation; built from source on each machine).

## Methodology

**Datasets:**

- `multi` - 20 files of 100 MiB each, 2000 MiB total (a typical
  usenet-style multi-file post)
- `single` - one 2 GiB file (worst case for parallel pipelines: within
  one file, the per-file MD5 chain is serial)

**Protocol:**

- 1 MiB slices, true 10% redundancy (`-r10%`, 200 recovery slices for
  the multi set) unless noted. This is the heavy-compute shape: at 10%
  redundancy the GF(2^16) recovery computation dominates creation.
- Data lives on tmpfs: measurements are cpu/pipeline-bound, never
  disk-bound. Spinning-disk results will differ.
- Every measurement uses three repetitions with state reset before
  each run (creation outputs deleted; both implementations refuse to
  overwrite). Reported wall clocks are medians. cpu time (user +
  system) is captured alongside: it exposes *efficiency* separately
  from *latency*.
- All machines are shared/noisy; treat differences under ~5% as noise.

## Regression gating

The benchmark rows above compare implementations and tune kernels; they
are intentionally informational. Commit regressions are gated separately
by `.github/workflows/perf-regression.yml` using
`scripts/perf_regress.py`: baseline and candidate binaries are built from
the two compared revisions, then measured on the same runner in paired
interleaved order. The workload set covers create-single, create-multi,
memory-limited multi-pass creation, verify-single, verify-multi, corruption
repair, misaligned scan/repair, and every mutually supported distinct
native GF kernel implementation through forced-method creation. A method
that is selectable in the baseline but disappears in the candidate fails as
an availability/dispatch regression even before timing.

Because both builds see the same CPU, filesystem, noise weather, and input
bytes, machine speed cancels out; a failure requires best-of-N and
paired-median ratios to regress by at least 10% in either wall time or cpu
time. The cpu-time oracle also catches work-efficiency regressions that a
many-core host can hide in wall time but that become visible on fewer-core
machines. This is the percent-level complement to the release-mode
`perf_gate` catastrophe floors. Local use:

```sh
python3 scripts/perf_regress.py --base HEAD^ --candidate HEAD
```

## Test systems

| system | arch | CPU | cores | relevant ISA | kernel selected | ParPar ref |
| --- | --- | --- | --- | --- | --- | --- |
| Sandy Bridge | x86-64 | 2x Intel Xeon E5-2670, 2.60GHz | 16C/32T | AVX, SSSE3 | Shuffle (SSSE3) | 0.6.0 |
| Broadwell | x86-64 | 2x Intel Xeon E5-2680 v4, 2.40GHz | 28C/56T | AVX2 | Shuffle (AVX2) | 0.6.0 |
| Neoverse-N1 | aarch64 | Ampere Neoverse-N1 | 12 | NEON, PMULL | CLMul (NEON) | 0.4.6 |
| Zen 1 | x86-64 | Ryzen 7 1700X | 8C/16T | AVX2 | Shuffle (AVX2) | 0.6.0 |
| Kaby Lake-R | x86-64 | Intel Core i7-8550U, 1.80GHz | 4C/8T | AVX2 | Shuffle (AVX2) | 0.6.0 |
| Zen 3 | x86-64 | Ryzen 7 5800X | 8C/16T | AVX2, VAES, VPCLMULQDQ | Shuffle (AVX2) | 0.6.0 |
| Zen 4 | x86-64 | Ryzen 9 7950X3D | 8 CPU | GFNI, AVX-512, VBMI | Affine (GFNI+AVX512) | 0.6.0 |
| Zen 5 | x86-64 | Ryzen 9 9950X | 4 CPU | GFNI, AVX-512, VBMI | Affine (GFNI+AVX512) | 0.6.0 |
| Alder Lake-N | x86-64 | Intel N100 (Gracemont) | 4C/4T | GFNI, AVX2, VAES, VPCLMULQDQ | Affine (GFNI+AVX2) | 0.6.0 |
| Apple M4 | aarch64 | Apple M4 | 8 CPU | NEON, PMULL, SHA3 | CLMul (SHA3) | 0.6.0 |
| Apple M3 | aarch64 | Apple M3 | 11 CPU | NEON, PMULL, SHA3 | CLMul (SHA3) | 0.6.0 |
| Cortex-A72 | aarch64 | Broadcom BCM2711 Cortex-A72, 1.50GHz (Pi 4) | 4C/4T | NEON, CRC32 | CLMul (NEON) | 0.6.0 |
| Atom N2800 | x86-64 | Intel Atom N2800, 1.86GHz (Bonnell) | 2C/4T | SSSE3 (no SSE4/AVX) | XOR-Jit (SSE2) | n/a |
| Core 2 Duo | x86-64 | Intel Core 2 Duo E7500, 2.93GHz (Wolfdale) | 2C/2T | SSSE3 (no SSE4.2/AVX) | Shuffle (SSSE3) | n/a |
| Athlon II X4 | x86-64 | AMD Athlon II X4 630, 2.80GHz (K10/Propus) | 4C/4T | SSE3+SSE4a (no SSSE3!) | XOR-Jit (SSE2) | n/a |
| Kirkwood | armv5te | Marvell Feroceon 88FR131, 1.20GHz | 1 | (none: no NEON/SIMD) | Lookup | n/a |

Comparability notes:

- The Neoverse-N1 row was measured against ParPar 0.4.6; all other
  rows against ParPar 0.6.0.
- The Zen 5, both Apple and the Cortex-A72 rows used the reduced
  `--small` dataset (1 GiB single + 10x50 MiB multi); internally
  consistent per row but not comparable to the full-dataset rows.
- The Kirkwood row used a 16 MiB dataset (1 file single, 8x2 MiB
  multi, -s256K -r10%) fitting its 244 MiB RAM; no reference
  implementation exists for armv5 (no node for ParPar, no turbo
  build) so only absolute numbers are recorded.
- The Apple rows run inside a linuxkit VM on the host's macOS Docker
  Desktop (the benchbox setup below): cpu-side kernel work is native
  aarch64, but the memory hierarchy is virtualized - absolute numbers
  are lower than bare-metal M-series would produce. The M3 and M4
  bench boxes, and the Zen 4 (Ryzen 9 7950X3D) box used for the
  AVX-512 MD5 measurements in the negative results below, were
  contributed by
  [@nolombic](https://github.com/nolombic) - thanks!
- The Broadwell host runs co-resident VMs; cpu-s figures there are
  inflated by spin-wait contention for both implementations equally.
  Same-hour relative comparisons stand; absolute numbers run ~30-40%
  slower than a quiet machine would show.
- The Zen 1 and Alder Lake-N rows were measured with post-v0.8.3
  master builds (Zen 1: ba60f0c; Alder Lake-N: d7af9df, including
  the small-host auto-thread fix) against ParPar 0.6.0. Both are
  production hosts with light incidental load (a KVM/NAS box and a
  web/vpncloud node); per the methodology, <5% diffs are noise.
- The Sandy Bridge row was measured with master build 8798a58
  (including the SSSE3 auto-dispatch fix) on an idle Proxmox host
  against ParPar 0.6.0.
- The Atom N2800 row used a reduced dataset (200 MiB single, 4x50 MiB
  multi - the machine has 2 GiB RAM and a small tmpfs) against turbo
  1.5.0; ParPar has no useful presence there since turbo is the
  relevant low-end reference. Numbers are not comparable to other rows.

- The Kaby Lake-R row was measured with master build d7af9df
  (including the small-host auto-thread fix) on an idle laptop
  against ParPar 0.6.0.

## Results: creation

Wall clock (cpu time in parentheses). Lower is better.

| workload | parpar-rs | ParPar | par2cmdline-turbo |
| --- | --- | --- | --- |
| **Sandy Bridge** | | | |
| multi | **4.57 s** (135 cpu-s) | 15.42 s (452 cpu-s) | 8.12 s (98 cpu-s) |
| single | **7.42 s** (137 cpu-s) | 16.22 s (475 cpu-s) | 8.38 s (102 cpu-s) |
| **Broadwell** | | | |
| multi | **3.01 s** (98 cpu-s) | 3.79 s (114 cpu-s) | 7.41 s (128 cpu-s) |
| single | **6.42 s** (110 cpu-s) | 6.63 s (133 cpu-s) | 7.29 s (134 cpu-s) |
| **Neoverse-N1** | | | |
| multi | **6.43 s** (52 cpu-s) | 7.53 s (71 cpu-s) | 9.39 s (70 cpu-s) |
| single | **6.82 s** (55 cpu-s) | 8.07 s (76 cpu-s) | 12.04 s (72 cpu-s) |
| **Zen 1** | | | |
| multi | **5.69 s** (82 cpu-s) | 6.23 s (82 cpu-s) | 6.86 s (67 cpu-s) |
| single | **6.01 s** (85 cpu-s) | 6.61 s (86 cpu-s) | 7.09 s (69 cpu-s) |
| **Kaby Lake-R** | | | |
| multi | **6.85 s** (51 cpu-s) | 8.22 s (57 cpu-s) | 8.83 s (55 cpu-s) |
| single | **7.83 s** (60 cpu-s) | 8.42 s (60 cpu-s) | 8.98 s (57 cpu-s) |
| **Zen 3** | | | |
| multi | **3.42 s** (31 cpu-s) | 3.6 s (31 cpu-s) | 4.75 s (38 cpu-s) |
| single | 4.22 s (31 cpu-s) | **3.9 s** (32 cpu-s) | 4.89 s (35 cpu-s) |
| **Zen 4 (7950X3D)** | | | |
| multi | 2.62 s (14 cpu-s) | **2.0 s** (13 cpu-s) | 4.26 s (13 cpu-s) |
| single | 4.61 s (18 cpu-s) | **4.15 s** (15 cpu-s) | 4.43 s (12 cpu-s) |
| **Zen 5** | | | |
| multi | 1.61 s (4 cpu-s) | **0.81 s** (3 cpu-s) | 1.41 s (3 cpu-s) |
| single | 1.40 s (4 cpu-s) | **1.11 s** (3 cpu-s) | 1.41 s (3 cpu-s) |
| **Alder Lake-N (N100)** | | | |
| multi | **8.85 s** (31 cpu-s) | 18.23 s (70 cpu-s) | 9.14 s (30 cpu-s) |
| single | 11.51 s (41 cpu-s) | 19.82 s (76 cpu-s) | **9.51 s** (32 cpu-s) |
| **Apple M4** | | | |
| multi | **0.41 s** (2.5 cpu-s) | 0.40 s (2.2 cpu-s) | 0.72 s (2.0 cpu-s) |
| single | 1.60 s (8.5 cpu-s) | **1.45 s** (7.2 cpu-s) | 1.72 s (7.2 cpu-s) |
| **Apple M3** | | | |
| multi | **0.39 s** (2.9 cpu-s) | 0.40 s (2.6 cpu-s) | 0.78 s (2.2 cpu-s) |
| single | 1.59 s (9.2 cpu-s) | **1.47 s** (7.8 cpu-s) | 1.71 s (7.6 cpu-s) |
| **Cortex-A72** | | | |
| multi | **5.18 s** (17 cpu-s) | 8.24 s (28 cpu-s) | 5.36 s (17 cpu-s) |
| single | 17.32 s (55 cpu-s) | 29.87 s (103 cpu-s) | **16.73 s** (59 cpu-s) |
| **Atom N2800** (200 MiB) | | | |
| multi | **2.75 s** | - | 2.78 s (7.6 cpu-s) |
| single | **2.78 s** | - | 2.84 s (7.7 cpu-s) |
| **Core 2 Duo E7500** (256 MiB) | | | |
| single | **1.47 s** (2.5 cpu-s) | - | 1.49 s (2.4 cpu-s) |
| **Athlon II X4 630** (256 MiB) | | | |
| single | **1.57 s** (4.8 cpu-s) | - | 1.56 s (4.5 cpu-s) |
| **Kirkwood** (16 MiB) | | | |
| multi | 4.06 s (3.5 cpu-s) | - | - |
| single | 4.05 s (3.4 cpu-s) | - | - |

- **AVX2-only x86 (Broadwell, Zen 3): parpar-rs keeps the multi-file
  edge** - ~20% better wall clock on Broadwell with ~14% less cpu,
  ~5% on Zen 3 at equal cpu. Direct interleaved staging and the fused
  packed multiply skip copy passes that cost most on a dual-socket
  NUMA box.
- **GFNI hardware (Zen 4, Zen 5): ParPar stays ahead.** parpar-rs is
  near cpu parity (~14 cpu-s on the 7950X3D) but the reference still
  wins the wall clock, and wins decisively on the small Zen 5 VM. The
  residual delta is pipeline-side (feed and recovery-hash lanes), not
  the multiply: in isolation both kernels reach ~55 GB/s/core on the
  7950X3D.
- **ParPar also wins the single-file shape on all three newer x86
  machines and both Apple boxes** - within one file the input checksum
  is a serial dependency, and the reference's fused read/hash/prepare
  pass hides it better. On M4 the remaining gap is ~10% (1.60 vs
  1.45 s): the serial MD5 lane runs ~0.79 GB/s for both projects
  (measured on ParPar's `-r0` hash-only path: 1.23 s vs our 1.31 s),
  so the residual is feed-stretch - the hash thread losing cycles to
  the recovery crew's memory traffic - not hashing strategy.
  parpar-rs still wins single-file on Broadwell and Neoverse-N1.
- **Apple Silicon multi-file is at parity** (0.39 vs 0.40 s) while
  turbo trails ~1.8x behind - the virtualized memory hierarchy costs
  everyone equally.
- **Neoverse-N1 creation is ~15% ahead of ParPar** in wall clock and
  burns ~27% less cpu for identical mathematical work. The win comes
  from the ARM-specific data path: expanded low/high/low^high input
  planes, 32-input packed CLMUL passes, and direct interleaved
  staging. Explicit source prefetch is disabled because it costs
  front-end throughput on N1.
- **Zen 1 slots into the AVX2-family picture**: its half-rate
  256-bit datapath costs everyone equally, and parpar-rs keeps its
  usual edge (~9% wall over ParPar at equal cpu, ~22% more cpu than
  turbo for the same math).
- **Kaby Lake-R (i7-8550U) sweeps every row** - the 15W mobile part
  keeps the AVX2 creation edge (1.2x multi / 1.1x single over ParPar)
  and, unlike the N100, also takes the repair and scan rows, though
  the scan margin compresses to 1.1x - four weak cores again leave
  little room for the parallel scan's overhead.
- **GFNI without AVX-512 (Alder Lake-N) flips the GFNI story.**
  ParPar collapses to ~2x slower wall at ~2x the cpu - its GFNI
  kernels are AVX-512-only, so on GFNI+AVX2 silicon it falls back to
  a much weaker method, while our Affine (GFNI+AVX2) kernel holds
  up and wins the multi-file shape outright. turbo still leads the
  single-file shape (9.51 vs 11.51 s at ~25% less cpu) - on four
  Gracemont cores the serial-MD5 lane plus pipeline overhead, not
  the multiply, is what costs us.
- turbo *vendors ParPar's gf16 kernels*, so turbo and ParPar burn
  nearly identical cpu on the multi-file shape. turbo then loses wall
  clock to pipeline serialization on top - on Broadwell it is 2.4x
  behind both.
- **Pre-AVX2 x86 (Sandy Bridge): kernel choice is everything.** With
  the SSSE3 auto-dispatch fix, parpar-rs wins every row - 1.8x over
  turbo on multi-file creation (4.57 vs 8.12 s) while ParPar's own
  fallback path lands on a lookup-class kernel and trails ~3.4x
  behind at ~3.3x the cpu. Before the fix parpar-rs auto-selected
  Lookup as well (14.4 s / 449 cpu-s - worse than ParPar's pick);
  shuffle-sse is ~3x faster than any table-lookup variant measured.
- **Bonnell Atom (N2800): full parity on creation, wins everywhere
  else.** This was the one machine class where turbo won creation; it
  no longer does. The campaign had three distinct phases. First, the
  kernel: Bonnell's pshufb is microcoded, so turbo pretends SSSE3 does
  not exist and JIT-compiles a coefficient-specific straight-line XOR
  kernel into executable memory (2.08 vs 0.69 GB/s for its own shuffle
  kernel in isolation). parpar-rs now does the same (`xorjit_sse.rs`,
  selected on the Bonnell/Silvermont/Conroe/Bobcat/Jaguar model tables
  borrowed from turbo) - 1.91 GB/s isolated, plus software prefetch in
  the emitted code because on in-order silicon every streaming
  cacheline miss stalls the whole pipeline (crew cpu 8.4 -> 4.8 s).
  Second, the output tail: the write phase was capped at one core
  because the inverse plane transpose ran as a scalar bit loop (43
  MB/s) AND the crew-parallel output batching was hard-gated to
  aarch64. A delta-swap bit-matrix transpose in xmm lanes is 5.5x
  faster and the x86 gate is gone (output verified bit-identical);
  the tail collapsed 0.74 -> 0.33 s and with it create-single reached
  parity. Third, small steady-state items: slice-by-8 CRC32 for
  pre-SSE4.2 hardware (the byte-at-a-time fallback cost 1.5 s per 200
  MiB input). Repair improved alongside (reconstruction outputs share
  the untranspose path): 1.47 s vs turbo's 2.44. The definitive
  comparison, five interleaved same-session runs of create-single
  with the final binary: parpar 2.743/2.753/2.787/2.811/2.826 vs
  turbo 2.726/2.733/2.776/2.798/3.142 - medians 2.787 vs 2.776 (0.4%
  apart), means 2.78 vs 2.84 in parpar-rs's favor. Statistical parity
  on creation, wins of 1.3-2.6x on everything else.
- **Core 2 Duo (Wolfdale/Penryn): full parity on create after a
  kernel-level rewrite, big wins elsewhere.** The investigation is a
  cautionary tale in measurement methodology. The first round of analysis
  (cache-miss counts, load counts, marginal cpu slopes) pointed at memory
  behaviour: turbo's implied production multiply rate exceeded the box's
  measured memory bandwidth, input reuse had to be cache-resident, and
  every cache-geometry knob (tile 16-64 KiB, output grouping, batch
  3-96, iteration order, prefetch distance, packed interleave) was
  neutral. All of it was a dead end, because the isolated benches used
  sparse coefficients: small gf16 polynomials like 2 or 100 have 1-4
  dependency rows per output row, while real production coefficients
  average 8 - the benches measured a memory-bound kernel that production
  never runs. With dense coefficients the truth inverted: the multiply
  is compute-bound, memory-layout changes are worthless, and the kernel
  itself decides. Turbo's production kernel, extracted and benchmarked
  head-to-head in true tile geometry, ran 6.3 GB/s where ours managed
  3.3-3.5 - not because of xor count (nearly identical per block) but
  execution quality. Three fixes closed it: movdqa/movaps in place of
  movdqu for the aligned accumulator rows (Core 2 penalises the
  unaligned encodings even when aligned - +30% alone), dual interleaved
  accumulator chains for OoO parallelism, and the reference's central
  trick, pair-shared subexpressions: input rows needed by both rows of
  an output pair are xored once into a scratch register and consumed as
  one term per chain. Production create went 1.94 -> 1.45-1.49 s against
  turbo's 1.43-1.54, medians slightly in parpar-rs's favour. The same
  rewrite flipped the dispatch calculus: xorjit now beats shuffle even
  on fast-pshufb out-of-order cores, so SSSE3-without-AVX hardware
  (Penryn, Nehalem) auto-selects xorjit where it once took shuffle
  (1.45 vs 1.94 s auto). Crew sizing mattered first (2.45 -> 1.94), the
  kernel second - both fixes compose.
- **Athlon II X4 (K10, pre-SSSE3 AMD): full parity on create, big
  wins elsewhere.** K10 has SSE3+SSE4a but no SSSE3 at all, so the
  shuffle kernel cannot exist and both implementations must live on
  SSE2-class multiply - the one hardware class where the comparison is
  kernel-symmetric. The dispatch correctly auto-selects xorjit (no
  SSSE3 means no slow-pshufb question arises), the jit measures 8.7
  GB/s cache-hot isolated on K10's wide out-of-order pipeline (vs 5.5
  on Penryn, 1.9 on Bonnell), and create-single lands at noise-level
  parity (1.57 vs 1.56 s). Verify and repair dominate: 3.8x and 2.4x.
  Thread count beyond the n-1 crew is insensitive (memory-bound), so
  the 4-core sizing rule stands unchanged.
- **aarch64 without crypto extensions (Cortex-A72): parity after a
  staging fix.** turbo's CLMul NEON reached 5.2 s while our CLMul and
  Shuffle both sat at ~7.6-7.9 s - and the gap was not the multiply.
  The 8-bit polynomial multiply (pmull.8h) is base aarch64 ISA, so our
  CLMul kernel runs fine; what hurt it was the expanded input layout
  (a 1.5x scratch stream tuned for Neoverse) plus self-prefetch PRFM,
  both of which the small OoO A72 cannot absorb. Keying both defaults
  off the crypto-extension flag fixes it: canonical layout + no
  self-prefetch puts CLMul at 5.18 s - a hair ahead of turbo and
  1.6x over ParPar. The same fix also lifted create-single from
  29.5 s to 17.3 s (turbo 16.7 s, now within noise). Verification,
  repair and scan stay with parpar-rs (3.9x/2.0x, 1.1x, 1.04x).
- **Kirkwood (ARMv5te, no SIMD at all): the port just works.** The
  dispatch correctly falls through to the table-lookup kernel and a
  single thread on the 1.2 GHz Feroceon; creation runs at ~4 MiB/s
  through the GF pipe, dominated by the lookup-table multiply. The
  interesting porting work was not the kernel but the atomic layer:
  ARMv5 has no LDREXD, so 64-bit atomics go through a Mutex fallback
  (AtomicU64 exists only from ARMv6k up), and mimalloc's init-once
  deadlocks under libatomic's emulated ops - the global allocator is
  gated off on `target_has_atomic = "64"` targets.

### Large-slice archival creation (Skylake-SP)

The standard creation matrix uses 1 MiB slices, so `seq-read-size` never
subdivides a slice. Archival par2cmdline use is different: its default
block-count target makes the slice size grow with the input. The production
shape measured on a Xeon Silver 4108 (Skylake-SP, 16C/32T, 64 GiB RAM) had
319.23 GiB in 15 files, 2009 input slices of 163.44 MiB, and 41 recovery
slices at 2% redundancy. The upstream solver's default 4 MiB read/chunk
size therefore split every slice into 41 strip positions. The first strip
pass still reads the whole input once for ordered file/slice hashing but
multiplies only one strip; the other 40 strips are read again by later
passes. Total logical input traffic is `(2 - 1/41) * input`, or 1.976x.
That matched the production process exactly: about 635 GiB read for a
319 GiB input. Since the input was much larger than the machine's page
cache, this was physical rotational-disk traffic, not a bookkeeping
artifact.

#### Memory-conservative adaptive layout

parpar-rs detects this shape when `--seq-read-size` is not explicit. Instead
of choosing between only the original layout and a memory-heavy one-pass
layout, it probes progressively finer strip counts: every count from 1
through 8, then powers of two. It accepts the first solver layout whose total
pass count improves and whose estimated process memory fits the adaptive
budget. If nothing fits, the original 4 MiB-strip layout is unchanged.
Explicit `--seq-read-size` and OpenCL creation keep the upstream behavior.

For `p` strip positions the approximate logical input traffic is
`(2 - 1/p) * input`. Thus two positions already reduce traffic from 1.976x
to 1.5x for the production shape, while one position reaches 1.0x but needs
much more memory.

The memory estimate is deliberately more conservative than the solver's
`Memory Usage` print. It includes recovery output chunks, input staging or
recovery-fetch transfer chunks, read buffers, up to five chunk-sized write
jobs in flight, a thread-dependent pipeline/allocator reserve, and 15%
slack. In automatic mode the budget is at most one eighth of effective
memory (including cgroup memory limits) and at most half of MemAvailable.
An explicit `-m` is the opt-in for a larger memory-for-IO trade; adaptive
selection treats it as a budget for estimated total process memory, not just
solver memory, although it still is not a hard RSS cap. `-m0` means
unlimited. Explicit batching, read-buffer and hash options are respected.
When they are left at defaults, adaptive mode uses one multiply-kernel input
grouping, at most six recovery-hash batches, four read buffers and a matching
read-hash queue.

Cgroup layout probes of the production geometry show the graduated behavior.
The lowest-memory row did not adapt because even the finest useful enlarged
layout did not fit the conservative budget; it keeps the original layout.
The process-memory column is the model estimate, except where noted:

| effective memory | strip positions | logical input traffic | solver memory print | estimated process peak |
| --- | ---: | ---: | ---: | ---: |
| 2-4 GiB | 41 (original) | 1.976x | 327.48 MiB | not adaptive |
| 8 GiB | 16 | 1.938x | 511.68 MiB | 0.87 GiB |
| 16 GiB | 6 | 1.833x | 1364.48 MiB | 2.00 GiB |
| 24 GiB | 4 | 1.750x | 2046.72 MiB | 2.90 GiB |
| 32 GiB | 3 | 1.667x | 2728.96 MiB | 3.81 GiB |
| 64 GiB automatic | 2 | 1.500x | 4093.44 MiB | 5.62 GiB (5.71 GiB measured) |
| 64 GiB, explicit `-m12G` | 1 | 1.000x | 8186.87 MiB | 11.04 GiB |

A complete full-scale sparse tmpfs run of the current automatic layout
(319.00 GiB apparent input, 2010 slices, 41 recovery slices) completed
successfully with two strip positions. Its exact peak RSS was 5,986,996 KiB
(5.71 GiB), within 2% of the 5.62 GiB model estimate and far below the
11.81 GiB measured for the earlier all-or-nothing one-pass implementation.
A simulated 2 GiB cgroup selected the original 41-position, 327.48 MiB
solver layout. The same binary therefore remains memory-conservative by
default while using substantially more memory only when the host size and
current availability justify it.

The mathematical output is geometry-independent. Adaptive one-pass and
explicit multi-pass output were byte-identical, and the partial-pass case is
covered by an automated byte-identity test.

#### High-memory one-pass performance ceiling

Measured validation used a production-proportional 20 GiB tmpfs dataset
(15 files, 2000 slices, 10.29 MiB slice size, 40 recovery slices, `-r2%
-t32 -m512M`). To preserve the production strip ratio at 1/16 scale, the
multi-pass rows used `--seq-read-size 256K` (42 passes). Input data was
real nonzero tmpfs content, not sparse holes. These are single same-hour
runs, so small differences are noise, but the structural differences are
large. This table measured the earlier all-or-nothing one-pass tuning. It
is best interpreted as the high-memory ceiling; the current automatic
layout is more memory-conservative and normally uses four read buffers:

| implementation | input passes | wall | cpu | sys | solver memory | peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| ParPar v0.6.0 reference binary | 42 | 48.11 s | 213 cpu-s | 30.4 s | 15.7 MiB | 24 MiB |
| animetosho/parpar git master `f4fe1ce`, node/native addon | 42 | 31.75 s | 239 cpu-s | 29.0 s | 15.7 MiB | 66 MiB |
| parpar-rs before adaptive creation | 42 | 36.46 s | 251 cpu-s | 37.1 s | 19.6 MiB | 140 MiB |
| parpar-rs one-pass, high-memory tuning | 1 | 25.04 s | 269 cpu-s | 15.2 s | 504.3 MiB | 1.11 GiB |

The tmpfs measurement deliberately removes the disk, so it does **not**
include the main expected production win: eliminating repeated physical
reads of an uncacheable input. Even with that advantage removed, one-pass
creation was 1.46x faster in wall time than pre-adaptive parpar-rs, 1.27x
faster than the upstream-node measurement, and 1.92x faster than the pinned
ParPar v0.6.0 reference binary. System time drops by about 2x because the
input is read once rather than strip-wise.

A complete full-scale synthetic validation of that earlier high-memory
one-pass implementation also ran on the same host using sparse tmpfs inputs.
Sparse holes remove input-page and disk-read costs, so its wall time is a
pipeline/memory measurement rather than a production wall-time prediction.
Both repetitions completed in 520-522 s. The first run's final input-read
counter was 342,524,122,273 bytes versus 342,523,642,350 bytes of logical
input (about 0.5 MB of metadata/startup reads above the input), confirming
the single-pass read geometry end to end. In the exactly memory-instrumented
second run, peak RSS was 11.81 GiB while the solver memory print was
8166.4 MiB.

Single-pass low-redundancy creation must keep all recovery slices resident;
at production scale that is 6.54 GiB before transfer and pipeline buffering.
Peak memory occurs in the write phase, when recovery data is fetched/copied
into write buffers. The measured full-scale excess over the solver print was
about 3.84 GiB in the old tuning, covering read buffers, recovery-fetch/write
buffering, pipeline allocations and allocator behavior. The tmpfs output
write was fast; slow output media can keep the bounded write queue occupied
for longer. Memory figures here are measurements and model estimates, not
guaranteed upper bounds.

Two pipeline choices were measured deliberately:

- adaptive layouts use four read buffers rather than eight. In scaled
  two-position probes, eight buffers were only about 12% faster than four,
  while two buffers were much slower. Four is the efficiency floor, and the
  saved memory can be the difference between selecting a coarser or finer
  strip layout on borderline machines;
- multiply thread counts 8/16/32 were flat (about 21.8-22.4 s on the sparse
  control shape), so the automatic thread count remains unchanged.

## Results: verification

Intact sets, wall clock. Verification is pure reading + hashing - the
operation every download ends with. ParPar cannot verify, so the
baseline is turbo.

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| **Sandy Bridge** | | | |
| single | **0.60 s** (8 cpu-s) | 6.17 s (6 cpu-s) | **10.3x** |
| multi | **0.59 s** (7 cpu-s) | 3.24 s (6 cpu-s) | **5.5x** |
| **Broadwell** | | | |
| single | **0.90 s** (10 cpu-s) | 6.01 s (6 cpu-s) | **6.7x** |
| multi | **0.88 s** (10 cpu-s) | 3.77 s (7 cpu-s) | **4.3x** |
| **Neoverse-N1** | | | |
| single | **0.60 s** (6 cpu-s) | 5.71 s (6 cpu-s) | **9.5x** |
| multi | **0.68 s** (6 cpu-s) | 3.08 s (6 cpu-s) | **4.5x** |
| **Zen 1** | | | |
| single | **0.66 s** (8 cpu-s) | 3.77 s (4 cpu-s) | **5.7x** |
| multi | **0.64 s** (8 cpu-s) | 2.10 s (4 cpu-s) | **3.3x** |
| **Kaby Lake-R** | | | |
| single | **0.74 s** (5 cpu-s) | 3.23 s (3 cpu-s) | **4.4x** |
| multi | **0.71 s** (5 cpu-s) | 1.87 s (4 cpu-s) | **2.6x** |
| **Zen 3** | | | |
| single | **0.53 s** | 3.13 s | **5.8x** |
| multi | **0.55 s** | 1.48 s | **2.7x** |
| **Zen 4 (7950X3D)** | | | |
| single | **0.51 s** | 3.89 s | **7.6x** |
| multi | **0.50 s** | 2.09 s | **4.2x** |
| **Zen 5** | | | |
| single | **0.33 s** | 1.25 s | **3.7x** |
| multi | **0.38 s** | 0.67 s | **1.8x** |
| **Alder Lake-N (N100)** | | | |
| single | **1.23 s** (5 cpu-s) | 3.94 s (4 cpu-s) | **3.2x** |
| multi | **1.19 s** (5 cpu-s) | 2.22 s (4 cpu-s) | **1.9x** |
| **Apple M4** | | | |
| single | **0.31 s** (2.1 cpu-s) | 1.45 s (1.5 cpu-s) | **4.7x** |
| multi | **0.17 s** (1.1 cpu-s) | 0.41 s (0.7 cpu-s) | **2.4x** |
| **Apple M3** | | | |
| single | **0.21 s** (2.2 cpu-s) | 1.46 s (1.5 cpu-s) | **7.0x** |
| multi | **0.11 s** (1.1 cpu-s) | 0.41 s (0.8 cpu-s) | **3.7x** |
| **Cortex-A72** | | | |
| single | **1.86 s** (7 cpu-s) | 7.22 s (7 cpu-s) | **3.9x** |
| multi | **0.97 s** (3 cpu-s) | 1.92 s (4 cpu-s) | **2.0x** |
| **Atom N2800** (200 MiB) | | | |
| single | **0.71 s** | 1.87 s | **2.6x** |
| multi | **0.80 s** | 1.02 s | **1.3x** |
| **Core 2 Duo E7500** (256 MiB) | | | |
| single | **0.50 s** | 1.16 s | **2.3x** |
| **Athlon II X4 630** (256 MiB) | | | |
| single | **0.31 s** | 1.18 s | **3.8x** |
| **Kirkwood** (16 MiB) | | | |
| single | **0.65 s** (0.5 cpu-s) | - | - |

Where cpu times are recorded they are nearly identical - both
implementations perform the same hashing work - but turbo's
single-file verification uses exactly one core (cpu time equals wall
time), while parpar-rs verifies slices of one file in parallel across
all cores. turbo's serial design cannot improve on any machine,
present or future; parallel verification scales with core count.

The margins compress as per-core throughput rises: turbo benefits
from newer cores more than parpar-rs does, because parpar-rs is
already parallel - fewer idle cores remain for a faster core to
reclaim.

## Results: repair

Damage scenario: random data overwritten mid-file in one file of the
multi-file set (15 MiB - well within the 200-slice recovery capacity).
The damage
is re-applied fresh from pristine sources before every run, and no
copies of the originals exist inside the scan tree - so the damaged
slices can only be recovered by GF(2^16) reconstruction, not copied.
Wall clock for the full repair invocation, including the verify pass
that precedes it. Both implementations restored every file
byte-identically.

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| Sandy Bridge | **2.81 s** (47 cpu-s) | 5.24 s (16 cpu-s) | **1.9x** |
| Broadwell | **3.08 s** | 5.23 s | **1.7x** |
| Neoverse-N1 | **3.87 s** (20 cpu-s) | 5.34 s (15 cpu-s) | **1.4x** |
| Zen 1 | **2.70 s** (24 cpu-s) | 3.60 s (12 cpu-s) | **1.3x** |
| Kaby Lake-R | **2.48 s** (13 cpu-s) | 3.09 s (8 cpu-s) | **1.25x** |
| Zen 3 | **1.62 s** (11 cpu-s) | 2.36 s (6 cpu-s) | **1.45x** |
| Zen 4 (7950X3D) | **1.97 s** | 2.92 s | **1.5x** |
| Zen 5 | **0.90 s** | 0.99 s | **1.1x** |
| Alder Lake-N (N100) | **3.80 s** (12 cpu-s) | 3.82 s (8 cpu-s) | 1.01x |
| Apple M4 | **0.47 s** (2.0 cpu-s) | 0.74 s (1.4 cpu-s) | **1.6x** |
| Apple M3 | **0.41 s** (2.2 cpu-s) | 0.71 s (1.4 cpu-s) | **1.7x** |
| Cortex-A72 | **4.29 s** (12 cpu-s) | 4.75 s (11 cpu-s) | **1.1x** |
| Kirkwood (1 block, 16 MiB set) | **3.03 s** (1.9 cpu-s) | - |
| **Atom N2800** (200 MiB, 10 MiB damage) | **1.47 s** | 2.44 s | **1.7x** |
| **Core 2 Duo E7500** (256 MiB, 8 MiB damage) | **1.66 s** | - | |
| **Athlon II X4 630** (256 MiB, 8 MiB damage) | **1.51 s** | 3.58 s | **2.4x** |

Structure of the win: verification contributes only ~0.6 s of the
aarch64 wall clock. Reconstruction feeds all 2000 input slices (2 GiB)
to the recovery engine through a pool of parallel reader threads, and
the multiply itself runs across the full crew - par2cmdline's repair
path is largely serial in both phases. Every row is still a clear
wall-clock win, but it is not free: parpar-rs burns more cpu (11 vs 6
cpu-s on Zen 3, 20 vs 15 on Neoverse-N1) and uses roughly 1.0-1.6 GiB
RSS versus turbo's ~57 MiB. The wall-time margin is the headline; the
memory and cpu tradeoff is the caveat. On the 4-core N100 that margin
shrinks to parity (1.01x) - four Gracemont cores leave little room
for the parallel crew to amortize its overhead.

## Results: misaligned data (sliding scan)

The damaged-download shape: a 7.5 MiB region cut out mid-file
shifts all subsequent data to misaligned positions - 7 slices lost
entirely, ~50 displaced but recoverable. Recovery requires scanning
for misaligned blocks (the sliding CRC scan) plus reconstruction of
the missing slices. Same measurement protocol as repair.

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| Sandy Bridge | **2.28 s** (30 cpu-s) | 4.86 s (13 cpu-s) | **2.1x** |
| Broadwell | **3.07 s** | 5.13 s | **1.7x** |
| Neoverse-N1 | **2.91 s** (16 cpu-s) | 4.84 s (11 cpu-s) | **1.7x** |
| Zen 1 | **2.75 s** (23 cpu-s) | 3.25 s (10 cpu-s) | **1.2x** |
| Kaby Lake-R | **2.44 s** (12 cpu-s) | 2.72 s (6 cpu-s) | **1.1x** |
| Zen 3 | **1.68 s** | 2.13 s | **1.26x** |
| Zen 4 (7950X3D) | **2.07 s** | 2.78 s | **1.35x** |
| Zen 5 | **0.87 s** | 0.94 s | **1.1x** |
| Alder Lake-N (N100) | 3.75 s (11 cpu-s) | **3.39 s** (7 cpu-s) | 0.90x |
| Apple M4 | **0.43 s** (1.8 cpu-s) | 0.60 s (1.2 cpu-s) | **1.4x** |
| Apple M3 | **0.40 s** (2.1 cpu-s) | 0.57 s (1.2 cpu-s) | **1.4x** |
| Cortex-A72 | **3.90 s** (11 cpu-s) | 4.05 s (9 cpu-s) | **1.04x** |

The test files use independent random contents, so displaced slices
must genuinely be found by the scan - byte-identical copies would let
"missing" slices be found in place in neighboring files and the scan
would never run. parpar-rs's segment-parallel scan plus parallel
reconstruction is ahead on every machine - except the N100, the one
row where turbo still wins outright (3.39 vs 3.75 s): with only four
Gracemont cores the parallel scan's overhead costs more than the
serialization it avoids.

## CI-hosted runners

`bench-matrix.yml` runs the same `--small` suite plus a forced-method
kernel sweep on GitHub-hosted runners (workflow_dispatch or every
master push), fetching the same pinned turbo v1.5.0 / ParPar v0.6.0
reference binaries. These are shared ~4-vCPU virtual machines, so
absolute numbers are noisier than the dedicated-hardware rows above -
treat them as dispatch-coverage datapoints, not precise rankings.

| runner | actual CPU | kernel selected |
| --- | --- | --- |
| macos-15 | Apple M1 (Virtual) | CLMul (NEON) |
| ubuntu-24.04-arm | Ampere Neoverse-N2 | CLMul (SHA3) |
| ubuntu-latest | AMD EPYC 7763 (Zen 3) | Shuffle (AVX2) |
| windows-latest | AMD EPYC 9V45 (Zen 4c) | GFNI/AVX-512 path |
| macos-15-intel | Intel Core i7-8700B (Coffee Lake) | Shuffle (AVX2) |

Creation, wall clock (median-of-3, `--small` dataset):

| workload | parpar-rs | ParPar | turbo |
| --- | --- | --- | --- |
| **macos-15 (M1)** | | | |
| multi | **1.22 s** | 1.56 s | 1.25 s |
| single | 3.63 s | 4.17 s | **3.36 s** |
| **ubuntu-24.04-arm (N2)** | | | |
| multi | **1.04 s** | 1.61 s | 1.21 s |
| single | **3.16 s** | 4.41 s | 3.69 s |
| **ubuntu-latest (Zen 3)** | | | |
| multi | **0.54 s** | 1.00 s | 0.79 s |
| single | 1.74 s | 2.61 s | **1.71 s** |
| **windows-latest (Zen 4c)** | | | |
| multi | **0.60 s** | 1.01 s | 0.78 s |
| single | **1.61 s** | 2.23 s | 1.67 s |
| **macos-15-intel (Coffee Lake)** | | | |
| multi | **0.93 s** | 1.27 s | 1.17 s |
| single | 4.03 s | **3.03 s** | 3.61 s |

verify / repair / scan, parpar-rs vs turbo (wall):

| runner | verify-single | verify-multi | repair | scan |
| --- | --- | --- | --- | --- |
| macos-15 (M1) | **0.73** / 1.85 | **0.34** / 0.51 | 0.94 / 0.94 | 0.91 / **0.75** |
| ubuntu-24.04-arm (N2) | **0.48** / 1.89 | **0.23** / 0.51 | **0.69** / 0.99 | **0.66** / 0.82 |
| ubuntu-latest (Zen 3) | **0.47** / 1.41 | **0.23** / 0.38 | 0.69 / 0.70 | 0.67 / **0.57** |
| windows-latest (Zen 4c) | **0.43** / 1.49 | **0.22** / 0.41 | **0.53** / 0.69 | **0.51** / 0.59 |
| macos-15-intel | **0.48** / 1.60 | **0.23** / 0.43 | **0.85** / 0.91 | **0.77** / 0.84 |

Sweep notes:

- Everywhere the auto pick lands on (or within noise of) the fastest
  measured kernel - no dispatch gaps found on hosted silicon.
- Zen 4c (windows-latest) is the first dense-core Zen measurement:
  `shuffle-vbmi` (0.55 s) edges `affine-avx512` (0.61 s) as expected
  on a narrow AVX-512 core.
- Neoverse-N2 reports +SHA3 and the sha3 path runs; CLMul leads as
  on N1. parpar-rs wins every row on this runner - the cleanest
  aarch64 result in the matrix.
- The apple-silicon runner is an M1 VM (not M3/M4-class), so it
  cannot improve the Apple table rows - it confirms the no-SHA3
  aarch64 dispatch picks CLMul (NEON).
- Single-file creation still goes to the reference implementations
  on three of five runners (serial MD5 lane), mirroring the
  dedicated-hardware pattern; multi-file creation is ours on all
  five.

## Reproducing

`scripts/bench.py` is the self-contained suite (python3 + cargo,
Linux/macOS/Windows - no other dependencies). It builds the release
binaries, generates the dataset, runs the full create/verify/repair/
scan matrix median-of-3, and prints `RESULT|tag|label|wall|cpu` lines
plus a summary table. On macOS it auto-creates a RAM disk (4 GiB with
`--small`, else 6 GiB) unless `--workdir` points elsewhere; on other
platforms point `--workdir` at a tmpfs for disk-free numbers.

```sh
python3 scripts/bench.py                          # ours only, 4 GiB set
python3 scripts/bench.py --small                  # 10x50 MiB + 1 GiB set
python3 scripts/bench.py --no-build               # test an existing build
python3 scripts/bench.py --turbo /path/to/turbo-par2
python3 scripts/bench.py --ref /path/to/parpar.js # upstream ParPar + node
python3 scripts/bench.py --tag myhost | tee results.txt
```

For comparable results: close other load, put the workdir on a RAM
disk/tmpfs, and treat <5% diffs as noise. The repair scenario damages
fresh copies each run with pristine sources kept outside the scan tree
- the measured work is GF(2^16) reconstruction, not copying.

### Run the benchmark in Docker

`ghcr.io/parpar-rs/bench` is the zero-setup variant: the image builds
parpar-rs from this source tree and bundles the upstream ParPar +
par2cmdline-turbo release binaries, so a single command runs the
**full** comparison matrix (all three implementations) with no
toolchain on the host:

```sh
# full run vs ParPar + turbo, 4 GiB dataset
docker run --rm --tmpfs /tmp:size=6g ghcr.io/parpar-rs/bench

# podman: identical flags
podman run --rm --tmpfs /tmp:size=6g ghcr.io/parpar-rs/bench

# smaller machines: 1.5 GiB dataset
docker run --rm --tmpfs /tmp:size=4g ghcr.io/parpar-rs/bench --small
```

- `--tmpfs /tmp` puts the default workdir on RAM - numbers are
  cpu-bound like the methodology above. Without it the dataset lands
  on container disk and io contaminates timings (bench.py notes this).
- Any flag is passed through to bench.py: `--tag name` labels RESULT
  lines, `--method NAME --create-only` sweeps a single GF16 kernel
  (see GF_METHODS for names).
- On Apple Silicon, docker runs the linux/arm64 variant - real
  NEON/CLMul code path inside the Linux VM; near-native cpu, though
  the VM's memory subsystem differs from bare metal.
- Output: `RESULT|tag|label|wall|cpu` lines plus the summary table -
  `docker run ... --tag myhost | tee results.txt`.

### A bench box on someone else's hardware

`ghcr.io/parpar-rs/benchbox` is the persistent variant for benchmarking
machines you don't own (e.g. a friend's Apple Silicon Mac mini): the
volunteer starts one container once, and afterwards you reach it over
Tailscale, pull any branch, rebuild inside, and re-run the suite - no
per-iteration uploads.

1. On your tailnet create a **reusable, ephemeral, tagged** auth key
   (admin console → settings → keys).
2. Give the volunteer `docker-compose.benchbox.yml` (that one file is all
   they need) and have them run:

   ```sh
   TS_AUTHKEY=tskey-auth-XXXX \
     docker compose -f docker-compose.benchbox.yml up -d

   # podman works too, if a compose provider is installed:
   TS_AUTHKEY=tskey-auth-XXXX \
     podman compose -f docker-compose.benchbox.yml up -d
   ```

   Docker Desktop or OrbStack on macOS (docker engine or podman on
   Linux); the compose file grants
   NET_ADMIN + /dev/net/tun for kernel-mode tailnet, mounts a RAM tmpfs
   for the dataset, and persists the checkout, cargo cache, and node key
   in named volumes.
3. Connect: `tailscale ssh root@parpar-benchbox`. If the tailnet has no
   ssh ACL, pass `AUTHORIZED_KEYS="ssh-ed25519 ..."` instead and use
   `ssh -p 2222 root@parpar-benchbox`.
4. Inside:

   ```sh
   bench-sync exp/my-branch   # git fetch + checkout + cargo build --release
   bench --small              # full comparison run vs ParPar + turbo
   ```

Iterate freely: push a branch, `bench-sync <branch> && bench`, repeat. The
volunteer never has to touch the machine again.

CI runs `bench.py --small` on every push (ubuntu x64/arm64, windows,
macOS) as an end-to-end smoke: RESULT lines and per-run artifacts are
in the `bench.py` job of the Test Rust workflow. Hosted runners are
far noisier than the 5% rule above, so the job asserts nothing - it is
for trending, not gating.

After successful master runs, the bench-matrix workflow aggregates its
artifacts with `scripts/build_bench_site.py` and publishes a static
dashboard to
[parpar-rs.github.io/parpar-rs/benchmarks/](https://parpar-rs.github.io/parpar-rs/benchmarks/).
The generator parses the `RESULT|tag|label|wall|cpu` lines, writes
`benchmarks/data/latest.json` plus a rolling 120-run baseline history,
and overlays the dependency-free files from `site/` onto `gh-pages`;
the APT repository tree is not part of the generated output and is left
untouched.

Windows note: the release binary crashes with `0xC000001D` (illegal
`popcnt` in bundled mimalloc, upstream microsoft/mimalloc#1291) on
CPUs without POPCNT - anything pre-2008 Intel / pre-Bulldozer AMD.
bench.py itself runs fine on Windows; the crash is in the measured
binary, not the harness.

### Notes for spinning disks

Numbers here are pipeline/cpu measurements with storage removed from
the equation. On rotational media the parallel verifier's out-of-order
reads can cost more seeks than serial reading saves in cpu - use `-t1`
to force sequential io patterns.

## Negative results

Findings that did *not* produce an optimization, recorded so they are
not re-investigated:

- **NEON MD5 multibuffer (aarch64)**: interleaving 4 independent MD5
  lanes with NEON instructions does not beat scalar on Neoverse-N1.
  Lane-parallelism across independent files/blocks is the only MD5
  win on this core.
- **NEON x2 MD5 (Apple M3/M4)**: the intrinsic u32x2 two-lane kernel
  (`md5_block_x2_neon`, ported but undispatched) measures 0.27 GB/s -
  ~3x *slower* than the scalar lockstep at 0.79. Serial chains lose to
  vector-op latency even on the widest consumer OoO core.
- **Paired arm64 asm MD5 calls (Apple M3/M4)**: calling the scalar
  `md5-arm64-asm` port twice per block (one per lane) looked +18%
  faster in a flat microbench (0.94 vs 0.79 GB/s) but measured ~40%
  *slower* in the real pipeline (2.25 s vs 1.59 s create-single) -
  the bench's identical-lane data let OoO overlap chains that cannot
  overlap with real distinct inputs. Dispatch was reverted; the
  lockstep stays.
- **Expanded-input staging on Apple cores**: the N1-tuned expanded
  plane path (1.5x scratch stream, hoisted LD2 deinterleave) costs
  ~7% on M4 and is neutral on M3 - it is now disabled by default on
  CPU implementer 0x61 / macOS / iOS (`PARPAR_EXPANDED_INPUT`
  overrides). Neoverse-N1 keeps it.
- **Streaming recovery writes**: profiling showed the output write
  tail is only ~21 ms of a 1.6 s create - recovery slices finalize
  only after the last input contribution lands, and `write_files`
  already pipelines through the queue. No win available.
- **Serial MD5 floor (Apple M3/M4)**: scalar x1 0.75 GB/s, fused
  lockstep x2 0.79, arm64 asm x1 0.80 - all within noise of each
  other; the ~1.33 s/1 GiB chain is the create-single floor for both
  parpar-rs and the reference.
- **CRC32 folding via PMULL (aarch64)**: serial `crc32d` already runs
  at 12.5 GB/s per core on N1; folding does not pay off. CRC32 is not
  the pipeline bottleneck on ARM regardless: MD5 is 15-30x slower.
- **`target-cpu=neoverse-n1` builds**: no end-to-end benefit over the
  generic baseline - the aarch64 wins came from changing data layout
  and pipeline traffic, not from target-cpu scheduling.
- **Parallelizing the per-flush interleave copy across the worker
  crew**: the copy compresses 10-20x but wall time does not improve -
  the memory bandwidth was already saturated by the multiply. The copy
  has since been eliminated entirely by direct interleaved input
  staging.
- **Oracle-kernel FFI integration**: wiring ParPar's exact NEON kernel
  object code into the parpar-rs pipeline produced byte-identical
  output but no wall-clock change - simply swapping in the reference
  instruction sequence is insufficient; the surrounding input/output
  layouts and pipeline traffic have to change as well.
- **Controller-driven prefetch hints (x86 + aarch64)**: prefetching
  the next output tile and next-round input from the controller
  thread costs ~20% crew cpu on Zen 4 - the hardware prefetcher does
  better on its own. Disabled by default (`PARPAR_CTRL_PREFETCH=1`
  re-enables).
- **Fused multi-source multiply for the SSSE3 shuffle kernel
  (Atom N2800)**: batching up to 8 inputs per pass with memory-resident
  nibble tables (pshufb memory operands) won in isolation (0.55 vs
  0.44 GB/s cache-hot) but regressed end-to-end (crew_cpu 11.2 ->
  18.1s) even with fusion capped at 2 inputs - interleaving several
  src streams defeats Bonnell's primitive prefetcher, and
  purely-sequential streaming beats the reduced dst traffic. The
  kernel code path was reverted entirely. Related dead ends on the
  same machine: output grouping (`PARPAR_TASK_OGROUP`) and tile
  sizes 16/32/64KiB are all neutral-to-harmful because neither
  addresses the real bottleneck.
- **Register-resident input rows in the XORJIT codegen (Atom
  N2800)**: keeping the hottest input bit-planes in xmm2-15 across a
  block iteration should cut memory-operand pressure, but measured
  1.60 GB/s (14 slots) / 1.71 (6 slots) vs 1.89 for plain memory
  operands - the per-iteration reload cost plus rex-prefix bytes on
  xmm8-15 outweigh the saved loads. In-order cores pipeline
  memory-operand xors better than the uop-count model suggests.
- **Joint two-input muladd2 in the XORJIT codegen (Atom N2800)**:
  emitting one pass that accumulates two inputs into a shared dst
  (halving dst RMW traffic, correct and unit-tested) regressed crew
  cpu 4.95 -> 5.3 s end-to-end - two concurrent src streams cost more
  in cache/prefetch interference than the dst savings return, the same
  failure mode as the shuffle-kernel fusion experiment. Single-stream
  sequential passes remain the fastest shape on Bonnell.
- **Multiply crew thread count on in-order cores**: -t2/-t3/-t4 all
  measure 3.19-3.33 s on the N2800 create-single - the pipeline
  self-balances and the binding constraints (memory latency, serial
  MD5) do not respond to thread count. The lane-worker inflation
  under load (1.3 s isolated -> 2.4 s) is memory-bandwidth sharing
  with the multiply crew, not core starvation.
- **Packed-interleaved staging + joint multi-input codegen for the
  XORJIT kernel (Atom N2800)**: the structural fix for the fusion
  problem - inputs interleaved at 256B granularity so the multiply
  reads one contiguous stream, with coefficient-tuple-keyed joint
  code sharing one dst pass across 4 inputs. Implemented, unit-tested
  bit-identical, correctly engaged (jiteng counters) - and *neutral
  to slightly worse* end-to-end (3.21 vs 3.11 s; width-8 clearly
  worse at 3.46). The interleave write pattern roughly doubles
  prepare cost, and crew cpu does not drop because the multiply is
  xor-uop-bound, not traffic-bound: dst RMW is a small share of the
  memory ops and was mostly L1-resident anyway. `supports_packed`
  stays false for xorjit; codegen and tests remain as documentation.
- **Lane-split across producer/lane-worker threads on in-order cores
  (Atom N2800)**: parallel x1 MD5 chains measure 2x0.26 GB/s vs x2
  lockstep's 0.19 aggregate in isolation, yet the split is neutral
  pre-tail-fix and *worse* after it (2.98-3.0 vs 2.86-2.9 s) - the
  producer thread is not actually idle (pread + memcpy saturate it),
  so adding the file-MD5 lane just serializes there, and total cpu
  is conserved either way. Plumbing stripped.
- **CRC elimination ceiling (Atom N2800)**: skipping input CRC32
  entirely (measurement hack) improved wall only ~0.1 s - the feed
  pipeline stages are balanced-load across ~4 threads on 2 physical
  cores, so removing any single stage's work mostly migrates the
  bottleneck. Slice-by-8 (0.42 GB/s isolated) is near the hardware
  ceiling regardless; parallel CRC fusion into prepare was not
  pursued since the upside is capped by this measurement.
- **xorps-for-density in the XORJIT codegen**: one byte shorter per
  xor instruction (no 0x66 prefix), bitwise-identical operation -
  neutral in isolation (1.90 vs 1.91 GB/s): the kernel ceiling is
  load-port throughput on memory operands, not decode bandwidth.
  Kept since there is no downside.
- **Input batch size scaling (Atom N2800)**: --proc-batch-size 4-48
  spans 2.84-2.97 s post-tail-fix - batch geometry is noise-level
  because neither the dst-sweep traffic nor the cache-window effects
  are the binding constraint.
- **Sparse-coefficient bench methodology (the Core 2 root-cause
  trap)**: small gf16 coefficients (2, 100, low polynomials in general)
  are sparse in the bitplane matrix - 1-4 dependency rows per output
  row - while real production coefficients average 8. Every conclusion
  drawn from sparse-coefficient benches inverted under dense ones: the
  production multiply is compute-bound, not memory-bound; input-layout
  contiguity, iteration ordering and cache-window sizing are all
  worthless; xor-count reduction and execution quality are everything.
  Any future kernel bench must use dense coefficients (kbench has
  KBENCH_DENSE, pbench is dense by default).
- **Memory-layout theories against the Core 2 multiply gap** (all
  neutral, measured under dense coefficients after the sparse-coefficient
  trap was understood): input-arena contiguity vs scattered allocations,
  tile sizes 16-64 KiB, output grouping 1-8, input batch sizes 3-96,
  input-inner vs output-inner ordering, pairwise output ordering,
  prefetch distances 0-4 KiB, controller prefetch knobs, packed
  interleave (1.9 vs 1.7 s - worse). The cache-residency theory itself
  was disproven by counterfactual measurement: turbo executes *more*
  cache misses than we do for the same work, not fewer.
- **Domain-split logic xors in the xorjit codegen** (xorps for one
  accumulator chain, pxor for the other, replicating the reference's
  disassembly): neutral on Penryn - both flavors issue equivalently.
  Kept since it documents the reference design at zero cost.
- **Kernel selection on out-of-order pre-AVX x86 - superseded**: an
  early measurement had xorjit-sse vs shuffle-sse end-to-end noise-level
  identical (1.93 vs 1.95 s) and dispatch stayed on shuffle. That was
  the pre-rewrite kernel measured under sparse-coefficient assumptions;
  after the register-resident rewrite xorjit wins decisively (1.45 vs
  1.94 s) and the dispatch now prefers xorjit on SSSE3-without-AVX.
- **Write-tail depth knobs**: --recovery-buffers 20, --md5-batch-size
  4/16 all noise-level once the untranspose is vectorized and the
  output batching parallel.
- **AVX-512 x2/x1 serial MD5 (Zen 4, Zen 5)**: porting the
  reference's `md5-avx512-asm.h` (vpternlogd + vprold rounds, K
  folded via in-register delta constants over 4 message registers)
  reached the intended 4-op/step dependency chain but measured
  77ns/block vs the GPR two-lane asm's 57ns on a 7950X3D; the x1
  variant was 75 vs 55ns. The vector chain is 4c/step while the GPR
  side interleaves two independent ~3.5c/step chains, and the feed
  path only ever has two streams - not enough lanes for the vector
  unit. Re-measured end-to-end on a 9950X: lane-worker 1.35s vs
  1.00s for the GPR x2 on the same 1GiB input - the vector loss
  *grows* on Zen 5, so the GPR dispatch is confirmed on both cores.
  An intrinsic variant with a precomputed per-step `m+k` table got
  the same 4-op chain but paid ~160 uops/block rebuilding the
  table. Serial dispatch stays on the GPR kernel.
- **Splitting the two serial MD5 lanes across threads (single-file
  create)**: putting the file MD5 on the producer thread and the
  per-slice lane0 states on the lane worker measured feed=1.15s vs
  1.03s for one worker running the fused x2. The x2 already
  interleaves both lanes into one instruction stream (~2.2GB/s
  aggregate - the second lane costs only ~2ns/block over a lone
  x1); two x1 threads reach only ~2.3GB/s, which cannot cover the
  producer serialising pread+MD5 (~1.04s floor). A dedicated
  file-MD5 thread fed via shared-buffer broadcast could in
  principle approach ~0.95s (~8% on create-single), at real
  plumbing cost - not implemented.
- **AVX-512 MD5 multibuffer**: unlike the serial kernels, vector
  MD5 pays off where lanes are independent: the 16-lane zmm
  multibuffer reaches ~6.0GB/s on Zen 4 and ~6.3GB/s on Zen 5 vs
  ~4GB/s for the 8-lane, and a dual-interleaved 32-lane variant
  adds nothing. But `NativeHasherOutput` fans out one thread per
  group on large updates, so packing widest-first *loses* (one
  32-lane group ~6GB/s vs four 8-lane groups ~16GB/s on threads):
  the packing stays at ceil(n/8) 8-lane groups (AVX512VL mb8,
  ~4GB/s on Zen 5), with the tail dup-filled instead of scalar for
  >=3 leftover regions. The zmm mb16 kernel stays in the tree for
  strictly-serial multibuffer use.
