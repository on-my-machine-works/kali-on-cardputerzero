#!/usr/bin/env bash
# build-cz-shell.sh - Build & stage Cortex-A53 ARM64 `czctl` (with `flipctl` symlink),
# the Wayland apps `cz-deck` (with `kali-usb-deck`), and `cz-term` (`cz-flipper-term`)
# for M5Stack CardputerZero (Kali Dark 320x170 RGB565 + :8899 Web KVM).
#
# Enforces `-C target-cpu=cortex-a53` (ARMv8.0-A) and `-march=armv8-a+crc` plus an
# automated `objdump -d` gate rejecting any unguarded ARMv8.1+ LSE atomic instructions
# (`ldadd`, `ldclr`, `ldeor`, `ldset`, `swp`, `cas`) that would SIGILL on BCM2837/RP3A0.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SHELL_SRC="$REPO_ROOT/shell"
source "$SCRIPT_DIR/lib/shell-stage.sh"
source "$SCRIPT_DIR/lib/timing.sh"
FAST=0
ONLY=""
while (( $# )); do
    case "$1" in
        --fast) FAST=1 ;;
        --only)
            [[ -z "$ONLY" && $# -gt 1 ]] || { echo "Expected one --only TARGET" >&2; exit 1; }
            ONLY=$(shell_target "$2")
            shift ;;
        -h|--help) echo "Usage: $0 [--fast] [--only TARGET]"; exit 0 ;;
        *) echo "Unknown argument: $1" >&2; exit 1 ;;
    esac
    shift
done
PREBUILT_DIR=$(shell_stage)
if [[ -L "$PREBUILT_DIR" || -L "$PREBUILT_DIR/bin" ]]; then
    echo "Refusing to build through a staging symlink: $PREBUILT_DIR" >&2
    exit 1
fi
if [[ -z "$ONLY" && -d "$PREBUILT_DIR" && ! -f "$PREBUILT_DIR/.profile" &&
      ! -f "$PREBUILT_DIR/.inputs.sha256" && ! -x "$PREBUILT_DIR/bin/czctl" &&
      ( -e "$PREBUILT_DIR/bin" || -e "$PREBUILT_DIR/lib" || -e "$PREBUILT_DIR/share" ) ]]; then
    echo "Refusing to replace an unrecognized staging directory: $PREBUILT_DIR" >&2
    exit 1
fi
PROFILE=release
(( FAST )) && PROFILE=dev-opt
# Use the shared ARM64 flags from .cargo/config.toml and the workspace target paths.
unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS CARGO_TARGET_DIR CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS

HOST_ARCH="$(uname -m)"
CARGO_TARGET_ARGS=()
TARGET_PREFIX=""
CC_ARM="gcc"
CXX_ARM="g++"
OBJDUMP_ARM="objdump"
READELF_ARM="readelf"
STRIP_ARM="strip"

if [[ "$HOST_ARCH" != "aarch64" ]]; then
    CARGO_TARGET_ARGS=(--target aarch64-unknown-linux-gnu)
    TARGET_PREFIX="aarch64-unknown-linux-gnu/"
    CC_ARM="aarch64-linux-gnu-gcc"
    CXX_ARM="aarch64-linux-gnu-g++"
    OBJDUMP_ARM="aarch64-linux-gnu-objdump"
    READELF_ARM="aarch64-linux-gnu-readelf"
    STRIP_ARM="aarch64-linux-gnu-strip"
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="aarch64-linux-gnu-gcc"
    export PKG_CONFIG_LIBDIR_aarch64_unknown_linux_gnu="${PKG_CONFIG_LIBDIR_aarch64_unknown_linux_gnu:-/usr/lib/aarch64-linux-gnu/pkgconfig:/usr/share/pkgconfig}"
    export PKG_CONFIG_ALLOW_CROSS_aarch64_unknown_linux_gnu=1
    export CC_aarch64_unknown_linux_gnu="aarch64-linux-gnu-gcc"
    export CXX_aarch64_unknown_linux_gnu="aarch64-linux-gnu-g++"
fi

