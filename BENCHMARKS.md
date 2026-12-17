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
- Every measurement uses three interleaved repetitions with state reset
  before each run (creation outputs deleted; both implementations refuse
  to overwrite). Reported wall clocks are medians. cpu time (user +
  system) is captured alongside: it exposes *efficiency* separately from
  *latency*.
- Both machines are shared/noisy; treat differences under ~5% as noise.

## Results: creation

Wall clock (cpu time in parentheses). Lower is better.

| workload | parpar-rs | ParPar 0.4.6 | par2cmdline-turbo |
| --- | --- | --- | --- |
| **x86-64** | | | |
| multi-file @10% | **2.21 s** (59 cpu-s) | 2.28 s (59 cpu-s) | 5.27 s (60 cpu-s) |
| single-file @10% | 4.61 s (55 cpu-s) | 4.60 s (62 cpu-s) | 5.44 s (63 cpu-s) |
| **aarch64** | | | |
| multi-file @10% | **6.43 s** (52 cpu-s) | 7.53 s (71 cpu-s) | 9.39 s (70 cpu-s) |
| single-file @10% | **6.82 s** (55 cpu-s) | 8.07 s (76 cpu-s) | 12.04 s (72 cpu-s) |

Reading these honestly:

- **x86-64 creation is at parity with ParPar** - marginally ahead on
  the multi-file shape, dead even on single-file - while burning the
  same cpu. turbo is 2.4x behind both on wall clock: its GF16 kernels
  are fine, but the par2cmdline pipeline architecture serializes what
  ParPar and parpar-rs overlap.
- **aarch64 creation is ~15% ahead of ParPar** in wall clock and burns
  ~27% less cpu for identical mathematical work. The win comes from the
  ARM-specific data path rather than a compiler flag: expanded
  low/high/low^high input planes avoid repeated LD2 deinterleaving and
  middle-plane reconstruction, 32-input batches use width-32 packed
  CLMUL passes, direct interleaved staging removes the old batch-time
  copy, and the output tail streams checksums/gather/finish without
  extra contiguous copies. Explicit source prefetch is disabled for the
  expanded layout because it costs front-end throughput on
  Neoverse-N1.
- turbo *vendors ParPar's gf16 kernels*, so turbo and ParPar burn
  nearly identical cpu on the multi-file shape (70 vs 71 cpu-s). turbo
  then loses wall clock to pipeline serialization on top; parpar-rs now
  beats both implementations on aarch64 creation.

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
| multi-file 2 GiB | **0.68 s** (6 cpu-s) | 3.08 s (6 cpu-s) | **4.5x** |

The cpu times are nearly identical - both implementations perform the
same hashing work - but turbo's single-file verification uses exactly
one core (cpu time equals wall time), while parpar-rs verifies slices
of one file in parallel across all cores. turbo's serial design cannot
improve on any machine, present or future; parallel verification
scales with core count.

## Results: repair

Damage scenario: random data overwritten mid-file in one file of the
multi-file set (8 MiB on the x86-64 row, 15 MiB on the final aarch64
row; both are well within the 200-slice recovery capacity). The damage
is re-applied fresh from pristine sources before every run, and no
copies of the originals exist inside the scan tree - so the damaged
slices can only be recovered by GF(2^16) reconstruction, not copied.
Wall clock for the full repair invocation, including the verify pass
that precedes it. Both implementations restored every file
byte-identically.

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| **x86-64**, 8 MiB damage | **1.43 s** (14 cpu-s) | 3.41 s (8 cpu-s) | **2.4x** |
| **aarch64**, 15 MiB damage | **3.87 s** (20 cpu-s) | 5.34 s (15 cpu-s) | **1.4x** |

Structure of the win: verification contributes only ~0.6 s of the
aarch64 wall clock. Reconstruction feeds all 2000 input slices (2 GiB)
to the recovery engine through a pool of parallel reader threads, and
the multiply itself runs across the full crew - par2cmdline's repair
path is largely serial in both phases. The aarch64 row is still a
clear wall-clock win, but it is not free: parpar-rs burns more cpu and
uses roughly 1.0-1.6 GiB RSS versus turbo's ~57 MiB. The wall-time
margin is the headline; the memory tradeoff is the caveat.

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

## Results on additional CPUs

The same harness and protocol were run on three more x86-64 machines.
Two notes on comparability: the ParPar reference on these machines is
**0.6.0** (git `v0.6.0-1-ga3c83f8`), not the 0.4.6 used in the primary
table; and the Zen 5 row used a reduced dataset (1 GiB single +
20x50 MiB multi) because the machine's tmpfs was 7.9 GiB - that row is
internally consistent but its absolute numbers are not comparable to
the other rows.

