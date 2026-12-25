#!/usr/bin/env python3
"""Build the static benchmark dashboard data from bench-matrix artifacts."""

import argparse
import json
import os
import shutil
import sys
from datetime import datetime, timezone
from pathlib import Path

HISTORY_LIMIT = 120

RUNNER_NAMES = {
    "apple-silicon": "Apple Silicon",
    "azure-arm": "Azure ARM64",
    "azure-x64": "Azure x64",
    "intel-mac": "Intel Mac",
    "windows-x64": "Windows x64",
}
RUNNER_ORDER = list(RUNNER_NAMES)

OPERATION_NAMES = {
    "create-multi": "Create multi-file",
    "create-single": "Create single-file",
    "verify-multi": "Verify multi-file",
    "verify-single": "Verify single-file",
    "repair-corrupt": "Repair corruption",
    "scan-misalign": "Scan misaligned damage",
}
OPERATION_ORDER = list(OPERATION_NAMES)

IMPLEMENTATION_NAMES = {
    "parpar": "parpar-rs",
    "ref": "ParPar",
    "turbo": "par2cmdline-turbo",
}
IMPLEMENTATION_ORDER = list(IMPLEMENTATION_NAMES)

LABEL_SUFFIXES = (
    ("-parpar", "parpar"),
    ("-turbo", "turbo"),
    ("-ref", "ref"),
)


def utcnow():
    return datetime.now(timezone.utc).replace(microsecond=0).isoformat() \
        .replace("+00:00", "Z")


def split_tag(tag):
    if "-m=" in tag:
        base, method = tag.split("-m=", 1)
        return base, "method", method
    if tag.endswith("-nopacked"):
        return tag[:-len("-nopacked")], "nopacked", "auto"
    if tag.endswith("-ctrlpf"):
        return tag[:-len("-ctrlpf")], "ctrlpf", "auto"
    return tag, "baseline", "auto"


def split_label(label):
    for suffix, implementation in LABEL_SUFFIXES:
        if label.endswith(suffix):
            return label[:-len(suffix)], implementation
    return label, "unknown"


def platform_from_tag(base_tag):
    value = base_tag[3:] if base_tag.startswith("ci-") else base_tag
    if "-" in value:
        os_name, arch = value.rsplit("-", 1)
        return f"{os_name} {arch}"
    return value


def runner_from_artifact(name):
    if name.startswith("bench-matrix-"):
        return name[len("bench-matrix-"):]
    return name


def runner_name(slug):
    return RUNNER_NAMES.get(slug, slug.replace("-", " ").title())


def read_text(path):
    try:
        return path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def parse_result(tag, label, wall, cpu, artifact, runner):
    base_tag, variant, method = split_tag(tag)
    operation, implementation = split_label(label)
    return {
        "artifact": artifact,
        "runner": runner,
        "runner_name": runner_name(runner),
        "tag": tag,
        "base_tag": base_tag,
        "platform": platform_from_tag(base_tag),
        "variant": variant,
        "method": method,
        "operation": operation,
        "operation_name": OPERATION_NAMES.get(operation, operation),
        "implementation": implementation,
        "implementation_name": IMPLEMENTATION_NAMES.get(
            implementation, implementation),
        "wall": wall,
        "cpu": cpu,
    }


def parse_failure(tag, label, rc, artifact, runner):
    base_tag, variant, method = split_tag(tag)
    operation, implementation = split_label(label)
    return {
        "artifact": artifact,
        "runner": runner,
        "runner_name": runner_name(runner),
        "tag": tag,
        "base_tag": base_tag,
        "variant": variant,
        "method": method,
        "operation": operation,
        "operation_name": OPERATION_NAMES.get(operation, operation),
        "implementation": implementation,
        "implementation_name": IMPLEMENTATION_NAMES.get(
            implementation, implementation),
        "returncode": rc,
    }


