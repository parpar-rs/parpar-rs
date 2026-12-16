#!/usr/bin/env bash
# build-npm.sh - assemble the npm platform packages + main package from
# release artifacts.
#
# Usage: build-npm.sh <artifacts-dir> <version> <outdir>
#   artifacts-dir  directory containing the release tarballs/7z:
#                    parpar-vX.Y.Z-linux-musl-amd64.tar.xz
#                    parpar-vX.Y.Z-linux-musl-arm64.tar.xz
#                    parpar-vX.Y.Z-macos-amd64.tar.xz
#                    parpar-vX.Y.Z-macos-arm64.tar.xz
#                    parpar-vX.Y.Z-windows-amd64.7z
#   version        plain semver, e.g. 0.7.4 (no leading v)
#   outdir         staging directory; ends up containing one subdirectory
#                  per publishable package, ready for `npm publish`
#
# Layout mirrors the esbuild model: tiny platform packages gated by
# os/cpu in package.json carry the native binaries; the main parpar-rs
# package depends on all of them optionally and dispatches through JS
# bin shims. Linux binaries are the static musl builds, so one package
# per arch covers every distro and libc.
set -euo pipefail

artifacts=$1
version=$2
outdir=$3
repo_root=$(cd "$(dirname "$0")/.." && pwd)

# artifact slug -> npm platform triple
declare -A PLATFORMS=(
    [linux-musl-amd64]="linux-x64 linux x64"
    [linux-musl-arm64]="linux-arm64 linux arm64"
    [macos-amd64]="darwin-x64 darwin x64"
    [macos-arm64]="darwin-arm64 darwin arm64"
    [windows-amd64]="win32-x64 win32 x64"
)

mkdir -p "$outdir"

for slug in "${!PLATFORMS[@]}"; do
    read -r pname os cpu <<< "${PLATFORMS[$slug]}"
    pkg="@parpar-rs/$pname"
    dest="$outdir/$pkg"
    mkdir -p "$dest/bin"

    if [ "$os" = "win32" ]; then
        archive=$(ls "$artifacts"/parpar-*-"$slug".7z)
        tmp=$(mktemp -d)
        7z e -o"$tmp" "$archive" >/dev/null
        install -m 0755 "$tmp/parpar.exe" "$dest/bin/parpar.exe"
        install -m 0755 "$tmp/par2.exe" "$dest/bin/par2.exe"
        rm -rf "$tmp"
    else
        archive=$(ls "$artifacts"/parpar-*-"$slug".tar.xz)
        tmp=$(mktemp -d)
        tar -xJf "$archive" -C "$tmp"
        install -m 0755 "$tmp/parpar" "$dest/bin/parpar"
        install -m 0755 "$tmp/par2" "$dest/bin/par2"
        rm -rf "$tmp"
    fi

    sed -e "s|@parpar-rs/PLATFORM-NAME|$pkg|" \
        -e "s/PLATFORM-NAME/$pname/" \
        -e "s/PLATFORM-OS/$os/" \
        -e "s/PLATFORM-CPU/$cpu/" \
        -e "s/0\.0\.0-PLACEHOLDER/$version/" \
        "$repo_root/npm/platform/package.json.template" > "$dest/package.json"
    cat > "$dest/README.md" <<EOF2
# $pkg

Native $pname binaries for [parpar](https://github.com/parpar-rs/parpar-rs).
You do not install this package directly - install
[@parpar-rs/parpar](https://www.npmjs.com/package/@parpar-rs/parpar) and
npm resolves the correct platform package automatically.
EOF2
    echo "assembled $pkg"
done

# main package: copy template tree, substitute the version in both the
# package version and the optional dependency pins
main="$outdir/@parpar-rs/parpar"
mkdir -p "$main"
cp -a "$repo_root/npm/parpar-rs/." "$main/"
cp "$repo_root/README.md" "$main/README.md"
sed -i "s/0\.0\.0-PLACEHOLDER/$version/g" "$main/package.json"
echo "assembled @parpar-rs/parpar (main)"
