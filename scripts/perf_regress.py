#!/usr/bin/env python3
"""
Commit-to-commit performance regression harness for parpar-rs.

Absolute throughput floors cannot meaningfully catch a 5-15% slowdown on
hosted CI machines: their hardware and noise floor vary too much. This
harness therefore benchmarks the candidate against a baseline revision on
the same machine, in the same filesystem state, with paired interleaved
runs. Machine speed cancels out; persistent noise is filtered by requiring
best-of-N and paired-median ratios to cross the threshold. Wall time
catches end-to-end latency/serialization regressions; cpu time is an
additional oracle for regressions hidden by excess host parallelism.

The benchmark itself is intentionally external to the measured binaries and
uses only stable CLI interfaces. That keeps harness changes from being
misinterpreted as product performance changes.

Typical use:
    python3 scripts/perf_regress.py --base HEAD^ --candidate HEAD

Or compare two already-built binary directories (each containing parpar
and par2):
    python3 scripts/perf_regress.py \
        --base-bin /tmp/base-bin --candidate-bin /tmp/candidate-bin
"""

import argparse
import hashlib
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path

if os.name == "posix":
    import resource
else:
    import ctypes

    class _FILETIME(ctypes.Structure):
        _fields_ = [("lo", ctypes.c_uint32), ("hi", ctypes.c_uint32)]

    def _win_child_cpu(handle_int):
        ft = [_FILETIME() for _ in range(4)]
        ctypes.windll.kernel32.GetProcessTimes(
            ctypes.c_void_p(handle_int),
            ctypes.byref(ft[0]),
            ctypes.byref(ft[1]),
            ctypes.byref(ft[2]),
            ctypes.byref(ft[3]),
        )
        t = lambda f: (f.hi << 32 | f.lo) / 1e7
        return t(ft[2]) + t(ft[3])  # kernel + user


REPO = Path(__file__).resolve().parent.parent
MIB = 1024 * 1024
EXE_SUFFIX = ".exe" if os.name == "nt" else ""


class BenchFailure(Exception):
    pass


@dataclass
class Impl:
    label: str
    parpar: str
    par2: str
    revision: str


@dataclass
class RawRun:
    wall: float
    cpu: float
    rc: int
    stderr: str
    timed_out: bool


@dataclass
class Scenario:
    key: str
    kind: str
    dirname: str
    files: tuple
    slice_arg: str
    redundancy: str
    repetitions: int
    method: str = None
    extra_args: tuple = ()


def eprint(*args):
    print(*args, file=sys.stderr)


def exe(name):
    return name + EXE_SUFFIX


