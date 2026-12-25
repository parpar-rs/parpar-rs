#!/usr/bin/env python3
"""Overlay the static project-site benchmark dashboard onto a gh-pages checkout."""

import argparse
import json
import os
import shutil
import sys
from datetime import datetime, timezone
from pathlib import Path

from benchmark_data import load_data


def utcnow():
    return datetime.now(timezone.utc).replace(microsecond=0).isoformat() \
        .replace("+00:00", "Z")


def read_text(path):
    try:
        return path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def remove_path(path):
    if os.path.islink(path) or os.path.isfile(path):
        os.unlink(path)
    elif os.path.isdir(path):
        shutil.rmtree(path)


def numeric_run_id(value):
    try:
        return int(value)
    except (TypeError, ValueError):
        return None


def newer_data_exists(site_dir, run_id):
    path = site_dir / "benchmarks" / "data" / "publish.json"
    if not path.is_file():
        return False
    try:
        publish = json.loads(read_text(path))
    except json.JSONDecodeError:
        return False
    current = numeric_run_id(run_id)
    existing = numeric_run_id((publish.get("run") or {}).get("id"))
    return current is not None and existing is not None and current <= existing


def copy_static(static_dir, site_dir):
    if not static_dir.is_dir():
        raise ValueError(f"static site directory not found: {static_dir}")
    for rel in ("index.html", ".nojekyll", "assets", "benchmarks"):
        path = site_dir / rel
        if os.path.lexists(path):
            remove_path(path)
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
    ap.add_argument("--data", default=str(repo_root / "benchmarks.json"),
                    help="curated benchmark JSON source")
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
        data = load_data(args.data)
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        sys.exit(str(exc))

    if not args.force and newer_data_exists(site_dir, args.run_id):
        print("site already contains the same or a newer run; not overwriting")
        return

    publish = {
        "schema": 1,
        "generated_at": generated_at,
        "repository": args.repository,
        "run": {
            "id": str(args.run_id),
            "url": args.run_url,
            "sha": args.sha,
            "branch": args.branch,
        },
    }

    copy_static(static_dir, site_dir)
    substitute(site_dir, {
        "__REPOSITORY_URL__": args.repository,
    })
    write_json(site_dir / "benchmarks" / "data" / "benchmarks.json", data)
    write_json(site_dir / "benchmarks" / "data" / "publish.json", publish)

    print(f"validated {len(data['results'])} curated benchmark results "
          f"for {len(data['systems'])} systems")
    print(f"updated {site_dir / 'benchmarks'}")


if __name__ == "__main__":
    main()
