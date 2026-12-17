# ARM creation optimization - final session state (2026-12-17)

Working document for continuing or reviewing the ARM performance work. The
local `master` branch is at `14c50a7`, with nineteen unpushed commits on top
of pushed base `615ec7b`.

## Result

The stated performance goal is now met on the real target host
`web02.greensec.de` (12-core Ampere Neoverse-N1):

### ARM creation, 20 x 100MiB files, `-t12 -s1M -r10%`

Final `14c50a7` default binary versus latest ParPar 0.4.6 reference, three
interleaved runs:

| run | parpar-rs | ParPar 0.4.6 |
|---|---:|---:|
| 1 | 6.43s | 7.64s |
| 2 | 6.43s | 7.53s |
| 3 | 6.43s | 7.50s |

Median: **6.43s vs 7.53s** (`0.854x`, about **15% faster** wall). Candidate
user CPU was about 51s versus reference 70s. Logs are preserved under
`~/parpar-arm-artifacts-v16/measurements/v16-default-20261217T092754/`.

### ARM creation, one 2GiB file, `-t12 -s1M -r10%`

Warm three-run comparison:

| run | parpar-rs | ParPar 0.4.6 |
|---|---:|---:|
| 1 | 6.82s | 8.07s |
| 2 | 7.62s | 8.49s |
| 3 | 6.63s | 7.77s |

Median: **6.82s vs 8.07s** (`0.845x`, about **15% faster** wall). The very
first cold run after generating the file had a large `recv_idle` stall
(15.63s, then 12.22s, then 7.64s); the warm sequence above is the reliable
measurement. Logs: `~/parpar-arm-artifacts-v16/measurements/v16-single-warm-*`.

### ARM verify, same 20 x 100MiB + 10% set

`par2` from parpar-rs versus locally built par2cmdline-turbo master
`3e60f6f` / version 1.5.0:

| run | parpar-rs | turbo 1.5.0 |
|---|---:|---:|
| 1 | 0.68s | 3.08s |
| 2 | 0.69s | 3.08s |
| 3 | 0.60s | 3.06s |

Median: **0.68s vs 3.08s**, roughly **4.5x faster** wall.

### ARM repair, 15MiB overwrite in one file

Same implementation versions, three alternating repairs; every repaired file
was byte-identical to the master:

| run | parpar-rs | turbo 1.5.0 |
|---|---:|---:|
| 1 | 4.08s | 5.34s |
| 2 | 3.51s | 5.22s |
| 3 | 3.87s | 5.50s |

Median: **3.87s vs 5.34s** (`0.725x`, about **27% faster** wall). parpar-rs
used about 12.8s CPU vs turbo 12.5s, and much more RSS (roughly 1.0-1.6GiB
vs 57MiB), so this is a wall-time lead with a memory tradeoff.

The earlier x86 regression on `forgejo-runner` also remains favorable:

- verify multi 2GiB: **0.368s median** vs turbo **1.648s**
- repair 15MiB overwrite: **1.621s median** vs turbo **2.657s**
- every repair output was byte-identical

## Commit stack

```text
14c50a7 Use measured expanded width32 defaults on ARM
703cee0 Stream identity-finish outputs directly
1af362e Avoid zeroing output gather buffers
6c0637e Fuse output checksum into gather
f11d98e Stream output checksums without gather copies
85eddc7 Fix width64 ARM packed lane coverage
0518ba8 Extend ARM packed width experiment to 64 lanes
0b2a37d Add expanded-plane ARM multiply experiment
0b896b0 Avoid V0-only ARM PMULL2 operations
accba37 Use L2 for ARM controller prefetch
1812b1a Add ARM packed multiply fast paths
1ab1402 Add output checksum benchmark ablation
fc25296 Use reference round scheduling on ARM
dc401fe Enable direct ARM input staging by default
2e27d7c Match reference ARM tile distribution
9e0537a Refine ARM pipeline scheduling experiments
be331fc Add ARM pipeline scheduling experiment controls
fc83307 Add pipelined ARM input staging experiments
9266ac4 Optimize ARM creation multiply batching and staging
```

## Final aarch64 default behavior

`14c50a7` changes the default aarch64 CLMUL create shape to the measured best
safe configuration:

- input batch: 32 slices (`--proc-batch-size` still overrides);
- packed width: 32 lanes;
- expanded-plane input: enabled by default;
- expanded-stream self-prefetch: disabled by default;
- controller prefetch: L2;
- direct interleaved staging: enabled;
- contiguous static round scheduling: enabled;
- tile: reference-derived 7968-byte rounds for the target shape;
- output checksum/gather/finish path streams from interleaved output without
  temporary contiguous buffers for identity-finish kernels.

Useful controls after the measured-default commit:

- `PARPAR_EXPANDED_INPUT=0`: opt out of expanded input. This also restores
  the old batch16/width16 canonical-input defaults for diagnostics.
- `PARPAR_PACKED_WIDTH=1..64`: override packed width.
- `PARPAR_SRC_PREFETCH=1`: re-enable self-prefetch for expanded input.
- `PARPAR_NO_SRC_PREFETCH=1`: disable self-prefetch unconditionally.
- `PARPAR_CTRL_PF_L1=1`: force old L1 controller prefetch.
- `PARPAR_NO_CTRL_PREFETCH=1`: disable controller prefetch.
- `PARPAR_DIRECT_STAGE=0`: disable direct interleaved staging.
- `PARPAR_STATIC_ROUNDS=0`: re-enable atomic round stealing.
- `PARPAR_STAGE_SKEW=1`: cache-de-alias staging round/group strides.
- `PARPAR_NO_CKSUM=1`: ablation-only, skips output-checksum verification.
- `PARPAR_NO_PAROUT=1`: ablation-only, disables parallel output processing.

