#!/bin/sh
# fetch a ref and rebuild parpar inside the bench box.
#   bench-sync exp/my-branch   fetch + checkout + build
#   bench-sync                 rebuild the current checkout
set -e
# rustup env lives in the image ENV (PID1) - ssh sessions get a fresh PATH
export PATH="/usr/local/cargo/bin:$PATH"
export RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo
cd /src
if [ -n "${1:-}" ]; then
    git fetch origin "$1"
    git checkout --detach FETCH_HEAD
fi
cargo build --release -p parpar
echo "built $(git log -1 --oneline)"
echo "run: bench [--small]"