def parse_artifacts(root):
    root = Path(root)
    files = sorted(root.glob("*/bench-results.txt"))
    if (root / "bench-results.txt").is_file():
        files.insert(0, root / "bench-results.txt")
    if not files:
        raise ValueError(f"no bench-results.txt files under {root}")

    results = {}
    failures = {}
    artifacts = []
    for path in files:
        artifact = path.parent.name
        runner = runner_from_artifact(artifact)
        info = read_text(path.parent / "runner-info.txt").strip()
        count = fail_count = 0
        for line in read_text(path).splitlines():
            parts = line.split("|")
            if len(parts) >= 5 and parts[0] == "RESULT":
                try:
                    row = parse_result(parts[1], parts[2], float(parts[3]),
                                       float(parts[4]), artifact, runner)
                except ValueError:
                    continue
                results[(artifact, row["tag"], row["operation"],
                         row["implementation"], row["variant"],
                         row["method"])] = row
                count += 1
            elif len(parts) >= 4 and parts[0] == "FAIL":
                try:
                    rc = int(parts[3])
                except ValueError:
                    rc = -1
                row = parse_failure(parts[1], parts[2], rc, artifact, runner)
                failures[(artifact, row["tag"], row["operation"],
                          row["implementation"], row["variant"],
                          row["method"])] = row
                fail_count += 1
        artifacts.append({
            "name": artifact,
            "runner": runner,
            "runner_name": runner_name(runner),
            "runner_info": info,
            "results": count,
            "failures": fail_count,
        })

    def row_key(row):
        return (
            RUNNER_ORDER.index(row["runner"])
            if row["runner"] in RUNNER_ORDER else len(RUNNER_ORDER),
            row["runner"],
            row["variant"] != "baseline",
            row["variant"],
            row["method"],
            OPERATION_ORDER.index(row["operation"])
            if row["operation"] in OPERATION_ORDER else len(OPERATION_ORDER),
            row["operation"],
            IMPLEMENTATION_ORDER.index(row["implementation"])
            if row["implementation"] in IMPLEMENTATION_ORDER
            else len(IMPLEMENTATION_ORDER),
        )

    artifacts.sort(key=lambda a: (
        RUNNER_ORDER.index(a["runner"])
        if a["runner"] in RUNNER_ORDER else len(RUNNER_ORDER), a["name"]))
    return sorted(results.values(), key=row_key), \
        sorted(failures.values(), key=row_key), artifacts


def compact_baseline_rows(results):
    rows = []
    for row in results:
        if row["variant"] != "baseline":
            continue
        rows.append([
            row["runner"], row["operation"], row["implementation"],
            row["wall"], row["cpu"],
        ])
    return rows


def run_sort_key(run):
    try:
        return int(run.get("id", 0))
    except (TypeError, ValueError):
        return 0


def numeric_run_id(value):
    try:
        return int(value)
    except (TypeError, ValueError):
        return None


def newer_data_exists(site_dir, run_id):
    path = site_dir / "benchmarks" / "data" / "latest.json"
    if not path.is_file():
        return False
    try:
        latest = json.loads(read_text(path))
    except json.JSONDecodeError:
        return False
    current = numeric_run_id(run_id)
    existing = numeric_run_id((latest.get("run") or {}).get("id"))
    return current is not None and existing is not None and current <= existing


def merge_history(site_dir, results, run_meta, generated_at):
    path = site_dir / "benchmarks" / "data" / "history.json"
    old_runs = []
    if path.is_file():
        try:
            old = json.loads(read_text(path))
            if isinstance(old.get("runs"), list):
                old_runs = old["runs"]
        except (json.JSONDecodeError, AttributeError):
            old_runs = []

    current = dict(run_meta)
    current["generated_at"] = generated_at
    current["results"] = compact_baseline_rows(results)

    runs = [
        run for run in old_runs
        if str(run.get("id")) != str(run_meta.get("id"))
        and run.get("sha") != run_meta.get("sha")
    ]
    runs.append(current)
    runs.sort(key=run_sort_key)
    runs = runs[-HISTORY_LIMIT:]
    return {
        "schema": 1,
        "generated_at": generated_at,
        "limit": HISTORY_LIMIT,
        "runs": runs,
    }


