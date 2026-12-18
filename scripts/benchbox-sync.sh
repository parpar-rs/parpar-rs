#!/bin/sh
# fetch a ref and rebuild parpar inside the bench box.
#   bench-sync exp/my-branch   fetch + checkout + build
#   bench-sync                 rebuild the current checkout
set -e
cd /src
if [ -n "${1:-}" ]; then
    git fetch origin "$1"
    git checkout --detach FETCH_HEAD
fi
cargo build --release -p parpar
echo "built $(git log -1 --oneline)"
echo "run: bench [--small]"
