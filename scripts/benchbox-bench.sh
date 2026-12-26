#!/bin/sh
# run the benchmark suite against the currently-built binaries, with the
# bundled comparison implementations wired in. args pass through to bench.py:
#   bench --small
#   bench --method shuffle-avx512 --create-only
set -e
cd /src
[ -f /etc/benchbox-env ] && . /etc/benchbox-env

node_bin=${PARPAR_NODE:-}
if [ -z "$node_bin" ]; then
    for cand in /opt/node/bin/node /opt/node-v22/bin/node; do
        if [ -x "$cand" ]; then
            node_bin=$cand
            break
        fi
    done
fi
if [ -z "$node_bin" ]; then
    node_bin=$(command -v node 2>/dev/null || true)
fi

if [ -n "$node_bin" ] && [ -f /opt/parpar-js/bin/parpar.js ]; then
    exec python3 scripts/bench.py --no-build \
        --turbo /opt/turbo-par2 \
        --ref /opt/parpar-js/bin/parpar.js \
        --node "$node_bin" \
        --tag "${BENCH_TAG:-${TS_HOSTNAME:-$(hostname)}}" "$@"
fi

echo "warning: upstream Node.js ParPar is not installed; create reference rows will be skipped" >&2
echo "run update-upstream-parpar to clone and build animetosho/ParPar master" >&2
exec python3 scripts/bench.py --no-build \
    --turbo /opt/turbo-par2 \
    --tag "${BENCH_TAG:-${TS_HOSTNAME:-$(hostname)}}" "$@"
