#!/bin/bash
# Build the deck apps as panel AppImages and install them under
# ~/Apps/{Network,SDR,Tools} for czctl Menu -> Apps.
#
#   packaging/build-apps.sh [options] [app...]        default: every app
#     --apps DIR      install into DIR/{Network,SDR,Tools} instead of $CZ_APPS_DIR or ~/Apps
#     --no-install    leave the bundles in target/appimage
#     --appdir-only   stage the AppDirs, do not pack (no runtime download)
#   sudo packaging/build-apps.sh --system [--user NAME]
#                   device setup, once: narrow capture capabilities for dumpcap
#                   and nmap, the cz-jack-guard helper and its sudoers rule
#
# A bundle is the type-2 AppImage runtime with a squashfs behind it whose root
# holds the app.toml flipctl reads (wayland = "./AppRun", icon = "icon.png"),
# AppRun, icon.png (14x14 pixel alpha mask), a .desktop and usr/bin/<app>,
# stripped. Installing into ~/Apps/Network and ~/Apps/Tools groups the apps into
# Network and Tools folders inside czctl Menu -> Apps.
set -euo pipefail

HERE=$(cd "$(dirname "$0")/.." && pwd)
OUT=$HERE/target/appimage
ALL=(cz-lookglass cz-jack cz-netmap cz-pktlens cz-spiflash cz-probe cz-radio)
RUNTIME_URL=https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-aarch64
RUNTIME_SHA=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444
RUNTIME=${CZ_APPIMAGE_RUNTIME:-$HERE/../cache/deck/runtime-aarch64}

APPS_DIR=${CZ_APPS_DIR:-$HOME/Apps}
INSTALL=1
PACK=1
SYSTEM=0
DECK_USER=
apps=()
while [ $# -gt 0 ]; do
    case "$1" in
        --apps) APPS_DIR=$2; shift ;;
        --no-install) INSTALL=0 ;;
        --appdir-only) PACK=0; INSTALL=0 ;;
        --system) SYSTEM=1 ;;
        --user) DECK_USER=$2; shift ;;
        -h|--help) sed -n '2,18p' "$0"; exit 0 ;;
        cz-*) apps+=("$1") ;;
        *) echo "build-apps.sh: unknown argument $1" >&2; exit 2 ;;
    esac
    shift
