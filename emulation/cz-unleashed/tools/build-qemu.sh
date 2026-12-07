#!/usr/bin/env bash
# build-qemu.sh — Build & cache trimmed Cortex-A53 Flipper-only `qemu-system-arm`
# (7.7 MiB, ARMv8.0-A without LSE atomics) and extract license attribution files.
#
# Upstream tarballs are SHA-256-verified and cached in `$CACHE_DIR/src/`.
# Compiled output is cached in `$CACHE_DIR/prebuilt/` keyed by a SHA-256 stamp
# over `qemu-flipper/` + this script so incremental shell/OTA builds finish in <0.1s.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_ROOT="$(cd "$HERE/../.." && pwd)"
CACHE_DIR="${CZ_UNLEASHED_CACHE_DIR:-$REPO_ROOT/cache/unleashed}"
OUT_DIR="${1:-$CACHE_DIR/prebuilt}"
FORCE_REBUILD="${FORCE_QEMU_REBUILD:-0}"

QEMU_VER="11.1.3"
QEMU_TAR="qemu-${QEMU_VER}.tar.xz"
QEMU_URL="https://download.qemu.org/${QEMU_TAR}"
QEMU_SHA="5a8289c7940dc77d3873c81a6c29ba3afe1446fc9d36e77fa1658cdbecb84b22"

DTC_VER="1.8.1"
DTC_TAR="dtc-${DTC_VER}.tar.xz"
DTC_URL="https://www.kernel.org/pub/software/utils/dtc/${DTC_TAR}"
DTC_SHA="23526015a6f1550e0541a53fe7acea1b5a11e3697cdf3a3bdc076abc38f6045d"

compute_stamp() {
    {
        echo "qemu=$QEMU_SHA"
        echo "dtc=$DTC_SHA"
        sha256sum "$HERE/tools/build-qemu.sh"
        find "$HERE/qemu-flipper" -type f | LC_ALL=C sort | xargs sha256sum
    } | sha256sum | awk '{print $1}'
}

STAMP="$(compute_stamp)"

is_valid_arm64_elf() {
    local f="$1"
    [[ -x "$f" ]] || return 1
    python3 - "$f" <<'PY'
import struct, sys
with open(sys.argv[1], "rb") as fp:
    hdr = fp.read(20)
ok = len(hdr) == 20 and hdr[:6] == b"\x7fELF\x02\x01" and struct.unpack_from("<H", hdr, 18)[0] == 183
sys.exit(0 if ok else 1)
PY
}

if [[ "$FORCE_REBUILD" != "1" \
   && -f "$OUT_DIR/.build-stamp" \
   && "$(cat "$OUT_DIR/.build-stamp" 2>/dev/null || true)" == "$STAMP" \
   && -f "$OUT_DIR/doc/QEMU.COPYING" \
   && -f "$OUT_DIR/doc/FlipperZeroEmu.LICENSE" ]] \
   && is_valid_arm64_elf "$OUT_DIR/qemu-system-arm"; then
    echo "    [cz-unleashed] Reusing cached Cortex-A53 Flipper-only qemu-system-arm ($OUT_DIR/qemu-system-arm)"
    exit 0
fi

mkdir -p "$CACHE_DIR/src" "$OUT_DIR/doc"

fetch_verified() {
    local name="$1" url="$2" sha="$3"
    local mirror="https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest/download/${name}"
    local dst="$CACHE_DIR/src/$name"
    if [[ ! -f "$dst" ]] || [[ "$(sha256sum "$dst" | awk '{print $1}')" != "$sha" ]]; then
        echo "    [cz-unleashed] Downloading $name ..."
        if ! curl -fsSL --retry 3 --connect-timeout 20 "$url" -o "$dst.part"; then
            echo "    [cz-unleashed] Primary upstream unreachable; trying release source mirror ..."
            curl -fsSL --retry 3 --connect-timeout 20 "$mirror" -o "$dst.part"
        fi
        printf '%s  %s\n' "$sha" "$dst.part" | sha256sum -c - >/dev/null
        mv -f "$dst.part" "$dst"
    else
        printf '%s  %s\n' "$sha" "$dst" | sha256sum -c - >/dev/null
    fi
}

fetch_verified "$QEMU_TAR" "$QEMU_URL" "$QEMU_SHA"
fetch_verified "$DTC_TAR"  "$DTC_URL"  "$DTC_SHA"

