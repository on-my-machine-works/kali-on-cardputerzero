#!/bin/sh
# Build cz-radio as a standalone arm64 Debian package for Kali on CardputerZero
# or stock Debian / M5 AppStore environments.
#
# Usage:
#   deck/packaging/build-cz-radio-deb.sh [options]
#     --out-dir DIR    output directory for the .deb (default: deck/target/deb)
#     --version VER    Debian package version (default: from Cargo.toml + git rev)
#     --bin PATH       use a prebuilt aarch64 cz-radio binary (skips cargo build)
#     --skip-build     reuse existing release binary in target dir
#     --offline        pass --offline to cargo build
#     --stage-only     stage package tree without invoking dpkg-deb
#     -h, --help       show this help text
set -eu

SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
DECK_DIR=$(CDPATH='' cd -- "$SCRIPT_DIR/.." && pwd)
OUT_DIR=$DECK_DIR/target/deb
PKG_VERSION=
PREBUILT_BIN=
SKIP_BUILD=0
OFFLINE=0
STAGE_ONLY=0

usage() {
    sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
    case "$1" in
        --out-dir)
            [ $# -ge 2 ] || { echo "build-cz-radio-deb.sh: --out-dir requires a value" >&2; exit 2; }
            OUT_DIR=$2
            shift
            ;;
        --version)
            [ $# -ge 2 ] || { echo "build-cz-radio-deb.sh: --version requires a value" >&2; exit 2; }
            PKG_VERSION=$2
            shift
            ;;
        --bin)
            [ $# -ge 2 ] || { echo "build-cz-radio-deb.sh: --bin requires a value" >&2; exit 2; }
            PREBUILT_BIN=$2
            SKIP_BUILD=1
            shift
            ;;
        --skip-build)
            SKIP_BUILD=1
            ;;
        --offline)
            OFFLINE=1
            ;;
        --stage-only)
            STAGE_ONLY=1
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "build-cz-radio-deb.sh: unknown argument $1" >&2
            exit 2
            ;;
    esac
    shift
done

if [ -z "$PKG_VERSION" ]; then
    base_ver=$(awk -F'"' '/^version[[:space:]]*=/{print $2; exit}' "$DECK_DIR/Cargo.toml")
    base_ver=${base_ver:-0.1.0}
    git_rev=$(git -C "$DECK_DIR" rev-parse --short HEAD 2>/dev/null || true)
    if [ -n "$git_rev" ]; then
        PKG_VERSION="${base_ver}+git${git_rev}"
    else
        PKG_VERSION="$base_ver"
    fi
fi

TARGET_DIR=${CARGO_TARGET_DIR:-$DECK_DIR/target}
HOST_ARCH=$(uname -m)
if [ "$HOST_ARCH" = "aarch64" ]; then
    BIN_PATH=$TARGET_DIR/release/cz-radio
    STRIP_TOOL="strip"
else
    BIN_PATH=$TARGET_DIR/aarch64-unknown-linux-gnu/release/cz-radio
    STRIP_TOOL=aarch64-linux-gnu-strip
fi

if [ -n "$PREBUILT_BIN" ]; then
    BIN_PATH=$PREBUILT_BIN
    if [ "$HOST_ARCH" != "aarch64" ] && command -v aarch64-linux-gnu-strip >/dev/null 2>&1; then
        STRIP_TOOL=aarch64-linux-gnu-strip
    fi
fi

build_binary() {
    cargo_bin=${CARGO:-cargo}
    export CARGO_PROFILE_RELEASE_DEBUG=0
    export RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=cortex-a53 -C target-feature=-lse,-aes,-sha2,-sha3,-sm4,+crc"

    set -- build --release --locked -p cz-radio --bin cz-radio
    if [ "$OFFLINE" = 1 ]; then
        set -- "$@" --offline
    fi
    if [ "$HOST_ARCH" != "aarch64" ]; then
        export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER:-aarch64-linux-gnu-gcc}"
        set -- "$@" --target aarch64-unknown-linux-gnu
    fi

    echo "== $cargo_bin $* =="
    (cd "$DECK_DIR" && "$cargo_bin" "$@")
}