done
[ ${#apps[@]} -gt 0 ] || apps=("${ALL[@]}")

# --- device setup (root) -----------------------------------------------------
system_setup() {
    [ "$(id -u)" = 0 ] || { echo "build-apps.sh --system: run as root" >&2; exit 1; }
    local user=${DECK_USER:-${SUDO_USER:-$(id -un 1000 2>/dev/null || echo kali)}}
    # Capture without root: narrow file capability on dumpcap alone (tshark spawns it).
    local dumpcap
    dumpcap=$(command -v dumpcap || echo /usr/bin/dumpcap)
    if [ -x "$dumpcap" ]; then
        # Group and mode first: chgrp clears file capabilities, so setcap goes last.
        if getent group wireshark >/dev/null; then
            chgrp wireshark "$dumpcap" && chmod 0750 "$dumpcap"
            usermod -aG wireshark "$user"
        fi
        setcap cap_net_raw,cap_net_admin=eip "$dumpcap"
        echo "setcap   $dumpcap: $(getcap "$dumpcap" | cut -d' ' -f2-)"
    else
        echo "warning: no dumpcap (apt install tshark); cz-pktlens and cz-jack cannot capture" >&2
    fi
    # nmap SYN/ARP scans unprivileged; cz-netmap adds --privileged when it sees this.
    local nmap
    nmap=$(readlink -f "$(command -v nmap || echo /usr/bin/nmap)")
    if [ -x "$nmap" ]; then
        setcap cap_net_raw,cap_net_admin,cap_net_bind_service=eip "$nmap"
        echo "setcap   $nmap: $(getcap "$nmap" | cut -d' ' -f2-)"
    fi
    # The zero-TX guard: a fixed helper, the only thing the rule allows.
    install -m 0755 -o root -g root "$HERE/apps/cz-jack/helper/cz-jack-guard" /usr/bin/cz-jack-guard
    local rule
    rule=$(mktemp)
    sed "s/@USER@/$user/" "$HERE/packaging/sudoers.d/cz-jack" > "$rule"
    visudo -cqf "$rule"
    install -m 0440 -o root -g root "$rule" /etc/sudoers.d/cz-jack
    rm -f "$rule"
    echo "sudoers  /etc/sudoers.d/cz-jack: $user may run /usr/bin/cz-jack-guard"
    for grp in i2c dialout plugdev; do
        getent group "$grp" >/dev/null && usermod -aG "$grp" "$user"
    done
    if [ -x /usr/bin/cz-deck ]; then
        for deck_bin in cz-probe cz-radio; do
            ln -sfn cz-deck "/usr/bin/$deck_bin"
            [ -d /usr/local/bin ] && ln -sfn "../../bin/$deck_bin" "/usr/local/bin/$deck_bin"
            echo "symlink  /usr/bin/$deck_bin -> cz-deck"
        done
    fi
}

if [ "$SYSTEM" = 1 ]; then
    system_setup
    exit 0
fi

# --- per-app manifest & 14x14 pixel icon -------------------------------------
# folder|desktop_categories|name|comment|apt packages
meta() {
    case "$1" in
        cz-lookglass) echo "Network|Network;Security;|Looking Glass|DNS, MTR and TLS/HTTP inspector|bind9-dnsutils mtr-tiny curl openssl" ;;
        cz-jack)      echo "Network|Network;System;|Jack Profiler|Passive port, LLDP/CDP and VLAN profiler|tshark iproute2" ;;
        cz-netmap)    echo "Network|Network;Security;|Net Map|Subnet inventory and baseline diff|nmap" ;;
        cz-pktlens)   echo "Network|Network;Monitor;|Packet Lens|Passive conversation and broadcast monitor|tshark" ;;
        cz-spiflash)  echo "Tools|Utility;HardwareSettings;|SPI Flash|Read-only SPI flash dump, verify and map|flashrom binwalk" ;;
        cz-probe)     echo "Tools|Utility;HardwareSettings;|Probe Bench|I2C address matrix and zero-TX auto-baud UART monitor|i2c-tools tio" ;;
        cz-radio)     echo "SDR|Network;Utility;HamRadio;|Radio SDR|RTL-SDR ISM sensor sniffer, sweep histogram, and rtl_tcp offload|rtl-sdr rtl-433" ;;
        *) echo "build-apps.sh: unknown app $1" >&2; exit 2 ;;
    esac
}

write_icon_png() {
    local app=$1 dst=$2
    python3 - "$app" "$dst" <<'PY'
import struct, sys, zlib

ART = {
    "cz-lookglass": [
        "....#####.....",
        "..##.....##...",
        ".#...###...#..",
        ".#..#...#..#..",
        ".#..#.#.#..#..",
        ".#..#...#..#..",
        ".#...###...#..",
        "..##.....##...",
        "....#####.##..",
        "..........###.",
        "...........###",
        "............##",
        "..............",
        "..............",
    ],
    "cz-jack": [
        "..##########..",
        ".#..........#.",
        ".#.#.#..#.#.#.",
        ".#.#.#..#.#.#.",
        ".#..........#.",
        ".#..........#.",
        ".###......###.",
        "...#......#...",
        "...###..###...",
        ".....####.....",
        "......##......",
        "......##......",
        "..............",
        "..............",
    ],
    "cz-netmap": [
        ".....####.....",
        ".....#..#.....",
        ".....####.....",
        "......##......",
        "..##########..",
        "..#...##...#..",
        ".###.####.###.",
        ".#.#.#..#.#.#.",
        ".###.####.###.",
        "......##......",
        ".....####.....",
        ".....#..#.....",
        ".....####.....",
        "..............",
    ],
    "cz-pktlens": [
        "..............",
        "#............#",
        "#.....##.....#",
        "#....#..#....#",
        "#...#.##.#...#",
        "#..#.#..#.#..#",
        "#.#..#..#..#.#",
        "#..#.#..#.#..#",
        "#...#.##.#...#",
        "#....#..#....#",
        "#.....##.....#",
        "#............#",
        "##############",
        "..............",
    ],
    "cz-spiflash": [
        "....######....",
        "..##########..",
        "####......####",
        "...#.####.#...",
        "####.#..#.####",
        "...#.#..#.#...",
        "####.####.####",
        "...#......#...",
        "####......####",
        "...#......#...",
        "####......####",
        "..##########..",
        "....######....",
        "..............",
    ],
    "cz-probe": [
        "..#..#..#..#..",
        "..#..#..#..#..",
        ".############.",
        ".#...####...#.",
        ".#..#....#..#.",
        ".#..#.##.#..#.",
        ".#..#.##.#..#.",
        ".#..#....#..#.",
        ".#...####...#.",
        ".############.",
        "..#..#.....##.",
        "..#..#......##",
        ".............#",
        "..............",
    ],
    "cz-radio": [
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
    ],
}

rows = ART[sys.argv[1]]
raw = bytearray()
for r in rows:
    raw.append(0)
    for ch in r:
        raw.extend(b"\x00\x00\x00\xff" if ch == "#" else b"\x00\x00\x00\x00")

def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

png = (
    b"\x89PNG\r\n\x1a\n"
    + chunk(b"IHDR", struct.pack(">IIBBBBB", 14, 14, 8, 6, 0, 0, 0))
    + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    + chunk(b"IEND", b"")
)
open(sys.argv[2], "wb").write(png)
PY
}