valid_relr_probe() {
    local probe="$1"; shift
    printf 'int x = 1; int *p = &x; int main(void){return *p - 1;}\n' \
        | "$CC_ARM" -x c - -fPIE -pie "$@" -o "$probe" >/dev/null 2>&1 &&
    "$READELF_ARM" -d "$probe" 2>/dev/null | grep -F '(RELR)' >/dev/null &&
    "$READELF_ARM" -V "$probe" 2>/dev/null | grep -F 'GLIBC_ABI_DT_RELR' >/dev/null &&
    { [[ "$HOST_ARCH" != "aarch64" ]] || "$probe" >/dev/null 2>&1; }
}

# Release-only flags go via --config so dev, test and dev-opt keep one Cargo fingerprint.
release_rustflags_config() {
    local flags=('"-C"' '"force-unwind-tables=no"')
    if command -v "$CC_ARM" >/dev/null 2>&1 && command -v "$READELF_ARM" >/dev/null 2>&1; then
        local probe
        probe="$(mktemp "${TMPDIR:-/tmp}/cz-relr-probe.XXXXXX")"
        if valid_relr_probe "$probe" -fuse-ld=lld -Wl,--fix-cortex-a53-843419 -Wl,-z,pack-relative-relocs; then
            flags+=('"-C"' '"link-arg=-fuse-ld=lld"' '"-C"' '"link-arg=-Wl,--fix-cortex-a53-843419"' '"-C"' '"link-arg=-Wl,-z,pack-relative-relocs"')
        elif valid_relr_probe "$probe" -Wl,-z,pack-relative-relocs; then
            flags+=('"-C"' '"link-arg=-Wl,-z,pack-relative-relocs"')
        else
            echo "[!] Note: linker lacks ARM64 RELR support (install lld); building without DT_RELR" >&2
        fi
        rm -f "$probe"
    fi
    local joined
    joined="$(IFS=,; echo "${flags[*]}")"
    printf 'target.aarch64-unknown-linux-gnu.rustflags=[%s]' "$joined"
}

