#!/usr/bin/env bash
# build-ota-bundle.sh - Build & sign ARM64 Cortex-A53 OTA bundle for CardputerZero
#
# Produces in $OUT_DIR (default: output/ota):
#   - kali-cz-ota-<version>-arm64.tar.xz    (a few dozen MB, solid xz archive)
#   - kali-cz-ota-<version>-arm64.tar.xz.sha256
#   - ota-manifest.json
#   - ota-manifest.json.sig                 (when OTA_SIGNING_KEY or OTA_SIGNING_KEY_FILE is set)

set -euo pipefail
umask 022

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
PREBUILT_DIR="${PREBUILT_SHELL_DIR:-$REPO_ROOT/work/prebuilt-shell}"
KMOD_DIR="${PREBUILT_KMOD_DIR:-$REPO_ROOT/work/prebuilt-kmod}"
OUT_DIR="${OUT_DIR:-$REPO_ROOT/output/ota}"
PUBKEY_FILE="$REPO_ROOT/overlays/ota/ota-pub.pem"
source "$SCRIPT_DIR/lib/timing.sh"
source "$SCRIPT_DIR/lib/release-shell.sh"
source "$SCRIPT_DIR/lib/drivers.sh"
source "$SCRIPT_DIR/lib/stock-configs.sh"

FAST_XZ="${OTA_FAST_XZ:-0}"
REBUILD=0
for arg in "$@"; do
    case "$arg" in
        --fast-xz) FAST_XZ=1 ;;
        --rebuild) REBUILD=1 ;;
        -h|--help)
            sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'
            echo "Options: --rebuild, --fast-xz (unsigned development versions only)"
            exit 0
            ;;
        *) echo "Unknown argument: $arg" >&2; exit 1 ;;
    esac
done

OTA_REPO="${OTA_REPO:-on-my-machine-works/kali-on-cardputerzero}"
OTA_VERSION="${OTA_VERSION:-v$(date -u +%Y.%m.%d)}"
if [[ "$FAST_XZ" == 1 ]]; then
    if ! development_version "$OTA_VERSION" || [[ -n "${OTA_SIGNING_KEY:-}${OTA_SIGNING_KEY_FILE:-}" ]]; then
        echo "ERROR: --fast-xz requires an unsigned development version (e.g. OTA_VERSION=dev-local)" >&2
        exit 1
    fi
    OTA_CHANNEL=nightly
fi
OTA_COMMIT="${OTA_COMMIT:-$(git -C "$REPO_ROOT" rev-parse --short=7 HEAD 2>/dev/null || echo unknown)}"
OTA_BUILD_DATE="${OTA_BUILD_DATE:-$(date -u +%Y-%m-%dT%H:%M:%SZ)}"
OTA_IMAGE_EPOCH="${OTA_IMAGE_EPOCH:-1}"
OTA_KERNEL_ABI="${OTA_KERNEL_ABI:-$(python3 -c 'import json; print(json.load(open("'"$REPO_ROOT/upstream.lock.json"'"))["kernel"]["kver"])' 2>/dev/null || echo 6.18.39+rpt-rpi-v8)}"

if [[ -z "${OTA_CHANNEL:-}" ]]; then
    if [[ "$OTA_VERSION" == weekly-* || "$OTA_VERSION" == nightly-* ]]; then
        OTA_CHANNEL="nightly"
    else
        OTA_CHANNEL="release"
    fi
fi
OTA_BRANCH="release"
[[ "$OTA_CHANNEL" == "nightly" ]] && OTA_BRANCH="dev"

if [[ -z "${OTA_BUILD_NUM:-}" ]]; then
    # UTC Unix epoch seconds (strictly monotonic u32 until year 2106 across all tag formats)
    OTA_BUILD_NUM="$(date -u +%s)"
fi

ARCHIVE_NAME="kali-cz-ota-${OTA_VERSION}-arm64.tar.xz"
OTA_DOWNLOAD_URL="${OTA_DOWNLOAD_URL:-https://github.com/${OTA_REPO}/releases/download/${OTA_VERSION}/${ARCHIVE_NAME}}"

for m in "${BOARD_DRIVERS[@]}"; do
    check_driver "$KMOD_DIR/$OTA_KERNEL_ABI/$m.ko" "$OTA_KERNEL_ABI"
done
POWERFAIL_VERSION="$(powerfail_version "$REPO_ROOT/src/powerfail_suo.c")"
check_driver "$KMOD_DIR/$OTA_KERNEL_ABI/powerfail_suo.ko" "$OTA_KERNEL_ABI" "$POWERFAIL_VERSION"

if (( REBUILD )) || [[ ! -d "$PREBUILT_DIR" ]]; then
    PREBUILT_SHELL_DIR="$PREBUILT_DIR" "$REPO_ROOT/scripts/build-cz-shell.sh"
fi
verify_release_shell "$PREBUILT_DIR" "$SCRIPT_DIR" "$OTA_VERSION"
timing "drivers and release shell"

CAM_CACHE_DIR="$REPO_ROOT/cache/camera"
WANT_CAM_DEB="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(next(a["locked"]["filename"] for a in d["apps"] if a["slug"]=="camera"))' "$REPO_ROOT/upstream.lock.json")"
if [[ -f "$REPO_ROOT/work/resolved-lock.json" && "$REPO_ROOT/work/resolved-lock.json" -nt "$REPO_ROOT/upstream.lock.json" ]]; then
    WANT_CAM_DEB="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(next(a["locked"]["filename"] for a in d["apps"] if a["slug"]=="camera"))' "$REPO_ROOT/work/resolved-lock.json")"
fi
need_cam_resolve=0
for req_glob in "libcamera0.*" "libcamera-ipa_*" "libpisp1_*" "libtensorflow-lite*" "libabsl*" "libcpuinfo*" "libfarmhash*"; do
    compgen -G "$CAM_CACHE_DIR/$req_glob.deb" >/dev/null || need_cam_resolve=1
done
[[ -f "$REPO_ROOT/cache/apps/active/$WANT_CAM_DEB" || -f "$REPO_ROOT/cache/apps/locked/$WANT_CAM_DEB" ]] || need_cam_resolve=1
if (( need_cam_resolve )); then
    python3 "$REPO_ROOT/scripts/resolve-upstream.py" resolve-camera \
        --lock-file "$REPO_ROOT/upstream.lock.json" \
        --cache-dir "$REPO_ROOT/cache"
fi
CAMERA_APP_DEB="$REPO_ROOT/cache/apps/active/$WANT_CAM_DEB"
[[ -f "$CAMERA_APP_DEB" ]] || CAMERA_APP_DEB="$REPO_ROOT/cache/apps/locked/$WANT_CAM_DEB"
[[ -f "$CAMERA_APP_DEB" ]] || { echo "ERROR: Camera app .deb ($WANT_CAM_DEB) missing in cache/apps" >&2; exit 1; }

DESKTOP_OTA_CACHE="$REPO_ROOT/cache/desktop-ota"
mkdir -p "$DESKTOP_OTA_CACHE"
need_desktop_debs=0
for dpkg_name in seatd swaybg grim wl-clipboard earlyoom libzbar0t64 libturbojpeg0 libsndfile1 pipewire-bin alsa-utils \
                 libnftables1 nftables wireguard-tools libproxychains4 proxychains4 libevent-core-2.1-7t64 redsocks \
                 libcryptsetup12 cryptsetup-bin tio microsocks wget; do
    compgen -G "$DESKTOP_OTA_CACHE/${dpkg_name}_*.deb" >/dev/null || need_desktop_debs=1
done
if (( need_desktop_debs )); then
    echo "[+] Resolving offline Sway & cz-tunnel core transition .debs into $DESKTOP_OTA_CACHE ..."
    python3 - "$DESKTOP_OTA_CACHE" <<'PY'
import gzip
import hashlib
import os
import sys
import urllib.request

out_dir = sys.argv[1]
want = {
    "seatd",
    "swaybg",
    "grim",
    "wl-clipboard",
    "earlyoom",
    "libzbar0t64",
    "libturbojpeg0",
    "libsndfile1",
    "pipewire-bin",
    "alsa-utils",
    "libnftables1",
    "nftables",
    "wireguard-tools",
    "libproxychains4",
    "proxychains4",
    "libevent-core-2.1-7t64",
    "redsocks",
    "libcryptsetup12",
    "cryptsetup-bin",
    "tio",
    "microsocks",
    "wget",
}
mirror = "https://http.kali.org/kali"
idx_url = f"{mirror}/dists/kali-rolling/main/binary-arm64/Packages.gz"

found = {}
req = urllib.request.Request(idx_url, headers={"User-Agent": "cz-ota-builder/1.0"})
with urllib.request.urlopen(req, timeout=45) as resp:
    with gzip.GzipFile(fileobj=resp) as gz:
        pkg = fname = sha = ""
        for raw in gz:
            line = raw.decode("utf-8", "replace").rstrip("\r\n")
            if not line:
                if pkg in want and fname and sha:
                    found[pkg] = (fname, sha)
                    if len(found) == len(want):
                        break
                pkg = fname = sha = ""
            elif line.startswith("Package: "):
                pkg = line[9:].strip()
            elif line.startswith("Filename: "):
                fname = line[10:].strip()
            elif line.startswith("SHA256: "):
                sha = line[8:].strip()
        if pkg in want and fname and sha and pkg not in found:
            found[pkg] = (fname, sha)

missing = sorted(want - set(found))
if missing:
    raise SystemExit(f"ERROR: Could not locate packages in Kali arm64 index: {missing}")

for pkg, (rel_url, exp_sha) in sorted(found.items()):
    dest = os.path.join(out_dir, os.path.basename(rel_url))
    if os.path.isfile(dest):
        got = hashlib.sha256(open(dest, "rb").read()).hexdigest()
        if got.lower() == exp_sha.lower():
            continue
    dreq = urllib.request.Request(f"{mirror}/{rel_url}", headers={"User-Agent": "cz-ota-builder/1.0"})
    with urllib.request.urlopen(dreq, timeout=45) as dresp:
        data = dresp.read()
    got = hashlib.sha256(data).hexdigest()
    if got.lower() != exp_sha.lower():
        raise SystemExit(f"ERROR: SHA256 mismatch for {pkg}: {got} != {exp_sha}")
    for old in os.listdir(out_dir):
        if old.startswith(f"{pkg}_") and old.endswith(".deb"):
            os.unlink(os.path.join(out_dir, old))
    with open(dest, "wb") as f:
        f.write(data)
PY
fi

HOST_ARCH="$(uname -m)"
CC_ARM="gcc"
STRIP_ARM="strip"
OBJDUMP_ARM="objdump"
if [[ "$HOST_ARCH" != "aarch64" ]]; then
    CC_ARM="aarch64-linux-gnu-gcc"
    STRIP_ARM="aarch64-linux-gnu-strip"
    OBJDUMP_ARM="aarch64-linux-gnu-objdump"
fi

STAGE_TMP="$(mktemp -d)"
trap 'rm -rf "$STAGE_TMP"' EXIT
PAYLOAD="$STAGE_TMP/payload"
CSRC="$STAGE_TMP/c-src"

mkdir -p "$PAYLOAD/usr/bin" \
         "$PAYLOAD/usr/local/bin" \
         "$PAYLOAD/usr/lib/cz-kali" \
         "$PAYLOAD/usr/lib/cz-unleashed" \
         "$PAYLOAD/usr/share/doc/czctl" \
         "$PAYLOAD/usr/share/doc/cz-unleashed" \
         "$PAYLOAD/usr/share/applications" \
         "$PAYLOAD/usr/share/czctl/assets" \
         "$PAYLOAD/usr/share/czctl/apps" \
         "$PAYLOAD/usr/share/czctl/payloads" \
         "$PAYLOAD/usr/share/czctl/ota-tools/desktop-debs" \
         "$PAYLOAD/usr/share/czctl/desktop" \
         "$PAYLOAD/usr/share/czctl/ov" \
         "$PAYLOAD/usr/share/czctl/tealdeer" \
         "$PAYLOAD/usr/share/czctl/chawan" \
         "$PAYLOAD/etc/czctl" \
         "$PAYLOAD/etc/skel/.config/sway" \
         "$PAYLOAD/etc/skel/.config/foot" \
         "$PAYLOAD/etc/skel/.config/fuzzel" \
         "$PAYLOAD/etc/skel/.config/chawan" \
         "$PAYLOAD/etc/default" \
         "$PAYLOAD/etc/sudoers.d" \
         "$PAYLOAD/etc/umtprd" \
         "$PAYLOAD/etc/systemd/system" \
         "$PAYLOAD/etc/udev/rules.d" \
         "$PAYLOAD/usr/lib/NetworkManager/conf.d" \
         "$PAYLOAD/usr/lib/sysctl.d" \
         "$PAYLOAD/usr/lib/systemd/journald.conf.d" \
         "$PAYLOAD/usr/lib/modules-load.d" \
         "$CSRC"

timing "dependencies"
echo "[1/4] Compiling ARMv8.0 Cortex-A53 C framebuffer utilities & shim ..."
cp "$REPO_ROOT/src/Makefile" \
   "$REPO_ROOT/src/libcz_fb_lcd.c" \
   "$REPO_ROOT/src/libcz_mtp_gate.c" \
   "$REPO_ROOT/src/cz-splash.c" \
   "$CSRC/"

make -C "$CSRC" CC="$CC_ARM" DESTDIR="$PAYLOAD" install >/dev/null
"$STRIP_ARM" --strip-unneeded \
    "$PAYLOAD/usr/lib/cz-kali/libcz_fb_lcd.so" \
    "$PAYLOAD/usr/lib/cz-kali/libcz_mtp_gate.so" \
    "$PAYLOAD/usr/bin/cz-splash"
python3 "$SCRIPT_DIR/ci/check_erratum_843419.py" "$PAYLOAD/usr/lib/cz-kali" "$PAYLOAD/usr/bin/cz-splash"

timing "native helpers"
echo "[2/4] Staging Cortex-A53 binaries, apps, scripts & configs ..."
for sb in czctl cz-deck cz-cap cz-sys cz-wardrive-mon cz-timesync cz-mesh-pipe cz-term cz-qr-scan cz-camera-engine cz-unleashed cz-jack-guard ov hev-socks5-tunnel zmx zmx.real; do
    install -m 755 "$PREBUILT_DIR/bin/$sb" "$PAYLOAD/usr/bin/$sb"
    [[ "$sb" == cz-* ]] && ln -sfn "../../bin/$sb" "$PAYLOAD/usr/local/bin/$sb"
done
for tool in cz-boot-config cz-flipper-gadget cz-ota cz-share cz-stealth cz-tunnel cz-usb-gadget cz-vault; do
    ln -sfn cz-sys "$PAYLOAD/usr/bin/$tool"
    ln -sfn "../../bin/$tool" "$PAYLOAD/usr/local/bin/$tool"
done
install -m 755 "$PREBUILT_DIR/lib/cz-unleashed/panel" "$PAYLOAD/usr/lib/cz-unleashed/panel"
install -m 755 "$PREBUILT_DIR/lib/cz-unleashed/qemu-system-arm" "$PAYLOAD/usr/lib/cz-unleashed/qemu-system-arm"
for udoc in "$PREBUILT_DIR/share/doc/cz-unleashed/"*; do
    [[ -f "$udoc" ]] && install -m 644 "$udoc" "$PAYLOAD/usr/share/doc/cz-unleashed/$(basename "$udoc")"
done
[[ -f "$REPO_ROOT/docs/flipper-zero-unleashed.md" ]] && \
    install -m 644 "$REPO_ROOT/docs/flipper-zero-unleashed.md" "$PAYLOAD/usr/share/doc/cz-unleashed/README.md"