toml_list() {
    local first=1 out="["
    for p in "$@"; do
        [ $first = 1 ] || out+=", "
        out+="\"$p\""
        first=0
    done
    echo "$out]"
}

# --- build -------------------------------------------------------------------
cargo_bin=${CARGO:-/usr/bin/cargo}
[ -x "$cargo_bin" ] || cargo_bin=cargo
cargo_args=(build --release --locked)
bindir=$HERE/target/release
strip_tool=strip
export CARGO_PROFILE_RELEASE_DEBUG=${CARGO_PROFILE_RELEASE_DEBUG:-0}
export RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=cortex-a53 -C target-feature=-lse,-aes,-sha2,-sha3,-sm4,+crc"
if [ "$(uname -m)" != aarch64 ]; then
    cargo_args+=(--target aarch64-unknown-linux-gnu)
    bindir=$HERE/target/aarch64-unknown-linux-gnu/release
    strip_tool=aarch64-linux-gnu-strip
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER:-aarch64-linux-gnu-gcc}
fi
for a in "${apps[@]}"; do
    meta "$a" >/dev/null
    cargo_args+=(-p "$a")
done
echo "== $cargo_bin ${cargo_args[*]} =="
(cd "$HERE" && "$cargo_bin" "${cargo_args[@]}")

fetch_runtime() {
    if [ ! -s "$RUNTIME" ]; then
        mkdir -p "$(dirname "$RUNTIME")"
        echo "== fetching the AppImage runtime =="
        curl -fsSL --retry 3 -o "$RUNTIME.part" "$RUNTIME_URL"
        mv "$RUNTIME.part" "$RUNTIME"
    fi
    echo "$RUNTIME_SHA  $RUNTIME" | sha256sum -c --quiet - || {
        echo "build-apps.sh: $RUNTIME does not match the pinned sha256" >&2
        exit 1
    }
}
if [ "$PACK" = 1 ]; then
    command -v mksquashfs >/dev/null || { echo "build-apps.sh: apt install squashfs-tools" >&2; exit 1; }
    fetch_runtime
fi

version=$(cd "$HERE" && git describe --always --dirty 2>/dev/null || echo dev)
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(cd "$HERE" && git log -1 --format=%ct 2>/dev/null || date +%s)}

for a in "${apps[@]}"; do
    IFS='|' read -r folder categories name comment apt <<<"$(meta "$a")"
    # shellcheck disable=SC2206
    apt_list=($apt)
    appdir=$OUT/$a/AppDir
    doc=$appdir/usr/share/doc/$a
    shell=$HERE/../shell
    rm -rf "$OUT/$a"
    mkdir -p "$appdir/usr/bin" "$doc"
    install -m 0755 "$bindir/$a" "$appdir/usr/bin/$a"
    "$strip_tool" --strip-unneeded "$appdir/usr/bin/$a"
    write_icon_png "$a" "$appdir/icon.png"

    install -m 0644 "$HERE/../LICENSE" "$doc/LICENSE"
    install -m 0644 "$HERE/THIRD-PARTY-LICENSES.md" "$doc/THIRD-PARTY-LICENSES.md"
    install -m 0644 "$shell/crates/flipper-ui/assets/icons/NOTICE.md" "$doc/NOTICE-icons.md"
    install -m 0644 "$shell/LICENSES/CC-BY-SA-4.0.txt" "$doc/LICENSE-CC-BY-SA-4.0.txt"
    install -m 0644 "$shell/third_party/flipctl-fonts/HaxrCorp4090-FlipCTL/LICENSE" \
        "$doc/LICENSE-HaxrCorp4090-CC-BY-SA-3.0.txt"
    install -m 0644 "$shell/third_party/flipctl-fonts/Busy9px-FlipCTL/LICENSE" \
        "$doc/LICENSE-Busy9px-MIT.txt"
    cat > "$doc/copyright" <<EOF
