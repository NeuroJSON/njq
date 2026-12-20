#!/bin/sh
# Linux packages of a built njq: a .tar.gz, a .deb and (where rpmbuild is) an .rpm.
#
#   packaging/linux/build.sh BINARY OUT_DIR
#
# BINARY: target/release/njq; the architecture is the machine's (uname -m). The
# version is the workspace's (Cargo.toml). Each package holds the program, its
# manual page (doc/njq.1), the README and the two licenses.
set -eu
BIN=$1
OUT=$2
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)
ARCH=$(uname -m)
case $ARCH in
    x86_64) DEB_ARCH=amd64 ;;
    aarch64 | arm64) ARCH=aarch64 DEB_ARCH=arm64 ;;
    *) DEB_ARCH=$ARCH ;;
esac
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
# without its symbols
cp "$BIN" "$WORK/njq"
BIN=$WORK/njq
if command -v strip >/dev/null; then
    strip "$BIN"
fi
DOCS="$ROOT/README.md $ROOT/LICENSE_BSD.txt $ROOT/LICENSE_GPLv3.txt"

# the tar file: everything under one directory
T=$WORK/njq-$VERSION-linux-$ARCH
mkdir -p "$T/bin" "$T/share/man/man1"
install -m 755 "$BIN" "$T/bin/njq"
install -m 644 "$ROOT/doc/njq.1" "$T/share/man/man1/njq.1"
cp $DOCS "$T/"
tar -C "$WORK" -czf "$OUT/njq-$VERSION-linux-$ARCH.tar.gz" "njq-$VERSION-linux-$ARCH"

# the installed tree, shared by the .deb and the .rpm
R=$WORK/root
install -D -m 755 "$BIN" "$R/usr/bin/njq"
install -d "$R/usr/share/man/man1" "$R/usr/share/doc/njq"
gzip -9n -c "$ROOT/doc/njq.1" >"$R/usr/share/man/man1/njq.1.gz"
chmod 644 "$R/usr/share/man/man1/njq.1.gz"
install -m 644 $DOCS "$R/usr/share/doc/njq/"

if command -v dpkg-deb >/dev/null; then
    D=$WORK/deb
    cp -a "$R" "$D"
    mkdir -p "$D/DEBIAN"
    cat >"$D/DEBIAN/control" <<CONTROL
Package: njq
Version: $VERSION
Section: utils
Priority: optional
Architecture: $DEB_ARCH
Depends: libc6 (>= 2.17)
Installed-Size: $(du -sk "$R" | cut -f1)
Maintainer: NeuroJSON project <https://github.com/NeuroJSON/njq/issues>
Homepage: https://github.com/NeuroJSON/njq
Description: the jq language for JSON, binary JSON (BJData, MessagePack) and YAML
 njq implements the jq 1.7 language, queries JSON, BJData, UBJSON,
 MessagePack and YAML alike, converts between them, keeps typed N-D arrays
 typed, reads single members of JSON-Mmap files, and runs JSONPath
 (RFC 9535) queries.
CONTROL
    dpkg-deb --root-owner-group -Zxz --build "$D" "$OUT/njq_${VERSION}_$DEB_ARCH.deb" >/dev/null
fi

if command -v rpmbuild >/dev/null; then
    rpmbuild -bb --quiet \
        --define "_topdir $WORK/rpm" \
        --define "pkg_version $VERSION" \
        --define "pkg_root $R" \
        --target "$ARCH" \
        "$HERE/njq.spec" >/dev/null
    cp "$WORK"/rpm/RPMS/*/njq-*.rpm "$OUT/"
fi
ls -l "$OUT"
