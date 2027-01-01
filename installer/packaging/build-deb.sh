#!/usr/bin/env bash
# Build CardputerZero Store-compliant kali-cyberdeck-installer_<ver>-<rev>_arm64.deb
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PKG="kali-cyberdeck-installer"
VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$ROOT/app-builder.json")"
REV="${REV:-1}"
FULLVER="${VERSION}-${REV}"
ARCH="${ARCH:-arm64}"
MAINTAINER="${MAINTAINER:-Lwrless <happy.lwr@gmail.com>}"

make -C "$ROOT" all
if [[ ! -f "$ROOT/packaging/kali-cyberdeck-installer_100.png" ]]; then
    python3 "$ROOT/packaging/generate_assets.py"
fi

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
chmod 0755 "$STAGE"

# Strictly Store-policy-compliant install locations (install_path_policy.py):
#   - usr/bin/kali-cyberdeck-installer
#   - usr/lib/kali-cyberdeck-installer/**
#   - usr/share/kali-cyberdeck-installer/**
#   - usr/share/APPLaunch/applications/kali-cyberdeck-installer.desktop
#   - usr/share/APPLaunch/share/images/kali-cyberdeck-installer.png
#   - usr/share/doc/kali-cyberdeck-installer/copyright
install -d -m 0755 \
    "$STAGE/DEBIAN" \
    "$STAGE/usr/bin" \
    "$STAGE/usr/lib/$PKG" \
    "$STAGE/usr/share/$PKG" \
    "$STAGE/usr/share/APPLaunch/applications" \
    "$STAGE/usr/share/APPLaunch/share/images" \
    "$STAGE/usr/share/doc/$PKG"

install -m 0755 "$ROOT/src/kali-cyberdeck-installer" "$STAGE/usr/bin/$PKG"
install -m 0755 "$ROOT/src/kali-cz-initrd-ui"        "$STAGE/usr/lib/$PKG/kali-cz-initrd-ui"
install -m 0755 "$ROOT/libexec/kali-cz-helper"       "$STAGE/usr/lib/$PKG/kali-cz-helper"
install -m 0755 "$ROOT/libexec/kali-cz-engine.sh"    "$STAGE/usr/lib/$PKG/kali-cz-engine.sh"
install -m 0755 "$ROOT/libexec/initramfs-hook"       "$STAGE/usr/lib/$PKG/initramfs-hook"
install -m 0755 "$ROOT/libexec/initramfs-local-premount" "$STAGE/usr/lib/$PKG/initramfs-local-premount"
install -m 0755 "$ROOT/libexec/kci-init"             "$STAGE/usr/lib/$PKG/kci-init"

# Strip ELF binaries cleanly when strip is available
STRIP_BIN="${STRIP:-strip}"
if [[ "$(uname -m)" != "aarch64" ]] && command -v aarch64-linux-gnu-strip >/dev/null 2>&1; then
    STRIP_BIN="aarch64-linux-gnu-strip"
fi
if command -v "$STRIP_BIN" >/dev/null 2>&1; then
    "$STRIP_BIN" --strip-unneeded "$STAGE/usr/bin/$PKG" "$STAGE/usr/lib/$PKG/kali-cz-initrd-ui" 2>/dev/null || true
fi

install -m 0644 "$ROOT/packaging/ota-pub.pem" "$STAGE/usr/share/$PKG/ota-pub.pem"
install -m 0644 "$ROOT/packaging/kali-cyberdeck-installer.desktop" \
    "$STAGE/usr/share/APPLaunch/applications/$PKG.desktop"
install -m 0644 "$ROOT/packaging/kali-cyberdeck-installer_100.png" \
    "$STAGE/usr/share/APPLaunch/share/images/$PKG.png"
install -m 0644 "$ROOT/LICENSE" "$STAGE/usr/share/doc/$PKG/copyright"

SIZE_KB="$(du -sk --exclude=DEBIAN "$STAGE" | cut -f1)"
cat > "$STAGE/DEBIAN/control" <<EOF
Package: $PKG
Version: $FULLVER
Architecture: $ARCH
Maintainer: $MAINTAINER
Installed-Size: $SIZE_KB
Depends: libc6 (>= 2.36), bash, coreutils, util-linux, curl, ca-certificates, xz-utils, e2fsprogs, fdisk, dosfstools, initramfs-tools | linux-initramfs-tool, openssl, python3, sudo
Section: utils
Priority: optional
Homepage: https://github.com/on-my-machine-works/kali-on-cardputerzero
Description: Install Kali Linux Cyberdeck Edition on CardputerZero without a PC
 On-device 320x170 installer and Dual-Boot manager for Kali Linux Cyberdeck
 Edition on M5Stack CardputerZero. Lets you keep Stock CardputerZero OS and
 switch between systems with one button, or replace Stock OS with a clean
 single-OS Kali install. Every download is checked with Ed25519 signatures and
 SHA-256 checksums before touching the SD card.
EOF

mkdir -p "$ROOT/build" "$ROOT/dist"
rm -f "$ROOT/build/${PKG}_"*.deb "$ROOT/build/${PKG}_"*.deb.sha256
DEB_NAME="${PKG}_${FULLVER}_${ARCH}.deb"
DEB="$ROOT/build/${DEB_NAME}"
STABLE_NAME="${PKG}-${ARCH}.deb"
STABLE_DEB="$ROOT/dist/${STABLE_NAME}"

dpkg-deb --root-owner-group -Zxz --build "$STAGE" "$DEB" >/dev/null
(cd "$ROOT/build" && sha256sum "$DEB_NAME" > "${DEB_NAME}.sha256")

# Also stage an unversioned copy for stable /releases/latest/download/ URLs
cp -f "$DEB" "$STABLE_DEB"
(cd "$ROOT/dist" && sha256sum "$STABLE_NAME" > "${STABLE_NAME}.sha256")
echo "$DEB"