def run_timed(argv, cwd, timeout):
    """Run argv, returning wall and child cpu seconds plus diagnostics."""
    t0 = time.perf_counter()
    if os.name == "posix":
        r0 = resource.getrusage(resource.RUSAGE_CHILDREN)
        p = subprocess.Popen(
            [str(a) for a in argv],
            cwd=str(cwd),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        timed_out = False
        try:
            out, err = p.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            p.kill()
            out, err = p.communicate()
            timed_out = True
        wall = time.perf_counter() - t0
        r1 = resource.getrusage(resource.RUSAGE_CHILDREN)
        cpu = (r1.ru_utime - r0.ru_utime) + (r1.ru_stime - r0.ru_stime)
        rc = p.returncode
    else:
        p = subprocess.Popen(
            [str(a) for a in argv],
            cwd=str(cwd),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        timed_out = False
        try:
            out, err = p.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            p.kill()
            out, err = p.communicate()
            timed_out = True
        wall = time.perf_counter() - t0
        cpu = _win_child_cpu(int(p._handle))
        rc = p.returncode
    err_text = err.decode("utf-8", "replace") if isinstance(err, bytes) else (err or "")
    out_text = out.decode("utf-8", "replace") if isinstance(out, bytes) else (out or "")
    text = err_text + ("\n" if err_text and out_text else "") + out_text
    return RawRun(wall, cpu, rc, text[-4000:], timed_out)


def checked_run(argv, cwd, timeout, what):
    raw = run_timed(argv, cwd, timeout)
    if raw.timed_out or raw.rc != 0:
        state = "timed out" if raw.timed_out else f"exit {raw.rc}"
        raise BenchFailure(f"{what}: {state}\n{raw.stderr}")
    return raw


def resolve_revision(repo, rev):
    out = subprocess.check_output(
        ["git", "-C", str(repo), "rev-parse", "--verify", rev + "^{}"],
        text=True,
    )
    return out.strip()


def find_bins(label, directory, revision):
    directory = Path(directory).resolve()
    parpar = directory / exe("parpar")
    par2 = directory / exe("par2")
    if not parpar.is_file() or not par2.is_file():
        raise BenchFailure(f"{label}: expected {parpar} and {par2} to exist")
    return Impl(label, str(parpar), str(par2), revision)


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(MIB), b""):
            digest.update(chunk)
    return digest.hexdigest()


def binary_sha256(impl):
    return {
        "parpar": sha256_file(impl.parpar),
        "par2": sha256_file(impl.par2),
    }


def impl_payload(impl):
    return {"revision": impl.revision, "parpar": impl.parpar, "par2": impl.par2}


def platform_payload():
    return {
        "system": platform.system(),
        "release": platform.release(),
        "machine": platform.machine(),
        "processor": platform.processor(),
        "cpu_count": os.cpu_count(),
    }


def write_payload(path, payload):
    if path:
        Path(path).write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n")


def prepare_build_worktree(repo):
    """Create/reuse the managed revision worktree under target/."""
    wt = repo / "target" / "perf-regression-worktree"
    marker = wt / ".parpar-perf-worktree"
    if wt.exists():
        if not marker.is_file():
            raise BenchFailure(
                f"{wt} exists but is not a managed perf-regression worktree; "
                "move it away or remove it"
            )
        # Reuse only a worktree git still recognises: the registration
        # metadata lives in the main repo's .git, so a crash leftover or a
        # CI target/ cache restore can leave the checkout behind without
        # it. The marker proves the harness created the directory, and
        # everything under target/ is disposable, so a stale copy is
        # simply rebuilt.
        live = subprocess.run(
            ["git", "-C", str(wt), "rev-parse", "--git-dir"],
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        if live.returncode == 0:
            return wt
        eprint(f"worktree {wt} is stale (unregistered); recreating")
        shutil.rmtree(wt)
    wt.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(["git", "-C", str(repo), "worktree", "prune"], check=False)
    subprocess.run(
        ["git", "-C", str(repo), "worktree", "add", "--detach", str(wt), "HEAD"],
        check=True,
    )
    marker.write_text("managed by scripts/perf_regress.py\n")
    return wt


def build_revision(repo, wt, target_dir, revision, label):
    eprint(f"building {label} revision {revision[:12]} ...")
    subprocess.run(["git", "-C", str(wt), "checkout", "--detach", revision], check=True)
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target_dir)
    cmd = [
        "cargo",
        "build",
        "--release",
        "--locked",
        "--no-default-features",
        "-p",
        "parpar",
    ]
    try:
        subprocess.run(cmd, cwd=str(wt), env=env, check=True)
    except subprocess.CalledProcessError as e:
        raise BenchFailure(f"{label}: cargo build failed with exit {e.returncode}")

    outdir = repo / "target" / "perf-regression-bin" / label
    shutil.rmtree(outdir, ignore_errors=True)
    outdir.mkdir(parents=True, exist_ok=True)
    for name in ("parpar", "par2"):
        src = target_dir / "release" / exe(name)
        if not src.is_file():
            raise BenchFailure(f"{label}: build did not produce {src}")
        shutil.copy2(src, outdir / exe(name))
    return find_bins(label, outdir, revision)


def build_revisions(repo, base_rev, candidate_rev):
    base_rev = resolve_revision(repo, base_rev)
    candidate_rev = resolve_revision(repo, candidate_rev)
    wt = prepare_build_worktree(repo)
    target_dir = repo / "target" / "perf-regression-target"
    # Build the older revision first. The shared target directory then keeps
    # dependencies warm for the candidate build, exactly as an incremental
    # developer build would.
    base = build_revision(repo, wt, target_dir, base_rev, "base")
    candidate = build_revision(repo, wt, target_dir, candidate_rev, "candidate")
    return base, candidate


def write_random_file(path, size):
    chunk_size = 4 * MIB
    with open(path, "wb") as f:
        left = size
        while left:
            n = min(chunk_size, left)
            f.write(os.urandom(n))
            left -= n


def link_or_copy(src, dst):
    try:
        os.link(src, dst)
    except OSError:
        shutil.copyfile(src, dst)


def reset_case_dir(path, input_files, recovery_files=(), victim_name=None, victim_source=None):
    shutil.rmtree(path, ignore_errors=True)
    path.mkdir(parents=True)
    for src in input_files:
        link_or_copy(src, path / src.name)
    for src in recovery_files:
        link_or_copy(src, path / src.name)
    if victim_name is not None:
        victim = path / victim_name
        # unlink before copying: copyfile() truncates in place, which would
        # otherwise overwrite the pristine hardlinked source inode as well.
        if victim.exists():
            victim.unlink()
        shutil.copyfile(victim_source, victim)


def clean_par2(path):
    if not path.exists():
        return
    for f in path.iterdir():
        if f.is_file() and f.name.lower().endswith(".par2"):
            f.unlink()


class Fixture:
    def __init__(self, root, single_mib, multi_mib, gf_mib, multi_files, timeout):
        self.root = Path(root)
        self.single_mib = single_mib
        self.multi_mib = multi_mib
        self.gf_mib = gf_mib
        self.multi_files_count = multi_files
        self.timeout = timeout
        self.data = self.root / "data"
        self.work = self.root / "work"
        self.single = self.data / "single.bin"
        self.multi_inputs = []
        self.gf_inputs = []
        self.multi_names = []
        self.gf_names = []
        self.victim_name = ""
        self.victim_source = None
        self.verify_multi = self.work / "verify-multi"
        self.recovery_files = []
        self.damage_block = b""

    def prepare(self, base_impl):
        if self.multi_mib % self.multi_files_count or self.gf_mib % self.multi_files_count:
            raise BenchFailure(
                f"dataset sizes must divide across {self.multi_files_count} files"
            )
        eprint("generating benchmark dataset ...")
        self.data.mkdir(parents=True)
        self.work.mkdir(parents=True)
        write_random_file(self.single, self.single_mib * MIB)

        per_multi = self.multi_mib // self.multi_files_count
        per_gf = self.gf_mib // self.multi_files_count
        multidir = self.data / "multi"
        gfdir = self.data / "gf"
        multidir.mkdir()
        gfdir.mkdir()
        for i in range(self.multi_files_count):
            mp = multidir / f"file{i + 1:02d}.bin"
            gp = gfdir / f"gfile{i + 1:02d}.bin"
            write_random_file(mp, per_multi * MIB)
            write_random_file(gp, per_gf * MIB)
            self.multi_inputs.append(mp)
            self.gf_inputs.append(gp)
            self.multi_names.append(mp.name)
            self.gf_names.append(gp.name)
        victim_index = min(4, self.multi_files_count - 1)
        self.victim_source = self.multi_inputs[victim_index]
        self.victim_name = self.victim_source.name
        self.damage_block = os.urandom(8 * MIB)

        # Input-only cases. These directories persist; create output files
        # are deleted before every measured run.
        reset_case_dir(self.work / "create-single", [self.single])
        reset_case_dir(self.work / "create-multi", self.multi_inputs)
        reset_case_dir(self.work / "gf", self.gf_inputs)

        # Recovery is generated once by the baseline binary. Verify/repair
        # then measure the same immutable PAR2 set for both implementations.
        eprint("generating baseline recovery sets ...")
        verify_single = self.work / "verify-single"
        reset_case_dir(verify_single, [self.single])
        self.generate_recovery(base_impl, verify_single, [self.single.name])

        reset_case_dir(self.verify_multi, self.multi_inputs)
        self.generate_recovery(base_impl, self.verify_multi, self.multi_names)
        self.recovery_files = sorted(self.verify_multi.glob("*.par2"))
        if not self.recovery_files:
            raise BenchFailure("baseline recovery generation produced no .par2 files")

    def generate_recovery(self, impl, cwd, names):
        cmd = [
            impl.parpar,
            "-q",
            "-s1M",
            "-r10%",
            "-o",
            "set",
            "--",
        ] + list(names)
        checked_run(cmd, cwd, self.timeout, "baseline recovery generation")

    def reset_mutable_multi_case(self, path):
        reset_case_dir(
            path,
            self.multi_inputs,
            self.recovery_files,
            victim_name=self.victim_name,
            victim_source=self.victim_source,
        )

    def overwrite_damage(self, victim):
        size = victim.stat().st_size
        damage = min(len(self.damage_block), max(MIB, size // 4))
        start = max(0, size // 2 - damage // 2)
        with open(victim, "r+b") as f:
            f.seek(start)
            f.write(self.damage_block[:damage])

    def misalign_damage(self, victim):
        data = victim.read_bytes()
        cut_len = min(4 * MIB + 512 * 1024, max(MIB, len(data) // 5))
        cut0 = len(data) // 3
        cut1 = min(len(data), cut0 + cut_len)
        victim.write_bytes(data[:cut0] + data[cut1:])

    def setup_scenario(self, sc):
        path = self.work / sc.dirname
        if sc.kind == "create":
            clean_par2(path)
            return path
        if sc.kind == "verify":
            return path
        if sc.kind == "repair":
            self.reset_mutable_multi_case(path)
            self.overwrite_damage(path / self.victim_name)
            return path
        if sc.kind == "scan":
            self.reset_mutable_multi_case(path)
            self.misalign_damage(path / self.victim_name)
            return path
        raise BenchFailure(f"unknown scenario kind {sc.kind}")


def command_for(sc, impl):
    if sc.kind == "create":
        cmd = [
            impl.parpar,
            "-q",
            "-s" + sc.slice_arg,
            "-r" + sc.redundancy,
            "-o",
            "set",
        ]
        cmd += list(sc.extra_args)
        if sc.method:
            cmd += ["--method", sc.method]
        return cmd + ["--"] + list(sc.files)
    if sc.kind == "verify":
        return [impl.par2, "v", "-q", "-q", "--", "set.par2"]
    if sc.kind in ("repair", "scan"):
        return [impl.par2, "r", "-q", "-q", "--", "set.par2"]
    raise BenchFailure(f"unknown scenario kind {sc.kind}")


def measure_one(sc, impl, fixture, timeout):
    cwd = fixture.setup_scenario(sc)
    raw = run_timed(command_for(sc, impl), cwd, timeout)
    if raw.timed_out or raw.rc != 0:
        state = "timed out" if raw.timed_out else f"exit {raw.rc}"
        raise BenchFailure(
            f"{sc.key} on {impl.label}: {state}\n{raw.stderr}"
        )
    return raw


def x86_methods():
    # Distinct native implementations. Aliases whose only difference is the
    # reported method name are deliberately omitted to keep runtime bounded.
    return [
        "lookup",
        "shuffle-sse",
        "shuffle-avx2",
        "shuffle-avx512",
        "shuffle-vbmi",
        "shuffle2x-avx2",
        "shuffle2x-avx512",
        "xor-sse",
        "xorjit-sse",
        "xorjit-avx2",
        "xorjit-avx512",
        "affine-sse",
        "affine-avx2",
        "affine-avx512",
        "affine2x-sse",
        "affine2x-avx2",
        "affine2x-avx512",
        # Not implemented yet, but listed so a future implementation is
        # benchmarked automatically as soon as it becomes selectable.
        "affine-bmm",
    ]


def candidate_methods():
    machine = platform.machine().lower()
    if machine in ("x86_64", "amd64"):
        return x86_methods()
    if machine in ("aarch64", "arm64"):
        # Include the not-yet-native SVE methods too: support probing means
        # future implementations join the regression matrix without a
        # harness update.
        return [
            "lookup",
            "shuffle-neon",
            "shuffle128-sve",
            "shuffle128-sve2",
            "shuffle2x128-sve2",
            "shuffle512-sve2",
            "clmul-neon",
            "clmul-sha3",
            "clmul-sve2",
        ]
    if machine.startswith("riscv"):
        return ["lookup", "shuffle128-rvv", "clmul-rvv"]
    return ["lookup"]


def probe_method(impl, method, fixture, timeout):
    probe = fixture.work / "method-probe"
    if not probe.exists():
        reset_case_dir(probe, [fixture.gf_inputs[0]])
    clean_par2(probe)
    cmd = [
        impl.parpar,
        "-q",
        "-s256K",
        "-r2",
        "-o",
        "probe",
        "--method",
        method,
        "--",
        fixture.gf_inputs[0].name,
    ]
    raw = run_timed(cmd, probe, timeout)
    return not raw.timed_out and raw.rc == 0


def make_scenarios(args, fixture, base, candidate):
    reps = args.repetitions
    wanted = set(args.scenarios.split(",")) if args.scenarios else None
    scenarios = [
        Scenario(
            "create-single",
            "create",
            "create-single",
            (fixture.single.name,),
            "1M",
            "10%",
            reps,
        ),
        Scenario(
            "create-multi",
            "create",
            "create-multi",
            tuple(fixture.multi_names),
            "1M",
            "10%",
            reps,
        ),
        Scenario(
            "create-multipass",
            "create",
            "gf",
            tuple(fixture.gf_names),
            "1M",
            "50%",
            reps,
            extra_args=("-m32M",),
        ),
        Scenario(
            "verify-single",
            "verify",
            "verify-single",
            (),
            "1M",
            "10%",
            reps,
        ),
        Scenario(
            "verify-multi",
            "verify",
            "verify-multi",
            (),
            "1M",
            "10%",
            reps,
        ),
        Scenario(
            "repair-corrupt",
            "repair",
            "repair-case",
            (),
            "1M",
            "10%",
            reps,
        ),
        Scenario(
            "scan-misalign",
            "scan",
            "scan-case",
            (),
            "1M",
            "10%",
            reps,
        ),
    ]

    method_matrix = not args.no_method_matrix and (
        wanted is None or any(s.startswith("gf-") for s in wanted)
    )
    if method_matrix:
        for method in candidate_methods():
            support = {
                impl.label: probe_method(impl, method, fixture, args.timeout)
                for impl in (base, candidate)
            }
            if all(support.values()):
                scenarios.append(
                    Scenario(
                        "gf-" + method,
                        "create",
                        "gf",
                        tuple(fixture.gf_names),
                        "256K",
                        "50%",
                        args.method_repetitions,
                        method,
                    )
                )
            elif support["base"] and not support["candidate"]:
                raise BenchFailure(
                    f"method {method} is selectable in the baseline but not in "
                    "the candidate; this is an availability/dispatch regression"
                )
            else:
                states = ",".join(f"{k}={'yes' if v else 'no'}" for k, v in support.items())
                eprint(f"method {method}: not compared ({states})")

    if wanted is not None:
        have = {s.key for s in scenarios}
        unknown = sorted(wanted - have)
        if unknown:
            raise BenchFailure(
                "unknown/unavailable scenario(s): " + ",".join(unknown)
            )
        scenarios = [s for s in scenarios if s.key in wanted]
    if not scenarios:
        raise BenchFailure("no benchmark scenarios selected")
    return scenarios


def median(values):
    return statistics.median(values)


def summarise(sc, samples, threshold):
    b_wall = samples["base"]["wall"]
    c_wall = samples["candidate"]["wall"]
    b_cpu = samples["base"]["cpu"]
    c_cpu = samples["candidate"]["cpu"]
    best_ratio = min(c_wall) / min(b_wall)
    med_ratio = median(c_wall) / median(b_wall)
    pair_ratios = [c / b for b, c in zip(b_wall, c_wall)]
    pair_cpu_ratios = [c / b for b, c in zip(b_cpu, c_cpu)]
    cpu_med_ratio = median(c_cpu) / median(b_cpu) if median(b_cpu) else 0.0
    cpu_best_ratio = min(c_cpu) / min(b_cpu) if min(b_cpu) else 0.0
    paired_cpu_med_ratio = median(pair_cpu_ratios)
    # The paired median is the primary central estimate: the ABBA ordering
    # makes slow machine-wide noise weather land on both sides of a pair,
    # while taking the median discards isolated scheduler/page-fault bursts.
    # The unpaired median is still reported, but requiring it would needlessly
    # hide a real regression whenever the baseline happened to catch a slow
    # burst. The best-of-N ratio is required as a second, independent check;
    # for cpu-bound work minima are the classic noise-resistant estimator.
    wall_regressed = best_ratio >= threshold and median(pair_ratios) >= threshold
    # CPU time is machine-load independent, so it also exposes regressions
    # that excess host parallelism hides in wall time (a change burning 50%
    # more cpu may be wall-neutral on a 32-core workstation but very visible
    # on a 4-core runner). This is an additional oracle, not a replacement:
    # serialization can raise wall while lowering cpu, and remains governed
    # by the wall rule above.
    cpu_regressed = cpu_best_ratio >= threshold and paired_cpu_med_ratio >= threshold
    regressed = wall_regressed or cpu_regressed
    return {
        "scenario": sc.key,
        "base_best_wall": min(b_wall),
        "base_median_wall": median(b_wall),
        "candidate_best_wall": min(c_wall),
        "candidate_median_wall": median(c_wall),
        "best_wall_ratio": best_ratio,
        "median_wall_ratio": med_ratio,
        "paired_median_wall_ratio": median(pair_ratios),
        "paired_wall_ratios": pair_ratios,
        "base_best_cpu": min(b_cpu),
        "base_median_cpu": median(b_cpu),
        "candidate_best_cpu": min(c_cpu),
        "candidate_median_cpu": median(c_cpu),
        "best_cpu_ratio": cpu_best_ratio,
        "median_cpu_ratio": cpu_med_ratio,
        "paired_median_cpu_ratio": paired_cpu_med_ratio,
        "paired_cpu_ratios": pair_cpu_ratios,
        "wall_regressed": wall_regressed,
        "cpu_regressed": cpu_regressed,
        "regressed": regressed,
        "samples": samples,
    }


def print_summary(summaries, threshold):
    print("\n=== paired performance summary ===")
    print(
        f"{'scenario':<24} {'base best/med':>17} {'cand best/med':>17} "
        f"{'best':>7} {'pairmed':>8} {'med':>7} {'cpupm':>7} status"
    )
    for s in summaries:
        if s["regressed"]:
            causes = []
            if s["wall_regressed"]:
                causes.append("wall")
            if s["cpu_regressed"]:
                causes.append("cpu")
            status = "REGRESSED-" + "+".join(causes)
        else:
            status = "ok"
        print(
            f"{s['scenario']:<24} "
            f"{s['base_best_wall']:>7.3f}/{s['base_median_wall']:<7.3f}s "
            f"{s['candidate_best_wall']:>7.3f}/{s['candidate_median_wall']:<7.3f}s "
            f"{s['best_wall_ratio']:>7.3f} {s['paired_median_wall_ratio']:>8.3f} "
            f"{s['median_wall_ratio']:>7.3f} {s['paired_median_cpu_ratio']:>7.3f} {status}"
        )
        print(
            "PERFREG|{}|{:.6f}|{:.6f}|{:.6f}|{:.6f}|{:.6f}|{:.6f}|{:.6f}|{:.6f}|{}".format(
                s["scenario"],
                s["base_best_wall"],
                s["candidate_best_wall"],
                s["best_wall_ratio"],
                s["base_median_wall"],
                s["candidate_median_wall"],
                s["median_wall_ratio"],
                s["paired_median_wall_ratio"],
                s["paired_median_cpu_ratio"],
                status,
            )
        )
    print(
        "decision rule: regression requires best-of-N and paired-median "
        f"ratios >= {threshold:.3f} in either wall time or cpu time"
    )


def make_ramdisk(mib):
    """macOS RAM disk; returns (mountpoint, hdiutil_dev) or None."""
    if platform.system() != "Darwin":
        return None
    dev = None
    mp = None
    try:
        dev = subprocess.run(
            ["hdiutil", "attach", "-nomount", f"ram://{mib * 2048}"],
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        subprocess.run(
            ["newfs_hfs", "-v", "parpar-perf", dev], capture_output=True, check=True
        )
        mp = tempfile.mkdtemp(prefix="parpar-perf-vol-")
        subprocess.run(["mount", "-t", "hfs", dev, mp], check=True)
        return mp, dev
    except (subprocess.CalledProcessError, FileNotFoundError):
        if mp:
            try:
                os.rmdir(mp)
            except OSError:
                pass
        if dev:
            subprocess.run(["hdiutil", "detach", dev], capture_output=True)
        return None


def detach_ramdisk(mp, dev):
    try:
        subprocess.run(["umount", mp], capture_output=True)
        subprocess.run(["hdiutil", "detach", dev], capture_output=True)
        os.rmdir(mp)
    except Exception:
        pass


def make_workspace(args):
    ramdev = None
    if args.workdir:
        parent = Path(args.workdir).resolve()
        parent.mkdir(parents=True, exist_ok=True)
    else:
        rd = make_ramdisk(2048)
        if rd:
            parent, dev = rd
            ramdev = (parent, dev)
            eprint(f"using macOS RAM disk at {parent}")
        else:
            parent = Path(tempfile.gettempdir())
    root = Path(tempfile.mkdtemp(prefix="parpar-perf-", dir=str(parent)))
    return root, ramdev


def parse_args(argv):
    ap = argparse.ArgumentParser(
        description="paired same-machine performance regression check",
        formatter_class=argparse.ArgumentDefaultsHelpFormatter,
    )
    ap.add_argument("--repo", default=str(REPO), help="git repository used for revision builds")
    ap.add_argument("--base", default="HEAD^", help="baseline git revision")
    ap.add_argument("--candidate", default="HEAD", help="candidate git revision")
    ap.add_argument("--base-bin", help="directory containing baseline parpar/par2 binaries")
    ap.add_argument("--candidate-bin", help="directory containing candidate parpar/par2 binaries")
    ap.add_argument("--workdir", help="parent for benchmark data (ideally tmpfs/RAM disk)")
    ap.add_argument("--repetitions", type=int, default=5, help="paired repetitions for end-to-end scenarios")
    ap.add_argument("--method-repetitions", type=int, default=3, help="paired repetitions for forced-GF-method scenarios")
    ap.add_argument("--threshold", type=float, default=1.10, help="wall/cpu ratio at which a regression fails")
    ap.add_argument("--single-mib", type=int, default=384, help="single-file dataset size")
    ap.add_argument("--multi-mib", type=int, default=256, help="multi-file dataset total size")
    ap.add_argument("--gf-mib", type=int, default=64, help="forced-method dataset total size")
    ap.add_argument("--multi-files", type=int, default=8, help="number of input files in multi-file scenarios")
    ap.add_argument("--timeout", type=float, default=180.0, help="per-process timeout in seconds")
    ap.add_argument("--scenarios", help="comma-separated scenario allow-list")
    ap.add_argument("--no-method-matrix", action="store_true", help="skip forced-GF-method scenarios")
    ap.add_argument("--json-out", default="perf-regression-results.json", help="machine-readable result output")
    ap.add_argument("--warn-only", action="store_true", help="report regressions but exit zero")
    ap.add_argument("--keep-workdir", action="store_true", help="keep benchmark files for debugging")
    args = ap.parse_args(argv)
    if args.repetitions < 1 or args.method_repetitions < 1:
        ap.error("repetition counts must be positive")
    if args.multi_files < 3:
        ap.error(
            "--multi-files must be at least 3 so corruption stays within redundancy"
        )
    if args.single_mib < 1 or args.multi_mib < 1 or args.gf_mib < 1:
        ap.error("dataset sizes must be positive")
    if args.threshold <= 1.0:
        ap.error("--threshold must be greater than 1.0")
    if bool(args.base_bin) != bool(args.candidate_bin):
        ap.error("--base-bin and --candidate-bin must be supplied together")
    return args


def main(argv=None):
    args = parse_args(argv or sys.argv[1:])
    repo = Path(args.repo).resolve()
    try:
        if args.base_bin:
            base = find_bins("base", args.base_bin, args.base)
            candidate = find_bins("candidate", args.candidate_bin, args.candidate)
        else:
            base, candidate = build_revisions(repo, args.base, args.candidate)

        base_hashes = binary_sha256(base)
        candidate_hashes = binary_sha256(candidate)
        if base_hashes == candidate_hashes:
            base_info = impl_payload(base)
            candidate_info = impl_payload(candidate)
            base_info["sha256"] = base_hashes
            candidate_info["sha256"] = candidate_hashes
            payload = {
                "base": base_info,
                "candidate": candidate_info,
                "platform": platform_payload(),
                "threshold": args.threshold,
                "skipped": True,
                "reason": "baseline and candidate binaries are identical",
                "regressed": [],
                "results": [],
            }
            write_payload(args.json_out, payload)
            print("performance regression check SKIPPED (identical binaries)")
            return 0

        workroot, ramdev = make_workspace(args)
        try:
            fixture = Fixture(
                workroot,
                args.single_mib,
                args.multi_mib,
                args.gf_mib,
                args.multi_files,
                args.timeout,
            )
            fixture.prepare(base)
            scenarios = make_scenarios(args, fixture, base, candidate)
            eprint(
                "measuring {} scenarios: {}".format(
                    len(scenarios), ", ".join(s.key for s in scenarios)
                )
            )

            results = {}
            for sc in scenarios:
                samples = {"base": {"wall": [], "cpu": []}, "candidate": {"wall": [], "cpu": []}}
                # One unmeasured pair per scenario warms the binary, repair
                # template, and input pages without becoming part of the data.
                for impl in (base, candidate):
                    measure_one(sc, impl, fixture, args.timeout)
                for rep in range(sc.repetitions):
                    order = (base, candidate) if rep % 2 == 0 else (candidate, base)
                    for impl in order:
                        raw = measure_one(sc, impl, fixture, args.timeout)
                        samples[impl.label]["wall"].append(raw.wall)
                        samples[impl.label]["cpu"].append(raw.cpu)
                results[sc.key] = samples
                b = samples["base"]["wall"]
                c = samples["candidate"]["wall"]
                eprint(
                    f"{sc.key}: base {'/'.join(f'{x:.3f}' for x in b)} | "
                    f"candidate {'/'.join(f'{x:.3f}' for x in c)}"
                )

            summaries = [summarise(sc, results[sc.key], args.threshold) for sc in scenarios]
            print_summary(summaries, args.threshold)
            regressed = [s["scenario"] for s in summaries if s["regressed"]]
            payload = {
                "base": impl_payload(base),
                "candidate": impl_payload(candidate),
                "platform": platform_payload(),
                "threshold": args.threshold,
                "regressed": regressed,
                "results": summaries,
            }
            write_payload(args.json_out, payload)

            if regressed:
                msg = "performance regression check FAILED: " + ", ".join(regressed)
                print(msg)
                return 0 if args.warn_only else 2
            print(f"performance regression check PASSED ({len(summaries)} scenarios)")
            return 0
        finally:
            if args.keep_workdir:
                eprint(f"keeping benchmark workdir {workroot}")
            else:
                shutil.rmtree(workroot, ignore_errors=True)
                if ramdev:
                    detach_ramdisk(*ramdev)
    except BenchFailure as e:
        eprint(f"perf regression harness error: {e}")
        if args.json_out:
            try:
                Path(args.json_out).write_text(
                    json.dumps({"error": str(e)}, indent=2, sort_keys=True) + "\n"
                )
            except OSError:
                pass
        return 2
    except (subprocess.CalledProcessError, FileNotFoundError) as e:
        eprint(f"perf regression harness setup error: {e}")
        return 2


if __name__ == "__main__":
    sys.exit(main())
