# Benchmarks

Methodology, reproduction instructions, and results for parpar-rs
performance measurements.

**Honesty note:** an earlier version of this page measured creation
with `-r10`, which selects *10 recovery slices* in parpar semantics -
not 10% redundancy - while the turbo comparison rows ran at true 10%
(20x the recovery compute). The published creation numbers were
therefore irreproducible and the turbo comparison asymmetric. This
rewrite uses correct `-r10%` semantics throughout, compares creation
against ParPar itself (the upstream project parpar-rs ports, and the
fastest PAR2 creator), and reports losses as losses.

## Test systems

| | x86-64 | aarch64 |
| --- | --- | --- |
| CPU | 2x Intel Xeon E5-2680 v4 (Broadwell), 28 cores / 56 threads total, 2.40GHz | Ampere Neoverse-N1, 12 cores |
| RAM | 125 GB | 23 GB |
| kernel | 7.0.14 (x86_64) | 6.12 (arm64, Debian 13) |
| data storage | tmpfs | tmpfs |

Software under test: **parpar-rs** (git master, musl static build with
mimalloc) vs **ParPar 0.4.6** (upstream reference; creation only - it
has no verify/repair) vs **par2cmdline-turbo 1.3.0** (the fastest
par2-compatible verify/repair implementation; built from source on
each machine).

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
- Every measurement is best-of-3 wall clock with state reset before
  each run (creation outputs deleted; both implementations refuse to
  overwrite). cpu time (user + system) is captured alongside: it
  exposes *efficiency* separately from *latency*.
- Both machines are shared/noisy; treat differences under ~5% as noise.

## Results: creation

Wall clock (cpu time in parentheses). Lower is better.

| workload | parpar-rs | ParPar 0.4.6 | par2cmdline-turbo |
| --- | --- | --- | --- |
| **x86-64** | | | |
| multi-file @10% | **2.21 s** (59 cpu-s) | 2.28 s (59 cpu-s) | 5.27 s (60 cpu-s) |
| single-file @10% | 4.61 s (55 cpu-s) | 4.60 s (62 cpu-s) | 5.44 s (63 cpu-s) |
| **aarch64** | | | |
| multi-file @10% | 9.43 s (89 cpu-s) | **7.12 s** (71 cpu-s) | 9.39 s (70 cpu-s) |
| single-file @10% | 9.22 s (88 cpu-s) | **7.04 s** (71 cpu-s) | 12.04 s (72 cpu-s) |

Reading these honestly:

- **x86-64 creation is at parity with ParPar** - marginally ahead on
  the multi-file shape, dead even on single-file - while burning the
  same cpu. turbo is 2.4x behind both on wall clock: its GF16 kernels
  are fine, but the par2cmdline pipeline architecture serializes what
  ParPar and parpar-rs overlap.
- **aarch64 creation is ~30% behind ParPar** in wall clock and burns
  ~25% more cpu for identical mathematical work. The cpu rows make the
  structure of the gap visible: turbo *vendors ParPar's gf16 kernels*,
  so turbo and ParPar burn nearly identical cpu (70 vs 71 cpu-s) - and
  parpar-rs burns 88-89 for the same math. turbo then loses its wall
  clock to pipeline serialization on top. So the parpar-rs deficit
  decomposes into a per-core NEON multiply efficiency gap (the cpu
  delta) that neither kernel swapping, `target-cpu` builds, prefetch
  tuning, tile sizing, nor cache-structure iteration order has closed
  so far - the evidence points at memory-system interaction rather than
  instruction selection. Closing it is an active work item.
- **Single-file creation is feed-chain-bound for everyone**: the
  per-file MD5 chain is serial (~500-550 MiB/s per file), so a single
  large file cannot use the machine the way 20 files can. ParPar has
  the same 2x multi/single ratio as parpar-rs - this is inherent to
  the shape, not an implementation defect.

## Results: verification

Intact sets, wall clock. Verification is pure reading + hashing - the
operation every download ends with. ParPar cannot verify, so the
baseline is turbo.

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| **x86-64** | | | |
| single 2 GiB file | **0.44 s** (5 cpu-s) | 4.62 s (5 cpu-s) | **10.5x** |
| multi-file 2 GiB | **0.42 s** (4 cpu-s) | 2.44 s (4 cpu-s) | **5.8x** |
| **aarch64** | | | |
| single 2 GiB file | **0.60 s** (6 cpu-s) | 5.59 s (6 cpu-s) | **9.3x** |
| multi-file 2 GiB | **0.63 s** (7 cpu-s) | 3.11 s (6 cpu-s) | **4.9x** |

