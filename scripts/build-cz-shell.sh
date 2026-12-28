#!/usr/bin/env bash
# build-cz-shell.sh — Build & stage Cortex-A53 ARM64 `czctl` (with `flipctl` symlink),
# unified `kali-usb-deck` (5 Wayland apps), and `cz-term` (`cz-flipper-term`)
# for M5Stack CardputerZero (Kali Dark 320x170 RGB565 + :8899 Web KVM).
#
# Enforces `-C target-cpu=cortex-a53` (ARMv8.0-A) and `-march=armv8-a+crc` plus an
# automated `objdump -d` gate rejecting any unguarded ARMv8.1+ LSE atomic instructions
# (`ldadd`, `ldclr`, `ldeor`, `ldset`, `swp`, `cas`) that would SIGILL on BCM2837/RP3A0.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SHELL_SRC="$REPO_ROOT/shell"
PREBUILT_DIR="${PREBUILT_SHELL_DIR:-$REPO_ROOT/work/prebuilt-shell}"

HOST_ARCH="$(uname -m)"
CARGO_TARGET_ARGS=()
RELEASE_SUBDIR="release"
CXX_ARM="g++"
OBJDUMP_ARM="objdump"
STRIP_ARM="strip"

if [[ "$HOST_ARCH" != "aarch64" ]]; then
    CARGO_TARGET_ARGS=(--target aarch64-unknown-linux-gnu)
    RELEASE_SUBDIR="aarch64-unknown-linux-gnu/release"
    CXX_ARM="aarch64-linux-gnu-g++"
    OBJDUMP_ARM="aarch64-linux-gnu-objdump"
    STRIP_ARM="aarch64-linux-gnu-strip"
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="aarch64-linux-gnu-gcc"
    export CC_aarch64_unknown_linux_gnu="aarch64-linux-gnu-gcc"
    export CXX_aarch64_unknown_linux_gnu="aarch64-linux-gnu-g++"
fi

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
    for bin in "${AUDIT_BINS[@]}" "$AUDIT_OV"; do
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
    echo "[3/4] No unguarded ARMv8.1+ LSE atomics ($checked of $((${#AUDIT_BINS[@]} + 1)) binaries changed since the last check)"
}

INPUTS="$("$SCRIPT_DIR/cz-shell-inputs.sh")"

echo "[1/4] Checking token & panel-dimension guardrails (shell/ci/no-raw-colours.sh) ..."
sh "$SHELL_SRC/ci/no-raw-colours.sh"

echo "[2/4] Compiling czctl, kali-usb-deck, cz-term, Deck Suite & Flipper Zero Unleashed for Cortex-A53 ..."
(
    cd "$SHELL_SRC"
    CARGO_PROFILE_RELEASE_DEBUG=0 \
    CFLAGS="${CFLAGS:-} -march=armv8-a+crc" \
    CXXFLAGS="${CXXFLAGS:-} -march=armv8-a+crc" \
    RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=cortex-a53 -C target-feature=-lse,-aes,-sha2,-sha3,-sm4,+crc" \
        cargo build --release --locked "${CARGO_TARGET_ARGS[@]}" \
            -p flipctl --features flipctl/device,flipctl/slint,flipctl/remote,flipctl/wayland \
            -p kali-usb-deck \
            -p cz-term
)

DECK_SRC="$REPO_ROOT/deck"
(
    cd "$DECK_SRC"
    export CARGO_PROFILE_RELEASE_DEBUG=0
    export CFLAGS="${CFLAGS:-} -march=armv8-a+crc" CXXFLAGS="${CXXFLAGS:-} -march=armv8-a+crc"
    export RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=cortex-a53 -C target-feature=-lse,-aes,-sha2,-sha3,-sm4,+crc"
    cargo build --release --locked "${CARGO_TARGET_ARGS[@]}" -p cz-deck -p cz-cap -p cz-timesync -p cz-mesh-pipe
    # Many small tools in one program: full LTO makes it a sixth smaller, and "z" a tenth more.
    CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_OPT_LEVEL=z cargo build --release --locked "${CARGO_TARGET_ARGS[@]}" -p cz-sys
)

