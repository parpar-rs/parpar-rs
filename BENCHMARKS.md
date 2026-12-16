# Benchmarks

Methodology, reproduction instructions, and results for parpar-rs
performance measurements.

**Honesty note:** an earlier version of this page measured creation
with `-r10`, which selects *10 recovery slices* in parpar semantics -
not 10% redundancy - while the turbo comparison rows ran at true 10%
(20x the recovery compute). The published creation numbers were
therefore irreproducible and the turbo comparison asymmetric.
Separately, the repair measurements kept backup copies of the damaged
files inside the scan directory, so the verifier found the "destroyed"
slices in the backups and the measured repair was copying, not
reconstruction. This rewrite uses correct `-r10%` semantics throughout,
measures repair with pristine copies re-damaged from scratch for every
run (backups live outside the scan tree), compares creation against
ParPar itself (the upstream project parpar-rs ports, and the fastest
PAR2 creator), compares verify/repair against par2cmdline-turbo 1.5.0,
and reports losses as losses.

## Test systems

| | x86-64 | aarch64 |
| --- | --- | --- |
| CPU | 2x Intel Xeon E5-2680 v4 (Broadwell), 28 cores / 56 threads total, 2.40GHz | Ampere Neoverse-N1, 12 cores |
| RAM | 125 GB | 23 GB |
| kernel | 7.0.14 (x86_64) | 6.12 (arm64, Debian 13) |
| data storage | tmpfs | tmpfs |

Software under test: **parpar-rs** (git master, musl static build with
mimalloc) vs **ParPar 0.4.6** (upstream reference; creation only - it
has no verify/repair) vs **par2cmdline-turbo 1.5.0** (the fastest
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
| single 2 GiB file | **0.44 s** (5 cpu-s) | 4.56 s (5 cpu-s) | **10.4x** |
| multi-file 2 GiB | **0.43 s** (5 cpu-s) | 2.44 s (5 cpu-s) | **5.7x** |
| **aarch64** | | | |
| single 2 GiB file | **0.60 s** (6 cpu-s) | 5.71 s (6 cpu-s) | **9.5x** |
| multi-file 2 GiB | **0.61 s** (6 cpu-s) | 3.12 s (6 cpu-s) | **5.1x** |

The cpu times are nearly identical - both implementations perform the
same hashing work - but turbo's single-file verification uses exactly
one core (cpu time equals wall time), while parpar-rs verifies slices
of one file in parallel across all cores. turbo's serial design cannot
improve on any machine, present or future; parallel verification
scales with core count.

## Results: repair

Damage scenario: 8 MiB overwritten with random data mid-file in one
file of the multi-file set (8 lost input slices, well within the
200-slice recovery capacity). The damage is re-applied fresh from
pristine sources before every run, and no copies of the originals
exist inside the scan tree - so the damaged slices can only be
recovered by GF(2^16) reconstruction, not copied. Wall clock for the
full repair invocation, including the verify pass that precedes it.
Both implementations restored every file byte-identically.

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| **x86-64** | **1.43 s** (14 cpu-s) | 3.41 s (8 cpu-s) | **2.4x** |
| **aarch64** | **2.84 s** (16 cpu-s) | 5.15 s (12 cpu-s) | **1.8x** |

Structure of the win: verification contributes only ~0.4-0.6 s of the
wall clock. Reconstruction feeds all 2000 input slices (2 GiB) to the
recovery engine through a pool of parallel reader threads, and the
multiply itself runs across the full crew - par2cmdline's repair path
is largely serial in both phases. The higher cpu time is the price of
that parallelism (memory-stalled cores still burn cpu); on the noisy
shared aarch64 box the wall-clock margin is the more meaningful
number.

## Results: misaligned data (sliding scan)

The damaged-download shape: a 7.5 MiB region cut out mid-file
shifts all subsequent data to misaligned positions - 7 slices lost
entirely, ~50 displaced but recoverable. Recovery requires scanning
for misaligned blocks (the sliding CRC scan) plus reconstruction of
the missing slices. Same measurement protocol as repair.

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| **x86-64** | **1.56 s** (14 cpu-s) | 3.28 s (8 cpu-s) | **2.1x** |
| **aarch64** | **2.91 s** (16 cpu-s) | 4.84 s (11 cpu-s) | **1.7x** |

An earlier measurement of this shape had turbo *ahead* on x86-64 -
that result measured a degenerate dataset whose test files were
byte-identical copies of each other, so "missing" slices were found
in place in neighboring files and the scan never actually ran. With
independent random file contents the scan does its real work, and
parpar-rs's segment-parallel scan plus parallel reconstruction is
ahead on both architectures.

## Reproducing

```sh
# 1. get the binaries under test
#    parpar-rs: release tarball or cargo install parpar
#    turbo:     build par2cmdline-turbo 1.5.0 from source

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
