#!/usr/bin/env python3
"""
parpar-rs benchmark suite - measures create/verify/repair/scan with
wall-clock AND cpu time, median-of-3, state reset before every run.

Self-contained: builds the release binaries from this repo, generates the
dataset, runs the matrix, prints machine-readable RESULT|tag|label|wall|cpu
lines plus a summary table.

Usage:
    python3 scripts/bench.py                      # full run, ours only
    python3 scripts/bench.py --turbo /path/to/turbo-par2
    python3 scripts/bench.py --ref /path/to/parpar      # binary, or
    python3 scripts/bench.py --ref /path/to/parpar.js   # .js run via node
    python3 scripts/bench.py --tag myhost --workdir /fast/tmpfs/bench
    python3 scripts/bench.py --small              # 1 GiB set (laptops)

Methodology notes (same as BENCHMARKS.md):
    - 1 MiB slices, true 10% redundancy - the heavy-compute shape
    - dataset on a RAM disk / tmpfs when possible so measurements are
      cpu/pipeline-bound, never disk-bound (on macOS a 6 GiB RAM disk is
      created automatically unless --workdir is given)
    - median-of-3 wall clock; cpu = user+sys of the child process, which
      exposes efficiency separately from latency
    - repair damage is re-applied fresh per run; pristine copies live
      outside the scan tree so recovery must reconstruct, not copy

Requirements: python3, cargo (to build), ~6 GiB free in the workdir
(~3 GiB with --small).
Optional: par2cmdline-turbo binary, upstream ParPar checkout + node.
Works on Linux, macOS, and Windows.
"""

import argparse
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

if os.name == "posix":
    import resource
else:  # Windows: measure child cpu via GetProcessTimes on the handle
    import ctypes

    class _FILETIME(ctypes.Structure):
        _fields_ = [("lo", ctypes.c_uint32), ("hi", ctypes.c_uint32)]

    def _win_child_cpu(handle_int):
        ft = [_FILETIME() for _ in range(4)]
        ctypes.windll.kernel32.GetProcessTimes(
            ctypes.c_void_p(handle_int),
            ctypes.byref(ft[0]), ctypes.byref(ft[1]),
            ctypes.byref(ft[2]), ctypes.byref(ft[3]))
        t = lambda f: (f.hi << 32 | f.lo) / 1e7
        return t(ft[2]) + t(ft[3])  # kernel + user

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

SLICE = "1M"
REDUNDANCY = "10%"


def sh(args, cwd=None, quiet=False):
    """Run a command; return (rc, wall_s, cpu_s)."""
    if not quiet:
        print("  $ " + " ".join(args), file=sys.stderr)
    t0 = time.perf_counter()
    if os.name == "posix":
        r0 = resource.getrusage(resource.RUSAGE_CHILDREN)
        rc = subprocess.run(args, cwd=cwd, stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL).returncode
        r1 = resource.getrusage(resource.RUSAGE_CHILDREN)
        cpu = (r1.ru_utime - r0.ru_utime) + (r1.ru_stime - r0.ru_stime)
    else:
        p = subprocess.Popen(args, cwd=cwd, stdout=subprocess.DEVNULL,
                             stderr=subprocess.DEVNULL)
        rc = p.wait()
        cpu = _win_child_cpu(int(p._handle))
        # leave the handle to Popen - it closes it itself on cleanup
    return rc, time.perf_counter() - t0, cpu


def timed(label, setup, cmd, cwd, tag, results, runs=3):
    """Median-of-N (wall, cpu); setup() runs before each run.
    A non-zero exit marks the run FAIL (unsupported --method, missing
    binary) instead of recording a bogus near-zero time."""
    walls, cpus = [], []
    for _ in range(runs):
        setup()
        rc, w, c = sh(cmd, cwd=cwd, quiet=True)
        if rc != 0:
            print(f"FAIL|{tag}|{label}|{rc}")
            setup()
            return
        walls.append(w)
        cpus.append(c)
    setup()
    w, c = statistics.median(walls), statistics.median(cpus)
    results.append((label, w, c))
    print(f"RESULT|{tag}|{label}|{w:.2f}|{c:.1f}")
    print(f"  {label}: {w:.2f}s wall / {c:.1f}s cpu "
          f"(runs: {' '.join(f'{x:.2f}' for x in walls)})", file=sys.stderr)