ln -sfn czctl "$PAYLOAD/usr/bin/flipctl"
ln -sfn cz-deck "$PAYLOAD/usr/bin/kali-usb-deck"
ln -sfn cz-term "$PAYLOAD/usr/bin/cz-flipper-term"
ln -sfn ../../bin/cz-flipper-term "$PAYLOAD/usr/local/bin/"
for deck_app in cz-nfc cz-subghz cz-wardrive cz-loramon cz-mesh cz-probe cz-radio; do
    ln -sfn cz-deck "$PAYLOAD/usr/bin/$deck_app"
    ln -sfn "../../bin/$deck_app" "$PAYLOAD/usr/local/bin/$deck_app"
done

install -m 440 "$REPO_ROOT/overlays/etc/sudoers.d/czctl-helpers" "$PAYLOAD/etc/sudoers.d/czctl-helpers"
for s in cz-kali-menu cz-kali-pkgs cz-badusb \
         cz-ui-mode cz-hw-status cz-hdmi-hotplug cz-desktop-session cz-desktop-ctl \
         cz-desktop-bar cz-desktop-deps cz-tiling-tutorial gen-kali-wallpaper.py \
         px cz-cap-uart cz-ov cz-term80 cz-keyboard-layout cz-browser cz-pkg \
         cz-camera cz-session cz-nfc-cli cz-board cz-boot-status cz-harden; do
    install -m 755 "$REPO_ROOT/scripts/$s" "$PAYLOAD/usr/bin/$s"
    ln -sfn "../../bin/$s" "$PAYLOAD/usr/local/bin/$s"
done
install -d -m 755 "$PAYLOAD/usr/share/czctl/board"
for s in cz-v3-keys cz-v3-board cz-v3-headphones; do
    dtc -@ -q -I dts -O dtb -o "$PAYLOAD/usr/share/czctl/board/$s.dtbo" "$REPO_ROOT/overlays/boot/$s.dts"
done
install -m 755 "$REPO_ROOT/scripts/gpspipe" "$PAYLOAD/usr/local/bin/gpspipe"
install -m 755 "$REPO_ROOT/scripts/bench-cma-stress.sh" "$PAYLOAD/usr/local/bin/bench-cma-stress.sh"

for ddeb in "$DESKTOP_OTA_CACHE/"*.deb; do
    [[ -f "$ddeb" ]] && install -m 644 "$ddeb" "$PAYLOAD/usr/share/czctl/ota-tools/desktop-debs/$(basename "$ddeb")"
done

install -m 644 "$REPO_ROOT/overlays/desktop/sway-config" "$PAYLOAD/usr/share/czctl/desktop/sway-config"
install -m 644 "$REPO_ROOT/overlays/desktop/foot.ini" "$PAYLOAD/usr/share/czctl/desktop/foot.ini"
install -m 644 "$REPO_ROOT/overlays/desktop/fuzzel.ini" "$PAYLOAD/usr/share/czctl/desktop/fuzzel.ini"
install -m 644 "$REPO_ROOT/overlays/desktop/earlyoom.default" "$PAYLOAD/etc/default/earlyoom"
install -m 644 "$REPO_ROOT/overlays/desktop/cz-tiling-tutorial.desktop" "$PAYLOAD/usr/share/applications/cz-tiling-tutorial.desktop"
install -m 644 "$REPO_ROOT/overlays/rootfs/usr/share/czctl/assets/emblem-kali.png" \
    "$PAYLOAD/usr/share/czctl/assets/emblem-kali.png"
"$REPO_ROOT/scripts/install-notices.sh" "$PAYLOAD/usr/share/doc/czctl"
python3 "$REPO_ROOT/scripts/gen-kali-splash.py" \
    --emblem "$REPO_ROOT/overlays/rootfs/usr/share/czctl/assets/emblem-kali.png" \
    --bmp "$PAYLOAD/usr/share/czctl/assets/splash.bmp" \
    --rgb565 "$PAYLOAD/usr/share/czctl/assets/splash.rgb565"
chmod 644 "$PAYLOAD/usr/share/czctl/assets/splash.bmp" "$PAYLOAD/usr/share/czctl/assets/splash.rgb565"
python3 "$REPO_ROOT/scripts/gen-kali-wallpaper.py" \
    "$PAYLOAD/usr/share/czctl/assets/kali-sway-wallpaper.png" \
    "$PAYLOAD/usr/share/czctl/assets/startpage.html"

cp -a "$PREBUILT_DIR/share/czctl/assets/remote" "$PAYLOAD/usr/share/czctl/assets/remote"
cp -a "$PREBUILT_DIR/share/czctl/apps/." "$PAYLOAD/usr/share/czctl/apps/"
find "$PAYLOAD/usr/share/czctl/apps" -type f \( -name '*.fap.sh' -o -name '*.AppImage' \) -exec chmod 0755 {} +
install -m 644 "$REPO_ROOT/overlays/payloads/"* "$PAYLOAD/usr/share/czctl/payloads/"
install -m 644 "$PUBKEY_FILE" "$PAYLOAD/usr/share/czctl/ota-pub.pem"
ln -sfn czctl "$PAYLOAD/usr/share/flipctl"

install -m 755 "$REPO_ROOT/scripts/configure-kali-launcher.py" "$PAYLOAD/usr/share/czctl/ota-tools/configure-kali-launcher.py"
install -m 755 "$REPO_ROOT/scripts/gen-kali-splash.py" "$PAYLOAD/usr/share/czctl/ota-tools/gen-kali-splash.py"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/usr/lib/czctl/boot-layout.sh" "$PAYLOAD/usr/lib/czctl/boot-layout.sh"
install -D -m 755 "$REPO_ROOT/overlays/rootfs/etc/kernel/postinst.d/zz-cz-firmware-sync" "$PAYLOAD/etc/kernel/postinst.d/zz-cz-firmware-sync"
install -D -m 755 "$REPO_ROOT/overlays/rootfs/etc/initramfs/post-update.d/zz-cz-firmware-sync" "$PAYLOAD/etc/initramfs/post-update.d/zz-cz-firmware-sync"
install -m 644 "$REPO_ROOT/src/powerfail_suo.c" "$PAYLOAD/usr/share/czctl/ota-tools/powerfail_suo.c"

# The board drivers, as plain files: cz-ota backs up and restores them like any other.
# powerfail_suo.ko is not among them, update-powerfail-kmod.sh loads it without a restart.
mkdir -p "$PAYLOAD/usr/lib/modules/$OTA_KERNEL_ABI/extra" "$PAYLOAD/etc/modprobe.d" "$PAYLOAD/etc/udev/rules.d"
install -m 644 "$KMOD_DIR/$OTA_KERNEL_ABI/"*.ko "$PAYLOAD/usr/lib/modules/$OTA_KERNEL_ABI/extra/"
rm -f "$PAYLOAD/usr/lib/modules/$OTA_KERNEL_ABI/extra/powerfail_suo.ko"
install -m 644 "$KMOD_DIR/udev/"*.rules "$PAYLOAD/etc/udev/rules.d/"
install -D -m 644 "$KMOD_DIR/cardputerzero,st7789v_lcd.bin" "$PAYLOAD/usr/lib/firmware/cardputerzero,st7789v_lcd.bin"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/modprobe.d/cz-battery.conf" "$PAYLOAD/etc/modprobe.d/cz-battery.conf"

# Stage prebuilt powerfail_suo.ko & 150 ms DT overlay
install -D -m 644 "$KMOD_DIR/$OTA_KERNEL_ABI/powerfail_suo.ko" \
    "$PAYLOAD/usr/share/czctl/ota-tools/kmod/$OTA_KERNEL_ABI/powerfail_suo.ko"
if [[ -f "$KMOD_DIR/cardputerzero-v5-overlay.dtbo" ]]; then
    install -m 644 "$KMOD_DIR/cardputerzero-v5-overlay.dtbo" \
        "$PAYLOAD/usr/share/czctl/ota-tools/kmod/cardputerzero-v5-overlay.dtbo"
elif command -v dtc >/dev/null 2>&1 && command -v cpp >/dev/null 2>&1; then
    _dto_tar="$(ls "$REPO_ROOT/cache/src/m5stack-linux-dtoverlays-"*.tar.gz 2>/dev/null | head -n1 || true)"
    if [[ -n "$_dto_tar" && -f "$_dto_tar" ]]; then
        _dto_tmp="$STAGE_TMP/dto-v5"
        mkdir -p "$_dto_tmp"
        if tar -xzf "$_dto_tar" -O --wildcards '*/modules/CardputerZero/cardputerzero-v5-overlay.dts' 2>/dev/null \
           | sed 's/debounce-ms = <500>;/debounce-ms = <150>;/' > "$_dto_tmp/v5.dts" && [[ -s "$_dto_tmp/v5.dts" ]]; then
            cpp -nostdinc -undef -x assembler-with-cpp -DCONFIG_CARDPUTERO_V0_5=1 "$_dto_tmp/v5.dts" "$_dto_tmp/v5.dts.tmp"
            dtc -@ -I dts -O dtb -o "$PAYLOAD/usr/share/czctl/ota-tools/kmod/cardputerzero-v5-overlay.dtbo" "$_dto_tmp/v5.dts.tmp" 2>/dev/null || true
        fi
    fi
fi

cat > "$PAYLOAD/usr/share/czctl/ota-tools/update-powerfail-kmod.sh" <<'PFSCRIPT'
#!/usr/bin/env bash
# Installs & hot-loads the synchronous powerfail_suo.ko driver + 150 ms DT overlay:
#   --fast-or-bg : Applies prebuilt .ko synchronously in <0.5 s when matching running ABI,
#                  or launches a non-blocking background compile for same-ABI updates.
#   --compile    : Compiles powerfail_suo.ko from source against /usr/lib/modules/$KVER/build,
#                  verifying under cz-ota.lock that no rollback happened while compiling.
set -euo pipefail
umask 022

MODE="${1:---fast-or-bg}"
ROOT="${CZ_OTA_ROOT:-}"
ROOT="${ROOT%/}"
if [[ -n "$ROOT" && -n "${CZ_OTA_KERNEL_ABI:-}" ]]; then
    KVER="$CZ_OTA_KERNEL_ABI"
else
    KVER="$(uname -r)"
fi
SRC="${ROOT}/usr/share/czctl/ota-tools/powerfail_suo.c"
PREBUILT_DTBO="${ROOT}/usr/share/czctl/ota-tools/kmod/cardputerzero-v5-overlay.dtbo"
STAMP_FILE="${ROOT}/var/lib/cz-ota/powerfail_suo.sha256"
RELOAD_NOTES="${ROOT}/var/lib/cz-ota/postinstall.reloads"

[[ -f "$SRC" ]] || exit 0

