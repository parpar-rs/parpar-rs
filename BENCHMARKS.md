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

## Test systems

| system | arch | CPU | cores | relevant ISA | kernel selected | ParPar ref |
| --- | --- | --- | --- | --- | --- | --- |
| Broadwell | x86-64 | 2x Intel Xeon E5-2680 v4, 2.40GHz | 28C/56T | AVX2 | Shuffle (AVX2) | 0.6.0 |
| Neoverse-N1 | aarch64 | Ampere Neoverse-N1 | 12 | NEON, PMULL | CLMul (NEON) | 0.4.6 |
| Zen 1 | x86-64 | Ryzen 7 1700X | 8C/16T | AVX2 | Shuffle (AVX2) | 0.6.0 |
| Zen 3 | x86-64 | Ryzen 7 5800X | 8C/16T | AVX2, VAES, VPCLMULQDQ | Shuffle (AVX2) | 0.6.0 |
| Zen 4 | x86-64 | Ryzen 9 7950X3D | 8 CPU | GFNI, AVX-512, VBMI | Affine (GFNI+AVX512) | 0.6.0 |
| Zen 5 | x86-64 | Ryzen 9 9950X | 4 CPU | GFNI, AVX-512, VBMI | Affine (GFNI+AVX512) | 0.6.0 |
| Alder Lake-N | x86-64 | Intel N100 (Gracemont) | 4C/4T | GFNI, AVX2, VAES, VPCLMULQDQ | Affine (GFNI+AVX2) | 0.6.0 |
| Apple M4 | aarch64 | Apple M4 (Docker Desktop VM) | 8 CPU | NEON, PMULL, SHA3 | CLMul (SHA3) | 0.6.0 |
| Apple M3 | aarch64 | Apple M3 (Docker Desktop VM) | 11 CPU | NEON, PMULL, SHA3 | CLMul (SHA3) | 0.6.0 |

Comparability notes:

- All x86-64 rows were re-measured with the v0.8.2 binary against
  ParPar 0.6.0. The aarch64 row predates v0.8.2 (ParPar 0.4.6) but is
  unaffected - the ARM code path was not touched in this release.
- The Zen 5 and both Apple rows used the reduced `--small` dataset
  (1 GiB single + 10x50 MiB multi); internally consistent per row but
  not comparable to the full-dataset rows.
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
- The Zen 1 and Alder Lake-N rows were measured with a post-v0.8.3
  master build (ba60f0c) against ParPar 0.6.0. Both are production
  hosts with light incidental load (a KVM/NAS box and a
  web/vpncloud node); per the methodology, <5% diffs are noise.

## Results: creation

Wall clock (cpu time in parentheses). Lower is better.

| workload | parpar-rs | ParPar | par2cmdline-turbo |
| --- | --- | --- | --- |
| **Broadwell** | | | |
| multi | **3.01 s** (98 cpu-s) | 3.79 s (114 cpu-s) | 7.41 s (128 cpu-s) |
| single | **6.42 s** (110 cpu-s) | 6.63 s (133 cpu-s) | 7.29 s (134 cpu-s) |
| **Neoverse-N1** | | | |
| multi | **6.43 s** (52 cpu-s) | 7.53 s (71 cpu-s) | 9.39 s (70 cpu-s) |
| single | **6.82 s** (55 cpu-s) | 8.07 s (76 cpu-s) | 12.04 s (72 cpu-s) |
| **Zen 1** | | | |
| multi | **5.69 s** (82 cpu-s) | 6.23 s (82 cpu-s) | 6.86 s (67 cpu-s) |
| single | **6.01 s** (85 cpu-s) | 6.61 s (86 cpu-s) | 7.09 s (69 cpu-s) |
| **Zen 3** | | | |
| multi | **3.42 s** (31 cpu-s) | 3.6 s (31 cpu-s) | 4.75 s (38 cpu-s) |
| single | 4.22 s (31 cpu-s) | **3.9 s** (32 cpu-s) | 4.89 s (35 cpu-s) |
| **Zen 4 (7950X3D)** | | | |
| multi | 2.62 s (14 cpu-s) | **2.0 s** (13 cpu-s) | 4.26 s (13 cpu-s) |
| single | 4.61 s (18 cpu-s) | **4.15 s** (15 cpu-s) | 4.43 s (12 cpu-s) |
| **Zen 5 (reduced dataset)** | | | |
| multi | 1.61 s (4 cpu-s) | **0.81 s** (3 cpu-s) | 1.41 s (3 cpu-s) |
| single | 1.40 s (4 cpu-s) | **1.11 s** (3 cpu-s) | 1.41 s (3 cpu-s) |
| **Alder Lake-N (N100)** | | | |
| multi | 9.66 s (37 cpu-s) | 18.42 s (70 cpu-s) | **9.24 s** (31 cpu-s) |
| single | 11.64 s (45 cpu-s) | 19.63 s (74 cpu-s) | **9.59 s** (32 cpu-s) |
| **Apple M4 (reduced dataset)** | | | |
| multi | **0.41 s** (2.5 cpu-s) | 0.40 s (2.2 cpu-s) | 0.72 s (2.0 cpu-s) |
| single | 1.60 s (8.5 cpu-s) | **1.45 s** (7.2 cpu-s) | 1.72 s (7.2 cpu-s) |
| **Apple M3 (reduced dataset)** | | | |
| multi | **0.39 s** (2.9 cpu-s) | 0.40 s (2.6 cpu-s) | 0.78 s (2.2 cpu-s) |
| single | 1.59 s (9.2 cpu-s) | **1.47 s** (7.8 cpu-s) | 1.71 s (7.6 cpu-s) |