UNLEASHED_SRC="$REPO_ROOT/emulation/cz-unleashed"
UNLEASHED_CACHE="${CZ_UNLEASHED_CACHE_DIR:-$REPO_ROOT/cache/unleashed}"
(
    cd "$UNLEASHED_SRC"
    CARGO_PROFILE_RELEASE_DEBUG=0 \
    RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=cortex-a53 -C target-feature=-lse,-aes,-sha2,-sha3,-sm4,+crc -C link-arg=-Wl,-z,relro,-z,now" \
        cargo build --release --locked "${CARGO_TARGET_ARGS[@]}"
)
CZ_UNLEASHED_CACHE_DIR="$UNLEASHED_CACHE" "$UNLEASHED_SRC/tools/build-qemu.sh" "$UNLEASHED_CACHE/prebuilt"

mkdir -p "$SHELL_SRC/target/$RELEASE_SUBDIR"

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
    "$CXX_ARM" -std=c++20 -O2 -Wall -Wextra -Werror -march=armv8-a+crc -mno-outline-atomics \
        -I"$RPI_CAM_WORK/sysroot/usr/include/libcamera" \
        "$REPO_ROOT/src/$CAM_BIN.cpp" \
        -L"$RPI_CAM_WORK/sysroot/usr/lib/aarch64-linux-gnu" \
        -Wl,--disable-new-dtags \
        -Wl,-rpath,/opt/rpi-libcamera/usr/lib/aarch64-linux-gnu \
        -Wl,--allow-shlib-undefined \
        -lcamera -lcamera-base -ldl -pthread \
        -o "$SHELL_SRC/target/$RELEASE_SUBDIR/$CAM_BIN"
done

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
cp -a "$OV_WORK_DIR/root/usr/bin/ov" "$SHELL_SRC/target/$RELEASE_SUBDIR/ov"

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
cp -a "$HEV_BIN_PATH" "$SHELL_SRC/target/$RELEASE_SUBDIR/hev-socks5-tunnel"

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
tar -xzOf "$ZMX_TAR_PATH" zmx > "$SHELL_SRC/target/$RELEASE_SUBDIR/zmx.real"
chmod 0755 "$SHELL_SRC/target/$RELEASE_SUBDIR/zmx.real"

BIN_MAP=(
    "$SHELL_SRC/target/$RELEASE_SUBDIR/flipctl:czctl"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/kali-usb-deck:kali-usb-deck"
    "$DECK_SRC/target/$RELEASE_SUBDIR/cz-deck:cz-deck"
    "$DECK_SRC/target/$RELEASE_SUBDIR/cz-cap:cz-cap"
    "$DECK_SRC/target/$RELEASE_SUBDIR/cz-sys:cz-sys"
    "$DECK_SRC/target/$RELEASE_SUBDIR/cz-wardrive-mon:cz-wardrive-mon"
    "$DECK_SRC/target/$RELEASE_SUBDIR/cz-timesync:cz-timesync"
    "$DECK_SRC/target/$RELEASE_SUBDIR/cz-mesh-pipe:cz-mesh-pipe"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/cz-term:cz-term"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/cz-qr-scan:cz-qr-scan"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/cz-camera-engine:cz-camera-engine"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/ov:ov"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/hev-socks5-tunnel:hev-socks5-tunnel"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/zmx.real:zmx.real"
)