BUNDLE_KVER=""
if [[ -f "${ROOT}/etc/cz-release" ]]; then
    BUNDLE_KVER="$(sed -nE 's/^CZ_KERNEL_ABI="?([^"]*)"?$/\1/p' "${ROOT}/etc/cz-release" | tail -n1)"
fi
if [[ -z "$BUNDLE_KVER" ]]; then
    for _ko in "${ROOT}/usr/share/czctl/ota-tools/kmod/"*/powerfail_suo.ko; do
        [[ -f "$_ko" ]] || continue
        BUNDLE_KVER="$(basename "$(dirname "$_ko")")"
        break
    done
fi
[[ -n "$BUNDLE_KVER" ]] || BUNDLE_KVER="$KVER"
SAME_ABI=0
[[ "$BUNDLE_KVER" == "$KVER" ]] && SAME_ABI=1

if [[ -f "${ROOT}/usr/lib/czctl/boot-layout.sh" ]]; then
    # shellcheck disable=SC1091
    source "${ROOT}/usr/lib/czctl/boot-layout.sh"
elif [[ -f /usr/lib/czctl/boot-layout.sh ]]; then
    # shellcheck disable=SC1091
    source /usr/lib/czctl/boot-layout.sh
fi
BOOT_LAYOUT_OK=0
if declare -F cz_resolve_boot_layout >/dev/null 2>&1 && cz_resolve_boot_layout "${ROOT:-/}"; then
    BOOT_LAYOUT_OK=1
fi

note_depmod_abi() {
    install -d -m 755 "${ROOT}/var/lib/cz-ota"
    printf 'DEPMOD_ABI=%s\n' "$1" >> "$RELOAD_NOTES"
}

# Fallback rollback snapshot when invoked by v0.15.0 host cz-ota before powerfail/manifest.tsv existed.
snapshot_powerfail_if_needed() {
    local rb_dir="${ROOT}/var/lib/cz-ota/rollback"
    [[ -f "$rb_dir/prev.tar.gz" && ! -f "$rb_dir/powerfail/manifest.tsv" ]] || return 0
    local pf_dir="$rb_dir/powerfail"
    install -d -m 755 "$pf_dir"
    local tracked_abi="$BUNDLE_KVER"
    local -a targets=()
    if (( SAME_ABI )); then
        tracked_abi="$KVER"
        targets+=("usr/lib/modules/${KVER}/extra/powerfail_suo.ko" "var/lib/cz-ota/powerfail_suo.sha256")
    else
        targets+=("usr/lib/modules/${BUNDLE_KVER}/extra/powerfail_suo.ko")
    fi
    targets+=(
        "usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/powerfail_suo.c"
        "usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/cardputerzero-v5-overlay.dts"
    )
    if (( BOOT_LAYOUT_OK )); then
        local ov_rel="${CZ_BOOT_OVERLAYS_DIR#"$ROOT"}"
        ov_rel="${ov_rel#/}"
        [[ -n "$ov_rel" ]] && targets+=("${ov_rel}/cardputerzero-v5-overlay.dtbo")
    fi
    local tmp_manifest="$pf_dir/.manifest.tsv.$$"
    {
        printf '# cz-ota-powerfail v1\n'
        printf 'abi\t%s\n' "$tracked_abi"
        local idx=0 rel full mode slot
        for rel in "${targets[@]}"; do
            full="${ROOT}/${rel}"
            if [[ -f "$full" && ! -L "$full" ]]; then
                mode="$(stat -c '%04a' "$full")"
                slot="slot-${idx}"
                cp -f "$full" "$pf_dir/$slot"
                chmod "$mode" "$pf_dir/$slot"
                printf 'present\t%s\t%s\t%s\n' "$mode" "$slot" "$rel"
            else
                printf 'absent\t0000\t-\t%s\n' "$rel"
            fi
            idx=$((idx + 1))
        done
    } > "$tmp_manifest"
    mv -f "$tmp_manifest" "$pf_dir/manifest.tsv"
}

stage_prebuilt_dtbo() {
    if (( BOOT_LAYOUT_OK )) && [[ -f "$PREBUILT_DTBO" && -d "$CZ_BOOT_OVERLAYS_DIR" && -w "$CZ_BOOT_OVERLAYS_DIR" ]]; then
        install -m 644 "$PREBUILT_DTBO" "$CZ_BOOT_OVERLAYS_DIR/cardputerzero-v5-overlay.dtbo" 2>/dev/null || true
        if [[ "${CZ_BOOT_MODE:-}" == "dualboot" ]]; then
            cz_ensure_kali_overlay_metadata "${ROOT:-/}" "$BUNDLE_KVER"
        fi
    fi
}

stage_dtoverlay_sources() {
    local dto_dir="${ROOT}/usr/src/m5stack-linux-dtoverlays/modules/CardputerZero"
    if [[ -d "$dto_dir" ]]; then
        install -m 644 "$SRC" "$dto_dir/powerfail_suo.c"
        if [[ -f "$dto_dir/cardputerzero-v5-overlay.dts" ]]; then
            sed -i 's/debounce-ms = <500>;/debounce-ms = <150>;/' \
                "$dto_dir/cardputerzero-v5-overlay.dts" 2>/dev/null || true
        fi
    fi
}

if [[ "$MODE" != "--compile" ]]; then
    snapshot_powerfail_if_needed
    install -d -m 755 "${ROOT}/var/lib/cz-ota"
    stage_dtoverlay_sources
    stage_prebuilt_dtbo
fi

if (( ! SAME_ABI )); then
    BUNDLE_PREBUILT_KO="${ROOT}/usr/share/czctl/ota-tools/kmod/${BUNDLE_KVER}/powerfail_suo.ko"
    if [[ "$MODE" != "--compile" && -f "$BUNDLE_PREBUILT_KO" && -d "${ROOT}/usr/lib/modules/${BUNDLE_KVER}" ]]; then
        vmagic="$(modinfo -F vermagic "$BUNDLE_PREBUILT_KO" 2>/dev/null || true)"
        want_version="$(sed -nE 's/^MODULE_VERSION\("([0-9]+)"\);$/\1/p' "$SRC")"
        if [[ "$vmagic" == "${BUNDLE_KVER} "* && "$(modinfo -F version "$BUNDLE_PREBUILT_KO" 2>/dev/null || true)" == "$want_version" ]]; then
            install -d -m 755 "${ROOT}/usr/lib/modules/${BUNDLE_KVER}/extra"
            install -m 644 "$BUNDLE_PREBUILT_KO" "${ROOT}/usr/lib/modules/${BUNDLE_KVER}/extra/powerfail_suo.ko"
            depmod -a "$BUNDLE_KVER" 2>/dev/null || true
            note_depmod_abi "$BUNDLE_KVER"
        fi
    fi
    exit 0
fi

PREBUILT_KO="${ROOT}/usr/share/czctl/ota-tools/kmod/${KVER}/powerfail_suo.ko"
install -d -m 755 "${ROOT}/var/lib/cz-ota" "${ROOT}/usr/lib/modules/${KVER}/extra"

src_only_sha="$(sha256sum "$SRC" | awk '{print $1}')"
want_sha="${src_only_sha}:${KVER}"
prev_sha="$(cat "$STAMP_FILE" 2>/dev/null || true)"
if [[ "$MODE" != "--compile" && "$want_sha" == "$prev_sha" ]]; then
    if [[ -e "${ROOT}/sys/module/powerfail_suo/parameters/off_time_ms" ]] || \
       [[ -n "$ROOT" && -f "${ROOT}/usr/lib/modules/${KVER}/extra/powerfail_suo.ko" ]]; then
        exit 0
    fi
fi

# 1. Fast path (<0.5 s): matching prebuilt .ko shipped in the signed OTA bundle
if [[ "$MODE" != "--compile" && -f "$PREBUILT_KO" ]]; then
    vmagic="$(modinfo -F vermagic "$PREBUILT_KO" 2>/dev/null || true)"
    want_version="$(sed -nE 's/^MODULE_VERSION\("([0-9]+)"\);$/\1/p' "$SRC")"
    if [[ "$vmagic" == "${KVER} "* && "$(modinfo -F version "$PREBUILT_KO" 2>/dev/null || true)" == "$want_version" ]]; then
        install -m 644 "$PREBUILT_KO" "${ROOT}/usr/lib/modules/${KVER}/extra/powerfail_suo.ko"
        depmod -a "$KVER" 2>/dev/null || true
        note_depmod_abi "$KVER"
        if [[ -z "$ROOT" ]]; then
            modprobe -r powerfail_suo 2>/dev/null || rmmod powerfail_suo 2>/dev/null || true
            modprobe powerfail_suo 2>/dev/null || true
        fi
        echo "$want_sha" > "$STAMP_FILE"
        exit 0
    fi
fi

rel_sha="$(sha256sum "${ROOT}/etc/cz-release" 2>/dev/null | awk '{print $1}' || true)"

# 2. Fallback path: compile against local kernel headers without blocking cz-ota UI commit
if [[ "$MODE" == "--fast-or-bg" ]]; then
    if [[ -z "$ROOT" ]] && command -v systemd-run >/dev/null 2>&1; then
        systemctl --no-ask-password reset-failed cz-powerfail-kmod.service 2>/dev/null || true
        systemd-run --no-ask-password --no-block --collect --unit=cz-powerfail-kmod \
            /usr/share/czctl/ota-tools/update-powerfail-kmod.sh --compile "$src_only_sha" "$rel_sha" >/dev/null 2>&1 || true
        exit 0
    fi
fi

expect_src_sha="${2:-$src_only_sha}"
expect_rel_sha="${3:-$rel_sha}"

[[ -d "${ROOT}/usr/lib/modules/${KVER}/build" ]] && command -v make >/dev/null 2>&1 || exit 0
if [[ -z "$ROOT" ]]; then
    for _t in gcc gcc-ar gcc-nm gcc-ranlib; do
        if command -v "aarch64-linux-gnu-${_t}" >/dev/null 2>&1 && [[ ! -e "/usr/bin/aarch64-linux-gnu-${_t}-14" ]]; then
            ln -sf "aarch64-linux-gnu-${_t}" "/usr/bin/aarch64-linux-gnu-${_t}-14" 2>/dev/null || true
        fi
    done
fi

tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT
cp "$SRC" "$tmp_dir/powerfail_suo.c"
printf 'obj-m += powerfail_suo.o\n' > "$tmp_dir/Makefile"
built_ko=0
if make -C "${ROOT}/usr/lib/modules/${KVER}/build" M="$tmp_dir" modules >/dev/null 2>&1 && [[ -f "$tmp_dir/powerfail_suo.ko" ]]; then
    built_ko=1
fi

install -d -m 755 "${ROOT}/run"
(
    if command -v flock >/dev/null 2>&1; then
        flock -w 120 9 || exit 0
    fi
    now_src_sha="$(sha256sum "$SRC" 2>/dev/null | awk '{print $1}' || true)"
    now_rel_sha="$(sha256sum "${ROOT}/etc/cz-release" 2>/dev/null | awk '{print $1}' || true)"
    commit_status="$(tr -d '\n' < "${ROOT}/run/cz-ota-commit.status" 2>/dev/null || true)"
    if [[ "$now_src_sha" != "$expect_src_sha" ]] || \
       [[ -n "$expect_rel_sha" && "$now_rel_sha" != "$expect_rel_sha" ]] || \
       [[ "$commit_status" == rolled_back* ]]; then
        exit 0
    fi
    if (( built_ko )); then
        install -m 644 "$tmp_dir/powerfail_suo.ko" "${ROOT}/usr/lib/modules/${KVER}/extra/powerfail_suo.ko"
        depmod -a "$KVER" 2>/dev/null || true
        if [[ -z "$ROOT" ]]; then
            modprobe -r powerfail_suo 2>/dev/null || rmmod powerfail_suo 2>/dev/null || true
            modprobe powerfail_suo 2>/dev/null || true
        fi
        echo "$want_sha" > "$STAMP_FILE"
    fi
    dto_dir="${ROOT}/usr/src/m5stack-linux-dtoverlays/modules/CardputerZero"
    if [[ ! -f "$PREBUILT_DTBO" && -d "$dto_dir" ]] && command -v dtc >/dev/null 2>&1 && \
       (( BOOT_LAYOUT_OK )) && [[ -d "$CZ_BOOT_OVERLAYS_DIR" && -w "$CZ_BOOT_OVERLAYS_DIR" ]]; then
        (cd "$dto_dir" && \
         make CONFIG_CARDPUTERO_V0_5=y cardputerzero-v5-overlay.dtbo >/dev/null 2>&1 && \
         install -m 644 cardputerzero-v5-overlay.dtbo "$CZ_BOOT_OVERLAYS_DIR/cardputerzero-v5-overlay.dtbo") || true
        if [[ "${CZ_BOOT_MODE:-}" == "dualboot" ]]; then
            cz_ensure_kali_overlay_metadata "${ROOT:-/}" "$KVER"
        fi
    fi
) 9>"${ROOT}/run/cz-ota.lock"
PFSCRIPT
chmod 755 "$PAYLOAD/usr/share/czctl/ota-tools/update-powerfail-kmod.sh"

# Stage isolated Raspberry Pi libcamera runtime (/opt/rpi-libcamera) + M5 CameraApp 1.0.4+
mkdir -p "$PAYLOAD/opt/rpi-libcamera"
for cdeb in "$CAM_CACHE_DIR/"*.deb; do
    [[ -f "$cdeb" ]] && dpkg-deb -x "$cdeb" "$PAYLOAD/opt/rpi-libcamera"
done
if [[ -d "$PAYLOAD/opt/rpi-libcamera/usr/share/doc" ]]; then
    find "$PAYLOAD/opt/rpi-libcamera/usr/share/doc" -type f ! -name copyright -delete
    find "$PAYLOAD/opt/rpi-libcamera/usr/share/doc" -xtype l -delete
    find "$PAYLOAD/opt/rpi-libcamera/usr/share/doc" -depth -type d -empty -delete
fi
rm -rf "$PAYLOAD/opt/rpi-libcamera/usr/share/lintian" "$PAYLOAD/opt/rpi-libcamera/usr/share/locale"

CAM_UNPACK="$STAGE_TMP/cam-app-unpack"
mkdir -p "$CAM_UNPACK"
dpkg-deb -x "$CAMERA_APP_DEB" "$CAM_UNPACK"
dpkg-deb -e "$CAMERA_APP_DEB" "$CAM_UNPACK/DEBIAN"
install -m 755 "$CAM_UNPACK/usr/bin/camera_app" "$PAYLOAD/usr/lib/cz-kali/camera_app.real"
for sdir in CameraApp camera_app APPLaunch; do
    if [[ -d "$CAM_UNPACK/usr/share/$sdir" ]]; then
        mkdir -p "$PAYLOAD/usr/share/$sdir"
        cp -a "$CAM_UNPACK/usr/share/$sdir/." "$PAYLOAD/usr/share/$sdir/"
    fi
done
# Repack uncompressed (-Znone) so the outer solid xz deduplicates camera_app.real + assets to ~0 extra bytes
dpkg-deb --root-owner-group -Znone --build "$CAM_UNPACK" "$PAYLOAD/usr/share/czctl/ota-tools/camera-app.deb" >/dev/null

SONAME_VER="$(basename "$(ls "$PAYLOAD/opt/rpi-libcamera/usr/lib/aarch64-linux-gnu/libcamera.so."0.*.* 2>/dev/null | sort -V | tail -n1)" 2>/dev/null | sed 's/^libcamera\.so\.//')"
SONAME_VER="${SONAME_VER:-0.8.0}"
ABI_XY="$(printf '%s' "$SONAME_VER" | cut -d. -f1-2)"
SHIM_STAGE="$STAGE_TMP/cz-rpi-libcamera-shim"
mkdir -p "$SHIM_STAGE/DEBIAN" "$SHIM_STAGE/usr/share/doc/cz-rpi-libcamera"
cat > "$SHIM_STAGE/DEBIAN/control" <<SHIMEOF
Package: cz-rpi-libcamera
Version: ${SONAME_VER}-3
Section: libs
Priority: optional
Architecture: arm64
Maintainer: Lwrless <Lwrless@users.noreply.github.com>
Depends: libc6, libdw1t64, libgcc-s1, libgnutls30t64, liblttng-ust1t64, libstdc++6, libudev1, libyaml-0-2
Provides: libcamera${ABI_XY} (= ${SONAME_VER}), libcamera0.8 (= 0.8.0), libcamera0.7 (= 0.7.2), libcamera-ipa (= ${SONAME_VER}), librpicam-app1 (= 1.15.0), rpicam-apps-core (= 1.15.0), rpicam-apps-lite (= 1.15.0), libcamera-apps-lite (= 1.15.0)
Description: Isolated Raspberry Pi libcamera & rpicam-apps runtime virtual provider
 Satisfies M5 CameraApp and rpicam-apps-lite dpkg dependencies via /opt/rpi-libcamera
 without conflicting with Kali Rolling system Boost, Abseil, FFmpeg, or libcamera packages.
SHIMEOF
printf 'Isolated Raspberry Pi libcamera runtime (/opt/rpi-libcamera).\n' > "$SHIM_STAGE/usr/share/doc/cz-rpi-libcamera/README"
dpkg-deb --root-owner-group -Zxz --build "$SHIM_STAGE" "$PAYLOAD/usr/share/czctl/ota-tools/cz-rpi-libcamera.deb" >/dev/null

install -m 755 "$REPO_ROOT/scripts/camera_app.wrapper" "$PAYLOAD/usr/bin/camera_app"
if [[ -x "$PAYLOAD/opt/rpi-libcamera/usr/bin/rpicam-hello" ]]; then
    install -m 755 "$REPO_ROOT/scripts/rpicam.wrapper" "$PAYLOAD/usr/bin/rpicam-hello"
    for rctool in still vid jpeg raw detect; do
        ln -sfn rpicam-hello "$PAYLOAD/usr/bin/rpicam-$rctool"
    done
    for rctool in hello still vid jpeg raw detect; do
        ln -sfn "rpicam-$rctool" "$PAYLOAD/usr/bin/libcamera-$rctool"
    done
    install -d -m 755 "$PAYLOAD/usr/lib/aarch64-linux-gnu" "$PAYLOAD/usr/share"
    ln -sfn /opt/rpi-libcamera/usr/lib/aarch64-linux-gnu/rpicam-apps-preview "$PAYLOAD/usr/lib/aarch64-linux-gnu/rpicam-apps-preview"
    ln -sfn /opt/rpi-libcamera/usr/lib/aarch64-linux-gnu/rpicam-apps-postproc "$PAYLOAD/usr/lib/aarch64-linux-gnu/rpicam-apps-postproc"
    ln -sfn /opt/rpi-libcamera/usr/share/rpi-camera-assets "$PAYLOAD/usr/share/rpi-camera-assets"
fi

fill_stock_configs > "$PAYLOAD/usr/share/czctl/ota-tools/postinstall.sh" <<'POSTEOF'
#!/usr/bin/env bash
# Idempotent post-OTA migration hook shipped inside each signed OTA bundle so
# devices jumping across many versions pick up new units, masks, or sysctl/udev
# tweaks even when started by an older on-device cz-ota script.
set -Eeuo pipefail
umask 022

# An updater up to v0.13 ignores a failure here, so "cz-ota status" shows what this file says.
FAILED_MARK="${CZ_OTA_ROOT:-}/var/lib/cz-ota/postinstall.failed"
report_failure() {
    echo "postinstall.sh: line $1 failed: $2" >&2
    install -d -m 755 "${FAILED_MARK%/*}"
    printf 'line %s: %s\n' "$1" "${2%%$'\n'*}" > "$FAILED_MARK"
}
trap 'report_failure "$LINENO" "$BASH_COMMAND"' ERR
rm -f "$FAILED_MARK"

rescue_v013_conffiles() {
    python3 - <<'PY'
import hashlib
import os
import re
import stat
import tarfile

ROOT = os.path.join(os.environ.get("CZ_OTA_ROOT", "/"), "")
RETIRED_STOCK_SHA256 = dict((
    ("etc/NetworkManager/conf.d/20-wifi-powersave.conf", {
        "9382eae12d1827043efdc6a11f42bd9ccedb99eabc6b0447a7daac87d953faee",
    }),
    ("etc/NetworkManager/conf.d/25-cz-privacy.conf", {
        "dbe031b742dfbaca19133e07c9b1a0a6ec2b8ff6e45c2b388ff5719386ea5f46",
    }),
    ("etc/sysctl.d/50-cz-network.conf", {
        "2d7e11231f1728cb152799107dfc329a6b05a739ae4e335c5386dd5f123d2f29",
    }),
    ("etc/systemd/journald.conf.d/volatile.conf", {
        "b86aaef6227a5824e04d89c3ce772d8479fadd5e6a1e13d908cce627bfd5f7cc",
    }),
    ("etc/modules-load.d/cardputerzero.conf", {
        "9fb4fd38f16afb08ecadcbc5e090dbd34ab19a6290b86296ef153fc13bff4680",
        "a1b0b368b2d7c3ac0ee06ba9e842fc24686edb078ce84b403fa410617124eb1e",
        "ae611e8b8ec902a879609c4084f0ca1351ea89634b0a10cd41ba9d46deeb6f74",
    }),
    ("etc/czctl/ov-config.yaml", {
        "f0f3d10d3cf7a10e8d76095837f69e533cffa157b9a684002e37a2cef553ea0d",
    }),
    ("etc/czctl/tealdeer/config.toml", {
        "607c33ee73ac1c0e1f79df816391b253126ff5868e5e79d416b11bf23765a858",
        "ec0f004abc58cfec141d99304b6743d471bb03210609bd0628dd82490e57ccf0",
    }),
))

def file_sha256(path):
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()

# "wifi.powersave = 3" was our default up to this build. After it, only a user writes that.
WIFI_SAVING_ON = "77b1584f71b7ae30085df5c8df25f09d81e3910ce99d1b72b1f87047671efc3d"
WIFI_SAVING_ON_UNTIL = 1797175033
try:
    with open(os.path.join(ROOT, "var/lib/cz-ota/rollback/prev.cz-release"), encoding="utf-8") as f:
        prev_build = int(re.search(r'^CZ_BUILD_NUM="?(\d+)', f.read(), re.M).group(1))
except (OSError, AttributeError):
    prev_build = WIFI_SAVING_ON_UNTIL
if prev_build < WIFI_SAVING_ON_UNTIL:
    RETIRED_STOCK_SHA256["etc/NetworkManager/conf.d/20-wifi-powersave.conf"].add(WIFI_SAVING_ON)

# Our own copies in /etc hide the defaults that are now in /usr.
for rel, stock in RETIRED_STOCK_SHA256.items():
    path = os.path.join(ROOT, rel)
    if os.path.isfile(path) and not os.path.islink(path) and file_sha256(path) in stock:
        os.unlink(path)

stamp = os.path.join(ROOT, "var/lib/cz-ota/migrations/v014-conffile-rescue.done")
if os.path.isfile(stamp):
    raise SystemExit(0)

@KNOWN_STOCK_SHA256@

LEGACY_DESKTOP_STOCK_SHA256 = dict((
    ("etc/czctl/desktop/sway-config", {
        "9d46edd545637699bee3360e493336a2b0737d2bb9037f8cb4a9b7f0508192b9",
        "f0e171fd088bebca1cdd033e8c8021f3aa55bca782413a66ca8785309007a13f",
        "fa094f6dc67c1ed7f439d1c744b5a8b5cf277bfc55ad838e535a541156b9f3b4",
        "e7a49a9c8578e4eeb8cd15b4ae4bc1fb2c04c77ddb912a68ef60af5fc16c3dd4",
        "adc04943438a7796e2bfced08d4e82c8c8d7ea1918f65a48d655835e00a924a3",
        "ce35ae9fcfd8e26fa656906b3ecfba13beaa14918bc5e874d4220412e38edff4",
    }),
    ("etc/czctl/desktop/foot.ini", {
        "4cb5d2e061466f4ae1ebe9d3d0bcd3b6ae038967345831df3b81c8a9585b10db",
        "e577bd13ffb6e79685e925db88e5aeae301a95bbedc0f7c572fd079ff94668ea",
    }),
    ("etc/czctl/desktop/fuzzel.ini", {
        "a441c609621f9a4b63f720453465ee53b1aae87a1f9633879be51a663416d93e",
        "aca6d5f461c09ec3c91981a3d6f659029fa68baf172200c361c186c2f20dc4be",
    }),
    ("etc/czctl/chawan/config.toml", {
        "8b359723b5716eb3c7fdd65937db583a1b95ac3a4a5dede774e45bf033b67b71",
        "8b17512ece0b19bf8080667665284f42af16ac5a893efd837e1d63ccfacd756c",
    }),
))

def beside_name(rel, suffix):
    # Chromium reads every file in its folder but *.dpkg*.
    return rel + (".dpkg" if rel.startswith("etc/chromium.d/") else "") + suffix

def atomic_write(path, data, mode=0o644):
    parent = os.path.dirname(path)
    os.makedirs(parent, exist_ok=True)
    tmp = os.path.join(parent, f".{os.path.basename(path)}.rescue.{os.getpid()}")
    try:
        with open(tmp, "wb") as f:
            f.write(data)
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    finally:
        if os.path.lexists(tmp):
            try:
                os.unlink(tmp)
            except OSError:
                pass

# These three have no old default of ours, so every version of them is the user's.
STOCK = {**dict.fromkeys(("etc/bluetooth/main.conf", "etc/zsh/zshrc", "etc/bash.bashrc"), ()),
         **KNOWN_STOCK_SHA256, **LEGACY_DESKTOP_STOCK_SHA256, **RETIRED_STOCK_SHA256}
prev_tar = os.path.join(ROOT, "var/lib/cz-ota/rollback/prev.tar.gz")
rescued_cz_new = []
if os.path.isfile(prev_tar):
    try:
        tf_ctx = tarfile.open(prev_tar, "r:gz")
    except (tarfile.TarError, OSError):
        tf_ctx = None
    if tf_ctx is not None:
        with tf_ctx as tf:
            for member in tf.getmembers():
                if not member.isfile():
                    continue
                rel = member.name.lstrip("./")
                if rel not in STOCK:
                    continue
                prev_bytes = tf.extractfile(member).read()
                prev_sha = hashlib.sha256(prev_bytes).hexdigest()
                disk_path = os.path.join(ROOT, rel)
                on_disk = os.path.isfile(disk_path) and not os.path.islink(disk_path)
                disk_sha = file_sha256(disk_path) if on_disk else None
                if prev_sha in STOCK[rel] or prev_sha == disk_sha:
                    continue
                if on_disk and disk_sha not in STOCK[rel]:
                    sidecar = beside_name(rel, ".cz-new")
                    with open(disk_path, "rb") as df:
                        atomic_write(os.path.join(ROOT, sidecar), df.read())
                    rescued_cz_new.append("/" + sidecar)
                atomic_write(disk_path, prev_bytes, stat.S_IMODE(member.mode) or 0o644)

if rescued_cz_new:
    cz_new_list = os.path.join(ROOT, "var/lib/cz-ota/last-cz-new.list")
    os.makedirs(os.path.dirname(cz_new_list), exist_ok=True)
    existing = set()
    if os.path.isfile(cz_new_list):
        with open(cz_new_list, encoding="utf-8") as f:
            existing = {l.strip() for l in f if l.strip()}
    with open(cz_new_list, "w", encoding="utf-8") as f:
        for p in sorted(existing | set(rescued_cz_new)):
            f.write(p + "\n")

os.makedirs(os.path.dirname(stamp), mode=0o755, exist_ok=True)
with open(stamp, "w", encoding="utf-8") as f:
    f.write("1\n")
PY
}
rescue_v013_conffiles || true

MIGRATIONS_DIR="${CZ_OTA_ROOT:-}/var/lib/cz-ota/migrations"
migration_needed() {
    [[ ! -f "$MIGRATIONS_DIR/$1.done" ]]
}
mark_migration_done() {
    install -d -m 755 "$MIGRATIONS_DIR"
    printf '1\n' > "$MIGRATIONS_DIR/$1.done"
}

ROLLBACK_TAR="${CZ_OTA_ROOT:-}/var/lib/cz-ota/rollback/prev.tar.gz"
UPDATE_ADDED="$(if [[ -f "${ROLLBACK_TAR%/*}/NEWLY_ADDED.list" ]]; then cat "${ROLLBACK_TAR%/*}/NEWLY_ADDED.list"; elif [[ -f "$ROLLBACK_TAR" ]]; then tar -xzOf "$ROLLBACK_TAR" --occurrence=1 NEWLY_ADDED.list 2>/dev/null || tar -xzOf "$ROLLBACK_TAR" NEWLY_ADDED.list 2>/dev/null || true; fi)"
if [[ -f "${ROLLBACK_TAR%/*}/changed-paths.list" ]]; then
    UPDATE_CHANGED="$(cat "${ROLLBACK_TAR%/*}/changed-paths.list")"
elif [[ -f "$ROLLBACK_TAR" ]]; then
    UPDATE_CHANGED="$(printf '%s\n%s\n' "$(tar -xzOf "$ROLLBACK_TAR" --occurrence=1 FILELIST.present 2>/dev/null || true)" "$UPDATE_ADDED")"
else
    UPDATE_CHANGED="$UPDATE_ADDED"
fi
UNITS_CHANGED=0
UDEV_CHANGED=0
if printf '%s\n' "$UPDATE_CHANGED" | grep -qE '^(etc|lib|usr/lib)/systemd/system/'; then
    UNITS_CHANGED=1
fi
if printf '%s\n' "$UPDATE_CHANGED" | grep -qE '^(etc|usr/lib)/udev/rules\.d/'; then
    UDEV_CHANGED=1
fi
was_added() {
    [[ $'\n'"$UPDATE_ADDED"$'\n' == *$'\n'"$1"$'\n'* ]]
}
was_changed() {
    [[ $'\n'"$UPDATE_CHANGED"$'\n' == *$'\n'"$1"$'\n'* ]]
}

# A unit that was here before the update with no link was turned off by the user, so it stays off.
link_unit() {
    local unit="$1" dir="${CZ_OTA_ROOT:-}/etc/systemd/system" target rel on=0
    shift
    [[ -f "$dir/$unit" ]] || return 0
    was_added "etc/systemd/system/$unit" && on=1
    for target in "$@"; do
        rel="etc/systemd/system/$target.wants/$unit"
        [[ -L "$dir/$target.wants/$unit" ]] && ! was_added "$rel" && on=1
    done
    for target in "$@"; do
        rel="etc/systemd/system/$target.wants/$unit"
        if (( on )); then
            install -d -m 755 "$dir/$target.wants"
            if [[ "$(readlink "$dir/$target.wants/$unit" 2>/dev/null || true)" != "/etc/systemd/system/$unit" ]]; then
                ln -sfn "/etc/systemd/system/$unit" "$dir/$target.wants/$unit"
                UNITS_CHANGED=1
            fi
        elif was_added "$rel"; then
            if [[ -L "$dir/$target.wants/$unit" || -e "$dir/$target.wants/$unit" ]]; then
                rm -f "$dir/$target.wants/$unit"
                UNITS_CHANGED=1
            fi
        fi
    done
}

ensure_unit_symlink() {
    local target="$1" link_path="$2"
    install -d -m 755 "${link_path%/*}"
    if [[ "$(readlink "$link_path" 2>/dev/null || true)" != "$target" ]]; then
        ln -sfn "$target" "$link_path"
        UNITS_CHANGED=1
    fi
}

# An updater up to v0.13 replaces the /dev/null link of a masked unit with the unit.
restore_masked_units() {
    local dir="${CZ_OTA_ROOT:-}/etc/systemd/system" rb_dir="${ROLLBACK_TAR%/*}" unit link
    for link in "$dir"/*; do
        [[ -L "$link" && "$(readlink "$link" 2>/dev/null || true)" == "/dev/null" ]] || continue
        ln -sfn /dev/null "$link"
    done
    if [[ -f "$rb_dir/masked-units.list" ]]; then
        while IFS= read -r unit; do
            [[ -n "$unit" ]] && ln -sfn /dev/null "$dir/$unit"
        done < "$rb_dir/masked-units.list"
        return 0
    fi
    [[ -f "$ROLLBACK_TAR" ]] || return 0
    # Updaters >= v0.14 write ADDED.files in the archive header and never overwrite /dev/null masks.
    if tar -xzOf "$ROLLBACK_TAR" --occurrence=1 ADDED.files >/dev/null 2>&1; then
        return 0
    fi
    if ! { tar -xzOf "$ROLLBACK_TAR" --occurrence=1 FILELIST.present 2>/dev/null || true; } | grep -q '^etc/systemd/system/[^/]*$'; then
        return 0
    fi
    while IFS= read -r unit; do
        ln -sfn /dev/null "$dir/$unit"
    done < <({ tar -tvzf "$ROLLBACK_TAR" 2>/dev/null || true; } |
        sed -n 's#^l.* \(\./\)\{0,1\}etc/systemd/system/\([^/ ]*\) -> /dev/null$#\2#p')
}
restore_masked_units

install -d -m 755 /etc/default /etc/systemd/system/multi-user.target.wants /usr/lib/modules-load.d /usr/lib/cz-kali
for def_f in cz-stealth cz-hdmi-desktop; do
    if [[ ! -f "/etc/default/$def_f" && -f "/usr/share/czctl/ota-tools/defaults/$def_f" ]]; then
        install -m 644 "/usr/share/czctl/ota-tools/defaults/$def_f" "/etc/default/$def_f"
    fi
done
rm -f /etc/chromium.d/99-cz-lowram
# The file was called zz-cz-lowram up to v0.13.
move_chromium_conf() {
    local dir="${CZ_OTA_ROOT:-}/etc/chromium.d" stock=" 5f3e3d60950ec84cb30cd2f28efd2403b5aa4575862639c6698fed08d3850405 292ebdb6bf9c8b4e846c6520aed3c2de9a78b2a46d4665fd21216126522b9305 " sha sha50
    [[ -f "$dir/zz-cz-lowram" && ! -L "$dir/zz-cz-lowram" ]] || return 0
    sha="$(sha256sum < "$dir/zz-cz-lowram")"
    if [[ "$stock" == *" ${sha%% *} "* ]]; then
        rm -f "$dir/zz-cz-lowram"
        return 0
    fi
    if [[ -f "$dir/50-cz-lowram" ]]; then
        sha50="$(sha256sum < "$dir/50-cz-lowram")"
        [[ "$sha50" == "$sha" || "$stock" == *" ${sha50%% *} "* ]] || return 0
    fi
    mv -f "$dir/zz-cz-lowram" "$dir/50-cz-lowram"
}
move_chromium_conf
if [[ -x /usr/bin/cz-desktop-ctl ]]; then
    /usr/bin/cz-desktop-ctl ensure-xdg >/dev/null 2>&1 || true
fi
modprobe uinput 2>/dev/null || true

# The update has already written our camera files over those of a newer version.
restore_newer_camera() {
    local cur="$1" want="$2" root="${CZ_OTA_ROOT:-/}"
    dpkg --compare-versions "$cur" gt "$want" || return 1
    tar -xzf "$ROLLBACK_TAR" -C "$root" --wildcards '*usr/lib/cz-kali/camera_app.real' 2>/dev/null || return 1
    tar -xzf "$ROLLBACK_TAR" -C "$root" --wildcards \
        '*usr/share/CameraApp/*' '*usr/share/camera_app/*' '*usr/share/APPLaunch/*/camera*' 2>/dev/null || true
}

# Sync dpkg metadata for isolated /opt/rpi-libcamera provider & M5 CameraApp upgrade
_cam_stamp="${CZ_OTA_ROOT:-}/var/lib/cz-ota/camera.sha256"
_cam_debs=()
[[ -f /usr/share/czctl/ota-tools/cz-rpi-libcamera.deb ]] && _cam_debs+=(/usr/share/czctl/ota-tools/cz-rpi-libcamera.deb)
[[ -f /usr/share/czctl/ota-tools/camera-app.deb ]] && _cam_debs+=(/usr/share/czctl/ota-tools/camera-app.deb)
_cam_sha=""
if (( ${#_cam_debs[@]} > 0 )); then
    _cam_sha="$(sha256sum "${_cam_debs[@]}" | sha256sum | awk '{print $1}')"
fi
_cam_need_sync=1
if [[ -n "$_cam_sha" && "$_cam_sha" == "$(cat "$_cam_stamp" 2>/dev/null || true)" ]] && \
   [[ ! -f /usr/share/czctl/ota-tools/camera-app.deb || ( -x /usr/lib/cz-kali/camera_app.real && -x /usr/bin/camera_app ) ]] && \
   ! was_changed "usr/share/czctl/ota-tools/cz-rpi-libcamera.deb" && \
   ! was_changed "usr/share/czctl/ota-tools/camera-app.deb" && \
   ! was_changed "usr/lib/cz-kali/camera_app.real" && \
   ! was_changed "usr/bin/camera_app"; then
    _cam_need_sync=0
fi
if (( _cam_need_sync )); then
    if [[ -f /usr/share/czctl/ota-tools/cz-rpi-libcamera.deb ]]; then
        want_shim_ver="$(dpkg-deb -f /usr/share/czctl/ota-tools/cz-rpi-libcamera.deb Version 2>/dev/null || true)"
        cur_shim_ver="$(dpkg-query -W -f='${Version}' cz-rpi-libcamera 2>/dev/null || true)"
        if [[ -n "$want_shim_ver" && "$cur_shim_ver" != "$want_shim_ver" ]]; then
            DEBIAN_FRONTEND=noninteractive dpkg -i /usr/share/czctl/ota-tools/cz-rpi-libcamera.deb >/dev/null 2>&1 || true
        fi
    fi
    if [[ -f /usr/share/czctl/ota-tools/camera-app.deb ]]; then
        if ! dpkg-divert --list /usr/bin/camera_app 2>/dev/null | grep -q '/usr/bin/camera_app'; then
            dpkg-divert --local --rename --divert /usr/lib/cz-kali/camera_app.real --add /usr/bin/camera_app >/dev/null 2>&1 || true
        fi
        want_cam_ver="$(dpkg-deb -f /usr/share/czctl/ota-tools/camera-app.deb Version 2>/dev/null || true)"
        cur_cam_ver="$(dpkg-query -W -f='${Version}' camera 2>/dev/null || true)"
        if [[ -n "$want_cam_ver" && "$cur_cam_ver" != "$want_cam_ver" ]] && ! restore_newer_camera "$cur_cam_ver" "$want_cam_ver"; then
            DEBIAN_FRONTEND=noninteractive dpkg -i --force-overwrite /usr/share/czctl/ota-tools/camera-app.deb >/dev/null 2>&1 || true
        fi
        if ! head -c 2 /usr/bin/camera_app 2>/dev/null | grep -q '^#!'; then
            cat > /usr/bin/camera_app <<'WRAPEOF'
#!/bin/sh
R=/opt/rpi-libcamera
L=$R/usr/lib/aarch64-linux-gnu
export LD_LIBRARY_PATH="$L${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export LIBCAMERA_IPA_MODULE_PATH="$L/libcamera/ipa"
export LIBCAMERA_IPA_PROXY_PATH="$R/usr/libexec/aarch64-linux-gnu/libcamera"
export LIBCAMERA_IPA_CONFIG_PATH="$R/usr/share/libcamera/ipa"
export LIBCAMERA_RPI_CONFIG_FILE="${LIBCAMERA_RPI_CONFIG_FILE:-$R/usr/share/libcamera/pipeline/rpi/vc4/rpi_apps.yaml}"
export CAMERA_APP_FB_DEVICE="${CAMERA_APP_FB_DEVICE:-/dev/fb_lcd}"
export LV_LINUX_FBDEV_DEVICE="${LV_LINUX_FBDEV_DEVICE:-/dev/fb_lcd}"
export CAMERA_APP_KEYBOARD_GRAB="${CAMERA_APP_KEYBOARD_GRAB:-0}"
exec /usr/lib/cz-kali/camera_app.real "$@"
WRAPEOF
            chmod 755 /usr/bin/camera_app
        fi
    fi
    if [[ -n "$_cam_sha" ]]; then
        install -d -m 755 "${_cam_stamp%/*}"
        printf '%s\n' "$_cam_sha" > "$_cam_stamp"
    fi
fi
if [[ -d /opt/rpi-libcamera/usr/lib/aarch64-linux-gnu/rpicam-apps-preview ]]; then
    ln -sfn /opt/rpi-libcamera/usr/lib/aarch64-linux-gnu/rpicam-apps-preview /usr/lib/aarch64-linux-gnu/rpicam-apps-preview
    ln -sfn /opt/rpi-libcamera/usr/lib/aarch64-linux-gnu/rpicam-apps-postproc /usr/lib/aarch64-linux-gnu/rpicam-apps-postproc
    ln -sfn /opt/rpi-libcamera/usr/share/rpi-camera-assets /usr/share/rpi-camera-assets
fi

# Remove retired standalone app binaries, superseded C tools, and unused Btrfs helpers from pre-slimming installs
rm -rf /tmp/flipctl-* /tmp/cz_*
rm -f /usr/bin/flipctl-sysmon /usr/bin/flipctl-recorder /usr/bin/flipctl-radio \
      /usr/bin/flipctl-disk-bench /usr/bin/flipctl-bt-hid \
      /usr/bin/cz-boot-menu /usr/bin/flipper-boot-menu \
      /usr/bin/cz-sysmon /usr/local/bin/cz-sysmon \
      /usr/bin/fb-mirror.py /usr/share/applications/fb-mirror.desktop \
      /usr/local/bin/cz-wifiscan /usr/local/bin/cz-lanscan \
      /usr/local/bin/cz-pktsniff /usr/local/bin/cz-usbgadget \
      /usr/share/czctl/apps/*.fap.sh \
      /usr/share/czctl/apps/Network/lan-scan.fap.sh \
      /usr/share/czctl/apps/Network/net-matrix.fap.sh \
      /usr/share/czctl/apps/Network/pkt-sniff.fap.sh \
      /usr/share/czctl/apps/Wireless/wifi-recon.fap.sh \
      /usr/share/czctl/apps/Wireless/cz-radio.fap.sh \
      /usr/share/czctl/apps/Network/cz-*-aarch64.fap.AppImage \
      /usr/share/czctl/apps/Tools/cz-*-aarch64.fap.AppImage \
      /usr/share/czctl/apps/SDR/cz-*-aarch64.fap.AppImage

if [[ -f "${CZ_OTA_ROOT:-}/usr/lib/czctl/boot-layout.sh" ]]; then
    # shellcheck disable=SC1091
    source "${CZ_OTA_ROOT:-}/usr/lib/czctl/boot-layout.sh"
elif [[ -f /usr/lib/czctl/boot-layout.sh ]]; then
    # shellcheck disable=SC1091
    source /usr/lib/czctl/boot-layout.sh
fi
BOOT_LAYOUT_OK=0
if declare -F cz_resolve_boot_layout >/dev/null 2>&1 && cz_resolve_boot_layout "${CZ_OTA_ROOT:-/}"; then
    BOOT_LAYOUT_OK=1
fi
if (( BOOT_LAYOUT_OK )); then
    if [[ "$CZ_BOOT_MODE" == "dualboot" ]]; then
        install -d -m 755 "${CZ_OTA_ROOT:-}/etc/default"
        printf '# Dual-boot os_prefix=kali/ isolation (zz-cz-firmware-sync manages /boot/firmware/kali)\nKERNEL=no\nINITRAMFS=no\n' > "${CZ_OTA_ROOT:-}/etc/default/raspi-firmware"
        cz_ensure_kali_overlay_metadata "${CZ_OTA_ROOT:-/}" "$(uname -r)"
    fi
    rm -f "$CZ_BOOT_DIR/kernel_2712.img" "$CZ_BOOT_DIR/initramfs_2712"
fi

# Restore glycin SVG loader for Adwaita GTK3 icons & register netsurf-gtk default browser
for _gsvg in /usr/share/glycin-loaders/*/conf.d/glycin-svg.conf.disabled; do
    [[ -e "$_gsvg" ]] || continue
    _orig_gsvg="${_gsvg%.disabled}"
    if dpkg-divert --list "$_orig_gsvg" 2>/dev/null | grep -qF "$_orig_gsvg"; then
        dpkg-divert --rename --remove "$_orig_gsvg" >/dev/null 2>&1 || true
    elif [[ ! -e "$_orig_gsvg" ]]; then
        mv -f "$_gsvg" "$_orig_gsvg" 2>/dev/null || true
    fi
done
if [[ -x /usr/bin/netsurf-gtk ]]; then
    update-alternatives --install /usr/bin/x-www-browser x-www-browser /usr/bin/netsurf-gtk 50 >/dev/null 2>&1 || true
    update-alternatives --install /usr/bin/gnome-www-browser gnome-www-browser /usr/bin/netsurf-gtk 50 >/dev/null 2>&1 || true
fi
if [[ -e /etc/systemd/system/czctl.service.d/pixman.conf ]]; then
    rm -rf /etc/systemd/system/czctl.service.d/pixman.conf
    UNITS_CHANGED=1
fi
rm -rf /etc/sudoers.d/cz-jack
if migration_needed retire-legacy-user-apps; then
    if [[ -f /home/kali/Apps/boot-stock-os.fap.sh ]]; then
        mkdir -p /home/kali/Apps/System
        mv -f /home/kali/Apps/boot-stock-os.fap.sh /home/kali/Apps/System/boot-stock-os.fap.sh
        sed -i '/^# folder = /d' /home/kali/Apps/System/boot-stock-os.fap.sh 2>/dev/null || true
        chown -R 1000:1000 /home/kali/Apps/System 2>/dev/null || true
    fi
    # Retire standalone user-dir Unleashed & pre-merge Deck Suite AppImages now shipped in /usr
    # (leaves /home/kali/.local/share/cz-unleashed/profile and any user-installed apps untouched!)
    rm -rf /home/kali/Apps/System/unleashed.fap.sh /home/kali/Apps/System/.cz-unleashed \
           /home/kali/Apps/Network/cz-lookglass-aarch64.fap.AppImage \
           /home/kali/Apps/Network/cz-jack-aarch64.fap.AppImage \
           /home/kali/Apps/Network/cz-netmap-aarch64.fap.AppImage \
           /home/kali/Apps/Network/cz-pktlens-aarch64.fap.AppImage \
           /home/kali/Apps/Tools/cz-spiflash-aarch64.fap.AppImage \
           /home/kali/Apps/Tools/cz-probe-aarch64.fap.AppImage \
           /home/kali/Apps/Wireless/cz-radio-aarch64.fap.AppImage \
           /home/kali/Apps/SDR/cz-radio-aarch64.fap.AppImage
    rmdir /home/kali/Apps/Network /home/kali/Apps/Tools /home/kali/Apps/Wireless /home/kali/Apps/SDR 2>/dev/null || true
    [[ -d /home/kali/Apps/System ]] && chmod 0755 /home/kali/Apps/System || true
    mark_migration_done retire-legacy-user-apps
fi
sed -i 's/^# name = "Boot Stock OS"$/# name = "Boot Original OS"/' \
    /home/kali/Apps/System/boot-stock-os.fap.sh 2>/dev/null || true
[[ -d /usr/share/czctl ]] && chown -R 0:0 /usr/share/czctl && chmod -R go-w /usr/share/czctl || true
if migration_needed bt-deviceid-off; then
    if [[ -f /etc/bluetooth/main.conf ]]; then
        if grep -qE '^#?[[:space:]]*DeviceID[[:space:]]*=' /etc/bluetooth/main.conf; then
            sed -i -E 's/^#?[[:space:]]*DeviceID[[:space:]]*=.*/DeviceID = false/' /etc/bluetooth/main.conf
        elif grep -q '^\[General\]' /etc/bluetooth/main.conf; then
            sed -i '/^\[General\]/a DeviceID = false' /etc/bluetooth/main.conf
        else
            printf '\n[General]\nDeviceID = false\n' >> /etc/bluetooth/main.conf
        fi
    fi
    mark_migration_done bt-deviceid-off
fi
if migration_needed apt-sources-https && [[ -x /usr/lib/apt/methods/https && -s /etc/ssl/certs/ca-certificates.crt ]]; then
    for apt_src in /etc/apt/sources.list /etc/apt/sources.list.d/*.list /etc/apt/sources.list.d/*.sources; do
        [[ -f "$apt_src" ]] || continue
        sed -i -E 's#http://(http\.kali\.org|kali\.download)/kali#https://\1/kali#g' "$apt_src"
    done
    mark_migration_done apt-sources-https
fi
if [[ -x /usr/bin/dumpcap ]]; then
    getent group wireshark >/dev/null && chgrp wireshark /usr/bin/dumpcap && chmod 0750 /usr/bin/dumpcap
    setcap cap_net_raw,cap_net_admin=eip /usr/bin/dumpcap 2>/dev/null || true
fi
if [[ -x /usr/bin/nmap ]]; then
    _nmap_bin="$(readlink -f /usr/bin/nmap)"
    [[ -x "$_nmap_bin" ]] && setcap cap_net_raw,cap_net_admin,cap_net_bind_service=eip "$_nmap_bin" 2>/dev/null || true
fi

[[ -f /etc/systemd/system/czctl.service ]] && \
    ensure_unit_symlink /etc/systemd/system/czctl.service /etc/systemd/system/flipctl.service
[[ -f /etc/systemd/system/cz-stealth.service ]] && \
    ensure_unit_symlink /etc/systemd/system/cz-stealth.service /etc/systemd/system/multi-user.target.wants/cz-stealth.service
[[ -f /etc/systemd/system/cz-ui-ensure.service ]] && \
    ensure_unit_symlink /etc/systemd/system/cz-ui-ensure.service /etc/systemd/system/multi-user.target.wants/cz-ui-ensure.service
[[ -f /etc/systemd/system/cz-board.service ]] && \
    ensure_unit_symlink /etc/systemd/system/cz-board.service /etc/systemd/system/multi-user.target.wants/cz-board.service
if [[ -f /etc/systemd/system/cz-vault-shutdown.service ]]; then
    install -d -m 755 /etc/systemd/system/shutdown.target.wants
    ensure_unit_symlink /etc/systemd/system/cz-vault-shutdown.service /etc/systemd/system/shutdown.target.wants/cz-vault-shutdown.service
fi

# Restore stock M5 APPLaunch binary, ZClaw, and splash assets if upgrading from an earlier modded build
for leg_pair in \
    "/usr/share/APPLaunch/bin/M5CardputerZero-APPLaunch:/usr/lib/cz-kali/M5CardputerZero-APPLaunch.m5" \
    "/usr/share/APPLaunch/applications/zclaw.desktop:/usr/lib/cz-kali/zclaw.desktop.disabled" \
    "/usr/share/APPLaunch/bin/ZClaw:/usr/lib/cz-kali/ZClaw.disabled" \
    "/usr/share/APPLaunch/preinstalled-desktop-apps.tsv:/usr/lib/cz-kali/preinstalled-desktop-apps.tsv.disabled" \
    "/usr/share/APPLaunch/share/images/logo_lcd.png:/usr/lib/cz-kali/logo_lcd.png.m5" \
    "/usr/share/APPLaunch/share/images/lockscreen.png:/usr/lib/cz-kali/lockscreen.png.m5"; do
    orig_p="${leg_pair%%:*}"
    div_p="${leg_pair##*:}"
    if dpkg-divert --list "$orig_p" 2>/dev/null | grep -q "$orig_p"; then
        rm -f "$orig_p"
        dpkg-divert --local --rename --remove "$orig_p" >/dev/null 2>&1 || true
    elif [[ -f "$div_p" ]]; then
        cp -a "$div_p" "$orig_p" 2>/dev/null || true
        rm -f "$div_p"
    fi
done
# Rendering the return card takes ~7 s on the device: only when the script changed or the card is gone.
if [[ -d /usr/share/APPLaunch && -f /usr/share/czctl/ota-tools/configure-kali-launcher.py ]]; then
    _lsha="$(sha256sum /usr/share/czctl/ota-tools/configure-kali-launcher.py | awk '{print $1}')"
    if [[ ! -f /usr/share/APPLaunch/applications/kali-czctl.desktop ]] || \
       [[ "$_lsha" != "$(cat /var/lib/cz-ota/launcher.sha256 2>/dev/null || true)" ]]; then
        _had_kcfg=0; _had_czcfg=0
        [[ -e /home/kali/.config || -L /home/kali/.config ]] && _had_kcfg=1
        [[ -e /home/kali/.config/cardputerzero || -L /home/kali/.config/cardputerzero ]] && _had_czcfg=1
        python3 /usr/share/czctl/ota-tools/configure-kali-launcher.py / >/dev/null 2>&1 || true
        if id kali >/dev/null 2>&1; then
            (( ! _had_kcfg )) && [[ -d /home/kali/.config && ! -L /home/kali/.config ]] && chown -h kali:kali /home/kali/.config 2>/dev/null || true
            (( ! _had_czcfg )) && [[ -d /home/kali/.config/cardputerzero && ! -L /home/kali/.config/cardputerzero ]] && chown -h kali:kali /home/kali/.config/cardputerzero 2>/dev/null || true
            [[ -f /home/kali/.config/cardputerzero/config.json && ! -L /home/kali/.config/cardputerzero/config.json ]] && chown -h kali:kali /home/kali/.config/cardputerzero/config.json 2>/dev/null || true
        fi
        install -d -m 755 /var/lib/cz-ota
        echo "$_lsha" > /var/lib/cz-ota/launcher.sha256
    fi
fi

install -d -m 755 /etc/systemd/system/sysinit.target.wants /etc/systemd/system/graphical.target.wants /etc/systemd/system/multi-user.target.wants
if [[ -L /etc/systemd/system/sysinit.target.wants/fb_load.service || -e /etc/systemd/system/sysinit.target.wants/fb_load.service ]]; then
    rm -f /etc/systemd/system/sysinit.target.wants/fb_load.service
    UNITS_CHANGED=1
fi
link_unit cz-splash.service sysinit.target
link_unit cz-boot-status.service sysinit.target
link_unit czctl.service sysinit.target multi-user.target graphical.target
link_unit cz-desktop.service graphical.target
link_unit cz-desktop-deps.service multi-user.target
link_unit cz-mesh-listen.service meshtasticd.service

# Install bundled zero-churn core Sway packages (`seatd`, `swaybg`, `grim`, `wl-clipboard`, `earlyoom`)
# immediately offline if upgrading from an earlier LXDE image
if [[ -d /usr/share/czctl/ota-tools/desktop-debs ]]; then
    need_offline_debs=()
    for ddeb in /usr/share/czctl/ota-tools/desktop-debs/*.deb; do
        [[ -f "$ddeb" ]] || continue
        pkgname="$(dpkg-deb -f "$ddeb" Package 2>/dev/null || true)"
        if [[ -n "$pkgname" ]] && ! dpkg-query -W -f='${Status}' "$pkgname" 2>/dev/null | grep -qx 'install ok installed'; then
            need_offline_debs+=("$ddeb")
        fi
    done
    if (( ${#need_offline_debs[@]} > 0 )); then
        DEBIAN_FRONTEND=noninteractive dpkg -i --force-confold "${need_offline_debs[@]}" >/dev/null 2>&1 || true
    fi
fi
# Ensure redsocks never runs as a resident boot daemon (0.0 MiB idle RAM invariant)
if systemctl is-active --quiet redsocks.service 2>/dev/null; then
    systemctl stop redsocks.service 2>/dev/null || true
fi
if [[ -L /etc/systemd/system/multi-user.target.wants/redsocks.service ]] || systemctl is-enabled --quiet redsocks.service 2>/dev/null; then
    systemctl disable redsocks.service 2>/dev/null || true
    rm -f /etc/systemd/system/multi-user.target.wants/redsocks.service
    UNITS_CHANGED=1
fi
for _tun_req in nftables wireguard-tools proxychains4 libproxychains4 redsocks cryptsetup-bin libzbar0t64 libturbojpeg0 libsndfile1 pipewire-bin alsa-utils tio microsocks openssh-client wget rtl-sdr rtl-433; do
    if ! dpkg-query -W -f='${Status}' "$_tun_req" 2>/dev/null | grep -qx 'install ok installed'; then
        rm -f /var/lib/cz-ota/sway-desktop-deps.ok
        break
    fi
done

# LightDM would take HDMI at boot. Where the Sway desktop was here before, it is the user's own.
if was_added etc/systemd/system/cz-desktop.service; then
    systemctl stop lightdm.service 2>/dev/null || true
    systemctl disable lightdm.service 2>/dev/null || true
    rm -f /etc/systemd/system/display-manager.service \
          /etc/systemd/system/graphical.target.wants/lightdm.service \
          /etc/X11/xorg.conf.d/40-cardputerzero-no-grab.conf \
          /etc/X11/xorg.conf.d/98-vc4-no-glamor.conf \
          /etc/lightdm/lightdm.conf.d/lightdm-autologin-greeter.conf
    rm -rf /etc/systemd/system/lightdm.service.d
    UNITS_CHANGED=1
fi
if [[ -f /home/kali/.xsession ]] && grep -qx 'exec startlxde' /home/kali/.xsession 2>/dev/null; then
    rm -f /home/kali/.xsession
fi
if [[ -f /etc/skel/.xsession ]] && grep -qx 'exec startlxde' /etc/skel/.xsession 2>/dev/null; then
    rm -f /etc/skel/.xsession
fi

if [[ "${CZ_OTA_STANDALONE_POSTINSTALL:-0}" == "1" ]] && (( UDEV_CHANGED )); then
    udevadm control --reload-rules 2>/dev/null || true
    udevadm trigger --subsystem-match=backlight --subsystem-match=leds --subsystem-match=gpio --subsystem-match=misc 2>/dev/null || true
fi
DAEMON_RELOADED=0
if (( UNITS_CHANGED )); then
    systemctl daemon-reload 2>/dev/null || true
    DAEMON_RELOADED=1
fi
if [[ -L /etc/systemd/system/sysinit.target.wants/cz-boot-status.service ]]; then
    systemctl start cz-boot-status.service 2>/dev/null || true
fi
if [[ "${CZ_OTA_MANAGED_RELOADS:-0}" != "1" ]]; then
    if [[ "$(readlink /etc/systemd/system/serial-getty@ttyS0.service 2>/dev/null || true)" != "/dev/null" ]]; then
        systemctl mask serial-getty@ttyS0.service 2>/dev/null || true
    fi
    if systemctl is-active --quiet serial-getty@ttyS0.service 2>/dev/null; then
        systemctl stop serial-getty@ttyS0.service 2>/dev/null || true
    fi
    if [[ -f /lib/systemd/system/gpsd.socket || -f /usr/lib/systemd/system/gpsd.socket ]]; then
        if [[ -e /etc/systemd/system/multi-user.target.wants/gpsd.service ]]; then
            systemctl disable gpsd.service 2>/dev/null || true
        fi
        if [[ ! -e /etc/systemd/system/sockets.target.wants/gpsd.socket ]]; then
            systemctl enable gpsd.socket 2>/dev/null || true
        fi
        if systemctl is-active --quiet gpsd.service 2>/dev/null; then
            systemctl stop gpsd.service 2>/dev/null || true
        fi
        if ! systemctl is-active --quiet gpsd.socket 2>/dev/null; then
            systemctl start gpsd.socket 2>/dev/null || true
        fi
    fi
fi
systemctl try-restart cz-desktop-vnc.service cz-desktop-web.service || true
if was_added usr/share/wireplumber/wireplumber.conf.d/52-cardputerzero-soft-mixer.conf; then
    sudo -u kali XDG_RUNTIME_DIR=/run/user/1000 systemctl --user try-restart wireplumber.service || true
fi
# Update inherited power saving without reactivating the link carrying the OTA.
nmcli general reload conf 2>/dev/null || true
wifi_uuid=$(nmcli -g GENERAL.CON-UUID device show wlan0 2>/dev/null || true)
if [[ -n "$wifi_uuid" ]]; then
    case $(nmcli -g 802-11-wireless.powersave connection show uuid "$wifi_uuid" 2>/dev/null || true) in
        default|0) iw dev wlan0 set power_save off 2>/dev/null || true ;;
    esac
fi
# "enable --now" reloads systemd (~1 s each) even when the unit is already on.
for _unit in seatd earlyoom; do
    [[ -f /lib/systemd/system/$_unit.service || -f /usr/lib/systemd/system/$_unit.service ]] || continue
    if ! systemctl is-enabled --quiet "$_unit.service" 2>/dev/null || ! systemctl is-active --quiet "$_unit.service" 2>/dev/null; then
        systemctl enable --now "$_unit.service" >/dev/null 2>&1 || true
    fi
done
if [[ -x /usr/bin/gen-kali-wallpaper.py ]] && \
   [[ ! -s /usr/share/czctl/assets/kali-sway-wallpaper.png || ! -s /usr/share/czctl/assets/startpage.html ]]; then
    /usr/bin/gen-kali-wallpaper.py >/dev/null 2>&1 || true
fi
[[ -x /usr/bin/cz-ui-mode ]] && /usr/bin/cz-ui-mode sanitize >/dev/null 2>&1 || true
systemctl --no-block start cz-hdmi-hotplug.service 2>/dev/null || true
systemctl --no-block start cz-desktop-deps.service 2>/dev/null || true
systemctl --no-block start cz-zcompdump.service 2>/dev/null || true
# meshtasticd starts it from now on, but can be running already.
if systemctl is-active --quiet meshtasticd.service && systemctl is-enabled --quiet cz-mesh-listen.service; then
    systemctl --no-block restart cz-mesh-listen.service || true
fi
sysctl --system >/dev/null 2>&1 || sysctl -qw "net.ipv4.ping_group_range=0 2147483647" 2>/dev/null || true
if [[ -x /usr/bin/ping ]] && command -v setcap >/dev/null 2>&1; then
    setcap cap_net_raw+ep /usr/bin/ping 2>/dev/null || true
fi

if migration_needed shell-integration-rc; then
    for _rc in /etc/zsh/zshrc /etc/bash.bashrc; do
        if [[ -f "$_rc" ]] && ! grep -qF '/etc/czctl/shell-integration.sh' "$_rc"; then
            printf '\n# CardputerZero CLI QoL (OSC 133 semantic prompts & cz-ov pager)\n[ -r /etc/czctl/shell-integration.sh ] && . /etc/czctl/shell-integration.sh\n' >> "$_rc"
        fi
    done
    mark_migration_done shell-integration-rc
fi

_reloads_file="${CZ_OTA_ROOT:-}/var/lib/cz-ota/postinstall.reloads"
if [[ -x /usr/share/czctl/ota-tools/update-powerfail-kmod.sh ]]; then
    /usr/share/czctl/ota-tools/update-powerfail-kmod.sh --fast-or-bg || true
fi
if [[ "${CZ_OTA_MANAGED_RELOADS:-0}" == "1" ]]; then
    install -d -m 755 "${_reloads_file%/*}"
    {
        (( UNITS_CHANGED )) && printf 'UNITS_CHANGED=1\n'
        (( DAEMON_RELOADED )) && printf 'DAEMON_RELOADED=1\n'
        (( UDEV_CHANGED )) && printf 'UDEV_CHANGED=1\n'
    } >> "$_reloads_file"
else
    while IFS= read -r _kmod_abi; do
        [[ -n "$_kmod_abi" && -d "${CZ_OTA_ROOT:-}/usr/lib/modules/$_kmod_abi" ]] || continue
        if ! grep -qxF "DEPMOD_ABI=${_kmod_abi}" "$_reloads_file" 2>/dev/null; then
            depmod -a "$_kmod_abi" 2>/dev/null || true
        fi
    done < <(printf '%s\n' "$UPDATE_CHANGED" | sed -nE 's#^usr/lib/modules/([^/]+)/.*\.ko(\.(xz|zst))?$#\1#p' | sort -u)
    rm -f "$_reloads_file"
fi

sync_ota_boot_config_file() {
    local _bcfg="$1"
    [[ -f "$_bcfg" && ! -L "$_bcfg" && -w "$_bcfg" ]] || return 0
    if ! grep -qE '^gpu_mem=' "$_bcfg"; then
        sed -i '/^dtoverlay=vc4-kms-v3d/a gpu_mem=48' "$_bcfg"
    fi
    # A value that differs from ours and from an old default (after the colon) is the user's.
    local _kv _k
    for _kv in "auto_initramfs=0:1" "display_auto_detect=0:1" "ignore_lcd=1" "force_eeprom_read=0" "disable_splash=1" "boot_delay=0" "disable_poe_fan=1" "initial_turbo=20:15"; do
        _k="${_kv%%=*}"
        if ! grep -qE "^${_k}=" "$_bcfg"; then
            sed -i "/^disable_overscan=1$/a ${_kv%:*}" "$_bcfg"
        elif [[ "$_kv" == *:* ]]; then
            sed -i "s|^${_k}=${_kv#*:}\$|${_kv%:*}|" "$_bcfg"
        fi
    done
}
if (( BOOT_LAYOUT_OK )); then
    for _bcfg in "${CZ_BOOT_SYNC_CONFIGS[@]}"; do
        sync_ota_boot_config_file "$_bcfg"
    done
fi
# The updater of v0.14 checks the update after this script, and can undo it. It does not know the
# nftables rules of the new tools.
if iptables -S CZ_USB_GUARD >/dev/null 2>&1; then
    systemd-run --quiet --collect --on-active=60 /bin/sh -c '[ -L /usr/bin/cz-stealth ] || {
        if nft list table inet cz_share; then /usr/bin/cz-share off; nft delete table inet cz_share; fi
        nft delete table inet cz_stealth
    }' 2>/dev/null || true
fi
# Sharing that an older release started has its rules in iptables, and its script as the watcher.
if iptables -S CZ_SHARE >/dev/null 2>&1; then /usr/bin/cz-share _refresh || true; fi
[[ -x /usr/bin/cz-cap-uart ]] && { /usr/bin/cz-cap-uart sync || true; }
[[ -x /usr/bin/cz-board ]] && { /usr/bin/cz-board apply || true; }
patch_ota_cmdline() {
    local cmd_file="$1"
    [[ -f "$cmd_file" && ! -L "$cmd_file" && -w "$cmd_file" ]] || return 0
    local line changed=0 tok
    line="$(tr -d '\r\n' < "$cmd_file")"
    if [[ ! " $line " =~ [[:space:]](loglevel=[^[:space:]]+|debug)[[:space:]] ]]; then
        line="${line:+$line }loglevel=3"
        changed=1
    fi
    for tok in "logo.nologo" "vt.global_cursor_default=0"; do
        if [[ " $line " != *" $tok "* ]]; then
            line="${line:+$line }$tok"
            changed=1
        fi
    done
    (( changed )) && printf '%s\n' "$line" > "$cmd_file"
    return 0
}
if (( BOOT_LAYOUT_OK )); then
    patch_ota_cmdline "$CZ_BOOT_CMDLINE"
    if [[ -f "$CZ_BOOT_DIR/kernel8.img" && ! -L "$CZ_BOOT_DIR/kernel8.img" ]] && \
       command -v gzip >/dev/null 2>&1 && gzip -t "$CZ_BOOT_DIR/kernel8.img" 2>/dev/null; then
        if gzip -dc "$CZ_BOOT_DIR/kernel8.img" > "$CZ_BOOT_DIR/kernel8.img.raw" 2>/dev/null && [[ -s "$CZ_BOOT_DIR/kernel8.img.raw" ]]; then
            mv -f "$CZ_BOOT_DIR/kernel8.img.raw" "$CZ_BOOT_DIR/kernel8.img"
        else
            rm -f "$CZ_BOOT_DIR/kernel8.img.raw"
        fi
    fi
fi

# Asynchronously purge retired X11/Xfce/matplotlib/Pi5-2712 bloat (~380 MiB) & slim initramfs8 on upgraded installs
cat > /run/cz-ota-slim.sh <<'SLIMEOF'
#!/usr/bin/env bash
set -euo pipefail
_slim_layout_ok=0
if [[ -f /usr/lib/czctl/boot-layout.sh ]]; then
    # shellcheck disable=SC1091
    source /usr/lib/czctl/boot-layout.sh
    if cz_resolve_boot_layout /; then
        _slim_layout_ok=1
    fi
fi
rm -f /usr/bin/fb-mirror.py /usr/share/applications/fb-mirror.desktop
if (( _slim_layout_ok )); then
    rm -f "$CZ_BOOT_DIR/kernel_2712.img" "$CZ_BOOT_DIR/initramfs_2712"
fi
if [[ ! -f /var/lib/cz-ota/migrations/purge-mousepad-bloat.done ]]; then
    keep_manual=()
    for kp in gpsd-tools python3-gps python3-pil python3-gi gir1.2-gtk-3.0; do
        dpkg-query -W -f='${Status}' "$kp" 2>/dev/null | grep -qx 'install ok installed' && keep_manual+=("$kp")
    done
    (( ${#keep_manual[@]} > 0 )) && apt-mark manual "${keep_manual[@]}" >/dev/null 2>&1 || true

    purge_list=()
    for bp in kali-menu kali-themes-common kali-wallpapers-2024 kali-wallpapers-2026 \
              python3-gi-cairo gpsd-clients python3-matplotlib python3-sympy python3-fonttools \
              python3-tk python3.14-tk libtk8.6 mousepad libgtksourceview-4-0 \
              libgtksourceview-4-common libxfce4ui-2-0 libxfce4ui-common xfconf \
              linux-image-rpi-2712 linux-headers-rpi-2712 linux-base-rpi-2712; do
        dpkg-query -W -f='${Status}' "$bp" 2>/dev/null | grep -qx 'install ok installed' && purge_list+=("$bp")
    done
    while read -r k2712; do
        [[ -n "$k2712" ]] && purge_list+=("$k2712")
    done < <(dpkg-query -W -f='${Package}\t${Status}\n' 'linux-*+rpt-rpi-2712' 2>/dev/null | awk -F'\t' '$2 == "install ok installed" {print $1}')

    purge_ok=1
    if (( ${#purge_list[@]} > 0 )); then
        DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=120 purge -y \
            --autoremove --allow-change-held-packages "${purge_list[@]}" >/dev/null 2>&1 || purge_ok=0
        apt-get clean >/dev/null 2>&1 || true
    fi
    if (( purge_ok )); then
        install -d -m 755 /var/lib/cz-ota/migrations
        printf '1\n' > /var/lib/cz-ota/migrations/purge-mousepad-bloat.done
    fi
fi
if (( _slim_layout_ok )) && [[ -f "$CZ_BOOT_DIR/initramfs8" && ! -L "$CZ_BOOT_DIR/initramfs8" && -x /etc/initramfs-tools/hooks/zz-cz-slim ]] && command -v update-initramfs >/dev/null 2>&1; then
    _ird_sz="$(stat -c '%s' "$CZ_BOOT_DIR/initramfs8" 2>/dev/null || echo 0)"
    if (( _ird_sz > 12582912 )); then
        update-initramfs -u -k "$(uname -r)" >/dev/null 2>&1 || true
        [[ -f "/boot/initrd.img-$(uname -r)" ]] && cp -f "/boot/initrd.img-$(uname -r)" "$CZ_BOOT_DIR/initramfs8" 2>/dev/null || true
    fi
fi
rm -f /run/cz-ota-slim.sh
SLIMEOF
chmod 700 /run/cz-ota-slim.sh
if command -v systemd-run >/dev/null 2>&1; then
    systemctl reset-failed cz-ota-slim.service 2>/dev/null || true
    systemd-run --no-block --collect --unit=cz-ota-slim /run/cz-ota-slim.sh >/dev/null 2>&1 || /run/cz-ota-slim.sh || true
else
    /run/cz-ota-slim.sh || true
fi
if [[ "${CZ_OTA_MANAGED_RELOADS:-0}" != "1" && ! -d /run/cz-nfc && -f /etc/tmpfiles.d/cz-nfc.conf ]] && command -v systemd-tmpfiles >/dev/null 2>&1; then
    systemd-tmpfiles --create /etc/tmpfiles.d/cz-nfc.conf 2>/dev/null || true
fi
install -d -m 0755 -o root -g root /etc/cz-hooks/tunnel-event.d || true
[[ -d /run/cz-nfc ]] || install -d -m 0755 -o kali -g kali /run/cz-nfc 2>/dev/null || mkdir -p -m 0755 /run/cz-nfc 2>/dev/null || true
POSTEOF
cat "$REPO_ROOT/scripts/migrate-boot-stock-sudoers.sh" >> "$PAYLOAD/usr/share/czctl/ota-tools/postinstall.sh"
cat "$REPO_ROOT/scripts/migrate-ext4-noinit-itable.sh" >> "$PAYLOAD/usr/share/czctl/ota-tools/postinstall.sh"
cat "$REPO_ROOT/scripts/migrate-backlight-init.sh" >> "$PAYLOAD/usr/share/czctl/ota-tools/postinstall.sh"
echo 'rm -f "$FAILED_MARK"' >> "$PAYLOAD/usr/share/czctl/ota-tools/postinstall.sh"
chmod 755 "$PAYLOAD/usr/share/czctl/ota-tools/postinstall.sh"

install -d -m 755 "$PAYLOAD/usr/share/czctl/ota-tools/defaults"
install -m 644 "$REPO_ROOT/overlays/defaults/"* "$PAYLOAD/usr/share/czctl/ota-tools/defaults/"
install -m 644 "$REPO_ROOT/overlays/etc/umtprd/umtprd.conf" "$PAYLOAD/etc/umtprd/umtprd.conf"
install -m 644 "$REPO_ROOT/overlays/systemd/czctl.service" "$PAYLOAD/etc/systemd/system/czctl.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-splash.service" "$PAYLOAD/etc/systemd/system/cz-splash.service"
install -d -m 755 "$PAYLOAD/etc/systemd/system/sysinit.target.wants"
# Absolute, as postinstall.sh and cz-ui-mode write them, so an update finds them unchanged.
ln -sfn "/etc/systemd/system/cz-splash.service" "$PAYLOAD/etc/systemd/system/sysinit.target.wants/cz-splash.service"
ln -sfn "/etc/systemd/system/czctl.service" "$PAYLOAD/etc/systemd/system/sysinit.target.wants/czctl.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-boot-status.service" "$PAYLOAD/etc/systemd/system/cz-boot-status.service"
ln -sfn "/etc/systemd/system/cz-boot-status.service" "$PAYLOAD/etc/systemd/system/sysinit.target.wants/cz-boot-status.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-desktop.service" "$PAYLOAD/etc/systemd/system/cz-desktop.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-desktop-vnc.service" "$PAYLOAD/etc/systemd/system/cz-desktop-vnc.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-desktop-web.service" "$PAYLOAD/etc/systemd/system/cz-desktop-web.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-desktop-deps.service" "$PAYLOAD/etc/systemd/system/cz-desktop-deps.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-hdmi-hotplug.service" "$PAYLOAD/etc/systemd/system/cz-hdmi-hotplug.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-stealth.service" "$PAYLOAD/etc/systemd/system/cz-stealth.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-zcompdump.service" "$PAYLOAD/etc/systemd/system/cz-zcompdump.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-board.service" "$PAYLOAD/etc/systemd/system/cz-board.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-ui-ensure.service" "$PAYLOAD/etc/systemd/system/cz-ui-ensure.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-vault-shutdown.service" "$PAYLOAD/etc/systemd/system/cz-vault-shutdown.service"
install -d -m 755 "$PAYLOAD/etc/systemd/system/meshtasticd.service.wants"
ln -sfn /etc/systemd/system/cz-mesh-listen.service "$PAYLOAD/etc/systemd/system/meshtasticd.service.wants/cz-mesh-listen.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-mesh-listen.service" "$PAYLOAD/etc/systemd/system/cz-mesh-listen.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-tunnel-ssh@.service" "$PAYLOAD/etc/systemd/system/cz-tunnel-ssh@.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-tunnel-tor@.service" "$PAYLOAD/etc/systemd/system/cz-tunnel-tor@.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-tunnel-hev@.service" "$PAYLOAD/etc/systemd/system/cz-tunnel-hev@.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-tunnel-redsocks@.service" "$PAYLOAD/etc/systemd/system/cz-tunnel-redsocks@.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-tunnel-dnsmasq@.service" "$PAYLOAD/etc/systemd/system/cz-tunnel-dnsmasq@.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-tunnel-ca-http.service" "$PAYLOAD/etc/systemd/system/cz-tunnel-ca-http.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-tunnel-portal-grace.service" "$PAYLOAD/etc/systemd/system/cz-tunnel-portal-grace.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-tunnel-singbox@.service" "$PAYLOAD/etc/systemd/system/cz-tunnel-singbox@.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-tunnel-ligolo@.service" "$PAYLOAD/etc/systemd/system/cz-tunnel-ligolo@.service"
install -m 644 "$REPO_ROOT/overlays/systemd/cz-tunnel-tailscale@.service" "$PAYLOAD/etc/systemd/system/cz-tunnel-tailscale@.service"
install -m 644 "$REPO_ROOT/overlays/systemd/72-seat-cardputer-czctl.rules" "$PAYLOAD/etc/udev/rules.d/72-seat-cardputer-czctl.rules"
install -m 644 "$REPO_ROOT/overlays/systemd/91-cz-hdmi-hotplug.rules" "$PAYLOAD/etc/udev/rules.d/91-cz-hdmi-hotplug.rules"
install -d "$PAYLOAD/etc/systemd/network"
install -m 644 "$REPO_ROOT/overlays/systemd/10-cz-lan0.link" "$PAYLOAD/etc/systemd/network/10-cz-lan0.link"

for s in monstart monstop; do
    install -m 755 "$REPO_ROOT/scripts/$s" "$PAYLOAD/usr/bin/$s"
    ln -sfn "../../bin/$s" "$PAYLOAD/usr/local/bin/$s"
done
mkdir -p "$PAYLOAD/etc/chromium.d" "$PAYLOAD/etc/systemd/system/fb_load.service.d" "$PAYLOAD/etc/profile.d" "$PAYLOAD/etc/czctl" "$PAYLOAD/usr/share/czctl/ov" "$PAYLOAD/usr/share/czctl/tealdeer" "$PAYLOAD/usr/share/czctl/chawan" "$PAYLOAD/usr/share/czctl/browser" "$PAYLOAD/usr/lib/czctl/chawan/cgi-bin" "$PAYLOAD/etc/gtk-3.0" "$PAYLOAD/etc/xdg" "$PAYLOAD/usr/lib/modules-load.d" "$PAYLOAD/usr/lib/NetworkManager/conf.d" "$PAYLOAD/usr/lib/sysctl.d" "$PAYLOAD/usr/lib/systemd/journald.conf.d" "$PAYLOAD/etc/initramfs-tools/conf.d" "$PAYLOAD/etc/initramfs-tools/hooks" "$PAYLOAD/usr/share/doc/ov"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/systemd/system/fb_load.service.d/kali-splash.conf" \
    "$PAYLOAD/etc/systemd/system/fb_load.service.d/kali-splash.conf"
install -m 644 "$REPO_ROOT/overlays/rootfs/usr/lib/modules-load.d/cardputerzero.conf" \
    "$PAYLOAD/usr/lib/modules-load.d/cardputerzero.conf"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/initramfs-tools/conf.d/cz-slim.conf" \
    "$PAYLOAD/etc/initramfs-tools/conf.d/cz-slim.conf"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/initramfs-tools/modules" \
    "$PAYLOAD/etc/initramfs-tools/modules"
install -m 755 "$REPO_ROOT/overlays/rootfs/etc/initramfs-tools/hooks/zz-cz-slim" \
    "$PAYLOAD/etc/initramfs-tools/hooks/zz-cz-slim"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/gtk-3.0/settings.ini" \
    "$PAYLOAD/etc/gtk-3.0/settings.ini"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/xdg/mimeapps.list" \
    "$PAYLOAD/etc/xdg/mimeapps.list"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/usr/share/wireplumber/wireplumber.conf.d/52-cardputerzero-soft-mixer.conf" \
    "$PAYLOAD/usr/share/wireplumber/wireplumber.conf.d/52-cardputerzero-soft-mixer.conf"
install -m 644 "$REPO_ROOT/overlays/rootfs/usr/share/czctl/ov/config.yaml" \
    "$PAYLOAD/usr/share/czctl/ov/config.yaml"
# Chawan and tealdeer are extra packages, from Settings > Apps & Updates > Extra Packages:
# their settings, start page and search/help helpers come here for when they are installed.
install -m 644 "$REPO_ROOT/overlays/rootfs/usr/share/czctl/tealdeer/config.toml" \
    "$PAYLOAD/usr/share/czctl/tealdeer/config.toml"
install -m 644 "$REPO_ROOT/overlays/rootfs/usr/share/czctl/chawan/base.toml" \
    "$PAYLOAD/usr/share/czctl/chawan/base.toml"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/skel/.config/sway/config" \
    "$PAYLOAD/etc/skel/.config/sway/config"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/skel/.config/foot/foot.ini" \
    "$PAYLOAD/etc/skel/.config/foot/foot.ini"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/skel/.config/fuzzel/fuzzel.ini" \
    "$PAYLOAD/etc/skel/.config/fuzzel/fuzzel.ini"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/skel/.config/chawan/config.toml" \
    "$PAYLOAD/etc/skel/.config/chawan/config.toml"
install -m 644 "$REPO_ROOT/overlays/rootfs/usr/share/czctl/browser/start.html" \
    "$PAYLOAD/usr/share/czctl/browser/start.html"
install -m 755 "$REPO_ROOT/overlays/rootfs/usr/lib/czctl/chawan/cgi-bin/cz-search" \
    "$PAYLOAD/usr/lib/czctl/chawan/cgi-bin/cz-search"
install -m 755 "$REPO_ROOT/overlays/rootfs/usr/lib/czctl/chawan/cgi-bin/cz-help" \
    "$PAYLOAD/usr/lib/czctl/chawan/cgi-bin/cz-help"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/czctl/shell-integration.sh" \
    "$PAYLOAD/etc/czctl/shell-integration.sh"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/czctl/completion.zsh" \
    "$PAYLOAD/etc/czctl/completion.zsh"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/environment.d/50-cz-m5-store.conf" \
    "$PAYLOAD/etc/environment.d/50-cz-m5-store.conf"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/profile.d/cz-cli-qol.sh" \
    "$PAYLOAD/etc/profile.d/cz-cli-qol.sh"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/profile.d/cz-editor.sh" \
    "$PAYLOAD/etc/profile.d/cz-editor.sh"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/profile.d/cz-tunnel.sh" \
    "$PAYLOAD/etc/profile.d/cz-tunnel.sh"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/apt/apt.conf.d/90cz-tunnel" \
    "$PAYLOAD/etc/apt/apt.conf.d/90cz-tunnel"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/apt/apt.conf.d/91cz-zcompdump" \
    "$PAYLOAD/etc/apt/apt.conf.d/91cz-zcompdump"
install -D -m 755 "$REPO_ROOT/overlays/rootfs/usr/lib/czctl/apt-proxy-detect" \
    "$PAYLOAD/usr/lib/czctl/apt-proxy-detect"
install -m 755 "$REPO_ROOT/overlays/rootfs/usr/lib/czctl/zcompdump-refresh" \
    "$PAYLOAD/usr/lib/czctl/zcompdump-refresh"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/udev/rules.d/90-cz-tunnel-usb.rules" \
    "$PAYLOAD/etc/udev/rules.d/90-cz-tunnel-usb.rules"
install -D -m 755 "$REPO_ROOT/overlays/rootfs/etc/NetworkManager/dispatcher.d/90-cz-tunnel" \
    "$PAYLOAD/etc/NetworkManager/dispatcher.d/90-cz-tunnel"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/tmpfiles.d/cz-tunnel.conf" \
    "$PAYLOAD/etc/tmpfiles.d/cz-tunnel.conf"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/tmpfiles.d/cz-nfc.conf" \
    "$PAYLOAD/etc/tmpfiles.d/cz-nfc.conf"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/nfc/devices.d/cardputerzero-cap.conf" \
    "$PAYLOAD/etc/nfc/devices.d/cardputerzero-cap.conf"
for _lowram_svc in sing-box.service tailscaled.service tor.service tor@default.service; do
    install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/systemd/system/${_lowram_svc}.d/90-cz-lowram.conf" \
        "$PAYLOAD/etc/systemd/system/${_lowram_svc}.d/90-cz-lowram.conf"
done
install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/default/gpsd" \
    "$PAYLOAD/etc/default/gpsd"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/systemd/system/gpsd.service.d/cz-gnss.conf" \
    "$PAYLOAD/etc/systemd/system/gpsd.service.d/cz-gnss.conf"
install -m 644 "$REPO_ROOT/overlays/rootfs/usr/share/doc/ov/copyright" \
    "$PAYLOAD/usr/share/doc/ov/copyright"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/usr/share/doc/hev-socks5-tunnel/copyright" \
    "$PAYLOAD/usr/share/doc/hev-socks5-tunnel/copyright"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/usr/share/doc/zmx/copyright" \
    "$PAYLOAD/usr/share/doc/zmx/copyright"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/udev/rules.d/70-cardputerzero-peripherals.rules" \
    "$PAYLOAD/etc/udev/rules.d/70-cardputerzero-peripherals.rules"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/udev/rules.d/60-cz-rtlsdr.rules" \
    "$PAYLOAD/etc/udev/rules.d/60-cz-rtlsdr.rules"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/etc/modprobe.d/blacklist-rtlsdr.conf" \
    "$PAYLOAD/etc/modprobe.d/blacklist-rtlsdr.conf"
install -D -m 755 "$REPO_ROOT/overlays/rootfs/usr/lib/systemd/system-shutdown/cz-cyw43439-reset" \
    "$PAYLOAD/usr/lib/systemd/system-shutdown/cz-cyw43439-reset"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/usr/lib/systemd/system/applaunch-updater.service.d/90-cz-one-launcher.conf" \
    "$PAYLOAD/usr/lib/systemd/system/applaunch-updater.service.d/90-cz-one-launcher.conf"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/usr/lib/systemd/system/systemd-timesyncd.service.d/50-cz-passive.conf" \
    "$PAYLOAD/usr/lib/systemd/system/systemd-timesyncd.service.d/50-cz-passive.conf"
install -D -m 644 "$REPO_ROOT/overlays/rootfs/usr/lib/systemd/user/APPLaunch.service.d/90-cz-one-launcher.conf" \
    "$PAYLOAD/usr/lib/systemd/user/APPLaunch.service.d/90-cz-one-launcher.conf"
install -m 644 "$REPO_ROOT/overlays/rootfs/usr/lib/NetworkManager/conf.d/20-wifi-powersave.conf" \
    "$PAYLOAD/usr/lib/NetworkManager/conf.d/20-wifi-powersave.conf"
install -m 644 "$REPO_ROOT/overlays/rootfs/usr/lib/NetworkManager/conf.d/25-cz-privacy.conf" \
    "$PAYLOAD/usr/lib/NetworkManager/conf.d/25-cz-privacy.conf"
install -m 644 "$REPO_ROOT/overlays/rootfs/etc/chromium.d/50-cz-lowram" \
    "$PAYLOAD/etc/chromium.d/50-cz-lowram"
install -m 644 "$REPO_ROOT/overlays/rootfs/usr/lib/sysctl.d/50-cz-network.conf" \
    "$PAYLOAD/usr/lib/sysctl.d/50-cz-network.conf"
install -m 644 "$REPO_ROOT/overlays/rootfs/usr/lib/systemd/journald.conf.d/50-cz-volatile.conf" \
    "$PAYLOAD/usr/lib/systemd/journald.conf.d/50-cz-volatile.conf"

cat > "$PAYLOAD/etc/cz-release" <<EOF
CZ_VERSION="${OTA_VERSION}"
CZ_BUILD_NUM="${OTA_BUILD_NUM}"
CZ_COMMIT="${OTA_COMMIT}"
CZ_CHANNEL="${OTA_CHANNEL}"
CZ_BUILD_DATE="${OTA_BUILD_DATE}"
CZ_IMAGE_EPOCH="${OTA_IMAGE_EPOCH}"
CZ_KERNEL_ABI="${OTA_KERNEL_ABI}"
EOF

timing "payload staging"
# Audit every userspace ELF binary in payload for unguarded ARMv8.1+ LSE instructions
# (Linux arm64 .ko modules use runtime CPU-feature ALTERNATIVE tables rather than outline-atomics cbz w16/w8)
while IFS= read -r -d '' elf; do
    file "$elf" | grep -q 'ELF 64-bit' || continue
    if [[ "$(basename "$elf")" == "ov" ]]; then
        if ! { "$OBJDUMP_ARM" -d "$elf" 2>/dev/null || true; } | grep -qE '[[:space:]]ldaxr[[:space:]]'; then
            echo "ERROR: ov binary in OTA payload is missing ARMv8.0 ldaxr fallback instructions" >&2
            exit 1
        fi
        continue
    fi
    bad_lse="$("$OBJDUMP_ARM" -d "$elf" | awk '
        {
            if ($3 ~ /^(ldadd|ldclr|ldeor|ldset|swp|cas)[a-z]*$/ &&
                !((prev ~ /cbz[[:space:]]+w16,/ && prev2 ~ /ldrb[[:space:]]+w16,[[:space:]]*\[x16/) ||
                  (prev ~ /cbz[[:space:]]+w8,/  && prev2 ~ /ldrb[[:space:]]+w8,[[:space:]]*\[x8/))) {
                print $0
            }
            prev2 = prev
            prev = $0
        }
    ' | head -n 3)"
    if [[ -n "$bad_lse" ]]; then
        echo "ERROR: Unguarded ARMv8.1+ LSE atomic instruction in $elf:" >&2
        echo "$bad_lse" >&2
        exit 1
    fi
done < <(find "$PAYLOAD" -type f ! -name '*.ko' -print0)

timing "ARMv8.0 audit"
# cz-ota installs the files in this order. The links come last, so that no tool is ever a link to
# a program that is not there yet.
list_payload() {
    local kind
    cd "$1" || return
    for kind in f l; do
        find . -type "$kind" ! -name 'FILELIST.txt' ! -name 'FILEHASH.txt' | sed 's|^\./||' | LC_ALL=C sort
    done
}
(list_payload "$PAYLOAD") > "$PAYLOAD/FILELIST.txt"

echo "[3/4] Compressing OTA payload ($ARCHIVE_NAME) ..."
mkdir -p "$OUT_DIR"
chmod -R go-w "$PAYLOAD"
chmod 0440 "$PAYLOAD/etc/sudoers.d/czctl-helpers"

# FILEHASH.txt: what each FILELIST.txt path holds, so cz-ota can tell from the
# installed release's copy which files changed without reading the device's own.
# Tab-separated: "f <mode> <sha256 of contents> <path>" or "l - <sha256 of target> <path>".
# Written after the chmods above, because the mode is part of what changed.
python3 - "$PAYLOAD" <<'PY'
import hashlib, os, stat, sys
root = sys.argv[1]
with open(os.path.join(root, "FILELIST.txt"), encoding="utf-8") as f:
    rels = [l.strip() for l in f if l.strip()]
with open(os.path.join(root, "FILEHASH.txt"), "w", encoding="utf-8") as out:
    for rel in rels:
        p = os.path.join(root, rel)
        st = os.lstat(p)
        if stat.S_ISLNK(st.st_mode):
            digest = hashlib.sha256(os.fsencode(os.readlink(p))).hexdigest()
            out.write(f"l\t-\t{digest}\t{rel}\n")
            continue
        h = hashlib.sha256()
        with open(p, "rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                h.update(chunk)
        out.write(f"f\t{stat.S_IMODE(st.st_mode):04o}\t{h.hexdigest()}\t{rel}\n")
PY
chmod 0644 "$PAYLOAD/FILEHASH.txt"
timing "file manifest"
# One block and a 32 MiB window, so the big binaries share what they have in common: about
# a quarter smaller than xz -6. Unpacking needs the window in RAM, so keep it well under 414 MB.
xz_args=(-T1 --arm64 --lzma2=preset=9e,dict=32MiB,lc=2,lp=2,pb=2)
if [[ "$FAST_XZ" == 1 ]]; then
    xz_args=(-T0 -1)
fi
tar --sort=name --owner=0 --group=0 --numeric-owner -cf - -C "$PAYLOAD" . \
    | xz "${xz_args[@]}" > "$OUT_DIR/$ARCHIVE_NAME"

timing "compression"
# Security gate: every non-symlink entry in the OTA archive must be 0/0, non-group/world-writable,
# and /etc/sudoers.d/czctl-helpers must be mode 0440 (-r--r-----).
bad_ota_entries="$(tar -tvJf "$OUT_DIR/$ARCHIVE_NAME" | awk '
    $1 !~ /^l/ && ($2 != "0/0" || $1 ~ /^.....w/ || $1 ~ /^........w/) { print "BAD_PERM_OR_OWNER: " $0 }
    $6 == "./etc/sudoers.d/czctl-helpers" && $1 != "-r--r-----" { print "BAD_SUDOERS_MODE: " $0 }
')"
if [[ -n "$bad_ota_entries" ]]; then
    echo "ERROR: OTA archive failed ownership/mode security gate:" >&2
    echo "$bad_ota_entries" >&2
    exit 1
fi

SHA256="$(sha256sum "$OUT_DIR/$ARCHIVE_NAME" | awk '{print $1}')"
SIZE_BYTES="$(stat -c '%s' "$OUT_DIR/$ARCHIVE_NAME")"
(cd "$OUT_DIR" && printf '%s  %s\n' "$SHA256" "$ARCHIVE_NAME" > "${ARCHIVE_NAME}.sha256")

python3 - "$OUT_DIR/ota-manifest.json" \
    "$OTA_VERSION" "$OTA_BUILD_NUM" "$OTA_COMMIT" "$OTA_CHANNEL" "$OTA_BRANCH" \
    "$OTA_BUILD_DATE" "$OTA_IMAGE_EPOCH" "$OTA_KERNEL_ABI" \
    "$ARCHIVE_NAME" "$SIZE_BYTES" "$SHA256" "$OTA_DOWNLOAD_URL" "${OTA_NOTES:-}" <<'PY'
import json
import re
import subprocess
import sys

(
    out_path, ver, bnum, commit, channel, branch,
    built_at, epoch, kabi, archive, size_b, sha256, url, raw_notes
) = sys.argv[1:15]

notes = []
if raw_notes.strip():
    for line in raw_notes.replace("\\n", "\n").splitlines():
        # Drop the list marker only: a note can open with **bold**, which the device strips.
        clean = re.sub(r"^[-*+]\s+", "", line.strip()).strip()
        if clean:
            notes.append(clean)
else:
    try:
        log = subprocess.check_output(
            ["git", "log", "-n", "3", "--pretty=%s"],
            text=True,
            stderr=subprocess.DEVNULL,
        )
        for line in log.splitlines():
            if "[skip ci]" not in line and line.strip():
                notes.append(line.strip())
    except Exception:
        pass

manifest = {
    "format": 1,
    "version": ver,
    "build_num": int(bnum),
    "commit": commit,
    "channel": channel,
    "branch": branch,
    "built_at": built_at,
    "min_image_epoch": int(epoch),
    "kernel_abi": kabi,
    "archive": archive,
    "size_bytes": int(size_b),
    "sha256": sha256,
    "download_url": url,
    "notes": notes[:12],
}
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(manifest, f, indent=2)
    f.write("\n")
PY

echo "[4/4] Signing ota-manifest.json (if Ed25519 signing key provided) ..."
rm -f "$OUT_DIR/ota-manifest.json.sig"
KEY_TMP=""
if [[ -n "${OTA_SIGNING_KEY_FILE:-}" && -f "${OTA_SIGNING_KEY_FILE}" ]]; then
    KEY_SRC="$OTA_SIGNING_KEY_FILE"
elif [[ -n "${OTA_SIGNING_KEY:-}" ]]; then
    KEY_TMP="$(mktemp)"
    chmod 600 "$KEY_TMP"
    printf '%s\n' "$OTA_SIGNING_KEY" > "$KEY_TMP"
    KEY_SRC="$KEY_TMP"
else
    KEY_SRC=""
fi

if [[ -n "$KEY_SRC" ]]; then
    openssl pkeyutl -sign -inkey "$KEY_SRC" -rawin \
        -in "$OUT_DIR/ota-manifest.json" \
        -out "$OUT_DIR/ota-manifest.json.sig"
    [[ -n "$KEY_TMP" ]] && rm -f "$KEY_TMP"
    openssl pkeyutl -verify -pubin -inkey "$PUBKEY_FILE" \
        -sigfile "$OUT_DIR/ota-manifest.json.sig" -rawin \
        -in "$OUT_DIR/ota-manifest.json"
    echo "[+] Ed25519 signature verified against $PUBKEY_FILE"
else
    echo "[!] Note: OTA_SIGNING_KEY / OTA_SIGNING_KEY_FILE not set; generated unsigned ota-manifest.json"
fi

timing "archive audit and signing"
echo "[+] Built OTA bundle: $OUT_DIR/$ARCHIVE_NAME ($(du -h "$OUT_DIR/$ARCHIVE_NAME" | awk '{print $1}'), build ${OTA_BUILD_NUM})"