- **AVX2-only x86 (Broadwell, Zen 3): parpar-rs keeps the multi-file
  edge** - ~20% better wall clock on Broadwell with ~14% less cpu,
  ~5% on Zen 3 at equal cpu. Before v0.8.2 Broadwell was at parity;
  the direct interleaved staging and packed multiply eliminated copy
  passes that cost especially much on a dual-socket NUMA box.
- **GFNI hardware (Zen 4, Zen 5): ParPar stays ahead.** The fused
  packed-multiply work (see the historical notes) brought parpar-rs
  from 3.26 s / 20 cpu-s to 2.2-2.9 s / ~14 cpu-s on the 7950X3D - near cpu
  parity - but the reference still wins the wall clock, and wins
  decisively on the small Zen 5 VM. The residual delta is
  pipeline-side (feed and recovery-hash lanes), not the multiply: in
  isolation both kernels reach ~55 GB/s/core on the 7950X3D.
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
- **GFNI without AVX-512 (Alder Lake-N) flips the GFNI story.**
  ParPar collapses to ~1.9x slower wall at ~1.9x the cpu - its GFNI
  kernels are AVX-512-only, so on GFNI+AVX2 silicon it falls back to
  a much weaker method, while our Affine (GFNI+AVX2) kernel holds
  up. turbo still edges the create wall clock though (9.24 vs
  9.66 s multi, 9.59 vs 11.64 s single at ~30% less cpu): on four
  Gracemont cores the pipeline overhead, not the multiply, is what
  costs us.
- turbo *vendors ParPar's gf16 kernels*, so turbo and ParPar burn
  nearly identical cpu on the multi-file shape. turbo then loses wall
  clock to pipeline serialization on top - on Broadwell it is 2.4x
  behind both.

## Results: verification