# Prints the first ARMv8.1 atomic instructions in a program that the Cortex-A53 would run.
# Outline-atomics helpers (`libgcc` using `w16`, or Rust 1.101+ `compiler_builtins` using `w8`)
# load `__aarch64_have_lse_atomics` via `ldrb` and guard the LSE instruction with `cbz` to the
# ARMv8.0 `ldxr/stxr` fallback. Any unguarded LSE instruction is fatal.
unguarded_lse() {
    "$OBJDUMP_ARM" -d "$1" | awk '
        {
            if ($3 ~ /^(ldadd|ldclr|ldeor|ldset|swp|cas)[a-z]*$/ &&
                !((prev ~ /cbz[[:space:]]+w16,/ && prev2 ~ /ldrb[[:space:]]+w16,[[:space:]]*\[x16/) ||
                  (prev ~ /cbz[[:space:]]+w8,/  && prev2 ~ /ldrb[[:space:]]+w8,[[:space:]]*\[x8/))) {
                if (++found <= 5) print $0
            }
            prev2 = prev
            prev = $0
        }
    '
}

# The Go program `ov` picks its atomics at run time, so it must have the ARMv8.0 ones too.
has_plain_atomics() {
    { "$OBJDUMP_ARM" -d "$1" 2>/dev/null || true; } | grep -qE '[[:space:]]ldaxr[[:space:]]'
}

# Disassembles AUDIT_BINS and $AUDIT_OV, except for bytes that passed before. AUDIT_RECORD lists
# those. Its first line stands for this script and the disassembler, so a new rule checks
# everything again.
audit_binaries() {
    local rules passed="" bin line found checked=0
    if ! command -v "$OBJDUMP_ARM" >/dev/null 2>&1; then
        echo "ERROR: $OBJDUMP_ARM not found; cannot verify ARMv8.0 LSE safety" >&2
        exit 1
    fi
    rules="rules $( { cat "${BASH_SOURCE[0]}"; "$OBJDUMP_ARM" --version; } | sha256sum | cut -d' ' -f1)"
    if [[ -f "$AUDIT_RECORD" && "$(head -n 1 "$AUDIT_RECORD")" == "$rules" ]]; then
        passed="$(<"$AUDIT_RECORD")"
    fi
    AUDIT_PASSED="$rules"
    # Keep passes for other programs when alternating scoped builds.
    if [[ -n "${ONLY:-}" && -n "$passed" ]]; then
        AUDIT_PASSED=$(awk -v name="${AUDIT_BINS[0]##*/}" '$2 != name' <<< "$passed")
    fi
    local count=0
    for bin in "${AUDIT_BINS[@]}" "$AUDIT_OV"; do
        [[ -n "$bin" ]] || continue
        count=$((count + 1))
        line="$(sha256sum < "$bin" | cut -d' ' -f1) ${bin##*/}"
        if ! grep -qxF -- "$line" <<< "$passed"; then
            checked=$((checked + 1))
            if [[ "$bin" == "$AUDIT_OV" ]]; then
                if ! has_plain_atomics "$bin"; then
                    echo "ERROR: ov binary is missing ARMv8.0 ldaxr fallback instructions (likely built with GOARM64>=v8.1)" >&2
                    exit 1
                fi
            else
                found="$(unguarded_lse "$bin")"
                if [[ -n "$found" ]]; then
                    echo "ERROR: Unguarded ARMv8.1+ LSE instructions detected in $bin (unsafe for Cortex-A53 CM0):" >&2
                    echo "$found" >&2
                    exit 1
                fi
            fi
        fi
        AUDIT_PASSED+=$'\n'"$line"
    done
    echo "[3/4] No unguarded ARMv8.1+ LSE atomics ($checked of $count binaries changed since the last check)"
}

INPUTS="$("$SCRIPT_DIR/cz-shell-inputs.sh")"

echo "[1/4] Checking token & panel-dimension guardrails (shell/ci/no-raw-colours.sh) ..."
sh "$SHELL_SRC/ci/no-raw-colours.sh"

timing "inputs and guardrails"
echo "[2/4] Compiling ${ONLY:-all programs} ($PROFILE) for Cortex-A53 ..."
DECK_SRC="$REPO_ROOT/deck"
UNLEASHED_SRC="$REPO_ROOT/emulation/cz-unleashed"
UNLEASHED_CACHE="${CZ_UNLEASHED_CACHE_DIR:-$REPO_ROOT/cache/unleashed}"
BIN_SUBDIR="$TARGET_PREFIX$PROFILE"
CARGO_RELEASE_ARGS=()
if [[ "$PROFILE" == release ]]; then
    CARGO_RELEASE_ARGS=(--config "$(release_rustflags_config)")
fi
CARGO_ARGS=(build --profile "$PROFILE" --locked "${CARGO_TARGET_ARGS[@]}" "${CARGO_RELEASE_ARGS[@]}")
export CARGO_PROFILE_RELEASE_DEBUG=0
export CFLAGS="${CFLAGS:-} -march=armv8-a+crc" CXXFLAGS="${CXXFLAGS:-} -march=armv8-a+crc"

shell_packages=()
deck_packages=()
case "$ONLY" in
    ""|czctl) shell_packages+=(-p flipctl --features flipctl/device,flipctl/slint,flipctl/remote,flipctl/wayland) ;;&
    ""|cz-term) shell_packages+=(-p cz-term) ;;
esac
for package in cz-deck cz-cap cz-timesync cz-mesh-pipe; do
    if [[ -z "$ONLY" || "$ONLY" == "$package" || ( "$ONLY" == cz-wardrive-mon && "$package" == cz-cap ) ]]; then
        deck_packages+=(-p "$package")
    fi
