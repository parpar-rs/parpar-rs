#!/usr/bin/env bash
# make-deb.sh - repackage a parpar-rs release tarball into a .deb
#
# Usage: make-deb.sh <tarball> <version> <outdir>
#   tarball  parpar-vX.Y.Z-linux-musl-<arch>.tar.xz release artifact
#   version  plain semver, e.g. 0.7.4 (no leading v)
#   outdir   directory the .deb is written to
#
# The musl binaries are fully static, so one deb per architecture serves
# every Debian/Ubuntu release. The package declares the par2 replacement
# relationship properly: stock `par2` (par2cmdline) is what Debian's
# sabnzbdplus depends on, and `Provides: par2` lets this package satisfy
# that dependency while Conflicts/Replaces handle the file collision on
# /usr/bin/par2.
set -euo pipefail

tarball=$1
version=$2
outdir=$3

# arch override as 4th argument; otherwise infer from the artifact filename
debarch=${4:-}
if [ -z "$debarch" ]; then
    base=$(basename "$tarball")
    case $base in
        *amd64*) debarch=amd64 ;;
        *arm64*) debarch=arm64 ;;
        *) echo "make-deb: cannot map arch from $base (pass it as 4th argument)" >&2; exit 1 ;;
    esac
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/root
mkdir -p "$root/usr/bin" "$root/usr/share/doc/parpar-rs" "$work/DEBIAN-less" 2>/dev/null || true

tar -xJf "$tarball" -C "$work"
# tarball contains parpar, par2 and the par2create/par2verify/par2repair
# symlinks at top level
install -m 0755 "$work/parpar" "$root/usr/bin/parpar"
install -m 0755 "$work/par2" "$root/usr/bin/par2"
for link in par2create par2verify par2repair; do
    ln -sf par2 "$root/usr/bin/$link"
done

cat > "$root/usr/share/doc/parpar-rs/copyright" <<EOF
parpar-rs - high performance PAR2 creation, verification and repair
https://github.com/parpar-rs/parpar-rs

License: CC0-1.0
EOF

pkg=$work/pkg
mkdir -p "$pkg/DEBIAN"
cp -a "$root/usr" "$pkg/"
cat > "$pkg/DEBIAN/control" <<EOF
Package: parpar-rs
Version: $version
Architecture: $debarch
Maintainer: Stefan Meinecke <meinecke@greensec.de>
Section: utils
Priority: optional
Provides: par2, par2cmdline-turbo
Conflicts: par2, par2cmdline-turbo
Replaces: par2, par2cmdline-turbo
Description: high performance PAR2 creation, verification and repair
 parpar-rs is a Rust implementation of ParPar (multi-threaded PAR2
 recovery volume creation) shipping two binaries: parpar, a drop-in
 replacement for the Node.js ParPar CLI, and par2, a drop-in replacement
 for par2cmdline / par2cmdline-turbo with matching command line, exit
 codes and byte-interoperable recovery sets - including the classic
 par2create/par2verify/par2repair entry points.
Homepage: https://github.com/parpar-rs/parpar-rs
EOF

# normalize permissions regardless of caller umask: dirs 755, the
# copyright doc 644 (binaries are already 0755 from install)
find "$pkg" -type d -exec chmod 755 {} +
chmod 644 "$pkg/usr/share/doc/parpar-rs/copyright"

mkdir -p "$outdir"
out="$outdir/parpar-rs_${version}_${debarch}.deb"
dpkg-deb --build --root-owner-group "$pkg" "$out"
echo "built: $out"
