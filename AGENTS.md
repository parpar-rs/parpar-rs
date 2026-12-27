# AGENTS.md

## Benchmarks

- Create benchmarks: the ONLY valid reference implementation is upstream Node.js ParPar from https://github.com/animetosho/parpar at its latest master commit (`parpar.js` run via node, `--ref` in `scripts/bench.py`). Never use par2cmdline-turbo as a create reference, and never compare against an outdated or forked ParPar checkout - pull the upstream repo first.
- Verify, repair and scan benchmarks: use par2cmdline-turbo (`--turbo`) as the reference.
- Benchmark datasets must be RAM/tmpfs-backed so numbers are cpu/pipeline-bound, never disk-bound.

## Compatibility constraints (read before changing output or behavior)

- The Node.js ParPar implementation is the spec. Code comments reference JS files/lines on purpose (`mirrors lib/fileseqreader.js`, "JS lines ~818-826") - preserve that parity unless the change is deliberately divergent.
- `.par2` output must stay byte-compatible with the reference implementation; the differential/e2e suites compare byte-for-byte.
- CLI stdout/stderr formats are pinned by tests (`par2_cli_progress`, `create_progress`) and parsed by downstream consumers: sabnzbd feature-detects the binary via `-V` output, so the "par2cmdline-turbo version x.y.z compatible" line and exit codes 0-6 are contractual.
- JS number semantics are deliberate (`js_num`, `jnum`): integral floats print without decimals. Do not "fix" them into Rust formatting.

## rustfmt: do not run bare `cargo fmt`

The repo has pre-existing rustfmt drift (e.g. parts of `verify_repair.rs`, `e2e_gen.rs`, examples) - a plain `cargo fmt` rewrites unrelated files and pollutes commits. Instead: after editing, run `cargo fmt --check`, and if your files are flagged, hand-format only your own hunks. Verify with `git diff --check`. Never commit unrelated format churn.

## CI

- Full suite takes ~35-40 min. The long tail is `cargo test (qemu cross-arch)` (~30 min, emulated riscv64) - it is NOT a required check. Required: the three `perf regression` gates (linux-x64, linux-arm64, macos-arm64).
- GitHub's runner pool includes GFNI+AVX512 machines (Xeon 6975P-C). Kernel dispatch, pass planning and layout math are CPU-dependent: any test asserting pass counts, buffer counts or kernel names must pin the kernel via `PARPAR_FORCE_METHOD=1` (the arch-independent Lookup kernel) or it will flake by CPU lottery.
- perf-regression reuses `target/perf-regression-worktree` - do not delete that worktree.
- `e2e_integration` tests share `CLI_TEST_MUTEX`: one panic poisons it and cascades `PoisonError` failures into sibling tests. When a CI run shows many failures, only the FIRST non-PoisonError one is real.

## Benchmark machines (benchboxes)

- Official benchmark rows come from dedicated linuxkit VMs on the tailnet (aarch64 Apple Silicon; the M3 row was measured on `parpar-benchbox-1` at 100.66.204.92). Reach them with `ssh root@<tailscale-ip>`; they are not always online.
- Inside a box: `/src` is a clone of this repo. `bench-sync [branch|tag|sha]` fetches+checks out+`cargo build --release` (no arg = rebuild current checkout); `bench [args]` runs `scripts/bench.py` with references wired in (`--small` for the reduced dataset). `update-upstream-parpar` pulls+builds animetosho/ParPar master into `/opt/parpar-js`.
- References live in `/opt`: `parpar-js` (upstream Node.js ParPar, needs node from `/opt/node`), `turbo-par2`. Run `update-upstream-parpar` before any create benchmark run - the reference must track upstream master.
- Boxes are disposable containers; manual installs under `/opt` vanish if the image is rebuilt. The image bakes them in via `scripts/benchbox-entrypoint.sh`.

## Test/tuning environment hooks

Undocumented but intentional (grep `PARPAR_` / `PAR2_` in sources for the full set):

- `PARPAR_FORCE_METHOD=<id>` - override auto GF kernel selection (1 = Lookup); use for machine-independent layout tests.
- `PARPAR_DUMP_ARGS` - print resolved generation tuning; `PAR2_TIME=1` - phase timing for verify/repair.
- `PARPAR_STAGING_AREAS`, `PARPAR_EXPANDED_INPUT`, `PARPAR_NO_PACKED` - pipeline tuning/measurement hooks.

## Git workflow

- PRs merge with merge commits. `gh` CLI works for everything.
- "Implements #N" in a PR body does not auto-close the issue - close it manually after merging.