Intact sets, wall clock. Verification is pure reading + hashing - the
operation every download ends with. ParPar cannot verify, so the
baseline is turbo.

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| **Broadwell** | | | |
| single | **0.90 s** (10 cpu-s) | 6.01 s (6 cpu-s) | **6.7x** |
| multi | **0.88 s** (10 cpu-s) | 3.77 s (7 cpu-s) | **4.3x** |
| **Neoverse-N1** | | | |
| single | **0.60 s** (6 cpu-s) | 5.71 s (6 cpu-s) | **9.5x** |
| multi | **0.68 s** (6 cpu-s) | 3.08 s (6 cpu-s) | **4.5x** |
| **Zen 1** | | | |
| single | **0.66 s** (8 cpu-s) | 3.77 s (4 cpu-s) | **5.7x** |
| multi | **0.64 s** (8 cpu-s) | 2.10 s (4 cpu-s) | **3.3x** |
| **Zen 3** | | | |
| single | **0.53 s** | 3.13 s | **5.8x** |
| multi | **0.55 s** | 1.48 s | **2.7x** |
| **Zen 4 (7950X3D)** | | | |
| single | **0.51 s** | 3.89 s | **7.6x** |
| multi | **0.50 s** | 2.09 s | **4.2x** |
| **Zen 5 (reduced dataset)** | | | |
| single | **0.33 s** | 1.25 s | **3.7x** |
| multi | **0.38 s** | 0.67 s | **1.8x** |
| **Alder Lake-N (N100)** | | | |
| single | **1.27 s** (5 cpu-s) | 4.04 s (4 cpu-s) | **3.2x** |
| multi | **1.26 s** (5 cpu-s) | 2.26 s (4 cpu-s) | **1.8x** |
| **Apple M4 (reduced dataset)** | | | |
| single | **0.31 s** (2.1 cpu-s) | 1.45 s (1.5 cpu-s) | **4.7x** |
| multi | **0.17 s** (1.1 cpu-s) | 0.41 s (0.7 cpu-s) | **2.4x** |
| **Apple M3 (reduced dataset)** | | | |
| single | **0.21 s** (2.2 cpu-s) | 1.46 s (1.5 cpu-s) | **7.0x** |
| multi | **0.11 s** (1.1 cpu-s) | 0.41 s (0.8 cpu-s) | **3.7x** |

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
| Broadwell | **3.08 s** | 5.23 s | **1.7x** |
| Neoverse-N1 | **3.87 s** (20 cpu-s) | 5.34 s (15 cpu-s) | **1.4x** |
| Zen 1 | **2.70 s** (24 cpu-s) | 3.60 s (12 cpu-s) | **1.3x** |
| Zen 3 | **1.62 s** (11 cpu-s) | 2.36 s (6 cpu-s) | **1.45x** |
| Zen 4 (7950X3D) | **1.97 s** | 2.92 s | **1.5x** |
| Zen 5 (reduced dataset) | **0.90 s** | 0.99 s | **1.1x** |
| Alder Lake-N (N100) | **3.87 s** (12 cpu-s) | 3.94 s (8 cpu-s) | 1.02x |
| Apple M4 (reduced dataset) | **0.47 s** (2.0 cpu-s) | 0.74 s (1.4 cpu-s) | **1.6x** |
| Apple M3 (reduced dataset) | **0.41 s** (2.2 cpu-s) | 0.71 s (1.4 cpu-s) | **1.7x** |

Structure of the win: verification contributes only ~0.6 s of the
aarch64 wall clock. Reconstruction feeds all 2000 input slices (2 GiB)
to the recovery engine through a pool of parallel reader threads, and
the multiply itself runs across the full crew - par2cmdline's repair
path is largely serial in both phases. Every row is still a clear
wall-clock win, but it is not free: parpar-rs burns more cpu (11 vs 6
cpu-s on Zen 3, 20 vs 15 on Neoverse-N1) and uses roughly 1.0-1.6 GiB
RSS versus turbo's ~57 MiB. The wall-time margin is the headline; the
memory and cpu tradeoff is the caveat. On the 4-core N100 that margin
shrinks to parity (1.02x) - four Gracemont cores leave little room
for the parallel crew to amortize its overhead.

## Results: misaligned data (sliding scan)

The damaged-download shape: a 7.5 MiB region cut out mid-file
shifts all subsequent data to misaligned positions - 7 slices lost
entirely, ~50 displaced but recoverable. Recovery requires scanning
for misaligned blocks (the sliding CRC scan) plus reconstruction of
the missing slices. Same measurement protocol as repair.

| workload | parpar-rs | par2cmdline-turbo | speedup |
| --- | --- | --- | --- |
| Broadwell | **3.07 s** | 5.13 s | **1.7x** |
| Neoverse-N1 | **2.91 s** (16 cpu-s) | 4.84 s (11 cpu-s) | **1.7x** |
| Zen 1 | **2.75 s** (23 cpu-s) | 3.25 s (10 cpu-s) | **1.2x** |
| Zen 3 | **1.68 s** | 2.13 s | **1.26x** |
| Zen 4 (7950X3D) | **2.07 s** | 2.78 s | **1.35x** |
| Zen 5 (reduced dataset) | **0.87 s** | 0.94 s | **1.1x** |
| Alder Lake-N (N100) | 3.87 s (11 cpu-s) | **3.46 s** (7 cpu-s) | 0.89x |
| Apple M4 (reduced dataset) | **0.43 s** (1.8 cpu-s) | 0.60 s (1.2 cpu-s) | **1.4x** |
| Apple M3 (reduced dataset) | **0.40 s** (2.1 cpu-s) | 0.57 s (1.2 cpu-s) | **1.4x** |