The cpu times are nearly identical - both implementations perform the
same hashing work - but turbo's single-file verification uses exactly
one core (cpu time equals wall time), while parpar-rs verifies slices
of one file in parallel across all cores. turbo's serial design cannot
improve on any machine, present or future; parallel verification
scales with core count.

## Results: repair

Damage scenario: 8 MiB overwritten mid-file in one file of the
multi-file set (8 lost input slices, well within the 200-slice
recovery capacity). Wall clock, including the full verify pass that
precedes repair. Both implementations completed the repair correctly
where measured.

| workload | parpar-rs | par2cmdline-turbo |
| --- | --- | --- |
| **x86-64** | **2.48 s** (9 cpu-s) | 3.45 s (8 cpu-s) |
| **aarch64** | **1.15 s** (8 cpu-s) | did not complete (*) |

(*) par2cmdline-turbo 1.3.0 built for aarch64 spun single-core for
over 5 minutes on this shape without finishing, on both repair and
sliding-scan repair. Reported as observed; possibly a turbo-on-aarch64
defect rather than a fair performance result.

Honest context: parpar-rs repair wall time is currently dominated by
a mostly-serial reconstruction phase - on x86-64 the repair takes 2 s
beyond the 0.42 s verification it includes, which is far more than
the mathematical work justifies. Repair-path parallelization is a
known work item; the gap to turbo here is much smaller than the
verification gap, and on the scan shape below turbo is ahead.

## Results: misaligned data (sliding scan)

The classic damaged-download shape: 100 bytes *deleted* mid-file shift
all subsequent data, so slices no longer sit at their expected
positions. Recovery requires scanning for misaligned blocks rather
than simple verification.

| workload | parpar-rs | par2cmdline-turbo |
| --- | --- | --- |
| **x86-64** | 3.47 s | **2.79 s** |
| **aarch64** | **1.36 s** | did not complete (*) |

**turbo is ahead of parpar-rs on x86-64 here** - par2cmdline's sliding
scan is a decade mature, while the parpar-rs scan path is younger and
does not yet parallelize the window search as effectively. This is a
known deficit, reported as measured.

## Reproducing

```sh
# 1. get the binaries under test
#    parpar-rs: release tarball or cargo install parpar
#    turbo:     build par2cmdline-turbo 1.3.0 from source

# 2. on a machine with a tmpfs large enough for ~8 GiB:
export WORKDIR=/tmp/bench          # must be tmpfs for comparable results
export PARPAR=/path/to/parpar
export PAR2=/path/to/par2
export TURBO=/path/to/turbo-par2   # optional; skips comparison rows if unset
export TAG=myhost

./scripts/benchmark.sh | tee results.txt
```

Results print as `RESULT|tag|label|value|unit` lines. The harness
builds the dataset once and reuses it on subsequent runs. Note the
harness measures against turbo only - the ParPar creation comparison
above uses the same shapes and protocol but invokes `parpar -s1M
-r10%` for both binaries, since ParPar cannot verify or repair.

### Notes for spinning disks

Numbers here are pipeline/cpu measurements with storage removed from
the equation. On rotational media the parallel verifier's out-of-order
reads can cost more seeks than serial reading saves in cpu - use `-t1`
to force sequential io patterns.

## Measurement archive: negative results

Findings that did *not* produce optimizations, recorded so they are
not re-investigated:

- **NEON MD5 multibuffer (aarch64)**: interleaving 4 independent MD5
  lanes with NEON instructions does not beat scalar on Neoverse-N1.
  Lane-parallelism across independent files/blocks is the only MD5
  win on this core.
- **CRC32 folding via PMULL (aarch64)**: serial `crc32d` already runs
  at 12.5 GB/s per core on N1; folding does not pay off. CRC32 is not
  the pipeline bottleneck on ARM regardless: MD5 is 15-30x slower.
- **`target-cpu=neoverse-n1` builds**: retested after the
  position-private iteration restructure - no end-to-end benefit over
  the generic baseline. The compute bottleneck is memory-system
  behavior, not instruction scheduling.
- **Parallelizing the per-flush interleave copy across the worker
  crew**: the copy compresses 10-20x but wall time does not improve -
  the memory bandwidth was already saturated by the multiply. The real
  fix is overlapping the copy with the previous batch's multiply
  (pipelined staging), not parallelizing it.
- **Oracle-kernel FFI integration**: wiring ParPar's exact NEON kernel
  object code into the parpar-rs pipeline produced byte-identical
  output but no wall-clock change - evidence that the aarch64 gap is
  memory-system interaction rather than kernel instruction selection.