write_icon_png() {
    dst=$1
    python3 - "$dst" <<'PY'
import struct, sys, zlib

ART = [
    "......##......",
    "....#.##.#....",
    "...#..##..#...",
    "..#.#.##.#.#..",
    "..#.#.##.#.#..",
    "...#..##..#...",
    "......##......",
    ".....####.....",
    "....##..##....",
    "...##.##.##...",
    "..##..##..##..",
    ".############.",
    "..............",
    "..............",
]

raw = bytearray()
for row in ART:
    raw.append(0)
    for ch in row:
        raw.extend(b"\x00\x00\x00\xff" if ch == "#" else b"\x00\x00\x00\x00")

def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

png = (
    b"\x89PNG\r\n\x1a\n"
    + chunk(b"IHDR", struct.pack(">IIBBBBB", 14, 14, 8, 6, 0, 0, 0))
    + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    + chunk(b"IEND", b"")
)
with open(sys.argv[1], "wb") as fh:
    fh.write(png)
PY
}

if [ "$SKIP_BUILD" = 0 ]; then
    build_binary
fi

if [ ! -f "$BIN_PATH" ]; then
    echo "build-cz-radio-deb.sh: binary not found: $BIN_PATH" >&2
    exit 1
fi

mkdir -p "$OUT_DIR"
STAGE_DIR="$OUT_DIR/cz-radio_${PKG_VERSION}_arm64.stage"
rm -rf "$STAGE_DIR"

mkdir -p \
    "$STAGE_DIR/DEBIAN" \
    "$STAGE_DIR/usr/bin" \
    "$STAGE_DIR/usr/share/applications" \
    "$STAGE_DIR/usr/share/cz-radio" \
    "$STAGE_DIR/usr/share/doc/cz-radio" \
    "$STAGE_DIR/usr/share/pixmaps" \
    "$STAGE_DIR/usr/share/icons/hicolor/14x14/apps" \
    "$STAGE_DIR/etc/modprobe.d" \
    "$STAGE_DIR/etc/udev/rules.d"

install -m 0755 "$BIN_PATH" "$STAGE_DIR/usr/bin/cz-radio"
if command -v "$STRIP_TOOL" >/dev/null 2>&1; then
    "$STRIP_TOOL" --strip-unneeded "$STAGE_DIR/usr/bin/cz-radio"
fi

doc="$STAGE_DIR/usr/share/doc/cz-radio"
shell="$DECK_DIR/../shell"
install -m 0644 "$DECK_DIR/../LICENSE" "$doc/LICENSE"
install -m 0644 "$shell/LICENSE" "$doc/LICENSE-flipctl-MIT.txt"
install -m 0644 "$DECK_DIR/THIRD-PARTY-LICENSES.md" "$doc/THIRD-PARTY-LICENSES.md"
install -m 0644 "$shell/crates/flipper-ui/assets/icons/NOTICE.md" "$doc/NOTICE-icons.md"
install -m 0644 "$shell/LICENSES/CC-BY-SA-4.0.txt" "$doc/LICENSE-CC-BY-SA-4.0.txt"
install -m 0644 "$shell/third_party/flipctl-fonts/HaxrCorp4090-FlipCTL/LICENSE" \
    "$doc/LICENSE-HaxrCorp4090-CC-BY-SA-3.0.txt"
install -m 0644 "$shell/third_party/flipctl-fonts/Busy9px-FlipCTL/LICENSE" \
    "$doc/LICENSE-Busy9px-MIT.txt"
cat > "$doc/copyright" <<'EOF'
cz-radio (Radio SDR)
Source: https://github.com/on-my-machine-works/kali-on-cardputerzero (deck/apps/cz-radio)