def remove_path(path):
    if os.path.islink(path) or os.path.isfile(path):
        os.unlink(path)
    elif os.path.isdir(path):
        shutil.rmtree(path)


def copy_static(static_dir, site_dir):
    if not static_dir.is_dir():
        raise ValueError(f"static site directory not found: {static_dir}")
    for rel in ("index.html", ".nojekyll", "assets"):
        path = site_dir / rel
        if os.path.lexists(path):
            remove_path(path)
    bench_dir = site_dir / "benchmarks"
    if os.path.islink(bench_dir):
        remove_path(bench_dir)
    elif bench_dir.is_dir():
        for child in bench_dir.iterdir():
            if child.name != "data":
                remove_path(child)
    shutil.copytree(static_dir, site_dir, dirs_exist_ok=True)


def substitute(site_dir, mapping):
    for rel in (Path("index.html"), Path("benchmarks") / "index.html"):
        path = site_dir / rel
        if not path.is_file():
            continue
        text = read_text(path)
        for key, value in mapping.items():
            text = text.replace(key, value)
        path.write_text(text, encoding="utf-8")


def write_json(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(data, separators=(",", ":")) + "\n",
                   encoding="utf-8")
    os.replace(tmp, path)


def main():
    repo_root = Path(__file__).resolve().parent.parent
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--artifacts", required=True,
                    help="directory with downloaded bench-matrix artifacts")
    ap.add_argument("--site", required=True,
                    help="gh-pages checkout to update in place")
    ap.add_argument("--static", default=str(repo_root / "site"),
                    help="static site source directory")
    ap.add_argument("--run-id", default="local")
    ap.add_argument("--run-url", default="")
    ap.add_argument("--sha", default="unknown")
    ap.add_argument("--branch", default="master")
    ap.add_argument("--repository",
                    default="https://github.com/parpar-rs/parpar-rs")
    ap.add_argument("--force", action="store_true",
                    help="overwrite even when the site has a newer run")
    args = ap.parse_args()

    site_dir = Path(args.site)
    site_dir.mkdir(parents=True, exist_ok=True)
    static_dir = Path(args.static)
    generated_at = utcnow()

    try:
        results, failures, artifacts = parse_artifacts(args.artifacts)
    except ValueError as exc:
        sys.exit(str(exc))
    if not results:
        sys.exit("artifacts contained no RESULT rows")

    if not args.force and newer_data_exists(site_dir, args.run_id):
        print("site already contains the same or a newer run; not overwriting")
        return

    run_meta = {
        "id": str(args.run_id),
        "url": args.run_url,
        "sha": args.sha,
        "branch": args.branch,
    }
    latest = {
        "schema": 1,
        "generated_at": generated_at,
        "repository": args.repository,
        "run": run_meta,
        "operations": OPERATION_NAMES,
        "implementations": IMPLEMENTATION_NAMES,
        "artifacts": artifacts,
        "results": results,
        "failures": failures,
    }
    history = merge_history(site_dir, results, run_meta, generated_at)

    copy_static(static_dir, site_dir)
    substitute(site_dir, {
        "__REPOSITORY_URL__": args.repository,
    })
    write_json(site_dir / "benchmarks" / "data" / "latest.json", latest)
    write_json(site_dir / "benchmarks" / "data" / "history.json", history)

    print(f"parsed {len(results)} results and {len(failures)} failures "
          f"from {len(artifacts)} artifacts")
    print(f"updated {site_dir / 'benchmarks'}")
    print(f"history: {len(history['runs'])} runs")


if __name__ == "__main__":
    main()
