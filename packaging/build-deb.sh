#!/bin/bash
# usage: packaging/build-deb.sh <version>   (a leading "v" is stripped)
# Packs target/release/pyro, built by `cargo build --release`, into
# target/deb/pyro_<version>_amd64.deb.
set -euo pipefail
cd "$(dirname "$0")/.."
V="${1:?usage: packaging/build-deb.sh <version>}"; V="${V#v}"
R="target/deb/pyro_${V}_amd64"
rm -rf target/deb
mkdir -p "$R/DEBIAN" "$R/usr/bin" "$R/usr/share/doc/pyro"
install -m 755 target/release/pyro "$R/usr/bin/pyro"
strip "$R/usr/bin/pyro"
# The newest C library function used says how old a system may be.
GLIBC=$(objdump -T "$R/usr/bin/pyro" | grep -oE 'GLIBC_[0-9.]+' | sort -uV | tail -1)
cp README.md "$R/usr/share/doc/pyro/"
{ printf 'Copyright 2026 Hristo Iliev\n\n'; cat LICENSE; } > "$R/usr/share/doc/pyro/copyright"
cat > "$R/DEBIAN/control" <<CONTROL
Package: pyro
Version: $V
Section: utils
Priority: optional
Architecture: amd64
Depends: libc6 (>= ${GLIBC#GLIBC_}), libgcc-s1
Maintainer: Hristo Iliev <hsiliev@users.noreply.github.com>
Homepage: https://github.com/hsiliev/libpyro
Description: command line disc burning on libpyro
 pyro burns, verifies and blanks CDs, DVDs and Blu-ray discs, talking to the
 drive itself, without other burning programs.
CONTROL
find "$R" -type d -exec chmod 755 {} +
find "$R/usr/share" -type f -exec chmod 644 {} +
fakeroot dpkg-deb --build "$R" target/deb/
