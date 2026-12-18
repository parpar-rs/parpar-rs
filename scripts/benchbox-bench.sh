#!/bin/sh
# run the benchmark suite against the currently-built binaries, with the
# bundled comparison implementations wired in. args pass through to bench.py:
#   bench --small
#   bench --method shuffle-avx512 --create-only
set -e
cd /src
[ -f /etc/benchbox-env ] && . /etc/benchbox-env
exec python3 scripts/bench.py --no-build \
    --turbo /opt/turbo-par2 \
    --ref /opt/parpar/bin/parpar.js \
    --tag "${BENCH_TAG:-${TS_HOSTNAME:-$(hostname)}}" "$@"