def rm_par2(d):
    def _f():
        for f in os.listdir(d):
            if f.endswith(".par2"):
                os.remove(os.path.join(d, f))
    return _f


def gen_file(path, mib):
    with open(path, "wb") as f:
        remaining = mib * 1024 * 1024
        while remaining > 0:
            chunk = min(remaining, 64 * 1024 * 1024)
            f.write(os.urandom(chunk))
            remaining -= chunk


def mkdata(d, small):
    multi = os.path.join(d, "multi")
    single = os.path.join(d, "single.bin")
    if os.path.isdir(multi) and os.path.isfile(single):
        return
    print("building dataset...", file=sys.stderr)
    os.makedirs(multi, exist_ok=True)
    n, size = (10, 50) if small else (20, 100)
    for i in range(1, n + 1):
        gen_file(os.path.join(multi, f"file{i}.bin"), size)
    gen_file(single, 1024 if small else 2048)


def on_tmpfs(path):
    """True if path lives on a tmpfs mount (longest-prefix match)."""
    path = os.path.realpath(path)
    try:
        best = ""
        for line in open("/proc/mounts"):
            parts = line.split()
            if len(parts) >= 3 and parts[2] == "tmpfs" and \
                    path.startswith(parts[1]) and len(parts[1]) > len(best):
                best = parts[1]
        return bool(best)
    except OSError:
        return False


def make_ramdisk(gib):
    """macOS RAM disk; returns (mountpoint, hdiutil_dev) or None."""
    if platform.system() != "Darwin":
        return None
    try:
        dev = subprocess.run(
            ["hdiutil", "attach", "-nomount",
             f"ram://{gib * 2048 * 1024}"],  # 512-byte sectors
            capture_output=True, text=True, check=True).stdout.strip()
        subprocess.run(["newfs_hfs", "-v", "parpar-bench", dev],
                       capture_output=True, check=True)
        mp = tempfile.mkdtemp(prefix="parpar-bench-")
        subprocess.run(["mount", "-t", "hfs", dev, mp], check=True)
        return mp, dev
    except (subprocess.CalledProcessError, FileNotFoundError):
        return None


def detach_ramdisk(mp, dev):
    try:
        subprocess.run(["umount", mp], capture_output=True)
        subprocess.run(["hdiutil", "detach", dev], capture_output=True)
        os.rmdir(mp)
    except Exception:
        pass


def link_or_copy(src, dst):
    try:
        os.link(src, dst)
    except OSError:
        shutil.copy2(src, dst)


def copytree_files(src, names, dst):
    for n in names:
        link_or_copy(os.path.join(src, n), os.path.join(dst, n))