done
if (( ${#shell_packages[@]} )); then
    (cd "$SHELL_SRC" && ZSTD_SYS_USE_PKG_CONFIG=1 cargo "${CARGO_ARGS[@]}" "${shell_packages[@]}")
fi
if (( ${#deck_packages[@]} )); then
    (cd "$DECK_SRC" && cargo "${CARGO_ARGS[@]}" "${deck_packages[@]}")
fi
if [[ -z "$ONLY" || "$ONLY" == cz-sys ]]; then
    # Only the release profile uses fat LTO for this multicall binary.
    (cd "$DECK_SRC" && CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_OPT_LEVEL=z cargo "${CARGO_ARGS[@]}" -p cz-sys)
fi
if [[ -z "$ONLY" ]]; then
    (cd "$UNLEASHED_SRC" && cargo build --profile release --locked "${CARGO_TARGET_ARGS[@]}" "${CARGO_RELEASE_ARGS[@]}")
    CZ_UNLEASHED_CACHE_DIR="$UNLEASHED_CACHE" "$UNLEASHED_SRC/tools/build-qemu.sh" "$UNLEASHED_CACHE/prebuilt"
fi
timing "Cargo and emulator"

if [[ -z "$ONLY" || "$ONLY" == cz-qr-scan || "$ONLY" == cz-camera-engine ]]; then
    mkdir -p "$SHELL_SRC/target/$BIN_SUBDIR"
    # Build the IMX219 helpers (`cz-qr-scan`, `cz-camera-engine`) against SHA256-verified RPi libcamera 0.8
    RPI_CAM_WORK="$REPO_ROOT/work/rpi-libcamera-dev"
    mkdir -p "$RPI_CAM_WORK/sysroot"
    RPI_POOL="https://archive.raspberrypi.com/debian/pool/main/libc/libcamera"
    RPI_DEV_DEB="libcamera-dev_0.8.0+rpt20261104-1_arm64.deb"
    RPI_DEV_SHA="ecd13e4a5c8b87a6db5b51c4450de67435dfbd214880615072dd7bc274a790ce"
    RPI_LIB_DEB="libcamera0.8_0.8.0+rpt20261104-1_arm64.deb"
    RPI_LIB_SHA="102493a126767d59ae6c475da1fa78b5a1445a9cd0bd731de6b563b0620d2183"

    ensure_rpi_deb() {
        local deb="$1" sha="$2" dst="$RPI_CAM_WORK/$1"
        if [[ -f "$REPO_ROOT/cache/camera/$deb" ]] && \
           [[ "$(sha256sum "$REPO_ROOT/cache/camera/$deb" | awk '{print $1}')" == "$sha" ]]; then
            dst="$REPO_ROOT/cache/camera/$deb"
        elif [[ ! -f "$dst" ]] || [[ "$(sha256sum "$dst" | awk '{print $1}')" != "$sha" ]]; then
            curl -fsSL --retry 3 --connect-timeout 15 "$RPI_POOL/$deb" -o "$dst.part"
            echo "${sha}  ${dst}.part" | sha256sum -c - >/dev/null
            mv "$dst.part" "$dst"
        fi
        dpkg-deb -x "$dst" "$RPI_CAM_WORK/sysroot"
    }

    if [[ ! -f "$RPI_CAM_WORK/sysroot/usr/include/libcamera/libcamera/camera.h" ]] || \
       [[ ! -e "$RPI_CAM_WORK/sysroot/usr/lib/aarch64-linux-gnu/libcamera.so" ]]; then
        ensure_rpi_deb "$RPI_DEV_DEB" "$RPI_DEV_SHA"
        ensure_rpi_deb "$RPI_LIB_DEB" "$RPI_LIB_SHA"
    fi

    for CAM_BIN in cz-qr-scan cz-camera-engine; do
        [[ -z "$ONLY" || "$ONLY" == "$CAM_BIN" ]] || continue
        src="$REPO_ROOT/src/$CAM_BIN.cpp"
        dest="$SHELL_SRC/target/$BIN_SUBDIR/$CAM_BIN"
        libs="$RPI_CAM_WORK/sysroot/usr/lib/aarch64-linux-gnu"
        flags=(-std=c++20 -O2 -Wall -Wextra -Werror -march=armv8-a+crc -mno-outline-atomics
               -I"$RPI_CAM_WORK/sysroot/usr/include/libcamera" -pthread)
        link=(-L"$libs" -Wl,--disable-new-dtags -Wl,-rpath,/opt/rpi-libcamera/usr/lib/aarch64-linux-gnu
              -Wl,--allow-shlib-undefined -lcamera -lcamera-base -ldl)
        # Include system headers, compiler version and linker inputs in the cache key.
        key=$({
            printf '%s\0' "$CXX_ARM" "${flags[@]}" "${link[@]}"
            "$CXX_ARM" --version
            sha256sum "$src" "$REPO_ROOT"/src/*.h "$libs"/libcamera{,-base}.so
            "$CXX_ARM" "${flags[@]}" -E "$src"
        } | sha256sum)
        if [[ -x "$dest" && -f "$dest.key" && "$(<"$dest.key")" == "$key $(sha256sum "$dest")" ]]; then
            echo "[cache] $CAM_BIN unchanged"
            continue
        fi
        "$CXX_ARM" "${flags[@]}" "$src" "${link[@]}" -o "$dest"
        echo "$key $(sha256sum "$dest")" > "$dest.key"
    done
fi
timing "camera helpers"

if [[ -z "$ONLY" ]]; then
    # Fetch & verify SHA256-pinned `ov` ARM64 section pager (GOARM64=v8.0 HWCAP-guarded for Cortex-A53)
    OV_CACHE_DIR="$REPO_ROOT/cache/tools"
    OV_WORK_DIR="$REPO_ROOT/work/ov-unpack"
    mkdir -p "$OV_CACHE_DIR" "$OV_WORK_DIR"
    read -r OV_DEB_NAME OV_DEB_URL OV_DEB_SHA < <(
        python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))["tools"]["ov"]
print(d["filename"], d["url"], d["sha256"])
' "$REPO_ROOT/upstream.lock.json"
    )
    OV_DEB_PATH="$OV_CACHE_DIR/$OV_DEB_NAME"
    if [[ ! -f "$OV_DEB_PATH" ]] || [[ "$(sha256sum "$OV_DEB_PATH" | awk '{print $1}')" != "$OV_DEB_SHA" ]]; then
        curl -fsSL --retry 3 --connect-timeout 15 "$OV_DEB_URL" -o "$OV_DEB_PATH.part"
        echo "${OV_DEB_SHA}  ${OV_DEB_PATH}.part" | sha256sum -c - >/dev/null
        mv "$OV_DEB_PATH.part" "$OV_DEB_PATH"
    fi
    rm -rf "$OV_WORK_DIR/root"
    mkdir -p "$OV_WORK_DIR/root"
    dpkg-deb -x "$OV_DEB_PATH" "$OV_WORK_DIR/root"
    if [[ ! -x "$OV_WORK_DIR/root/usr/bin/ov" ]]; then
        echo "ERROR: Extracted ov binary missing at $OV_WORK_DIR/root/usr/bin/ov" >&2
        exit 1
    fi
    cp -a "$OV_WORK_DIR/root/usr/bin/ov" "$SHELL_SRC/target/$BIN_SUBDIR/ov"

    # Fetch & verify SHA256-pinned `hev-socks5-tunnel` ARM64 static C-TUN worker (~450 KB, MIT)
    read -r HEV_BIN_NAME HEV_BIN_URL HEV_BIN_SHA < <(
        python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))["tools"]["hev-socks5-tunnel"]
print(d["filename"], d["url"], d["sha256"])
' "$REPO_ROOT/upstream.lock.json"
    )
    HEV_BIN_PATH="$OV_CACHE_DIR/$HEV_BIN_NAME"
    if [[ ! -f "$HEV_BIN_PATH" ]] || [[ "$(sha256sum "$HEV_BIN_PATH" | awk '{print $1}')" != "$HEV_BIN_SHA" ]]; then
        curl -fsSL --retry 3 --connect-timeout 15 "$HEV_BIN_URL" -o "$HEV_BIN_PATH.part"
        echo "${HEV_BIN_SHA}  ${HEV_BIN_PATH}.part" | sha256sum -c - >/dev/null
        mv "$HEV_BIN_PATH.part" "$HEV_BIN_PATH"
    fi
    chmod 0755 "$HEV_BIN_PATH"
    cp -a "$HEV_BIN_PATH" "$SHELL_SRC/target/$BIN_SUBDIR/hev-socks5-tunnel"

    # Fetch & verify SHA256-pinned `zmx` ARM64 static session keeper (MIT)
    read -r ZMX_TAR_NAME ZMX_TAR_URL ZMX_TAR_SHA < <(
        python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))["tools"]["zmx"]
print(d["filename"], d["url"], d["sha256"])
' "$REPO_ROOT/upstream.lock.json"
    )
    ZMX_TAR_PATH="$OV_CACHE_DIR/$ZMX_TAR_NAME"
    if [[ ! -f "$ZMX_TAR_PATH" ]] || [[ "$(sha256sum "$ZMX_TAR_PATH" | awk '{print $1}')" != "$ZMX_TAR_SHA" ]]; then
        curl -fsSL --retry 3 --connect-timeout 15 "$ZMX_TAR_URL" -o "$ZMX_TAR_PATH.part"
        echo "${ZMX_TAR_SHA}  ${ZMX_TAR_PATH}.part" | sha256sum -c - >/dev/null
        mv "$ZMX_TAR_PATH.part" "$ZMX_TAR_PATH"
    fi
    tar -xzOf "$ZMX_TAR_PATH" zmx > "$SHELL_SRC/target/$BIN_SUBDIR/zmx.real"
    chmod 0755 "$SHELL_SRC/target/$BIN_SUBDIR/zmx.real"
fi
timing "pinned tools"

BIN_MAP=(
    "$SHELL_SRC/target/$BIN_SUBDIR/flipctl:czctl"
    "$DECK_SRC/target/$BIN_SUBDIR/cz-deck:cz-deck"
    "$DECK_SRC/target/$BIN_SUBDIR/cz-cap:cz-cap"
    "$DECK_SRC/target/$BIN_SUBDIR/cz-sys:cz-sys"
    "$DECK_SRC/target/$BIN_SUBDIR/cz-wardrive-mon:cz-wardrive-mon"
    "$DECK_SRC/target/$BIN_SUBDIR/cz-timesync:cz-timesync"
    "$DECK_SRC/target/$BIN_SUBDIR/cz-mesh-pipe:cz-mesh-pipe"
    "$SHELL_SRC/target/$BIN_SUBDIR/cz-term:cz-term"
    "$SHELL_SRC/target/$BIN_SUBDIR/cz-qr-scan:cz-qr-scan"
    "$SHELL_SRC/target/$BIN_SUBDIR/cz-camera-engine:cz-camera-engine"
    "$SHELL_SRC/target/$BIN_SUBDIR/ov:ov"
    "$SHELL_SRC/target/$BIN_SUBDIR/hev-socks5-tunnel:hev-socks5-tunnel"
    "$SHELL_SRC/target/$BIN_SUBDIR/zmx.real:zmx.real"
)

AUDIT_BINS=()
AUDIT_OV=""
for pair in "${BIN_MAP[@]}"; do
    if [[ -n "$ONLY" ]]; then
        [[ "${pair##*:}" == "$ONLY" ]] || continue
        BIN_MAP=("$pair")
    fi
    if [[ "${pair##*:}" == ov ]]; then
        AUDIT_OV="${pair%%:*}"
    else
        AUDIT_BINS+=("${pair%%:*}")
    fi
done
if [[ -z "$ONLY" ]]; then
    AUDIT_BINS+=("$UNLEASHED_SRC/target/${TARGET_PREFIX}release/panel" "$UNLEASHED_CACHE/prebuilt/qemu-system-arm")
elif (( ${#AUDIT_BINS[@]} != 1 )); then
    echo "No binary selected for $ONLY" >&2
    exit 1
fi
AUDIT_RECORD="$PREBUILT_DIR/.lse-audit.sha256"

for BIN in "${AUDIT_BINS[@]}"; do
    if [[ ! -x "$BIN" ]]; then
        echo "ERROR: Expected binary not found at $BIN" >&2
        exit 1
    fi
    if command -v "$READELF_ARM" >/dev/null 2>&1 &&
       "$READELF_ARM" -d "$BIN" 2>/dev/null | grep -F '(RELR)' >/dev/null &&
       ! "$READELF_ARM" -V "$BIN" 2>/dev/null | grep -F 'GLIBC_ABI_DT_RELR' >/dev/null; then
        echo "ERROR: $BIN has DT_RELR without GLIBC_ABI_DT_RELR dependency" >&2
        exit 1
    fi
done

if [[ -z "$ONLY" || "$ONLY" == czctl ]]; then
    if ! "$READELF_ARM" -d "$SHELL_SRC/target/$BIN_SUBDIR/flipctl" | grep -F '[libzstd.so.1]' >/dev/null; then
        echo "ERROR: czctl must link the target system libzstd.so.1" >&2
        exit 1
    fi
fi

audit_binaries
timing "ARMv8.0 audit"

echo "[4/4] Staging prebuilt Cortex-A53 binaries & assets into $PREBUILT_DIR ..."
if [[ -n "$ONLY" ]]; then
    # A partial build cannot vouch for the freshness of untouched programs.
    if [[ ! -d "$PREBUILT_DIR/bin" ]]; then
        mkdir -p "$PREBUILT_DIR/bin"
        if [[ -d "$REPO_ROOT/work/prebuilt-shell/bin" ]]; then
            cp -a "$REPO_ROOT/work/prebuilt-shell/bin/." "$PREBUILT_DIR/bin/"
        fi
    fi
    rm -f "$PREBUILT_DIR/.payload.sha256" "$PREBUILT_DIR/.inputs.sha256" "$PREBUILT_DIR/.profile" "$PREBUILT_DIR/.lse-audit.sha256"
else
    # Invalidate the old stage before replacing anything. Keep unrelated files
    # outside the managed paths, including any caller-owned parent directory.
    rm -f "$PREBUILT_DIR/.inputs.sha256" "$PREBUILT_DIR/.payload.sha256" "$PREBUILT_DIR/.profile" "$AUDIT_RECORD"
    rm -rf "$PREBUILT_DIR/bin" "$PREBUILT_DIR/lib" "$PREBUILT_DIR/share"
    install -d -m 755 "$PREBUILT_DIR/bin" \
                      "$PREBUILT_DIR/lib/cz-unleashed" \
                      "$PREBUILT_DIR/share/doc/cz-unleashed" \
                      "$PREBUILT_DIR/share/czctl/assets" \
                      "$PREBUILT_DIR/share/czctl/apps" \
                      "$PREBUILT_DIR/share/czctl/payloads"
fi

for pair in "${BIN_MAP[@]}"; do
    src_bin="${pair%%:*}"
    dst_name="${pair##*:}"
    tmp=$(mktemp "$PREBUILT_DIR/bin/.stage.XXXXXX")
    install -m 755 "$src_bin" "$tmp"
    if command -v "$STRIP_ARM" >/dev/null 2>&1; then
        "$STRIP_ARM" --strip-unneeded "$tmp"
    fi
    mv -fT "$tmp" "$PREBUILT_DIR/bin/$dst_name"
done
if [[ -z "$ONLY" || "$ONLY" == cz-deck ]]; then
    ln -sfn cz-deck "$PREBUILT_DIR/bin/kali-usb-deck"
fi

if [[ -z "$ONLY" ]]; then
    install -m 755 "$UNLEASHED_SRC/packaging/cz-unleashed" "$PREBUILT_DIR/bin/cz-unleashed"
    install -m 755 "$REPO_ROOT/scripts/zmx.wrapper" "$PREBUILT_DIR/bin/zmx"
    install -m 755 "$DECK_SRC/apps/cz-jack/helper/cz-jack-guard" "$PREBUILT_DIR/bin/cz-jack-guard"
    install -m 755 "$UNLEASHED_SRC/target/${TARGET_PREFIX}release/panel" "$PREBUILT_DIR/lib/cz-unleashed/panel"
    install -m 755 "$UNLEASHED_CACHE/prebuilt/qemu-system-arm" "$PREBUILT_DIR/lib/cz-unleashed/qemu-system-arm"
    if command -v "$STRIP_ARM" >/dev/null 2>&1; then
        "$STRIP_ARM" --strip-unneeded \
            "$PREBUILT_DIR/lib/cz-unleashed/panel" \
            "$PREBUILT_DIR/lib/cz-unleashed/qemu-system-arm"
    fi
    for doc_f in "$UNLEASHED_CACHE/prebuilt/doc/"*; do
        [[ -f "$doc_f" ]] && install -m 644 "$doc_f" "$PREBUILT_DIR/share/doc/cz-unleashed/$(basename "$doc_f")"
    done
    if [[ -f "$UNLEASHED_SRC/THIRD-PARTY-LICENSES.md" ]]; then
        install -m 644 "$UNLEASHED_SRC/THIRD-PARTY-LICENSES.md" "$PREBUILT_DIR/share/doc/cz-unleashed/THIRD-PARTY-LICENSES.md"
    fi
    if [[ -f "$REPO_ROOT/docs/flipper-zero-unleashed.md" ]]; then
        install -m 644 "$REPO_ROOT/docs/flipper-zero-unleashed.md" "$PREBUILT_DIR/share/doc/cz-unleashed/README.md"
    fi

    # Compatibility symlinks for existing .fap.sh bundles and AppRun scripts
    ln -sfn czctl "$PREBUILT_DIR/bin/flipctl"
    ln -sfn cz-term "$PREBUILT_DIR/bin/cz-flipper-term"
    ln -sfn czctl "$PREBUILT_DIR/share/flipctl"
    for deck_app in cz-nfc cz-subghz cz-wardrive cz-loramon cz-mesh cz-probe cz-radio; do
        ln -sfn cz-deck "$PREBUILT_DIR/bin/$deck_app"
    done
    for tool in cz-boot-config cz-flipper-gadget cz-ota cz-share cz-stealth cz-tunnel cz-usb-gadget cz-vault; do
        ln -sfn cz-sys "$PREBUILT_DIR/bin/$tool"
    done

    if [[ -d "$REPO_ROOT/overlays/apps" ]]; then
        rm -rf "$PREBUILT_DIR/share/czctl/apps"
        mkdir -p "$PREBUILT_DIR/share/czctl/apps"
        cp -a "$REPO_ROOT/overlays/apps/." "$PREBUILT_DIR/share/czctl/apps/"
        find "$PREBUILT_DIR/share/czctl/apps" -type f -name '*.fap.sh' -exec chmod 0755 {} +
    fi
    if [[ -d "$REPO_ROOT/overlays/payloads" ]]; then
        for f in "$REPO_ROOT/overlays/payloads/"*; do
            [[ -f "$f" ]] && install -m 644 "$f" "$PREBUILT_DIR/share/czctl/payloads/"
        done
    fi
fi
if [[ ( -z "$ONLY" || "$ONLY" == czctl ) && -d "$SHELL_SRC/crates/flipper-ui/src/remote" ]]; then
    rm -rf "$PREBUILT_DIR/share/czctl/assets/remote"
    install -d -m 755 "$PREBUILT_DIR/share/czctl/assets"
    cp -a "$SHELL_SRC/crates/flipper-ui/src/remote" "$PREBUILT_DIR/share/czctl/assets/remote"
    rm -f "$PREBUILT_DIR/share/czctl/assets/remote/"*.rs
    find "$PREBUILT_DIR/share/czctl/assets/remote" -type d -exec chmod 755 {} +
    find "$PREBUILT_DIR/share/czctl/assets/remote" -type f -exec chmod 644 {} +
fi
if [[ "$INPUTS" != "$("$SCRIPT_DIR/cz-shell-inputs.sh")" ]]; then
    echo "ERROR: Build inputs changed during staging. Run the build again." >&2
    exit 1
fi
printf '%s\n' "$AUDIT_PASSED" > "$AUDIT_RECORD"
printf '%s\n' "$PROFILE" > "$PREBUILT_DIR/.profile"
if [[ -z "$ONLY" ]]; then
    shell_payload_hash "$PREBUILT_DIR" > "$PREBUILT_DIR/.payload.sha256"
    printf '%s\n' "$INPUTS" > "$PREBUILT_DIR/.inputs.sha256"
fi
timing "staging"