An earlier measurement of this shape had turbo *ahead* on x86-64 -
that result measured a degenerate dataset whose test files were
byte-identical copies of each other, so "missing" slices were found
in place in neighboring files and the scan never actually ran. With
independent random file contents the scan does its real work, and
parpar-rs's segment-parallel scan plus parallel reconstruction is
ahead on every machine - except the N100, the one row where turbo
wins outright (3.46 vs 3.87 s). With only four Gracemont cores the
parallel scan's overhead costs more than the serialization it
avoids.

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
   ```

   Docker Desktop or OrbStack on macOS; the compose file grants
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

Windows note: the v0.8.2 windows binary crashes with
`0xC000001D` (illegal `popcnt` in bundled mimalloc, upstream
microsoft/mimalloc#1291) on CPUs without POPCNT - anything pre-2008
Intel / pre-Bulldozer AMD. bench.py itself runs fine on Windows; the
crash is in the measured binary, not the harness.

### Notes for spinning disks

Numbers here are pipeline/cpu measurements with storage removed from
the equation. On rotational media the parallel verifier's out-of-order
reads can cost more seeks than serial reading saves in cpu - use `-t1`
to force sequential io patterns.

## Historical notes

### The GFNI creation gap (fixed in v0.8.2)

Earlier measurements showed parpar-rs 50-60% behind the reference on
GFNI+AVX-512 machines (3.26 s vs 2.17 s on the 7950X3D). The root cause was
twofold: every x86 kernel lacked a fused multi-input packed multiply
(each output tile was read-modify-written once per input instead of
once per multi-input group), and the controller-driven input/output
prefetch hints cost front-end throughput the hardware prefetcher
recovered for free. v0.8.2 ports the C++ register-resident fusion to
every auto-selectable x86 kernel (affine 1x: 6 inputs/pass on AVX-512,
3 on AVX2/GFNI; shuffle: 2/3/4 on AVX2/AVX-512/VBMI), enables direct
interleaved staging for non-identity kernels, and disables the
controller prefetch by default. All outputs verified byte-identical;
isolated kernel throughput now matches the C++ oracle at
~55 GB/s/core.

### Progress-ticker shutdown latency (fixed, all platforms)

Every create call paid up to ~400 ms of fixed overhead: the scan-phase
and processing-phase progress threads each `sleep(200 ms)` per tick,
and `join()` on shutdown blocked until the in-flight sleep finished -
~410 ms on an 8 MiB create where ParPar spends ~50 ms. JS's
`setInterval` has no such teardown cost. Both tickers now sleep on a
`Condvar` and are woken on stop; tiny creates dropped to ~14 ms and
every create/verify/repair row improved ~0.3-0.4 s (e.g. M4
create-multi 0.81 → 0.39 s, Zen 3 create-multi 1.0 → 0.56 s).

### Corrections to earlier versions of this page

An earlier version of this page measured creation with `-r10`, which
selects *10 recovery slices* in parpar semantics - not 10% redundancy -
while the turbo comparison rows ran at true 10% (20x the recovery
compute). Separately, repair measurements kept backup copies of the
damaged files inside the scan directory, so the verifier found the
"destroyed" slices in the backups and measured copying, not
reconstruction. Both are fixed in the tables above.

### Negative results

Findings that did *not* produce optimizations, recorded so they are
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
- **Controller-driven prefetch hints (x86 + aarch64)**: prefetching
  the next output tile and next-round input from the controller
  thread costs ~20% crew cpu on Zen 4 - the hardware prefetcher does
  better on its own. Disabled by default (`PARPAR_CTRL_PREFETCH=1`
  re-enables).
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
