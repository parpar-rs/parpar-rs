#!/bin/sh
# Clone or update upstream Node.js ParPar and rebuild its native addon.
# The create reference must be animetosho/ParPar master run through node;
# do not substitute the smeinecke/ParPar Rust continuation binaries.
set -eu

dir=${1:-${PARPAR_JS_DIR:-/opt/parpar-js}}
repo=https://github.com/animetosho/ParPar.git

if [ -n "${NODE_HOME:-}" ]; then
    PATH="$NODE_HOME/bin:$PATH"
elif [ -x /opt/node/bin/node ]; then
    PATH="/opt/node/bin:$PATH"
elif [ -x /opt/node-v22/bin/node ]; then
    PATH="/opt/node-v22/bin:$PATH"
fi
export PATH

for tool in git node npm; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "missing $tool; install Node.js or set NODE_HOME" >&2
        exit 1
    fi
done

if [ ! -d "$dir/.git" ]; then
    git clone --depth 1 --branch master "$repo" "$dir"
else
    remote=$(git -C "$dir" remote get-url origin 2>/dev/null || true)
    case $remote in
        *animetosho/ParPar*|*animetosho/parpar*) ;;
        *)
            echo "$dir is not an animetosho/ParPar checkout: $remote" >&2
            exit 1
            ;;
    esac
    git -C "$dir" fetch --depth 1 origin master
    git -C "$dir" checkout --force --detach FETCH_HEAD
fi

(
    cd "$dir"
    npm install --production --ignore-scripts
    npm rebuild
)

commit=$(git -C "$dir" rev-parse --short HEAD)
node_bin=$(command -v node)
echo "upstream ParPar ready at $commit"
echo "benchmark with: python3 scripts/bench.py --ref '$dir/bin/parpar.js' --node '$node_bin'"