AUDIT_BINS=(
    "$SHELL_SRC/target/$RELEASE_SUBDIR/flipctl"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/kali-usb-deck"
    "$DECK_SRC/target/$RELEASE_SUBDIR/cz-deck"
    "$DECK_SRC/target/$RELEASE_SUBDIR/cz-cap"
    "$DECK_SRC/target/$RELEASE_SUBDIR/cz-sys"
    "$DECK_SRC/target/$RELEASE_SUBDIR/cz-wardrive-mon"
    "$DECK_SRC/target/$RELEASE_SUBDIR/cz-timesync"
    "$DECK_SRC/target/$RELEASE_SUBDIR/cz-mesh-pipe"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/cz-term"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/cz-qr-scan"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/cz-camera-engine"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/hev-socks5-tunnel"
    "$SHELL_SRC/target/$RELEASE_SUBDIR/zmx.real"
    "$UNLEASHED_SRC/target/$RELEASE_SUBDIR/panel"
    "$UNLEASHED_CACHE/prebuilt/qemu-system-arm"
)
AUDIT_OV="$SHELL_SRC/target/$RELEASE_SUBDIR/ov"
AUDIT_RECORD="$PREBUILT_DIR/.lse-audit.sha256"

for BIN in "${AUDIT_BINS[@]}"; do
    if [[ ! -x "$BIN" ]]; then
        echo "ERROR: Expected release binary not found at $BIN" >&2
        exit 1
    fi
done

audit_binaries

echo "[4/4] Staging prebuilt Cortex-A53 binaries & assets into $PREBUILT_DIR ..."
rm -rf "$PREBUILT_DIR"
install -d -m 755 "$PREBUILT_DIR/bin" \
                  "$PREBUILT_DIR/lib/cz-unleashed" \
                  "$PREBUILT_DIR/share/doc/cz-unleashed" \
                  "$PREBUILT_DIR/share/czctl/assets" \
                  "$PREBUILT_DIR/share/czctl/apps" \
                  "$PREBUILT_DIR/share/czctl/payloads"

for pair in "${BIN_MAP[@]}"; do
    src_bin="${pair%%:*}"
    dst_name="${pair##*:}"
    cp -a "$src_bin" "$PREBUILT_DIR/bin/$dst_name"
    if command -v "$STRIP_ARM" >/dev/null 2>&1; then
        "$STRIP_ARM" --strip-unneeded "$PREBUILT_DIR/bin/$dst_name"
    fi
done

install -m 755 "$UNLEASHED_SRC/packaging/cz-unleashed" "$PREBUILT_DIR/bin/cz-unleashed"
install -m 755 "$REPO_ROOT/scripts/zmx.wrapper" "$PREBUILT_DIR/bin/zmx"
install -m 755 "$DECK_SRC/apps/cz-jack/helper/cz-jack-guard" "$PREBUILT_DIR/bin/cz-jack-guard"
install -m 755 "$UNLEASHED_SRC/target/$RELEASE_SUBDIR/panel" "$PREBUILT_DIR/lib/cz-unleashed/panel"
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

cp -a "$SHELL_SRC/crates/flipper-ui/src/remote" "$PREBUILT_DIR/share/czctl/assets/remote"
rm -f "$PREBUILT_DIR/share/czctl/assets/remote/"*.rs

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

if [[ "$INPUTS" != "$("$SCRIPT_DIR/cz-shell-inputs.sh")" ]]; then
    echo "ERROR: Build inputs changed during staging. Run the build again." >&2
    exit 1
fi
printf '%s\n' "$AUDIT_PASSED" > "$AUDIT_RECORD"
printf '%s\n' "$INPUTS" > "$PREBUILT_DIR/.inputs.sha256"

echo "[+] Staged Cortex-A53 binaries:"
for pair in "${BIN_MAP[@]}"; do
    b="${pair##*:}"
    echo "    - $PREBUILT_DIR/bin/$b ($(du -h "$PREBUILT_DIR/bin/$b" | awk '{print $1}'))"
done
echo "    - $PREBUILT_DIR/lib/cz-unleashed/panel ($(du -h "$PREBUILT_DIR/lib/cz-unleashed/panel" | awk '{print $1}'))"
echo "    - $PREBUILT_DIR/lib/cz-unleashed/qemu-system-arm ($(du -h "$PREBUILT_DIR/lib/cz-unleashed/qemu-system-arm" | awk '{print $1}'))"