- Source code: MIT License (see LICENSE)
- Parts from flipctl (https://github.com/flipperdevices/flipctl): MIT License, Copyright (c) 2026 Flipper Devices (see LICENSE-flipctl-MIT.txt)
- Compiled binary: GPL-3.0-only, because it links Slint (see /usr/share/common-licenses/GPL-3)
- Rust crates in the deck workspace (superset of cz-radio): see THIRD-PARTY-LICENSES.md
- HaxrCorp 4090 font: CC-BY-SA-3.0 (sahwar and Flipper Devices; see LICENSE-HaxrCorp4090-CC-BY-SA-3.0.txt)
- Busy9px font: MIT License (Yana Odobesku, Lunev Mikhail, and Flipper Devices; see LICENSE-Busy9px-MIT.txt)
- Born2bSportyV2 font: The Unlicense (JapanYoshi and Flipper Devices)
- Icons: see NOTICE-icons.md
EOF

write_icon_png "$STAGE_DIR/usr/share/pixmaps/cz-radio.png"
install -m 0644 "$STAGE_DIR/usr/share/pixmaps/cz-radio.png" \
    "$STAGE_DIR/usr/share/icons/hicolor/14x14/apps/cz-radio.png"

cat > "$STAGE_DIR/usr/share/cz-radio/app.toml" <<EOF
# Standalone launcher metadata for cz-radio ($PKG_VERSION).
name = "Radio SDR"
icon = "/usr/share/pixmaps/cz-radio.png"
wayland = "/usr/bin/cz-radio"
size = "320x170"
comment = "RTL-SDR ISM sensor sniffer, sweep histogram, and rtl_tcp offload"
apt = ["rtl-sdr", "rtl-433"]
EOF

cat > "$STAGE_DIR/usr/share/applications/cz-radio.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Radio SDR
Comment=RTL-SDR ISM sensor sniffer, sweep histogram, and rtl_tcp offload
Exec=/usr/bin/cz-radio
Icon=cz-radio
Categories=Network;Utility;HamRadio;
Terminal=false
X-FlipCTL-App=cz-radio
X-FlipCTL-Category=SDR
X-FlipCTL-Manifest=/usr/share/cz-radio/app.toml
EOF

# Names of its own, so they do not clash with files of the image.
cat > "$STAGE_DIR/etc/modprobe.d/cz-radio-rtlsdr.conf" <<'EOF'
# Keep kernel DVB-T drivers off RTL2832U dongles so user-space SDR tools can claim them.
blacklist dvb_usb_rtl28xxu
blacklist rtl2832
blacklist rtl2830
EOF

cat > "$STAGE_DIR/etc/udev/rules.d/65-cz-radio-rtlsdr.rules" <<'EOF'
# Grant non-root access to Realtek RTL2832U SDR dongles.
SUBSYSTEM=="usb", ATTRS{idVendor}=="0bda", ATTRS{idProduct}=="2832", MODE="0660", GROUP="plugdev", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0bda", ATTRS{idProduct}=="2838", MODE="0660", GROUP="plugdev", TAG+="uaccess"
EOF

cat > "$STAGE_DIR/DEBIAN/conffiles" <<'EOF'
/etc/modprobe.d/cz-radio-rtlsdr.conf
/etc/udev/rules.d/65-cz-radio-rtlsdr.rules
EOF

cat > "$STAGE_DIR/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "configure" ] && [ -S /run/udev/control ] && command -v udevadm >/dev/null 2>&1; then
    udevadm control --reload-rules >/dev/null 2>&1 || true
fi
exit 0
EOF
chmod 0755 "$STAGE_DIR/DEBIAN/postinst"

cat > "$STAGE_DIR/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "remove" ] || [ "$1" = "purge" ]; then
    if [ -S /run/udev/control ] && command -v udevadm >/dev/null 2>&1; then
        udevadm control --reload-rules >/dev/null 2>&1 || true
    fi
fi
exit 0
EOF
chmod 0755 "$STAGE_DIR/DEBIAN/postrm"

installed_kb=$(du -sk "$STAGE_DIR" | awk '{print $1}')
cat > "$STAGE_DIR/DEBIAN/control" <<EOF
Package: cz-radio
Version: ${PKG_VERSION}
Section: hamradio
Priority: optional
Architecture: arm64
Installed-Size: ${installed_kb}
Maintainer: Lwrless <Lwrless@users.noreply.github.com>
Depends: libc6, libgcc-s1, rtl-sdr, rtl-433
Description: Handheld RTL-SDR receiver and spectrum micro-app for CardputerZero
 Provides a 320x170 Wayland interface with three RTL2832U receiver presets:
 ISM sensor sniffer (rtl_433), bounded spectrum sweep bar (rtl_power),
 and USB-gadget-first IQ server (rtl_tcp) that Passive locks on the LAN.
 Includes non-conflicting DVB blacklist and udev rules for stock Debian.
EOF

if [ "$STAGE_ONLY" = 1 ]; then
    echo "== staged $STAGE_DIR =="
    exit 0
fi

command -v dpkg-deb >/dev/null 2>&1 || {
    echo "build-cz-radio-deb.sh: dpkg-deb not found" >&2
    exit 1
}

DEB_FILE="$OUT_DIR/cz-radio_${PKG_VERSION}_arm64.deb"
dpkg-deb --root-owner-group -Zxz --build "$STAGE_DIR" "$DEB_FILE" >/dev/null
rm -rf "$STAGE_DIR"
(cd "$OUT_DIR" && sha256sum "$(basename -- "$DEB_FILE")" > "$(basename -- "$DEB_FILE").sha256")
echo "== built $DEB_FILE ($(du -h "$DEB_FILE" | awk '{print $1}')) =="