def main():
    ap = argparse.ArgumentParser(description="parpar-rs benchmark suite")
    ap.add_argument("--tag", default=platform.node() or "host",
                    help="tag embedded in RESULT lines")
    ap.add_argument("--workdir", default=None,
                    help="benchmark dir (should be tmpfs/RAM disk)")
    ap.add_argument("--turbo", default=None, help="par2cmdline-turbo binary")
    ap.add_argument("--ref", default=None,
                    help="upstream ParPar binary or parpar.js (run via node)")
    ap.add_argument("--node", default="node", help="node binary for --ref")
    ap.add_argument("--small", action="store_true",
                    help="1 GiB dataset instead of 4 GiB")
    ap.add_argument("--no-build", action="store_true",
                    help="skip cargo build; use existing target/release bins")
    ap.add_argument("--method", default=None,
                    help="force a GF16 method name for the create runs "
                         "(kernel sweeps; unsupported methods FAIL cleanly)")
    ap.add_argument("--create-only", action="store_true",
                    help="run only the create rows; skip verify/repair/scan")
    args = ap.parse_args()

    # ---- build ----
    if not args.no_build:
        print("building parpar-rs (cargo build --release)...", file=sys.stderr)
        subprocess.run(["cargo", "build", "--release", "-p", "parpar"],
                       cwd=REPO, check=True)
    def find_bin(name):
        for cand in (name, name + ".exe"):
            p = os.path.join(REPO, "target", "release", cand)
            if os.path.isfile(p):
                return p
        sys.exit(f"missing binary: {name} (run cargo build --release)")

    pp, pp2 = find_bin("parpar"), find_bin("par2")

    # ---- workdir / ramdisk ----
    ramdev = None
    workdir = args.workdir
    if not workdir:
        rd = make_ramdisk(4 if args.small else 6)
        if rd:
            workdir, ramdev = rd
            print(f"using macOS RAM disk at {workdir}", file=sys.stderr)
        else:
            workdir = os.path.join(tempfile.gettempdir(), "parpar-bench")
            if platform.system() == "Darwin":
                print("NOTE: no tmpfs on macOS and RAM-disk creation failed; "
                      "results will include disk io", file=sys.stderr)
            elif not on_tmpfs(workdir):
                print("NOTE: --workdir is not on tmpfs; results may include "
                      "disk io (export a tmpfs path for clean numbers)",
                      file=sys.stderr)
    os.makedirs(workdir, exist_ok=True)

    results = []
    try:
        data = os.path.join(workdir, "data-small" if args.small else "data")
        mkdata(data, args.small)
        files = sorted(os.listdir(os.path.join(data, "multi")))
        print("=== dataset ready ===", file=sys.stderr)

        tag = args.tag
        t = lambda label, setup, cmd, cwd: timed(label, setup, cmd, cwd,
                                                 tag, results)
        mflag = ["--method", args.method] if args.method else []

        # ---------- create: multi ----------
        print("--- create", file=sys.stderr)
        cmulti = os.path.join(workdir, "cmulti")
        shutil.rmtree(cmulti, ignore_errors=True)
        os.makedirs(cmulti)
        copytree_files(os.path.join(data, "multi"), files, cmulti)
        t("create-multi-parpar", rm_par2(cmulti),
          [pp, "-s" + SLICE, "-r" + REDUNDANCY, "-o", "set"] + mflag +
          ["--"] + files, cmulti)
        if args.ref:
            ref = [args.node, args.ref] if args.ref.endswith(".js") \
                else [args.ref]
            t("create-multi-ref", rm_par2(cmulti),
              ref + ["-s" + SLICE, "-r" + REDUNDANCY,
                     "-o", "ref", "--"] + files, cmulti)
        if args.turbo:
            t("create-multi-turbo", rm_par2(cmulti),
              [args.turbo, "c", "-s1048576", "-r10", "-q", "-q", "--",
               "turbo.par2"] + files, cmulti)
        shutil.rmtree(cmulti)

        # ---------- create: single ----------
        csingle = os.path.join(workdir, "csingle")
        shutil.rmtree(csingle, ignore_errors=True)
        os.makedirs(csingle)
        link_or_copy(os.path.join(data, "single.bin"),
                     os.path.join(csingle, "single.bin"))
        t("create-single-parpar", rm_par2(csingle),
          [pp, "-s" + SLICE, "-r" + REDUNDANCY, "-o", "set"] + mflag +
          ["--", "single.bin"], csingle)
        if args.ref:
            ref = [args.node, args.ref] if args.ref.endswith(".js") \
                else [args.ref]
            t("create-single-ref", rm_par2(csingle),
              ref + ["-s" + SLICE, "-r" + REDUNDANCY,
                     "-o", "ref", "--", "single.bin"], csingle)
        if args.turbo:
            t("create-single-turbo", rm_par2(csingle),
              [args.turbo, "c", "-s1048576", "-r10", "-q", "-q", "--",
               "turbo.par2", "single.bin"], csingle)
        if not args.create_only:
            # leave a par2 set behind for verify
            rm_par2(csingle)()
            sh([pp, "-s" + SLICE, "-r" + REDUNDANCY, "-o", "single", "--",
                "single.bin"], cwd=csingle, quiet=True)

            # ---------- verify ----------
            print("--- verify", file=sys.stderr)
            t("verify-single-parpar", lambda: None,
              [pp2, "v", "-q", "-q", "--", "single.par2"], csingle)
            if args.turbo:
                t("verify-single-turbo", lambda: None,
                  [args.turbo, "v", "-q", "-q", "--", "single.par2"], csingle)

            vmulti = os.path.join(workdir, "vmulti")
            shutil.rmtree(vmulti, ignore_errors=True)
            os.makedirs(vmulti)
            copytree_files(os.path.join(data, "multi"), files, vmulti)
            sh([pp, "-s" + SLICE, "-r" + REDUNDANCY, "-o", "set", "--"] +
               files, cwd=vmulti, quiet=True)
            t("verify-multi-parpar", lambda: None,
              [pp2, "v", "-q", "-q", "--", "set.par2"], vmulti)
            if args.turbo:
                t("verify-multi-turbo", lambda: None,
                  [args.turbo, "v", "-q", "-q", "--", "set.par2"], vmulti)

            # ---------- repair: 15 MiB overwritten mid-file ----------
            print("--- repair", file=sys.stderr)
            rtest = os.path.join(workdir, "rtest")
            shutil.rmtree(rtest, ignore_errors=True)
            os.makedirs(rtest)
            copytree_files(os.path.join(data, "multi"), files, rtest)
            copytree_files(vmulti,
                           [f for f in os.listdir(vmulti)
                            if f.endswith(".par2")], rtest)
            shutil.rmtree(vmulti)

            def damage(d):
                def _f():
                    victim = os.path.join(d, "file5.bin")
                    if os.path.lexists(victim):
                        os.remove(victim)
                    shutil.copy2(os.path.join(data, "multi", "file5.bin"),
                                 victim)
                    with open(victim, "r+b") as f:
                        f.seek(40 * 1024 * 1024)
                        f.write(os.urandom(15 * 1024 * 1024))
                return _f

            t("repair-corrupt-parpar", damage(rtest),
              [pp2, "r", "-q", "-q", "--", "set.par2"], rtest)
            if args.turbo:
                t("repair-corrupt-turbo", damage(rtest),
                  [args.turbo, "r", "-q", "-q", "--", "set.par2"], rtest)

            # ------ scan: 7.5 MiB cut out mid-file (misaligns rest) ------
            print("--- scan", file=sys.stderr)
            scan = os.path.join(workdir, "scan")
            shutil.rmtree(scan, ignore_errors=True)
            os.makedirs(scan)
            copytree_files(os.path.join(data, "multi"), files, scan)
            sh([pp, "-s" + SLICE, "-r" + REDUNDANCY, "-o", "set", "--"] +
               files, cwd=scan, quiet=True)

            def misalign(d):
                def _f():
                    victim = os.path.join(d, "file5.bin")
                    src = os.path.join(data, "multi", "file5.bin")
                    with open(src, "rb") as f:
                        buf = f.read()
                    cut0 = 40 * 1024 * 1024
                    cut1 = 47 * 1024 * 1024 + 512 * 1024
                    if os.path.lexists(victim):
                        os.remove(victim)
                    with open(victim, "wb") as f:
                        f.write(buf[:cut0] + buf[cut1:])
                return _f

            t("scan-misalign-parpar", misalign(scan),
              [pp2, "r", "-q", "-q", "--", "set.par2"], scan)
            if args.turbo:
                t("scan-misalign-turbo", misalign(scan),
                  [args.turbo, "r", "-q", "-q", "--", "set.par2"], scan)

            # correctness: repair must restore file5 byte-identically
            misalign(scan)()
            sh([pp2, "r", "-q", "set.par2"], cwd=scan, quiet=True)
            for n in files:
                a = os.path.join(scan, n)
                b = os.path.join(data, "multi", n)
                same = os.path.isfile(a) and open(a, "rb").read() == \
                    open(b, "rb").read()
                if not same:
                    print(f"WARNING: scan-repair output {n} not "
                          f"byte-identical", file=sys.stderr)
            shutil.rmtree(rtest)
            shutil.rmtree(scan)

        shutil.rmtree(csingle, ignore_errors=True)

        # ---------- summary ----------
        print("\n=== summary ===")
        print(f"{'label':<28} {'wall s':>8} {'cpu s':>8}")
        for label, w, c in results:
            print(f"{label:<28} {w:>8.2f} {c:>8.1f}")
        print(f"DONE|{tag}")
    finally:
        if ramdev:
            detach_ramdisk(workdir, ramdev)


if __name__ == "__main__":
    main()
