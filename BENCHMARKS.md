# Benchmarks

Methodology, reproduction instructions, and results for parpar-rs
performance measurements. All numbers on this page were produced with
[`scripts/benchmark.sh`](scripts/benchmark.sh) - see
[Reproducing](#reproducing) to run the identical matrix on your own
hardware.

## Test systems

| | x86-64 | aarch64 |
| --- | --- | --- |
| CPU | 2x Intel Xeon E5-2680 v4 (Broadwell), 28 cores / 56 threads total, 2.40 GHz | Ampere Neoverse-N1, 12 cores |
| RAM | 125 GB | 23 GB |
| kernel | 7.0.14 (x86_64) | 6.12 (arm64, Debian 13) |
| data storage | tmpfs | tmpfs |

Software under test: **parpar-rs v0.8.1** (official release binaries,
`linux-musl` static builds) vs **par2cmdline-turbo 1.3.0** (built from
source with the system compiler on each machine). turbo is the fastest
reference implementation and the drop-in target for the `par2` binary,
so it is the meaningful baseline.

## Methodology

**Datasets** (deterministic across machines):

- `single` - one 2 GiB file of random data (worst case for
  single-threaded verifiers: no cross-file parallelism exists)
- `multi` - 20 files of 100 MiB each, 2 GiB total (a typical
  usenet-style multi-file post)

All volumes are created with 1 MiB slices at 10% redundancy unless
noted - the most common real-world shape.

**Protocol:**

- Data lives on tmpfs: measurements are cpu/pipeline-bound, never
  disk-bound. This deliberately measures the software, not the storage;
  spinning-disk results will differ (see
  [Notes](#notes-for-spinning-disks)).
- Every measurement is the median of 3 runs. State is reset before
  *each* run: creation outputs are deleted (both implementations refuse
  to overwrite), damaged files are restored and re-damaged identically.
  Without this, repeat runs silently measure no-ops.
- Wall clock is the primary metric. Total cpu time (user + system,
  via `/usr/bin/time -v`) is captured once per operation: it exposes
  *efficiency* (how much compute the implementation burns) separately
  from *latency* (how long you wait).
- All tools run with default thread counts unless a `-t` scaling row
  says otherwise.

## Results: creation

2 GiB input, 1 MiB slices, wall clock (cpu time in parentheses).

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| **x86-64** | | | |
| multi-file @10% | **2.0 s** (7.2 cpu-s) | 4.2 s (58.2 cpu-s) | 2.1x wall / **8.1x less cpu** |
| single-file @10% | **4.2 s** (7.3 cpu-s) | 6.5 s (61.1 cpu-s) | 1.5x wall / **8.3x less cpu** |
| **aarch64** | | | |
| multi-file @10% | **4.2 s** (13.9 cpu-s) | 9.5 s (72.5 cpu-s) | 2.3x wall / **5.2x less cpu** |
| single-file @10% | **5.4 s** (13.2 cpu-s) | 12.6 s (74.5 cpu-s) | 2.3x wall / **5.6x less cpu** |

### Redundancy is free until it isn't

parpar-rs single-file creation, x86-64, scaling redundancy:

| redundancy | wall | cpu |
| --- | --- | --- |
| 0% | 4.21 s | 4.8 cpu-s |
| 10% | 4.21 s | 7.3 cpu-s |
| 50% | 4.41 s | 15.4 cpu-s |

Wall clock is unchanged from 0% to 10% and grows only 5% at 50%: the
GF(2^16) recovery computation overlaps the input pipeline almost
completely. Until recovery math exceeds the input-feed time,
redundancy is nearly free. aarch64 shows the same pattern with
slightly more leakage (5.0 / 5.4 / 5.6 s wall for 0/10/50%).

### Known headroom: single-file creation feed

Multi-file creation finishes the same 2 GiB in half the wall time of
single-file creation with identical cpu cost (x86-64: 2.0 s vs 4.2 s) -
creation parallelism within one large file does not scale the way it
does across files, capping single-file input throughput near
490 MiB/s on the x86 machine and 410 MiB/s on aarch64. The GF16
kernels themselves are not the limit (cpu time stays flat); the
single-stream input pipeline is. This is the largest identified
creation-side optimization target.

## Results: verification

Intact sets, wall clock. Verification is pure reading + hashing - the
operation every download ends with.

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| **x86-64** | | | |
| single 2 GiB file | **0.29 s** | 4.2 s | **14.6x** |
| multi-file 2 GiB | **0.28 s** | 2.1 s | **7.4x** |
| **aarch64** | | | |
| single 2 GiB file | **0.62 s** | 5.4 s | **8.7x** |
| multi-file 2 GiB | **0.61 s** | 2.7 s | **4.5x** |

### Why: turbo verifies serially, parpar-rs verifies slice-parallel

turbo's single-file verification uses exactly one core no matter how
many exist: cpu time equals wall time (4.2 s wall / 4.2 cpu-s on
x86-64, 5.5 s / 5.5 cpu-s on aarch64), so its single-file verify time
cannot improve on any machine, present or future. Multi-file shapes
halve that time at best. parpar-rs verifies slices of one file in
parallel across all cores - the 56-thread x86 machine needs just 16
threads to saturate the workload.

Thread scaling, single 2 GiB file, x86-64 (`-t` controls verification
threads; `-t1` restores sequential io for spinning disks):

| threads | wall |
| --- | --- |
| 1 | 4.12 s |
| 4 | 1.05 s |
| 16 | 0.29 s |
| default (all) | 0.29 s |

Near-perfect linear scaling through 16 threads. Note that `-t1`
(4.12 s) matches turbo (4.2 s) almost exactly - same serial hashing
work - and saturating the workload takes only 16 of the 56 hardware
threads. aarch64 scales the same way through its 12 cores
(4.81 s / 1.23 s / 0.63 s at -t1 / -t4 / default) - and there even
the single-threaded run (4.81 s) already beats turbo (5.4 s).

## Results: repair

Damage scenario: 15 MiB overwritten mid-file in one file of the
multi-file set (well within the 10% recovery capacity). Wall clock,
including the full verify pass that precedes repair:

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| **x86-64** | **0.40 s** (4.4 cpu-s) | 2.3 s (4.6 cpu-s) | **5.8x** |
| **aarch64** | **0.72 s** (6.5 cpu-s) | 2.9 s (5.7 cpu-s) | **4.1x** |

Cpu cost is nearly identical (~4.5 cpu-s both) - both implementations
perform the same core work, but parpar-rs overlaps verification,
recovery computation, and rewrite across cores while turbo serializes.

## Results: misaligned data (sliding scan)

The classic damaged-download shape: bytes *deleted* mid-file shift all
subsequent data, so slices no longer sit at their expected positions.
Recovery requires scanning for misaligned blocks rather than simple
verification. 100 bytes deleted at the 40 MiB mark of one file:

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| **x86-64** | **0.57 s** | 2.5 s | **4.3x** |
| **aarch64** | **0.89 s** | 3.2 s | **3.6x** |

parpar-rs parallelizes the sliding scan both across files and within
large files, and skips re-scanning data that verified aligned.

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
builds the dataset once (2 GiB single + 20x100 MiB multi = 4 GiB of
random data) and reuses it on subsequent runs.

### Notes for spinning disks

Numbers here are pipeline/cpu measurements with storage removed from
the equation. On rotational media the parallel verifier's out-of-order
reads can cost more seeks than serial reading saves in cpu - use `-t1`
to force sequential io patterns. `-t1` still benefits from the fused
single-pass hash design (no redundant whole-file pre-read), so it is
never slower than the old serial implementation even when serialization
is what you want.

## Measurement archive: negative results

Findings that did *not* produce optimizations, recorded so they are
not re-investigated:

- **NEON MD5 multibuffer (aarch64)**: interleaving 4 independent MD5
  lanes with NEON does not beat the scalar implementation on
  Neoverse-N1 (both ~0.55 GB/s per core). The N1's NEON pipeline does
  not hide MD5's serial dependency chain any better than the scalar
  unit. Lane-parallelism across independent files/blocks is the only
  MD5 win on this core.
- **CRC32 folding via PMULL (aarch64)**: serial `crc32d` already runs
  at 12.5 GB/s per core on N1; 2-way instruction interleaving reaches
  20.5 GB/s but the carry-less-multiply folding approach used on x86
  does not pay off - the win is bounded at ~1.65x and folding adds
  complexity without beating simple interleaving. CRC32 is not the
  pipeline bottleneck on ARM regardless: MD5 is 15-30x slower.