$a ($name)
Source: https://github.com/on-my-machine-works/kali-on-cardputerzero (deck/apps/$a)

- Source code: MIT License (see LICENSE)
- Compiled binary: GPL-3.0-only, because it links Slint (see /usr/share/common-licenses/GPL-3)
- AppImage type2-runtime: MIT License (https://github.com/AppImage/type2-runtime, which also has the source and build instructions). It contains:
  - libfuse: LGPL-2.1 (https://github.com/libfuse/libfuse; see /usr/share/common-licenses/LGPL-2.1)
  - musl libc: MIT License (https://musl.libc.org)
  - mimalloc: MIT License (https://github.com/microsoft/mimalloc)
  - squashfuse: BSD-2-Clause (https://github.com/vasi/squashfuse)
  - libzstd: BSD-3-Clause (https://github.com/facebook/zstd)
  - zlib: zlib License (https://zlib.net)
- Rust crates in the deck workspace (superset of $a): see THIRD-PARTY-LICENSES.md
- HaxrCorp 4090 font: CC-BY-SA-3.0 (sahwar and Flipper Devices; see LICENSE-HaxrCorp4090-CC-BY-SA-3.0.txt)
- Busy9px font: MIT License (Yana Odobesku, Lunev Mikhail, and Flipper Devices; see LICENSE-Busy9px-MIT.txt)
- Born2bSportyV2 font: The Unlicense (JapanYoshi and Flipper Devices)
- Icons: see NOTICE-icons.md
EOF

    cat > "$appdir/AppRun" <<EOF
#!/bin/sh
# Entry point of the $a bundle (packaging/build-apps.sh).
# Unset FLIPCTL_HOSTED means a desktop launched it: hand it to flipctl.
set -eu
APPDIR=\${APPDIR:-\$(cd "\$(dirname "\$0")" && pwd)}
export APPDIR
if [ -z "\${FLIPCTL_HOSTED:-}" ] && command -v flipctl >/dev/null 2>&1; then
    exec flipctl open "\${APPIMAGE:-\$0}"
fi
exec "\$APPDIR/usr/bin/$a" "\$@"
EOF
    chmod 0755 "$appdir/AppRun"

    cat > "$appdir/app.toml" <<EOF
# Generated by packaging/build-apps.sh at $version. Do not edit.
name = "$name"
icon = "icon.png"
wayland = "./AppRun"
size = "320x170"
comment = "$comment"
apt = $(toml_list "${apt_list[@]}")
EOF

    cat > "$appdir/$a.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=$name
Comment=$comment
Exec=AppRun
Icon=icon
Categories=$categories
Terminal=false
X-AppImage-Version=$version
X-FlipCTL-App=$a
X-FlipCTL-Category=$folder
X-FlipCTL-Manifest=app.toml
EOF

    if [ "$PACK" = 0 ]; then
        echo "== staged $appdir ($folder) =="
        continue
    fi
    bundle=$OUT/$folder/$a-aarch64.fap.AppImage
    mkdir -p "$OUT/$folder"
    sq=$OUT/$a/squashfs
    mksquashfs "$appdir" "$sq" -root-owned -noappend -no-progress -quiet -comp zstd -Xcompression-level 19 >/dev/null
    cat "$RUNTIME" "$sq" > "$bundle"
    chmod 0755 "$bundle"
    rm -f "$sq"
    (cd "$OUT/$folder" && sha256sum "$(basename "$bundle")" > "$(basename "$bundle").sha256")
    echo "== $(du -h "$bundle" | cut -f1) $bundle =="
    if [ "$INSTALL" = 1 ]; then
        mkdir -p "$APPS_DIR/$folder"
        rm -f "$APPS_DIR/$(basename "$bundle")"
        install -m 0755 "$bundle" "$APPS_DIR/$folder/"
        echo "   -> $APPS_DIR/$folder/$(basename "$bundle")"
    fi
done

if [ "$INSTALL" = 1 ] && [ "$PACK" = 1 ] && ! getcap "$(command -v dumpcap 2>/dev/null || echo /nonexistent)" 2>/dev/null | grep -q cap_net_raw; then
    echo "note: dumpcap has no capture capability yet: sudo $0 --system"
fi