TMP_BUILD="$(mktemp -d "${TMPDIR:-/tmp}/cz-qemu-build.XXXXXX")"
trap 'rm -rf "$TMP_BUILD"' EXIT

echo "    [cz-unleashed] Extracting & patching QEMU ${QEMU_VER} (Flipper STM32WB55 machine only) ..."
tar -C "$TMP_BUILD" -xf "$CACHE_DIR/src/$QEMU_TAR"
QSRC="$TMP_BUILD/qemu-${QEMU_VER}"
mkdir -p "$QSRC/subprojects/dtc"
tar -C "$QSRC/subprojects/dtc" --strip-components=1 -xf "$CACHE_DIR/src/$DTC_TAR"

(
    cd "$QSRC"
    for p in "$HERE"/qemu-flipper/patches/*.patch; do
        patch -p1 -s -f --no-backup-if-mismatch < "$p"
    done
    ln -s "$HERE/qemu-flipper/hw/arm/flipper" hw/arm/flipper
    sed -i "s/^hw_common_arch += {'arm': arm_common_ss}/subdir('flipper')\\n\\n&/" hw/arm/meson.build
    grep -Fq "subdir('flipper')" hw/arm/meson.build
    printf '\nsource flipper/Kconfig\n' >> hw/arm/Kconfig
    printf 'CONFIG_FLIPPER_ZERO=y\nCONFIG_ARM_GICV5=y\n' > configs/devices/arm-softmmu/flipper.mak
)

CROSS_ARGS=()
STRIP_BIN="strip"
if [[ "$(uname -m)" != "aarch64" ]]; then
    CROSS_ARGS=(--cross-prefix=aarch64-linux-gnu-)
    STRIP_BIN="aarch64-linux-gnu-strip"
fi

mkdir -p "$TMP_BUILD/build"
(
    cd "$TMP_BUILD/build"
    "$QSRC/configure" \
        --target-list=arm-softmmu \
        "${CROSS_ARGS[@]}" \
        --without-default-features \
        --without-default-devices \
        --with-devices-arm=flipper \
        --enable-system --enable-tcg --enable-fdt=internal --enable-pixman \
        --enable-trace-backends=log --disable-docs --disable-guest-agent \
        --disable-xen --disable-werror --disable-download --disable-tools \
        --disable-debug-info --disable-user --disable-qom-cast-debug \
        --extra-cflags="-mcpu=cortex-a53 -mno-outline-atomics -O2 -ffunction-sections -fdata-sections -ffile-prefix-map=$TMP_BUILD=/build" \
        --extra-ldflags="-Wl,--gc-sections,-z,relro,-z,now"
    grep -q '^CONFIG_FLIPPER_ZERO=y' arm-softmmu-config-devices.mak
    ninja -j "${JOBS:-$(nproc)}" qemu-system-arm
    "$STRIP_BIN" --strip-unneeded -o "$OUT_DIR/qemu-system-arm.tmp" qemu-system-arm
)

chmod 755 "$OUT_DIR/qemu-system-arm.tmp"
is_valid_arm64_elf "$OUT_DIR/qemu-system-arm.tmp"
mv -f "$OUT_DIR/qemu-system-arm.tmp" "$OUT_DIR/qemu-system-arm"

install -m 644 "$HERE/LICENSE"                               "$OUT_DIR/doc/copyright"
install -m 644 "$HERE/qemu-flipper/FlipperZeroEmu.LICENSE"   "$OUT_DIR/doc/FlipperZeroEmu.LICENSE"
install -m 644 "$QSRC/COPYING"                               "$OUT_DIR/doc/QEMU.COPYING"
install -m 644 "$QSRC/COPYING.LIB"                           "$OUT_DIR/doc/QEMU.COPYING.LIB"
install -m 644 "$QSRC/roms/seabios/COPYING"                  "$OUT_DIR/doc/GPL-3.0"
install -m 644 "$QSRC/subprojects/dtc/BSD-2-Clause"          "$OUT_DIR/doc/libfdt.BSD"

printf '%s\n' "$STAMP" > "$OUT_DIR/.build-stamp"
echo "    [cz-unleashed] Built $OUT_DIR/qemu-system-arm ($(du -h "$OUT_DIR/qemu-system-arm" | awk '{print $1}'))"
