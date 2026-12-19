#!/bin/sh
# macOS packages of a built njq: a .pkg installer and a .tar.gz.
#
#   packaging/macos/build.sh BINARY OUT_DIR [ARCH_NAME]
#
# BINARY: a universal binary (lipo of the arm64 and x86_64 builds) or one
# architecture's; ARCH_NAME names the files (universal by default). The installer
# puts njq in /usr/local/bin and its manual page in /usr/local/share/man/man1.
set -eu
BIN=$1
OUT=$2
ARCH=${3:-universal}
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
DOCS="$ROOT/README.md $ROOT/LICENSE_BSD.txt $ROOT/LICENSE_GPLv3.txt"

T=$WORK/njq-$VERSION-macos-$ARCH
mkdir -p "$T/bin" "$T/share/man/man1"
install -m 755 "$BIN" "$T/bin/njq"
install -m 644 "$ROOT/doc/njq.1" "$T/share/man/man1/njq.1"
cp $DOCS "$T/"
tar -C "$WORK" -czf "$OUT/njq-$VERSION-macos-$ARCH.tar.gz" "njq-$VERSION-macos-$ARCH"

R=$WORK/root
mkdir -p "$R/usr/local/bin" "$R/usr/local/share/man/man1" "$R/usr/local/share/doc/njq"
install -m 755 "$BIN" "$R/usr/local/bin/njq"
install -m 644 "$ROOT/doc/njq.1" "$R/usr/local/share/man/man1/njq.1"
install -m 644 $DOCS "$R/usr/local/share/doc/njq/"
pkgbuild --root "$R" --identifier org.neurojson.njq --version "$VERSION" \
    --install-location / "$OUT/njq-$VERSION-macos-$ARCH.pkg"
ls -l "$OUT"