## Hardware measurement conclusions

The one-rep screening matrix found:

- default half-block canonical width16: `8.24s` vs adjacent ref `7.36s`;
- expanded width16/batch16: `7.24s` vs `7.17s` (parity);
- expanded width32/batch32: `6.82s` vs `7.21s`;
- expanded width64/batch64: `6.84s` vs `7.53s`;
- expanded width64/batch64/tile4K: `6.85s` vs `7.44s`;
- expanded + no source prefetch: `6.83s` vs `7.50s`;
- canonical batch32/batch64 were worse (`8.03s`, `9.02s`);
- batch128 shapes were worse than batch64 despite lower outer RMW traffic;
- legacy staging, cache skew, atomic rounds, no-controller-prefetch, L1
  controller prefetch, and checksum skipping were not improvements.

The three-rep selected matrix found:

| case | parpar-rs | adjacent ref | ratio |
|---|---:|---:|---:|
| expanded batch32 width32 | 6.63s | 7.27s | 0.912 |
| expanded batch32 width32, no source prefetch | 6.22s | 7.30s | 0.852 |
| expanded batch64 width64 | 6.63s | 7.21s | 0.920 |
| expanded batch64 width64, no source prefetch | 6.44s | 7.17s | 0.898 |
| expanded batch64 width64/tile4K | 6.42s | 7.23s | 0.888 |
| expanded batch64 width64/tile4K, no source prefetch | 6.25s | 7.17s | 0.872 |
| expanded batch16 width16, no source prefetch | 6.43s | 7.26s | 0.886 |
| expanded batch16 width16, prefetch on | 7.43s | 7.24s | 1.026 |

`expanded + batch32 + width32 + no source prefetch` was selected because it
had the best/lowest-variance median and lower RSS/CPU than batch64+width64.

## Instruction-level explanation

Arm's Neoverse-N1 optimization guide gives byte polynomial multiply
throughput:

- D-form low `PMULL`: 1/cycle, V0;
- Q-form `PMULL`/`PMULL2`: 1/2 cycle, V0.

The committed half-block form avoids the V0-only Q-form bottleneck in the
canonical path. The expanded representation goes further: it stores low,
high, and low-XOR-high planes once per round, so every output pass avoids
LD2 deinterleaving and the middle-plane XOR. llvm-mca static estimates per
32-byte tile were approximately:

- original PMULL2 canonical loop: 180 cycles;
- half-block canonical loop: 159;
- expanded width16: 119;
- expanded width64: 432 per 64-lane pass = 108 per 16 lanes.

Real N1 measurements then showed that the expanded stream's explicit sparse
source `PRFM` was a front-end loss; disabling it was one of the largest wins.

## Correctness status

Passed on or after the final `14c50a7` source:

- qemu-aarch64 `parpar-gf16`: **31/31 tests**.
- qemu-aarch64 full `parpar` suite with `--test-threads=1`: every section
  green, including `e2e_integration` **24/24 tests**.
- Native x86 full `parpar` suite: all sections green.
- qemu `-cpu neoverse-n1` release smoke: final default output is
  byte-identical to prior canonical output for every PAR2 volume;
  `PARPAR_EXPANDED_INPUT=0` output is also byte-identical.
- qemu all-volume matrix before the default flip: canonical, expanded,
  width32, width64, batch64, batch128/tile4096 all byte-identical.
- ARM repair benchmark: repaired file byte-identical in all runs.
- ARM verify benchmark: all runs rc=0.

One qemu full-suite run had three e2e failures only because it was run in
parallel with the native x86 suite; those tests share fixture paths and a
mutex can remain poisoned after a child failure. The same e2e suite passed
24/24 sequentially. Run qemu suites sequentially, not alongside another
cargo test invocation.

## Deployable artifacts

Use `~/parpar-arm-artifacts-v16/`:

- `parpar-v16-default-aarch64`
  sha256 `7b0f2370141d92d7eb136a92952c091e999e4cee2055276148003e07b27d340c`
  (release build of `14c50a7`)
- `par2-v16-aarch64`
  sha256 `c08bb7ab5d1c426d39e678480d329d988195870897830ea33c6cc1d9b042b03f`
- `parpar-ref`
  sha256 `9f65349fb4f6739a353f01166edb4ec24a620b21a5c54e07fba5c884e16b3b1f`
  (upstream aarch64 ParPar 0.4.6; gf16 code is performance-identical to
  latest master)
- `par2-turbo-aarch64`
  sha256 `16fdbb82ed20c5b9fc81f1fc72bacee7bc6c9f929c0d6dc931d5715f34eeb2f1`
  (local web02 build of par2cmdline-turbo `3e60f6f`, version 1.5.0)
- `run-arm-v16-multi.sh`
- `run-arm-v16-single.sh`
- `run-arm-v16-verify.sh`
- `run-arm-v16-repair.sh`
- `measurements/` containing all remote result logs
- `summarize-arm-matrix.py`

Tarball: `~/parpar-arm-artifacts-v16.tar.gz`, sha256
`267489634423300408faa5d063665e71fd0773a15d42640a1becd8cb7f9fbdb9`.

Older v10-v15 artifacts are superseded. In particular, the v15 candidate was
built before the output-path commits and before the measured default flip.

## Remaining work

- Push the local commit stack if appropriate; nothing has been pushed.
- The remote benchmark directories on web02 remain under `/tmp/bench` and
  `/tmp/turbo-src`; they can be cleaned when no longer needed.
- If further optimization is desired, the next plausible target is reducing
  preparation overhead: `PARPAR_PERF` shows about 1.6-1.9s prepare versus
  about 5.5-5.9s flush in the winning default. The expanded scratch transform
  is still serial per pack group, but total wall is already ahead of upstream.