| system | CPU | cores | kernel path selected |
| --- | --- | --- | --- |
| Ryzen 7 5800X (Zen 3) | 8C/16T | AVX2, VAES, VPCLMULQDQ | Shuffle (AVX2) |
| EPYC Genoa, ntldes01 (Zen 4) | 8 vCPU | GFNI, AVX-512, VBMI | Affine (GFNI+AVX512) |
| Ryzen 9 9950X, srv01 (Zen 5) | 4 vCPU | GFNI, AVX-512, VBMI | Affine (GFNI+AVX512) |

### Creation (wall clock; cpu in parentheses)

| workload | parpar-rs | ParPar ref | turbo |
| --- | --- | --- | --- |
| **Zen 3** | | | |
| multi @10% | **2.61 s** (30) | 3.36 s (35) | 4.75 s (38) |
| single @10% | 3.71 s (31) | 3.57 s (36) | 4.89 s (35) |
| **Zen 4 (Genoa)** | | | |
| multi @10% | 3.26 s (20) | **2.17 s** (12) | 4.26 s (13) |
| single @10% | 4.26 s (21) | **3.98 s** (14) | 4.43 s (12) |
| **Zen 5 (9950X, reduced dataset)** | | | |
| multi @10% | 1.61 s (4) | **0.88 s** (3) | 1.41 s (3) |
| single @10% | 1.62 s (4) | **~1.16 s** (3) | 1.41 s (3) |

The rows above were measured before the GFNI gap was diagnosed and
fixed. The root cause was twofold: every x86 kernel lacked a fused
multi-input packed multiply (each output tile was read-modify-written
once per input instead of once per 6-input group), and the
controller-driven input/output prefetch hints cost front-end
throughput the hardware prefetcher recovered for free. The fix
(commits `84fd549`, `779c3b4`) ports the C++ `gf16_affine_muladd_x`
register-resident fusion to the affine-1x kernels, disables the
controller prefetch by default, and lets non-identity kernels
direct-stage into the interleave after preparing. Byte-identical
volumes in every check.

Post-fix, same machine and dataset (2 GiB multi @10%, 8 vCPU Genoa):

| | wall | cpu |
|---|---:|---:|
| parpar-rs | 2.21-2.40 s | 14.2-14.7 cpu-s |
| ParPar ref | 1.98-2.05 s | 12.4-13.1 cpu-s |

The isolated kernel now matches the C++ oracle (~55 GB/s/core both),
crew cpu is ~9 s, and the residual wall/cpu delta sits in the feed and
recovery-hash lanes, not the multiply. On AVX2-only hardware
parpar-rs keeps its earlier advantage.

### Verify / repair / scan (wall clock; parpar-rs vs turbo)

| workload | Zen 3 | Zen 4 (Genoa) | Zen 5 (reduced) |
| --- | --- | --- | --- |
| verify single | **0.53 s** vs 3.13 s (5.8x) | **0.51 s** vs 3.89 s (7.6x) | **0.33 s** vs 1.25 s (3.7x) |
| verify multi | **0.55 s** vs 1.48 s (2.7x) | **0.50 s** vs 2.09 s (4.2x) | **0.38 s** vs 0.67 s (1.8x) |
| repair corrupt | **1.62 s** vs 2.36 s (1.45x) | **1.97 s** vs 2.92 s (1.5x) | **0.90 s** vs 0.99 s (1.1x) |
| scan misaligned | **1.68 s** vs 2.13 s (1.26x) | **2.07 s** vs 2.78 s (1.35x) | **0.87 s** vs 0.94 s (1.1x) |

Verify and repair keep winning on every machine, but the margins
compress as per-core throughput rises: turbo benefits from newer cores
more than parpar-rs does, because parpar-rs is already parallel -
fewer idle cores remain for a faster core to reclaim. The repair cpu
tradeoff remains: on Zen 3, 11 cpu-s vs turbo's 6.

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
  the generic baseline. The eventual aarch64 win came from changing
  data layout and pipeline traffic, not from target-cpu scheduling.
- **Parallelizing the per-flush interleave copy across the worker
  crew**: the copy compresses 10-20x but wall time does not improve -
  the memory bandwidth was already saturated by the multiply. The
  eventual fix was eliminating that copy entirely with direct
  interleaved input staging.
- **Oracle-kernel FFI integration**: wiring ParPar's exact NEON kernel
  object code into the parpar-rs pipeline produced byte-identical
  output but no wall-clock change - evidence that simply swapping in
  the reference instruction sequence was insufficient. The final win
  required the surrounding input/output layouts and pipeline traffic
  to change as well.
