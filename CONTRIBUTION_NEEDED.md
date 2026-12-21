# Hardware contributions needed

parpar-rs is optimized against real silicon, not spec sheets. Every kernel
dispatch decision, pipeline default and negative result in this repo comes
from measuring actual machines - and there are whole classes of hardware we
currently cannot measure at all. If you have any of the systems below
sitting around, you can meaningfully move this project forward.

There are two ways to help, depending on how much you want to be involved.

## Mode 1: run the benchmark once (release validation)

The `bench` container image is self-contained: it builds parpar-rs from
source, bundles pinned copies of upstream ParPar and par2cmdline-turbo, and
runs the full create/verify/repair/scan matrix. No toolchain needed, one
command:

```
docker run --rm --tmpfs /tmp:size=6g ghcr.io/parpar-rs/bench
```

(--tmpfs makes the workdir RAM-backed so numbers are cpu/pipeline-bound;
use `--small` for a quick pass on slow hardware.)

Then open an issue with the output and your CPU model (`lscpu` /
`sysctl machdep.cpu` / whatever applies). This validates that the current
release picks the right kernels and holds up on your hardware - it catches
dispatch bugs, bad defaults and regressions we cannot see from CI.

## Mode 2: benchbox access (improvement work)

For hardware we want to actively develop against - not just measure - there
is the `benchbox` image: a persistent container you start once and forget.
It joins our Tailscale with an auth key we hand you, keeps a git checkout
warm, and we do the remote testing session from our side: fetch/build/bench
any branch, iterate on kernels, measure as we go. Zero effort for you after
the one command in
[docker-compose.benchbox.yml](docker-compose.benchbox.yml).

This is how the Apple Silicon, Neoverse and Atom results in BENCHMARKS.md
happened. Sessions are time-limited and we clean up after ourselves.

# The wishlist

## Priority 1: validate the XORJIT dispatch on real hardware

master ships a JIT-compiled XOR kernel that activates by CPU model on
in-order pre-AVX cores. It is verified on exactly one machine (Atom N2800)
and dispatches blind on the rest:

| platform | example systems | why |
| --- | --- | --- |
| Silvermont/Airmont Atom | Bay Trail Celeron/Pentium (J1900, N3540), Atom E3800, x5/x7-Z8x00 | turbo's model table says these want the JIT; completely untested |
| AMD Jaguar/Puma | Athlon 5350/5370, GX-412HC, Opteron X2150 | in-order AMD, same dispatch question |
| AMD Bobcat | Zacate/Ontario E-350, C-60 | older in-order AMD |
| Core 2 Duo/Quad | Conroe/Penryn era (E8400, Q6600, T9300 laptops) | SSSE3 but no SSE4.2 CRC - the boundary case for two different dispatch paths |

Either mode works for these; even a single bench-image run settles the
dispatch question.

## Priority 2: ISA we have no kernel for at all

These are potential development targets - benchbox mode, since the point
is writing and tuning new kernels, not just measuring:

| platform | example systems | why |
| --- | --- | --- |
| ARM SVE/SVE2 | NVIDIA Grace, AWS Graviton4 (Neoverse-V2), Cortex-X3/X4 phones | 128-2048bit scalable vectors, gather/scatter - potentially a large multiply win nobody in this space uses yet |
| RISC-V RVV 1.0 | SpacemiT K1/M1, T-Head TH1520, Canaan K230 | scalar riscv64 already runs (qemu CI); vector width varies wildly across parts, which is exactly what needs measuring |
| Qualcomm Oryon | Snapdragon X Elite laptops/devkits | new ARM core, unknown memory hierarchy behavior |
| POWER9/10 | Talos II, Blackbird, IBM LPARs | VSX big-core; completely different cache/threading geometry |
| LoongArch | 3A5000/3A6000 | LSX/LASX vector ISAs, no data at all |

## Priority 3: microarchitecture coverage gaps

Bench-image runs are enough for these - the kernels exist, we want the
numbers:

| platform | why |
| --- | --- |
| Hybrid Intel (Alder/Raptor Lake, P+E cores) | big.little x86: does the pipeline's thread sizing do the right thing when half the cores are half-speed? |
| Zen 2 | the missing generation between Zen 1 and Zen 3 |
| Cortex-A76/A77/A78 (RK3588, Raspberry Pi 5) | big-core ARM that is neither Apple nor Neoverse |
| Cortex-A53/A55 (Raspberry Pi 3, most SBCs) | the most common aarch64 hardware on earth, small in-order cores |
| ARMv7 32-bit NEON (Cortex-A7/A9/A15) | no 32-bit NEON kernel exists; measurements would decide if a port is worth the effort |
| Pre-Bonnell Atoms (N270/N450 Diamondville/Pineview) | SSE3 only, no SSSE3 - exercises paths even the N2800 does not hit |
| Intel Haswell/Skylake-era desktop/server | AVX2 refinement generations; Broadwell is covered, these are close but not identical |

## Not needed

Already measured and documented in [BENCHMARKS.md](BENCHMARKS.md): Sandy
Bridge, Broadwell, Kaby Lake-R, Alder Lake-N, Zen 1/3/4/5, Atom N2800,
Apple M3/M4, Neoverse-N1, Cortex-A72, Kirkwood (ARMv5te). If all you have
is one of these, we are still happy to take bench-image runs as regression
coverage, but nothing new will come of it.
