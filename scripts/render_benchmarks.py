#!/usr/bin/env python3
"""Render BENCHMARKS.md from BENCHMARKS.md.tmpl and benchmarks.json."""

import argparse
import sys
from pathlib import Path

from benchmark_data import render_template


def main():
    repo_root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", default=str(repo_root / "benchmarks.json"))
    parser.add_argument("--template", default=str(repo_root / "BENCHMARKS.md.tmpl"))
    parser.add_argument("--output", default=str(repo_root / "BENCHMARKS.md"))
    parser.add_argument("--check", action="store_true",
                        help="fail instead of writing when the output is stale")
    args = parser.parse_args()
    try:
        changed = render_template(args.template, args.output, args.data,
                                  check=args.check)
    except (OSError, ValueError) as exc:
        sys.exit(str(exc))
    if args.check:
        print(f"{args.output} is in sync")
    elif changed:
        print(f"rendered {args.output}")


if __name__ == "__main__":
    main()
