#!/usr/bin/env bash
# deploy-live.sh — Unified live SSH deployer for Kali Cyberdeck Edition on M5Stack CardputerZero
#
# Builds & deploys in one idempotent SSH session:
#   1. Cortex-A53 ARM64 `czctl` shell (with `flipctl` symlink), unified `kali-usb-deck`,
#      and `cz-term` (`cz-flipper-term`)
#   2. App `.fap.sh` bundles, `:8899` Web KVM assets, `.duck` & `.ir` payloads, `umtprd.conf`
#   3. Native `320x170` C framebuffer utilities (`libcz_fb_lcd.so`),
#      Kali boot splash, and stock on-demand M5 `APPLaunch` (`0.6.111+` + `Kali Cyberdeck` return card)
#   4. Composite USB-C OTG Arsenal (`cz-usb-gadget`, `cz-flipper-gadget`, `cz-badusb`) & `cz-ui-mode`
#   5. IMX219 camera `/opt/rpi-libcamera` `0.7.2` SONAME alignment & `/usr/bin/camera_app` fix
#
# Usage:
#   ./scripts/deploy-live.sh kali@<cardputer-ip> [--rebuild] [--skip-apt] [--keep-applaunch] [--reset-configs]

set -euo pipefail
umask 022

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
PREBUILT_DIR="${PREBUILT_SHELL_DIR:-$REPO_ROOT/work/prebuilt-shell}"
CAM_CACHE_DIR="$REPO_ROOT/cache/camera"

parse_deploy_args() {
    TARGET=""
    REBUILD=0
    SKIP_APT=0
    RESET_CONFIGS=0
    UI_MODE="czctl"

    local arg
    for arg in "$@"; do
        case "$arg" in
            --rebuild)        REBUILD=1 ;;
            --skip-apt)       SKIP_APT=1 ;;
            --keep-applaunch) UI_MODE="applaunch" ;;
            --reset-configs)  RESET_CONFIGS=1 ;;
            -h|--help)
                echo "Usage: $0 kali@<cardputer-ip> [--rebuild] [--skip-apt] [--keep-applaunch] [--reset-configs]"
                exit 0
                ;;
            -*)
                echo "Unknown option: $arg" >&2
                exit 1
                ;;
            *)
                if [[ -z "$TARGET" ]]; then
                    TARGET="$arg"
                else
                    echo "Unknown argument: $arg" >&2
                    exit 1
                fi
                ;;
        esac
    done

    if [[ -z "$TARGET" ]]; then
        echo "Usage: $0 kali@<cardputer-ip> [--rebuild] [--skip-apt] [--keep-applaunch] [--reset-configs]" >&2
        exit 1
    fi
}
parse_deploy_args "$@"

need_build="$REBUILD"
for sb in czctl kali-usb-deck cz-deck cz-cap cz-sys cz-wardrive-mon cz-timesync cz-mesh-pipe cz-term cz-qr-scan cz-camera-engine cz-unleashed cz-jack-guard ov hev-socks5-tunnel zmx zmx.real; do
    [[ -x "$PREBUILT_DIR/bin/$sb" ]] || need_build=1
done
for ub in panel qemu-system-arm; do
    [[ -x "$PREBUILT_DIR/lib/cz-unleashed/$ub" ]] || need_build=1
done
if [[ "$need_build" -eq 0 ]]; then
    inputs="$("$SCRIPT_DIR/cz-shell-inputs.sh")"
    if [[ ! -f "$PREBUILT_DIR/.inputs.sha256" || "$inputs" != "$(<"$PREBUILT_DIR/.inputs.sha256")" ]]; then
        echo "[*] Staged shell inputs changed or unknown; rebuilding"
        need_build=1
    fi
fi
if [[ "$need_build" -eq 1 ]]; then
    PREBUILT_SHELL_DIR="$PREBUILT_DIR" "$REPO_ROOT/scripts/build-cz-shell.sh"
fi

# Ensure SHA256-verified M5 CameraApp 1.0.4+, APPLaunch 0.6.111+, & RPi libcamera runtime debs are cached locally
python3 "$REPO_ROOT/scripts/resolve-upstream.py" resolve-camera \
    --lock-file "$REPO_ROOT/upstream.lock.json" \
    --cache-dir "$REPO_ROOT/cache"
python3 "$REPO_ROOT/scripts/resolve-upstream.py" resolve-launcher \
    --lock-file "$REPO_ROOT/upstream.lock.json" \
    --cache-dir "$REPO_ROOT/cache"
CAMERA_APP_DEB="$(ls "$REPO_ROOT/cache/apps/active/"*[Cc]amera*_arm64.deb "$REPO_ROOT/cache/apps/locked/"*[Cc]amera*_arm64.deb 2>/dev/null | head -n1)"
[[ -n "$CAMERA_APP_DEB" && -f "$CAMERA_APP_DEB" ]] || { echo "ERROR: Camera app .deb missing in cache/apps" >&2; exit 1; }
APPLAUNCH_DEB="$(ls "$REPO_ROOT/cache/apps/active/applaunch_"*_arm64.deb "$REPO_ROOT/cache/apps/locked/applaunch_"*_arm64.deb 2>/dev/null | head -n1)"
[[ -n "$APPLAUNCH_DEB" && -f "$APPLAUNCH_DEB" ]] || { echo "ERROR: APPLaunch .deb missing in cache/apps" >&2; exit 1; }

TMP_BUNDLE="$(mktemp -d)"
trap 'rm -rf "$TMP_BUNDLE"' EXIT

mkdir -p "$TMP_BUNDLE/c-src" \
         "$TMP_BUNDLE/usr/bin" \
         "$TMP_BUNDLE/usr/local/bin" \
         "$TMP_BUNDLE/usr/lib/cz-unleashed" \
         "$TMP_BUNDLE/usr/share/doc/cz-unleashed" \
         "$TMP_BUNDLE/usr/share/applications" \
         "$TMP_BUNDLE/usr/share/czctl/assets" \
         "$TMP_BUNDLE/usr/share/czctl/apps" \
         "$TMP_BUNDLE/usr/share/czctl/payloads" \
         "$TMP_BUNDLE/usr/share/czctl/desktop" \
         "$TMP_BUNDLE/etc/default" \
         "$TMP_BUNDLE/etc/sudoers.d" \
         "$TMP_BUNDLE/etc/umtprd" \
         "$TMP_BUNDLE/etc/systemd/system" \
         "$TMP_BUNDLE/etc/udev/rules.d" \
         "$TMP_BUNDLE/camera-debs"

cp "$REPO_ROOT/src/Makefile" \
   "$REPO_ROOT/src/libcz_fb_lcd.c" \
   "$REPO_ROOT/src/libcz_mtp_gate.c" \
   "$REPO_ROOT/src/cz-splash.c" \
   "$TMP_BUNDLE/c-src/"

cp "$REPO_ROOT/scripts/gen-kali-splash.py" \
   "$REPO_ROOT/scripts/configure-kali-launcher.py" \
   "$TMP_BUNDLE/"

cp -a "$PREBUILT_DIR/bin/"* "$TMP_BUNDLE/usr/bin/"
for sb in "$PREBUILT_DIR/bin/"*; do
    sb_name="$(basename "$sb")"
    [[ "$sb_name" == cz-* ]] && ln -sfn "../../bin/$sb_name" "$TMP_BUNDLE/usr/local/bin/$sb_name"
done
cp -a "$PREBUILT_DIR/lib/cz-unleashed/." "$TMP_BUNDLE/usr/lib/cz-unleashed/"
cp -a "$PREBUILT_DIR/share/doc/cz-unleashed/." "$TMP_BUNDLE/usr/share/doc/cz-unleashed/"
[[ -f "$REPO_ROOT/docs/flipper-zero-unleashed.md" ]] && \
    install -m 644 "$REPO_ROOT/docs/flipper-zero-unleashed.md" "$TMP_BUNDLE/usr/share/doc/cz-unleashed/README.md"
cp -a "$PREBUILT_DIR/share/czctl/assets/remote" "$TMP_BUNDLE/usr/share/czctl/assets/remote"
cp -a "$PREBUILT_DIR/share/czctl/apps/." "$TMP_BUNDLE/usr/share/czctl/apps/"
find "$TMP_BUNDLE/usr/share/czctl/apps" -type f \( -name '*.fap.sh' -o -name '*.AppImage' \) -exec chmod 0755 {} +
cp -a "$REPO_ROOT/overlays/payloads/"* "$TMP_BUNDLE/usr/share/czctl/payloads/"
cp -a "$REPO_ROOT/overlays/ota/ota-pub.pem" "$TMP_BUNDLE/usr/share/czctl/ota-pub.pem"
mkdir -p "$TMP_BUNDLE/usr/share/czctl/ota-tools" "$TMP_BUNDLE/etc"
cp -a "$REPO_ROOT/scripts/configure-kali-launcher.py" "$TMP_BUNDLE/usr/share/czctl/ota-tools/"
cp -a "$REPO_ROOT/scripts/gen-kali-splash.py" "$TMP_BUNDLE/usr/share/czctl/ota-tools/"
cp -a "$REPO_ROOT/src/powerfail_suo.c" "$TMP_BUNDLE/usr/share/czctl/ota-tools/powerfail_suo.c"
cp -a "$REPO_ROOT/overlays/etc/umtprd/umtprd.conf" "$TMP_BUNDLE/etc/umtprd/umtprd.conf"

DEPLOY_GIT_REV="$(git -C "$REPO_ROOT" rev-parse --short=7 HEAD 2>/dev/null || echo unknown)"
DEPLOY_BUILD_NUM="${CZ_BUILD_NUM:-$(date -u +%s)}"
DEPLOY_VERSION="${CZ_VERSION:-v$(date -u +%Y.%m.%d)}"
DEPLOY_KABI="$(python3 -c 'import json; print(json.load(open("'"$REPO_ROOT/upstream.lock.json"'"))["kernel"]["kver"])' 2>/dev/null || echo 6.18.39+rpt-rpi-v8)"
cat > "$TMP_BUNDLE/etc/cz-release" <<CZREL
CZ_VERSION="${DEPLOY_VERSION}"
CZ_BUILD_NUM="${DEPLOY_BUILD_NUM}"
CZ_COMMIT="${DEPLOY_GIT_REV}"
CZ_CHANNEL="release"
CZ_BUILD_DATE="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
CZ_IMAGE_EPOCH="1"
CZ_KERNEL_ABI="${DEPLOY_KABI}"
CZREL

cp -a "$REPO_ROOT/overlays/rootfs" "$TMP_BUNDLE/rootfs-overlay"
find "$TMP_BUNDLE/rootfs-overlay" \( -name '__pycache__' -o -name '*.pyc' \) -prune -exec rm -rf {} +
"$REPO_ROOT/scripts/install-notices.sh" "$TMP_BUNDLE/rootfs-overlay/usr/share/doc/czctl"
cp -a "$REPO_ROOT/overlays/defaults" "$TMP_BUNDLE/defaults-overlay"
cp -a "$REPO_ROOT/overlays/etc/sudoers.d/czctl-helpers" "$TMP_BUNDLE/etc/sudoers.d/czctl-helpers"
for s in cz-kali-menu cz-kali-pkgs cz-usb-gadget cz-flipper-gadget cz-badusb cz-ui-mode cz-hw-status cz-hdmi-hotplug cz-desktop-session cz-desktop-ctl cz-desktop-bar cz-desktop-deps cz-tiling-tutorial gen-kali-wallpaper.py cz-stealth cz-share px cz-ota cz-cap-uart cz-boot-config monstart monstop cz-ov cz-term80 cz-keyboard-layout cz-browser cz-pkg cz-camera cz-session cz-nfc-cli cz-board cz-boot-status cz-harden; do
    cp -a "$REPO_ROOT/scripts/$s" "$TMP_BUNDLE/usr/bin/$s"
    ln -sfn "../../bin/$s" "$TMP_BUNDLE/usr/local/bin/$s"
done
mkdir -p "$TMP_BUNDLE/usr/share/czctl/board"
for s in cz-v3-keys cz-v3-board cz-v3-headphones; do
    dtc -@ -q -I dts -O dtb -o "$TMP_BUNDLE/usr/share/czctl/board/$s.dtbo" "$REPO_ROOT/overlays/boot/$s.dts"
done
cp -a "$REPO_ROOT/scripts/gpspipe" "$TMP_BUNDLE/usr/local/bin/gpspipe"
cp -a "$REPO_ROOT/scripts/bench-cma-stress.sh" "$TMP_BUNDLE/usr/local/bin/bench-cma-stress.sh"

cp -a "$REPO_ROOT/overlays/desktop/sway-config" "$TMP_BUNDLE/usr/share/czctl/desktop/sway-config"
cp -a "$REPO_ROOT/overlays/desktop/foot.ini" "$TMP_BUNDLE/usr/share/czctl/desktop/foot.ini"
cp -a "$REPO_ROOT/overlays/desktop/fuzzel.ini" "$TMP_BUNDLE/usr/share/czctl/desktop/fuzzel.ini"
cp -a "$REPO_ROOT/overlays/desktop/earlyoom.default" "$TMP_BUNDLE/etc/default/earlyoom"
cp -a "$REPO_ROOT/overlays/desktop/cz-tiling-tutorial.desktop" "$TMP_BUNDLE/usr/share/applications/cz-tiling-tutorial.desktop"

cp -a "$REPO_ROOT/overlays/systemd/czctl.service" "$TMP_BUNDLE/etc/systemd/system/czctl.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-desktop.service" "$TMP_BUNDLE/etc/systemd/system/cz-desktop.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-desktop-vnc.service" "$TMP_BUNDLE/etc/systemd/system/cz-desktop-vnc.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-desktop-web.service" "$TMP_BUNDLE/etc/systemd/system/cz-desktop-web.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-desktop-deps.service" "$TMP_BUNDLE/etc/systemd/system/cz-desktop-deps.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-hdmi-hotplug.service" "$TMP_BUNDLE/etc/systemd/system/cz-hdmi-hotplug.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-stealth.service" "$TMP_BUNDLE/etc/systemd/system/cz-stealth.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-zcompdump.service" "$TMP_BUNDLE/etc/systemd/system/cz-zcompdump.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-board.service" "$TMP_BUNDLE/etc/systemd/system/cz-board.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-ui-ensure.service" "$TMP_BUNDLE/etc/systemd/system/cz-ui-ensure.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-vault-shutdown.service" "$TMP_BUNDLE/etc/systemd/system/cz-vault-shutdown.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-boot-status.service" "$TMP_BUNDLE/etc/systemd/system/cz-boot-status.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-splash.service" "$TMP_BUNDLE/etc/systemd/system/cz-splash.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-tunnel-ssh@.service" "$TMP_BUNDLE/etc/systemd/system/cz-tunnel-ssh@.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-tunnel-tor@.service" "$TMP_BUNDLE/etc/systemd/system/cz-tunnel-tor@.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-tunnel-hev@.service" "$TMP_BUNDLE/etc/systemd/system/cz-tunnel-hev@.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-tunnel-redsocks@.service" "$TMP_BUNDLE/etc/systemd/system/cz-tunnel-redsocks@.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-tunnel-dnsmasq@.service" "$TMP_BUNDLE/etc/systemd/system/cz-tunnel-dnsmasq@.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-tunnel-ca-http.service" "$TMP_BUNDLE/etc/systemd/system/cz-tunnel-ca-http.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-tunnel-portal-grace.service" "$TMP_BUNDLE/etc/systemd/system/cz-tunnel-portal-grace.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-tunnel-singbox@.service" "$TMP_BUNDLE/etc/systemd/system/cz-tunnel-singbox@.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-tunnel-ligolo@.service" "$TMP_BUNDLE/etc/systemd/system/cz-tunnel-ligolo@.service"
cp -a "$REPO_ROOT/overlays/systemd/cz-tunnel-tailscale@.service" "$TMP_BUNDLE/etc/systemd/system/cz-tunnel-tailscale@.service"
cp -a "$REPO_ROOT/overlays/systemd/72-seat-cardputer-czctl.rules" "$TMP_BUNDLE/etc/udev/rules.d/72-seat-cardputer-czctl.rules"
cp -a "$REPO_ROOT/overlays/systemd/91-cz-hdmi-hotplug.rules" "$TMP_BUNDLE/etc/udev/rules.d/91-cz-hdmi-hotplug.rules"
cp -a "$REPO_ROOT/overlays/systemd/10-cz-lan0.link" "$TMP_BUNDLE/10-cz-lan0.link"

mkdir -p "$TMP_BUNDLE/camera-debs/runtime"
cp -a "$CAM_CACHE_DIR/"*.deb "$TMP_BUNDLE/camera-debs/runtime/"
cp -a "$CAMERA_APP_DEB" "$TMP_BUNDLE/camera-debs/camera-app.deb"
cp -a "$APPLAUNCH_DEB" "$TMP_BUNDLE/camera-debs/applaunch.deb"

SHIM_UNPACK="$TMP_BUNDLE/cam-rt-probe"
mkdir -p "$SHIM_UNPACK"
for rdeb in "$CAM_CACHE_DIR/libcamera0."*.deb; do
    [[ -f "$rdeb" ]] && dpkg-deb -x "$rdeb" "$SHIM_UNPACK"
done
SONAME_VER="$(basename "$(ls "$SHIM_UNPACK/usr/lib/aarch64-linux-gnu/libcamera.so."0.*.* 2>/dev/null | sort -V | tail -n1)" 2>/dev/null | sed 's/^libcamera\.so\.//')"
SONAME_VER="${SONAME_VER:-0.8.0}"
ABI_XY="$(printf '%s' "$SONAME_VER" | cut -d. -f1-2)"
rm -rf "$SHIM_UNPACK"

SHIM_STAGE="$TMP_BUNDLE/cz-rpi-libcamera-shim"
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
dpkg-deb --root-owner-group -Zxz --build "$SHIM_STAGE" "$TMP_BUNDLE/camera-debs/cz-rpi-libcamera.deb" >/dev/null
rm -rf "$SHIM_STAGE"

cp -a "$REPO_ROOT/scripts/camera_app.wrapper" "$TMP_BUNDLE/camera-debs/camera_app.wrapper"
cp -a "$REPO_ROOT/scripts/rpicam.wrapper" "$TMP_BUNDLE/camera-debs/rpicam.wrapper"

cat > "$TMP_BUNDLE/_deploy_helpers.sh" <<'HELPERS'
#!/usr/bin/env bash

deploy_migration_needed() {
    local root="${CZ_DEPLOY_ROOT:-}"
    [[ "${RESET_CONFIGS:-0}" == "1" || ! -f "$root/var/lib/cz-ota/migrations/$1.done" ]]
}

mark_deploy_migration_done() {
    local root="${CZ_DEPLOY_ROOT:-}"
    install -d -m 755 "$root/var/lib/cz-ota/migrations"
    printf '1\n' > "$root/var/lib/cz-ota/migrations/$1.done"
}

deploy_conffile() {
    local src="$1" rel="$2" mode="${3:-0644}"
    python3 - "$src" "$rel" "$mode" "${RESET_CONFIGS:-0}" "${CZ_DEPLOY_ROOT:-/}" <<'PY'
import hashlib
import os
import shutil
import stat
import sys

src, rel, mode_str, reset_flag, root_arg = sys.argv[1:6]
rel = rel.lstrip("/")
mode = int(mode_str, 8)
reset = (reset_flag == "1")
ROOT = os.path.join(root_arg or "/", "")

KNOWN_STOCK_SHA256 = dict((
    ("etc/default/gpsd", {
        "64cda65ebc52eb08665bcc8c605436db86c6917e3b382dee833bb5986af9888d",
        "8e8284ef6c7d0b4d6ac3de6b32fd1ff927e57050f7af330edc2f567241c2cdb3",
    }),
    ("etc/default/earlyoom", {
        "166c9bbbb69eda6916e32cbc5f2857a042b9a2639f23209b9e198005f5e204f2",
    }),
    ("etc/default/zramswap", {
        "44a399c502dbf8682baf178055ca843d9ad03b4fbf51667c177478ce0f781e49",
    }),
    ("etc/umtprd/umtprd.conf", {
        "6fd32a8144a920918d6b69ecbc1a2133b2939874f7e7dd795589f3ee68f775e9",
        "61e6395dd66aac91a715d713a047025ede00a54b0935842686966ede30b47d34",
    }),
    ("etc/gtk-3.0/settings.ini", {
        "06b9a60b2a92561f286cc1792c54926c8150c8d3a9eb1add735a125b47458e67",
    }),
    ("etc/xdg/mimeapps.list", {
        "13fe1fb5aef8dca97129d709706346f4ca2172ee821fa18f5b220f45abea88b8",
    }),
    ("etc/initramfs-tools/modules", {
        "42dea09196618a91511121a155f9b258e953fd29564613c0f3ca5d628279464b",
    }),
    ("etc/chromium.d/zz-cz-lowram", {
        "292ebdb6bf9c8b4e846c6520aed3c2de9a78b2a46d4665fd21216126522b9305",
    }),
    ("etc/chromium.d/50-cz-lowram", {
        "5f3e3d60950ec84cb30cd2f28efd2403b5aa4575862639c6698fed08d3850405",
        "292ebdb6bf9c8b4e846c6520aed3c2de9a78b2a46d4665fd21216126522b9305",
    }),
))

def beside_name(rel, suffix):
    # Chromium reads every file in its folder but *.dpkg*.
    return rel + (".dpkg" if rel.startswith("etc/chromium.d/") else "") + suffix

def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()

def atomic_install(sp, dp, fmode):
    parent = os.path.dirname(dp)
    os.makedirs(parent, exist_ok=True)
    tmp = os.path.join(parent, f".{os.path.basename(dp)}.deploy.{os.getpid()}")
    try:
        shutil.copy2(sp, tmp, follow_symlinks=False)
        os.chmod(tmp, fmode)
        os.replace(tmp, dp)
    finally:
        if os.path.lexists(tmp):
            try:
                os.unlink(tmp)
            except OSError:
                pass

def read_old_shipped_sha(rec_path, target_rel):
    try:
        with open(rec_path, encoding="utf-8") as f:
            lines = [ln.rstrip("\n") for ln in f if ln.strip()]
    except FileNotFoundError:
        return None
    for ln in lines:
        parts = ln.split("\t")
        if len(parts) == 6 and parts[0] in ("f", "l") and parts[5].strip().lstrip("/") == target_rel:
            return parts[2].strip() or None
        if len(parts) == 4 and parts[0].strip().lstrip("/") == target_rel:
            return parts[3].strip() or None
    return None

def update_installed_record(rec_path, target_rel, new_sha, fmode, dp):
    try:
        st = os.lstat(dp)
    except OSError:
        return
    # A device that never had an OTA has no record. Without one, the next OTA cannot tell
    # this default from an edit.
    lines = []
    if os.path.isfile(rec_path):
        with open(rec_path, encoding="utf-8") as f:
            lines = [ln.rstrip("\n") for ln in f if ln.strip()]
    os.makedirs(os.path.dirname(rec_path), exist_ok=True)
    out = []
    updated = False
    for ln in lines:
        parts = ln.split("\t")
        if len(parts) == 6 and parts[0] in ("f", "l") and parts[5].strip().lstrip("/") == target_rel:
            out.append(f"f\t{fmode:04o}\t{new_sha}\t{st.st_size}\t{st.st_mtime_ns}\t{target_rel}")
            updated = True
        elif len(parts) == 4 and parts[0].strip().lstrip("/") == target_rel:
            out.append(f"{target_rel}\t{st.st_size}\t{st.st_mtime_ns}\t{new_sha}")
            updated = True
        elif len(parts) == 3 and parts[0].strip().lstrip("/") == target_rel:
            out.append(f"{target_rel}\t{st.st_size}\t{st.st_mtime_ns}\t{new_sha}")
            updated = True
        else:
            out.append(ln)
    if not updated:
        out.append(f"f\t{fmode:04o}\t{new_sha}\t{st.st_size}\t{st.st_mtime_ns}\t{target_rel}")
    tmp = rec_path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        for ln in out:
            f.write(ln + "\n")
    os.replace(tmp, rec_path)

if not os.path.isfile(src):
    raise SystemExit(0)

dp = ROOT + rel
rec_path = ROOT + "var/lib/cz-ota/installed.files"
new_sha = sha256_file(src)

if reset:
    atomic_install(src, dp, mode)
    if os.path.lexists(ROOT + beside_name(rel, ".cz-new")):
        try:
            os.unlink(ROOT + beside_name(rel, ".cz-new"))
        except OSError:
            pass
    update_installed_record(rec_path, rel, new_sha, mode, dp)
    raise SystemExit(0)

if not os.path.lexists(dp):
    atomic_install(src, dp, mode)
    update_installed_record(rec_path, rel, new_sha, mode, dp)
    raise SystemExit(0)

st_dp = os.lstat(dp)
old_sha = read_old_shipped_sha(rec_path, rel)
stock_set = KNOWN_STOCK_SHA256.get(rel, set())

if stat.S_ISREG(st_dp.st_mode):
    disk_sha = sha256_file(dp)
    if old_sha is not None:
        unmodified = (disk_sha == old_sha)
        upstream_changed = (new_sha != old_sha)
    else:
        unmodified = (disk_sha in stock_set) or (disk_sha == new_sha)
        upstream_changed = (new_sha not in stock_set and new_sha != disk_sha)
else:
    disk_sha = None
    unmodified = False
    upstream_changed = (new_sha != old_sha) if old_sha is not None else (new_sha not in stock_set)

if unmodified:
    if disk_sha != new_sha or f"{stat.S_IMODE(st_dp.st_mode):04o}" != f"{mode:04o}":
        atomic_install(src, dp, mode)
else:
    if upstream_changed and disk_sha != new_sha:
        atomic_install(src, ROOT + beside_name(rel, ".cz-new"), mode)

update_installed_record(rec_path, rel, new_sha, mode, dp)
PY
}

# Our own copies in /etc hide the defaults that are now in /usr.
cleanup_legacy_vendor_etc_dropins() {
    local root="${CZ_DEPLOY_ROOT:-}" row path sha
    local zz="$root/etc/chromium.d/zz-cz-lowram" new50="$root/etc/chromium.d/50-cz-lowram"
    rm -f "$root/etc/chromium.d/99-cz-lowram"
    while read -r row; do
        [[ -n "$row" ]] || continue
        path="$root/${row%%:*}"
        [[ -f "$path" && ! -L "$path" ]] || continue
        sha="$(sha256sum < "$path")"
        if [[ "${RESET_CONFIGS:-0}" == "1" || "${row#*:}" == *"${sha%% *}"* ]]; then
            rm -f "$path"
        fi
    done <<'ROWS'
etc/chromium.d/zz-cz-lowram:5f3e3d60950ec84cb30cd2f28efd2403b5aa4575862639c6698fed08d3850405,292ebdb6bf9c8b4e846c6520aed3c2de9a78b2a46d4665fd21216126522b9305
etc/NetworkManager/conf.d/20-wifi-powersave.conf:9382eae12d1827043efdc6a11f42bd9ccedb99eabc6b0447a7daac87d953faee
etc/NetworkManager/conf.d/25-cz-privacy.conf:dbe031b742dfbaca19133e07c9b1a0a6ec2b8ff6e45c2b388ff5719386ea5f46
etc/sysctl.d/50-cz-network.conf:2d7e11231f1728cb152799107dfc329a6b05a739ae4e335c5386dd5f123d2f29
etc/systemd/journald.conf.d/volatile.conf:b86aaef6227a5824e04d89c3ce772d8479fadd5e6a1e13d908cce627bfd5f7cc
etc/modules-load.d/cardputerzero.conf:9fb4fd38f16afb08ecadcbc5e090dbd34ab19a6290b86296ef153fc13bff4680,a1b0b368b2d7c3ac0ee06ba9e842fc24686edb078ce84b403fa410617124eb1e,ae611e8b8ec902a879609c4084f0ca1351ea89634b0a10cd41ba9d46deeb6f74
etc/czctl/ov-config.yaml:f0f3d10d3cf7a10e8d76095837f69e533cffa157b9a684002e37a2cef553ea0d
etc/czctl/tealdeer/config.toml:607c33ee73ac1c0e1f79df816391b253126ff5868e5e79d416b11bf23765a858,ec0f004abc58cfec141d99304b6743d471bb03210609bd0628dd82490e57ccf0
ROWS
    # What is left at the old name is an edit.
    [[ -f "$zz" && ! -L "$zz" ]] || return 0
    if [[ -f "$new50" ]]; then
        sha="$(sha256sum < "$new50")"
        [[ "$sha" == "$(sha256sum < "$zz")" || "5f3e3d60950ec84cb30cd2f28efd2403b5aa4575862639c6698fed08d3850405 292ebdb6bf9c8b4e846c6520aed3c2de9a78b2a46d4665fd21216126522b9305" == *"${sha%% *}"* ]] || return 0
    fi
    mv -f "$zz" "$new50"
}

boot_unit_off() {
    local dir="${CZ_DEPLOY_ROOT:-}/etc/systemd/system" link
    [[ -e "$dir/$1" || -L "$dir/$1" ]] || return 1
    [[ "$(readlink "$dir/$1" 2>/dev/null)" != /dev/null ]] || return 0
    for link in "$dir"/*.target.wants/"$1" "$dir"/*.target.wants/"${2:-$1}"; do
        [[ ! -L "$link" ]] || return 1
    done
    return 0
}

clear_cz_new_sidecars() {
    local root="${CZ_DEPLOY_ROOT:-}"
    local rel
    for rel in \
        etc/default/gpsd \
        etc/default/earlyoom \
        etc/default/zramswap \
        etc/umtprd/umtprd.conf \
        etc/gtk-3.0/settings.ini \
        etc/xdg/mimeapps.list \
        etc/initramfs-tools/modules \
        etc/bluetooth/main.conf \
        etc/chromium.d/50-cz-lowram \
        etc/chromium.d/zz-cz-lowram \
        etc/zsh/zshrc \
        etc/bash.bashrc \
        etc/czctl/desktop/sway-config \
        etc/czctl/desktop/foot.ini \
        etc/czctl/desktop/fuzzel.ini \
        etc/czctl/chawan/config.toml; do
        rm -f "$root/$rel.cz-new" "$root/$rel.dpkg.cz-new"
    done
    rm -f "$root/var/lib/cz-ota/last-cz-new.list"
}

sync_boot_config_file() {
    local _bcfg="$1"
    [[ -f "$_bcfg" && -w "$_bcfg" ]] || return 0
    if ! grep -qxF 'dtparam=act_led_trigger=mmc0' "$_bcfg"; then
        sed -i '/^dtparam=audio=off$/a dtparam=act_led_trigger=mmc0' "$_bcfg"
    fi
    sed -i '/^arm_freq_min=/d' "$_bcfg"
    if [[ "${RESET_CONFIGS:-0}" == "1" ]]; then
        sed -i '/^arm_boost=/d' "$_bcfg"
        python3 - "$_bcfg" <<'PY'
import sys
p = sys.argv[1]
with open(p, encoding="utf-8", errors="surrogateescape") as f:
    lines = f.readlines()
out = []
in_fence = False
for ln in lines:
    s = ln.rstrip("\r\n")
    if s == "# BEGIN CZ-MANAGED":
        in_fence = True
    elif s == "# END CZ-MANAGED":
        in_fence = False
    elif not in_fence and s.startswith("core_freq_min="):
        continue
    out.append(ln)
with open(p, "w", encoding="utf-8", errors="surrogateescape") as f:
    f.writelines(out)
PY
        if grep -qE '^gpu_mem=' "$_bcfg"; then
            sed -i 's|^gpu_mem=.*|gpu_mem=48|' "$_bcfg"
        fi
    fi
    if ! grep -qE '^gpu_mem=' "$_bcfg"; then
        sed -i '/^dtoverlay=vc4-kms-v3d/a gpu_mem=48' "$_bcfg"
    fi
    local kv k
    # A value that differs from ours and from an old default (after the colon) is the user's.
    for kv in "auto_initramfs=0:1" "display_auto_detect=0:1" "ignore_lcd=1" "force_eeprom_read=0" "disable_splash=1" \
              "enable_tvout=0" "boot_delay=0" "disable_poe_fan=1" "initial_turbo=20:15"; do
        k="${kv%%=*}"
        if ! grep -qE "^${k}=" "$_bcfg"; then
            sed -i "/^disable_overscan=1$/a ${kv%:*}" "$_bcfg"
        elif [[ "${RESET_CONFIGS:-0}" == "1" ]]; then
            sed -i "s|^${k}=.*|${kv%:*}|" "$_bcfg"
        elif [[ "$kv" == *:* ]]; then
            sed -i "s|^${k}=${kv#*:}\$|${kv%:*}|" "$_bcfg"
        fi
    done
    for kv in "arm_freq=1000" "gpu_freq_min=150" "sdram_freq_min=250" "over_voltage_min=-2"; do
        k="${kv%%=*}"
        if grep -qE "^${k}=" "$_bcfg"; then
            if [[ "${RESET_CONFIGS:-0}" == "1" ]]; then
                sed -i "s|^${k}=.*|${kv}|" "$_bcfg"
            fi
        elif grep -q '^disable_overscan=1$' "$_bcfg"; then
            sed -i "/^disable_overscan=1$/a ${kv}" "$_bcfg"
        else
            printf '%s\n' "$kv" >> "$_bcfg"
        fi
    done
}

patch_deploy_cmdline() {
    local cmd_file="$1"
    [[ -f "$cmd_file" && -w "$cmd_file" ]] || return 0
    local line changed=0 tok
    line="$(tr -d '\r\n' < "$cmd_file")"
    if [[ "${RESET_CONFIGS:-0}" == "1" ]]; then
        local out_tokens=() had_loglevel=0
        for tok in $line; do
            case "$tok" in
                debug) changed=1 ;;
                loglevel=*)
                    if (( ! had_loglevel )); then
                        out_tokens+=("loglevel=3")
                        had_loglevel=1
                        [[ "$tok" != "loglevel=3" ]] && changed=1
                    else
                        changed=1
                    fi
                    ;;
                *) out_tokens+=("$tok") ;;
            esac
        done
        if (( ! had_loglevel )); then
            out_tokens+=("loglevel=3")
            changed=1
        fi
        line="${out_tokens[*]}"
    else
        if [[ ! " $line " =~ [[:space:]](loglevel=[^[:space:]]+|debug)[[:space:]] ]]; then
            line="${line:+$line }loglevel=3"
            changed=1
        fi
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

sync_kali_user_configs() {
    local launcher_py="${1:-}"
    local root="${CZ_DEPLOY_ROOT:-}"
    local khome="$root/home/kali"
    local kcfg="$khome/.config"
    local has_kali=0
    if [[ -z "$root" ]] && id kali >/dev/null 2>&1; then
        has_kali=1
    fi

    if [[ "${RESET_CONFIGS:-0}" == "1" ]]; then
        if [[ -d "$khome" && ! -L "$khome" ]]; then
            : > "$khome/.hushlogin"
            (( has_kali )) && chown -h kali:kali "$khome/.hushlogin"
            local xd
            for xd in sway foot fuzzel chawan; do
                rm -rf "${kcfg:?}/$xd"
                if [[ -d "$root/etc/skel/.config/$xd" ]]; then
                    mkdir -p -m 755 "$kcfg"
                    cp -a --no-preserve=ownership "$root/etc/skel/.config/$xd" "$kcfg/$xd"
                    (( has_kali )) && chown -R kali:kali "$kcfg/$xd"
                fi
            done
            rm -f "$kcfg/cardputerzero/config.json"
        fi
    fi

    if [[ -n "$launcher_py" && -f "$launcher_py" && -d "$root/usr/share/APPLaunch" ]]; then
        local had_kcfg=0 had_czcfg=0
        [[ -e "$kcfg" || -L "$kcfg" ]] && had_kcfg=1
        [[ -e "$kcfg/cardputerzero" || -L "$kcfg/cardputerzero" ]] && had_czcfg=1
        if [[ "${RESET_CONFIGS:-0}" == "1" ]]; then
            python3 "$launcher_py" --reset "${root:-/}"
        else
            python3 "$launcher_py" "${root:-/}"
        fi
        if (( has_kali )); then
            (( ! had_kcfg )) && [[ -d "$kcfg" && ! -L "$kcfg" ]] && chown -h kali:kali "$kcfg"
            (( ! had_czcfg )) && [[ -d "$kcfg/cardputerzero" && ! -L "$kcfg/cardputerzero" ]] && chown -h kali:kali "$kcfg/cardputerzero"
            [[ -f "$kcfg/cardputerzero/config.json" && ! -L "$kcfg/cardputerzero/config.json" ]] && chown -h kali:kali "$kcfg/cardputerzero/config.json"
        fi
    fi
}
HELPERS
chmod 755 "$TMP_BUNDLE/_deploy_helpers.sh"

cat > "$TMP_BUNDLE/_deploy_remote.sh" <<REMOTE
#!/usr/bin/env bash
set -euo pipefail
umask 022
RESET_CONFIGS="$RESET_CONFIGS"
# A running responder keeps its old library when the panel is replaced.
check_mtp_idle() {
    if [[ -e /sys/kernel/config/usb_gadget/kali_cz/configs/c.1/ffs.mtp ]] ||
        systemctl is-active --quiet cz-mtp.service || pgrep -x umtprd >/dev/null; then
        echo "ERROR: Finish transfers and switch MTP to USB Net before live deployment." >&2
        exit 1
    fi
}
exec 9>/run/cz-mtp-update.lock
flock -n 9 || { echo "ERROR: MTP startup or another deployment is in progress." >&2; exit 1; }
check_mtp_idle
rm -rf /tmp/cz-live-sync
cd "\$(dirname "\$0")"
source ./_deploy_helpers.sh
if [[ "\$RESET_CONFIGS" == "1" ]]; then
    clear_cz_new_sidecars
fi
visudo -cqf etc/sudoers.d/czctl-helpers

# Read before the install below puts the boot links back.
czctl_off=0
desktop_off=0
if [[ "\$RESET_CONFIGS" != "1" ]]; then
    boot_unit_off czctl.service flipctl.service && czctl_off=1
    boot_unit_off cz-desktop.service && desktop_off=1
fi

# 1. Remove excluded standalone demo packages & undo legacy APPLaunch/ZClaw/splash diversions
dpkg --purge m5cardputerzero-music m5cardputerzero-piano m5cardputerzero-keyboard-guide 2>/dev/null || true
rm -f /usr/share/APPLaunch/applications/{music,piano,keyboard-guide}.desktop

mkdir -p /usr/lib/cz-kali /usr/local/bin /usr/local/sbin
need_applaunch_reinstall=0
for leg_pair in \
    "/usr/share/APPLaunch/bin/M5CardputerZero-APPLaunch:/usr/lib/cz-kali/M5CardputerZero-APPLaunch.m5" \
    "/usr/share/APPLaunch/applications/zclaw.desktop:/usr/lib/cz-kali/zclaw.desktop.disabled" \
    "/usr/share/APPLaunch/bin/ZClaw:/usr/lib/cz-kali/ZClaw.disabled" \
    "/usr/share/APPLaunch/preinstalled-desktop-apps.tsv:/usr/lib/cz-kali/preinstalled-desktop-apps.tsv.disabled" \
    "/usr/share/APPLaunch/share/images/logo_lcd.png:/usr/lib/cz-kali/logo_lcd.png.m5" \
    "/usr/share/APPLaunch/share/images/lockscreen.png:/usr/lib/cz-kali/lockscreen.png.m5"; do
    orig_p="\${leg_pair%%:*}"
    div_p="\${leg_pair##*:}"
    if dpkg-divert --list "\$orig_p" 2>/dev/null | grep -q "\$orig_p"; then
        rm -f "\$orig_p"
        dpkg-divert --local --rename --remove "\$orig_p" || true
        need_applaunch_reinstall=1
    elif [[ -f "\$div_p" ]]; then
        cp -a "\$div_p" "\$orig_p" || true
        rm -f "\$div_p"
        need_applaunch_reinstall=1
    fi
done

# 2. Optionally install missing runtime packages via APT if reachable
if [[ "$SKIP_APT" -eq 0 ]]; then
    missing_pkgs=()
    command -v sway >/dev/null 2>&1 || missing_pkgs+=(sway)
    command -v umtprd >/dev/null 2>&1 || missing_pkgs+=(umtp-responder)
    command -v mkfs.vfat >/dev/null 2>&1 || missing_pkgs+=(dosfstools)
    command -v fusermount3 >/dev/null 2>&1 || missing_pkgs+=(fuse3)
    command -v usbip >/dev/null 2>&1 || missing_pkgs+=(usbip)
    for pkg in python3-requests python3-scapy kali-tweaks gpsd-tools python3-gps python3-pil python3-gi gir1.2-gtk-3.0 swaybg foot fuzzel xwayland wayvnc grim wl-clipboard seatd netsurf-gtk earlyoom libzbar0t64 libturbojpeg0 libsndfile1 pipewire-bin alsa-utils proxychains4 wireguard-tools nftables redsocks cryptsetup-bin e2fsprogs mount psmisc tio microsocks wget rtl-sdr rtl-433 libnfc-bin; do
        dpkg -s "\$pkg" >/dev/null 2>&1 || missing_pkgs+=("\$pkg")
    done
    if dpkg -s chromium >/dev/null 2>&1 && ! dpkg -s chromium-headless-shell >/dev/null 2>&1; then
        missing_pkgs+=(chromium-headless-shell)
    fi
    if [[ \${#missing_pkgs[@]} -gt 0 ]]; then
        echo "[*] Installing missing packages (\${missing_pkgs[*]}) via APT ..."
        if DEBIAN_FRONTEND=noninteractive apt-get update -qq 2>/dev/null; then
            DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
                -o Dpkg::Options::="--force-confdef" \
                -o Dpkg::Options::="--force-confold" \
                "\${missing_pkgs[@]}" || echo "[!] Warning: optional APT install failed; continuing."
            apt-get clean
        else
            echo "[!] Warning: APT offline; skipping optional package install (\${missing_pkgs[*]})."
        fi
    fi
fi

for tool in cryptsetup e2fsck mkfs.ext4 losetup; do
    command -v "\$tool" >/dev/null || { echo "Missing vault dependency: \$tool" >&2; exit 1; }
done

install -D -m 644 usr/share/czctl/ota-tools/powerfail_suo.c /usr/share/czctl/ota-tools/powerfail_suo.c

# Rebuild & hot-reload hardened powerfail_suo.ko (+ 150 ms DT overlay) when kernel headers are present
if [[ -f /usr/share/czctl/ota-tools/powerfail_suo.c && -d "/usr/lib/modules/\$(uname -r)/build" ]] && command -v make >/dev/null 2>&1; then
    install -d -m 755 /var/lib/cz-ota "/usr/lib/modules/\$(uname -r)/extra"
    _pf_sha="\$(sha256sum /usr/share/czctl/ota-tools/powerfail_suo.c | awk '{print \$1}'):\$(uname -r)"
    _pf_prev="\$(cat /var/lib/cz-ota/powerfail_suo.sha256 2>/dev/null || true)"
    if [[ "\$_pf_sha" != "\$_pf_prev" || "\$(cat /sys/module/powerfail_suo/version 2>/dev/null)" != 3 ]]; then
        echo "[*] Building & hot-loading synchronous powerfail_suo.ko for \$(uname -r) ..."
        for _t in gcc gcc-ar gcc-nm gcc-ranlib; do
            if command -v "aarch64-linux-gnu-\${_t}" >/dev/null 2>&1 && [[ ! -e "/usr/bin/aarch64-linux-gnu-\${_t}-14" ]]; then
                ln -sf "aarch64-linux-gnu-\${_t}" "/usr/bin/aarch64-linux-gnu-\${_t}-14" 2>/dev/null || true
            fi
        done
        _pf_tmp="\$(mktemp -d)"
        cp /usr/share/czctl/ota-tools/powerfail_suo.c "\$_pf_tmp/powerfail_suo.c"
        printf 'obj-m += powerfail_suo.o\n' > "\$_pf_tmp/Makefile"
        if make -C "/usr/lib/modules/\$(uname -r)/build" M="\$_pf_tmp" modules >/dev/null 2>&1; then
            install -m 644 "\$_pf_tmp/powerfail_suo.ko" "/usr/lib/modules/\$(uname -r)/extra/powerfail_suo.ko"
            depmod -a "\$(uname -r)"
            modprobe -r powerfail_suo 2>/dev/null || rmmod powerfail_suo 2>/dev/null || true
            modprobe powerfail_suo
            [[ "\$(cat /sys/module/powerfail_suo/version)" == 3 ]] || exit 1
            echo "\$_pf_sha" > /var/lib/cz-ota/powerfail_suo.sha256
        else
            echo "[!] Failed to build the vault power-off driver." >&2
            rm -rf "\$_pf_tmp"
            exit 1
        fi
        rm -rf "\$_pf_tmp"
    fi
    if [[ -d /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero ]]; then
        install -m 644 /usr/share/czctl/ota-tools/powerfail_suo.c /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/powerfail_suo.c
        if [[ -f /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/cardputerzero-v5-overlay.dts ]] && \
           grep -q 'debounce-ms = <500>;' /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/cardputerzero-v5-overlay.dts; then
            sed -i 's/debounce-ms = <500>;/debounce-ms = <150>;/' /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/cardputerzero-v5-overlay.dts
            if command -v dtc >/dev/null 2>&1 && [[ -w /boot/firmware/overlays ]]; then
                (cd /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero && \
                 make CONFIG_CARDPUTERO_V0_5=y cardputerzero-v5-overlay.dtbo >/dev/null 2>&1 && \
                 install -m 644 cardputerzero-v5-overlay.dtbo /boot/firmware/overlays/cardputerzero-v5-overlay.dtbo) || true
            fi
        fi
    fi
fi
[[ "\$(cat /sys/module/powerfail_suo/version 2>/dev/null)" == 3 ]] || {
    echo "Vault power-off support requires matching kernel headers and make." >&2
    exit 1
}

# 3. Stop active LCD UI services (and any stray standalone process) before updating binaries
# Older gadget helpers do not yet take the update lock.
check_mtp_idle
systemctl stop czctl.service flipctl.service 2>/dev/null || true
pkill -x czctl 2>/dev/null || true
pkill -x flipctl 2>/dev/null || true

# 4. Build & install C framebuffer utilities + libcz_fb_lcd.so + helper scripts + Cortex-A53 binaries
make -C c-src install
# With renames, and the links last: the kernel starts cz-vault when the power switch goes off.
for f in usr/bin/*; do
    [[ ! -L "\$f" ]] || continue
    base="\$(basename "\$f")"
    install -m 755 "\$f" "/usr/bin/.\$base.new"
    mv -fT "/usr/bin/.\$base.new" "/usr/bin/\$base"
done
for f in usr/bin/*; do
    [[ -L "\$f" ]] || continue
    base="\$(basename "\$f")"
    ln -sfnT "\$(readlink "\$f")" "/usr/bin/.\$base.new"
    mv -fT "/usr/bin/.\$base.new" "/usr/bin/\$base"
done
ln -sfn czctl /usr/bin/flipctl
ln -sfn cz-term /usr/bin/cz-flipper-term
for deck_app in cz-nfc cz-subghz cz-wardrive cz-loramon cz-mesh cz-probe cz-radio; do
    ln -sfn cz-deck "/usr/bin/\$deck_app"
    ln -sfn "../../bin/\$deck_app" "/usr/local/bin/\$deck_app"
done
install -d -m 755 -o 0 -g 0 /usr/lib/cz-unleashed /usr/share/doc/cz-unleashed
install -m 755 usr/lib/cz-unleashed/panel /usr/lib/cz-unleashed/panel
install -m 755 usr/lib/cz-unleashed/qemu-system-arm /usr/lib/cz-unleashed/qemu-system-arm
install -m 644 usr/share/doc/cz-unleashed/* /usr/share/doc/cz-unleashed/
rm -rf /etc/systemd/system/czctl.service.d/pixman.conf
if deploy_migration_needed bt-deviceid-off; then
    if [[ -f /etc/bluetooth/main.conf ]]; then
        if grep -qE '^#?[[:space:]]*DeviceID[[:space:]]*=' /etc/bluetooth/main.conf; then
            sed -i -E 's/^#?[[:space:]]*DeviceID[[:space:]]*=.*/DeviceID = false/' /etc/bluetooth/main.conf
        elif grep -q '^\[General\]' /etc/bluetooth/main.conf; then
            sed -i '/^\[General\]/a DeviceID = false' /etc/bluetooth/main.conf
        else
            printf '\n[General]\nDeviceID = false\n' >> /etc/bluetooth/main.conf
        fi
    fi
    mark_deploy_migration_done bt-deviceid-off
fi

for f in usr/local/bin/*; do
    base="\$(basename "\$f")"
    if [[ -L "\$f" ]]; then
        cp -d --remove-destination "\$f" "/usr/local/bin/\$base"
    else
        install -m 755 "\$f" "/usr/local/bin/\$base"
    fi
done

# Remove retired standalone app binaries, superseded C tools & legacy Btrfs helpers
rm -rf /tmp/flipctl-* /tmp/cz_* /tmp/test-initrd
rm -f /usr/bin/flipctl-sysmon /usr/bin/flipctl-recorder /usr/bin/flipctl-radio \
      /usr/bin/flipctl-disk-bench /usr/bin/flipctl-bt-hid \
      /usr/bin/cz-sysmon /usr/local/bin/cz-sysmon \
      /usr/bin/fb-mirror.py /usr/share/applications/fb-mirror.desktop \
      /usr/local/bin/cz-wifiscan /usr/local/bin/cz-lanscan \
      /usr/local/bin/cz-pktsniff /usr/local/bin/cz-usbgadget \
      /usr/bin/cz-boot-menu /usr/bin/flipper-boot-menu \
      /usr/local/sbin/add-dtbo /usr/local/sbin/apt-backup-profile /usr/local/sbin/boot-profile \
      /usr/local/sbin/btrfs-maintenance /usr/local/sbin/btrfs-show-space /usr/local/sbin/check-profile \
      /usr/local/sbin/create-profile /usr/local/sbin/create-snapshot /usr/local/sbin/create-swap \
      /usr/local/sbin/delete-profile /usr/local/sbin/delete-snapshot /usr/local/sbin/flipmeta \
      /usr/local/sbin/flipper-bless-boot /usr/local/sbin/list-profiles /usr/local/sbin/list-snapshots \
      /usr/local/sbin/migrate-profile /usr/local/sbin/receive-snapshot /usr/local/sbin/rename-profile \
      /usr/local/sbin/send-snapshot /usr/local/sbin/set-boot-order /usr/local/sbin/update-profile \
      /usr/lib/flipper-accountdb.awk /usr/lib/flipper-bls.sh /usr/lib/flipper-blsname.sh \
      /usr/lib/flipper-btrfs.sh /usr/lib/flipper-rootinfo.sh \
      /etc/kernel/install.d/55-flipper-initrd.install \
      /etc/kernel/install.d/90-loaderentry.install \
      /etc/kernel/install.d/99-flipper-clean-staging.install \
      /usr/lib/systemd/system/flipper-bless-boot.service \
      /etc/apt/apt.conf.d/80-flipper-apt-backup \
      /etc/initramfs-tools/hooks/flipper-boot-menu \
      /etc/initramfs-tools/scripts/local-top/flipper-boot-menu

# Clean unused Pi 5 BCM2712 kernel only from Kali's own boot directory (never Stock OS root on dual-boot)
_kali_boot="/boot/firmware"
if [[ -d /boot/firmware/kali ]] && grep -q '^os_prefix=kali/' /boot/firmware/config.txt /boot/firmware/config.kali.txt 2>/dev/null; then
    _kali_boot="/boot/firmware/kali"
    install -d -m 755 /etc/default
    printf '# Dual-boot os_prefix=kali/ isolation (zz-cz-firmware-sync manages /boot/firmware/kali)\nKERNEL=no\nINITRAMFS=no\n' > /etc/default/raspi-firmware
fi
rm -f "\$_kali_boot/kernel_2712.img" "\$_kali_boot/initramfs_2712"

# Restore glycin SVG loader for Adwaita GTK3 icons & register netsurf-gtk default browser
for _gsvg in /usr/share/glycin-loaders/*/conf.d/glycin-svg.conf.disabled; do
    [[ -e "\$_gsvg" ]] || continue
    _orig_gsvg="\${_gsvg%.disabled}"
    if dpkg-divert --list "\$_orig_gsvg" 2>/dev/null | grep -qF "\$_orig_gsvg"; then
        dpkg-divert --rename --remove "\$_orig_gsvg" >/dev/null 2>&1 || true
    elif [[ ! -e "\$_orig_gsvg" ]]; then
        mv -f "\$_gsvg" "\$_orig_gsvg" 2>/dev/null || true
    fi
done
if [[ -x /usr/bin/netsurf-gtk ]]; then
    update-alternatives --install /usr/bin/x-www-browser x-www-browser /usr/bin/netsurf-gtk 50 >/dev/null 2>&1 || true
    update-alternatives --install /usr/bin/gnome-www-browser gnome-www-browser /usr/bin/netsurf-gtk 50 >/dev/null 2>&1 || true
fi

# 5. Install /usr/share/czctl (+ /usr/share/flipctl symlink), umtprd.conf, systemd & udev rules
rm -rf /usr/share/flipctl /usr/share/czctl/assets/remote /usr/share/czctl/apps
install -d -m 755 -o 0 -g 0 /usr/share/czctl /usr/share/czctl/assets /usr/share/czctl/apps /usr/share/czctl/payloads /usr/share/czctl/ota-tools /etc/umtprd
cp -a usr/share/czctl/assets/remote /usr/share/czctl/assets/remote
cp -a usr/share/czctl/apps/. /usr/share/czctl/apps/
chown -R 0:0 /usr/share/czctl
chmod -R go-w /usr/share/czctl
find /usr/share/czctl/apps -type f \( -name '*.fap.sh' -o -name '*.AppImage' \) -exec chmod 0755 {} +
rm -rf /etc/systemd/system/czctl.service.d/pixman.conf /etc/sudoers.d/cz-jack
if deploy_migration_needed retire-legacy-user-apps; then
    if [[ -f /home/kali/Apps/boot-stock-os.fap.sh ]]; then
        mkdir -p -m 755 /home/kali/Apps/System
        mv -f /home/kali/Apps/boot-stock-os.fap.sh /home/kali/Apps/System/boot-stock-os.fap.sh
        sed -i '/^# folder = /d' /home/kali/Apps/System/boot-stock-os.fap.sh 2>/dev/null || true
        chown -R kali:kali /home/kali/Apps/System 2>/dev/null || true
    fi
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
    mark_deploy_migration_done retire-legacy-user-apps
fi
install -m 644 usr/share/czctl/payloads/* /usr/share/czctl/payloads/
install -m 644 usr/share/czctl/ota-pub.pem /usr/share/czctl/ota-pub.pem
install -d -m 755 /usr/share/czctl/board
install -m 644 usr/share/czctl/board/*.dtbo /usr/share/czctl/board/
install -m 755 usr/share/czctl/ota-tools/*.py /usr/share/czctl/ota-tools/
ln -sfn czctl /usr/share/flipctl
deploy_conffile etc/umtprd/umtprd.conf etc/umtprd/umtprd.conf 0644
install -m 644 etc/cz-release /etc/cz-release
install -d -m 755 /etc/czctl /usr/share/czctl/desktop /usr/share/czctl/ov /usr/share/czctl/tealdeer /usr/share/czctl/chawan /etc/gtk-3.0 /etc/xdg /usr/share/applications /etc/default /etc/profile.d /usr/share/doc/ov
deploy_conffile rootfs-overlay/etc/gtk-3.0/settings.ini etc/gtk-3.0/settings.ini 0644
deploy_conffile rootfs-overlay/etc/xdg/mimeapps.list etc/xdg/mimeapps.list 0644
[[ -f rootfs-overlay/etc/default/zramswap ]] && deploy_conffile rootfs-overlay/etc/default/zramswap etc/default/zramswap 0644
install -m 644 rootfs-overlay/usr/share/czctl/ov/config.yaml /usr/share/czctl/ov/config.yaml
install -m 644 rootfs-overlay/usr/share/czctl/tealdeer/config.toml /usr/share/czctl/tealdeer/config.toml
install -d -m 755 /usr/share/czctl/browser /usr/lib/czctl/chawan/cgi-bin
install -m 644 rootfs-overlay/usr/share/czctl/chawan/base.toml /usr/share/czctl/chawan/base.toml
install -D -m 644 rootfs-overlay/etc/skel/.config/sway/config /etc/skel/.config/sway/config
install -D -m 644 rootfs-overlay/etc/skel/.config/foot/foot.ini /etc/skel/.config/foot/foot.ini
install -D -m 644 rootfs-overlay/etc/skel/.config/fuzzel/fuzzel.ini /etc/skel/.config/fuzzel/fuzzel.ini
install -D -m 644 rootfs-overlay/etc/skel/.config/chawan/config.toml /etc/skel/.config/chawan/config.toml
install -m 644 rootfs-overlay/usr/share/czctl/browser/start.html /usr/share/czctl/browser/start.html
install -m 755 rootfs-overlay/usr/lib/czctl/chawan/cgi-bin/cz-search /usr/lib/czctl/chawan/cgi-bin/cz-search
install -m 755 rootfs-overlay/usr/lib/czctl/chawan/cgi-bin/cz-help /usr/lib/czctl/chawan/cgi-bin/cz-help
install -m 644 rootfs-overlay/etc/czctl/shell-integration.sh /etc/czctl/shell-integration.sh
install -m 644 rootfs-overlay/etc/czctl/completion.zsh /etc/czctl/completion.zsh
install -D -m 644 rootfs-overlay/etc/environment.d/50-cz-m5-store.conf /etc/environment.d/50-cz-m5-store.conf
install -m 644 rootfs-overlay/etc/profile.d/cz-cli-qol.sh /etc/profile.d/cz-cli-qol.sh
install -m 644 rootfs-overlay/etc/profile.d/cz-editor.sh /etc/profile.d/cz-editor.sh
install -m 644 rootfs-overlay/etc/profile.d/cz-tunnel.sh /etc/profile.d/cz-tunnel.sh
install -D -m 644 rootfs-overlay/etc/apt/apt.conf.d/90cz-tunnel /etc/apt/apt.conf.d/90cz-tunnel
install -D -m 644 rootfs-overlay/etc/apt/apt.conf.d/91cz-zcompdump /etc/apt/apt.conf.d/91cz-zcompdump
install -D -m 755 rootfs-overlay/usr/lib/czctl/apt-proxy-detect /usr/lib/czctl/apt-proxy-detect
install -m 755 rootfs-overlay/usr/lib/czctl/zcompdump-refresh /usr/lib/czctl/zcompdump-refresh
install -D -m 644 rootfs-overlay/etc/tmpfiles.d/cz-tunnel.conf /etc/tmpfiles.d/cz-tunnel.conf
install -D -m 644 rootfs-overlay/etc/tmpfiles.d/cz-nfc.conf /etc/tmpfiles.d/cz-nfc.conf
install -D -m 644 rootfs-overlay/etc/nfc/devices.d/cardputerzero-cap.conf /etc/nfc/devices.d/cardputerzero-cap.conf
install -D -m 755 rootfs-overlay/etc/NetworkManager/dispatcher.d/90-cz-tunnel /etc/NetworkManager/dispatcher.d/90-cz-tunnel
install -D -m 644 rootfs-overlay/usr/share/doc/hev-socks5-tunnel/copyright /usr/share/doc/hev-socks5-tunnel/copyright
install -D -m 644 rootfs-overlay/usr/share/doc/zmx/copyright /usr/share/doc/zmx/copyright
for _lowram_svc in sing-box.service tailscaled.service tor.service tor@default.service; do
    install -D -m 644 "rootfs-overlay/etc/systemd/system/\${_lowram_svc}.d/90-cz-lowram.conf" \
        "/etc/systemd/system/\${_lowram_svc}.d/90-cz-lowram.conf"
done
deploy_conffile rootfs-overlay/etc/default/gpsd etc/default/gpsd 0644
install -D -m 644 rootfs-overlay/etc/systemd/system/gpsd.service.d/cz-gnss.conf \
    /etc/systemd/system/gpsd.service.d/cz-gnss.conf
install -d -m 755 /run/cz-tunnel
install -d -m 755 -o kali -g kali /run/cz-nfc 2>/dev/null || install -d -m 755 /run/cz-nfc
install -m 644 rootfs-overlay/usr/share/doc/ov/copyright /usr/share/doc/ov/copyright
if deploy_migration_needed shell-integration-rc; then
    for _rc in /etc/zsh/zshrc /etc/bash.bashrc; do
        if [[ -f "\$_rc" ]] && ! grep -qF '/etc/czctl/shell-integration.sh' "\$_rc"; then
            printf '\n# CardputerZero CLI QoL (OSC 133 semantic prompts & cz-ov pager)\n[ -r /etc/czctl/shell-integration.sh ] && . /etc/czctl/shell-integration.sh\n' >> "\$_rc"
        fi
    done
    mark_deploy_migration_done shell-integration-rc
fi
install -m 644 usr/share/czctl/desktop/sway-config /usr/share/czctl/desktop/sway-config
install -m 644 usr/share/czctl/desktop/foot.ini /usr/share/czctl/desktop/foot.ini
install -m 644 usr/share/czctl/desktop/fuzzel.ini /usr/share/czctl/desktop/fuzzel.ini
if [[ "\$RESET_CONFIGS" == "1" ]]; then
    /usr/bin/cz-desktop-ctl ensure-xdg --reset
else
    /usr/bin/cz-desktop-ctl ensure-xdg
fi
deploy_conffile etc/default/earlyoom etc/default/earlyoom 0644
install -m 644 -o 0 -g 0 usr/share/applications/cz-tiling-tutorial.desktop /usr/share/applications/cz-tiling-tutorial.desktop
install -m 644 rootfs-overlay/usr/share/czctl/assets/emblem-kali.png /usr/share/czctl/assets/emblem-kali.png
install -d -m 755 /usr/share/doc/czctl
install -m 644 rootfs-overlay/usr/share/doc/czctl/* /usr/share/doc/czctl/
/usr/bin/gen-kali-wallpaper.py >/dev/null 2>&1 || true

rm -f /etc/systemd/system/flipctl.service \
      /etc/systemd/system/multi-user.target.wants/flipctl.service \
      /etc/systemd/system/graphical.target.wants/flipctl.service \
      /etc/udev/rules.d/72-seat-cardputer-flipctl.rules
[[ "\$(readlink /etc/systemd/system/czctl.service)" == /dev/null ]] ||
    install -m 644 etc/systemd/system/czctl.service /etc/systemd/system/czctl.service
install -m 644 etc/systemd/system/cz-desktop.service /etc/systemd/system/cz-desktop.service
install -m 644 etc/systemd/system/cz-desktop-vnc.service /etc/systemd/system/cz-desktop-vnc.service
install -m 644 etc/systemd/system/cz-desktop-web.service /etc/systemd/system/cz-desktop-web.service
install -m 644 etc/systemd/system/cz-desktop-deps.service /etc/systemd/system/cz-desktop-deps.service
install -m 644 etc/systemd/system/cz-hdmi-hotplug.service /etc/systemd/system/cz-hdmi-hotplug.service
install -m 644 etc/systemd/system/cz-stealth.service /etc/systemd/system/cz-stealth.service
install -m 644 etc/systemd/system/cz-zcompdump.service /etc/systemd/system/cz-zcompdump.service
install -m 644 etc/systemd/system/cz-board.service /etc/systemd/system/cz-board.service
install -m 644 etc/systemd/system/cz-ui-ensure.service /etc/systemd/system/cz-ui-ensure.service
install -m 644 etc/systemd/system/cz-vault-shutdown.service /etc/systemd/system/cz-vault-shutdown.service
install -m 644 etc/systemd/system/cz-boot-status.service /etc/systemd/system/cz-boot-status.service
install -m 644 etc/systemd/system/cz-splash.service /etc/systemd/system/cz-splash.service
install -m 644 etc/systemd/system/cz-tunnel-ssh@.service /etc/systemd/system/cz-tunnel-ssh@.service
install -m 644 etc/systemd/system/cz-tunnel-tor@.service /etc/systemd/system/cz-tunnel-tor@.service
install -m 644 etc/systemd/system/cz-tunnel-hev@.service /etc/systemd/system/cz-tunnel-hev@.service
install -m 644 etc/systemd/system/cz-tunnel-redsocks@.service /etc/systemd/system/cz-tunnel-redsocks@.service
install -m 644 etc/systemd/system/cz-tunnel-dnsmasq@.service /etc/systemd/system/cz-tunnel-dnsmasq@.service
install -m 644 etc/systemd/system/cz-tunnel-ca-http.service /etc/systemd/system/cz-tunnel-ca-http.service
install -m 644 etc/systemd/system/cz-tunnel-portal-grace.service /etc/systemd/system/cz-tunnel-portal-grace.service
install -m 644 etc/systemd/system/cz-tunnel-singbox@.service /etc/systemd/system/cz-tunnel-singbox@.service
install -m 644 etc/systemd/system/cz-tunnel-ligolo@.service /etc/systemd/system/cz-tunnel-ligolo@.service
install -m 644 etc/systemd/system/cz-tunnel-tailscale@.service /etc/systemd/system/cz-tunnel-tailscale@.service
ln -sfn /etc/systemd/system/czctl.service /etc/systemd/system/flipctl.service
install -d -m 755 /etc/systemd/system/sysinit.target.wants /etc/systemd/system/multi-user.target.wants /etc/systemd/system/graphical.target.wants
rm -f /etc/systemd/system/sysinit.target.wants/fb_load.service
ln -sfn /etc/systemd/system/cz-splash.service /etc/systemd/system/sysinit.target.wants/cz-splash.service
ln -sfn /etc/systemd/system/cz-boot-status.service /etc/systemd/system/sysinit.target.wants/cz-boot-status.service
(( czctl_off )) || ln -sfn /etc/systemd/system/czctl.service /etc/systemd/system/sysinit.target.wants/czctl.service
ln -sfn /etc/systemd/system/cz-stealth.service /etc/systemd/system/multi-user.target.wants/cz-stealth.service
ln -sfn /etc/systemd/system/cz-ui-ensure.service /etc/systemd/system/multi-user.target.wants/cz-ui-ensure.service
ln -sfn /etc/systemd/system/cz-board.service /etc/systemd/system/multi-user.target.wants/cz-board.service
install -d -m 755 /etc/systemd/system/shutdown.target.wants
ln -sfn /etc/systemd/system/cz-vault-shutdown.service /etc/systemd/system/shutdown.target.wants/cz-vault-shutdown.service
if (( ! desktop_off )); then
    ln -sfn /etc/systemd/system/cz-desktop.service /etc/systemd/system/graphical.target.wants/cz-desktop.service
    systemctl stop lightdm.service 2>/dev/null || true
    systemctl disable lightdm.service 2>/dev/null || true
fi
systemctl disable redsocks.service 2>/dev/null || true
systemctl enable seatd.service earlyoom.service 2>/dev/null || true
systemctl restart seatd.service earlyoom.service 2>/dev/null || true
install -m 644 -o 0 -g 0 etc/udev/rules.d/72-seat-cardputer-czctl.rules /etc/udev/rules.d/72-seat-cardputer-czctl.rules
install -m 644 -o 0 -g 0 rootfs-overlay/etc/udev/rules.d/90-cz-tunnel-usb.rules /etc/udev/rules.d/90-cz-tunnel-usb.rules
# Takes effect when the port next registers: at the next boot.
install -D -m 644 -o 0 -g 0 10-cz-lan0.link /etc/systemd/network/10-cz-lan0.link
install -m 644 -o 0 -g 0 rootfs-overlay/etc/udev/rules.d/70-cardputerzero-peripherals.rules /etc/udev/rules.d/70-cardputerzero-peripherals.rules
install -m 644 -o 0 -g 0 rootfs-overlay/etc/udev/rules.d/60-cz-rtlsdr.rules /etc/udev/rules.d/60-cz-rtlsdr.rules
install -D -m 644 -o 0 -g 0 rootfs-overlay/etc/modprobe.d/blacklist-rtlsdr.conf /etc/modprobe.d/blacklist-rtlsdr.conf
install -D -m 755 -o 0 -g 0 rootfs-overlay/usr/lib/systemd/system-shutdown/cz-cyw43439-reset /usr/lib/systemd/system-shutdown/cz-cyw43439-reset

modprobe uinput 2>/dev/null || true
install -d -m 755 /usr/lib/modules-load.d /etc/initramfs-tools/conf.d /etc/initramfs-tools/hooks
install -m 644 -o 0 -g 0 rootfs-overlay/usr/lib/modules-load.d/cardputerzero.conf /usr/lib/modules-load.d/cardputerzero.conf
install -m 644 -o 0 -g 0 rootfs-overlay/etc/initramfs-tools/conf.d/cz-slim.conf /etc/initramfs-tools/conf.d/cz-slim.conf
deploy_conffile rootfs-overlay/etc/initramfs-tools/modules etc/initramfs-tools/modules 0644
install -m 755 -o 0 -g 0 rootfs-overlay/etc/initramfs-tools/hooks/zz-cz-slim /etc/initramfs-tools/hooks/zz-cz-slim
if [[ -f "\$_kali_boot/kernel8.img" ]] && command -v gzip >/dev/null 2>&1 && gzip -t "\$_kali_boot/kernel8.img" 2>/dev/null; then
    echo "[*] Uncompressing \$_kali_boot/kernel8.img to skip 2.5s VideoCore VPU gunzip ..."
    if gzip -dc "\$_kali_boot/kernel8.img" > "\$_kali_boot/kernel8.img.raw" && [[ -s "\$_kali_boot/kernel8.img.raw" ]]; then
        mv -f "\$_kali_boot/kernel8.img.raw" "\$_kali_boot/kernel8.img"
    else
        rm -f "\$_kali_boot/kernel8.img.raw"
    fi
fi
if [[ -f rootfs-overlay/etc/kernel/postinst.d/zz-cz-firmware-sync ]]; then
    install -d -m 755 /etc/kernel/postinst.d
    sed "s|/boot/firmware/|\${_kali_boot}/|g" rootfs-overlay/etc/kernel/postinst.d/zz-cz-firmware-sync > /etc/kernel/postinst.d/zz-cz-firmware-sync
    chmod 755 /etc/kernel/postinst.d/zz-cz-firmware-sync
fi
if [[ -f "\$_kali_boot/initramfs8" ]] && command -v update-initramfs >/dev/null 2>&1; then
    _ird_sz="\$(stat -c '%s' "\$_kali_boot/initramfs8" 2>/dev/null || echo 0)"
    if (( _ird_sz > 12582912 )); then
        echo "[*] Rebuilding slim initramfs8 for \$(uname -r) into \$_kali_boot/initramfs8 ..."
        update-initramfs -u -k "\$(uname -r)" >/dev/null
        [[ -f "/boot/initrd.img-\$(uname -r)" ]] && cp -f "/boot/initrd.img-\$(uname -r)" "\$_kali_boot/initramfs8"
    fi
fi

# 6. Seed kali user directories, BadUSB .duck & IR .ir files, launcher layout & splash
if id kali >/dev/null 2>&1; then
    install -d -m 755 -o kali -g kali \
        /home/kali/Apps \
        /home/kali/isos \
        /home/kali/payloads \
        /home/kali/ir \
        /home/kali/Recordings \
        /home/kali/Videos \
        /home/kali/Pictures
    [[ -d /home/kali/captures ]] || install -d -m 755 -o kali -g kali /home/kali/captures
    for p in /usr/share/czctl/payloads/*.duck; do
        [[ -f "\$p" ]] || continue
        dest="/home/kali/payloads/\$(basename "\$p")"
        [[ -e "\$dest" ]] || install -m 644 -o kali -g kali "\$p" "\$dest"
    done
    for p in /usr/share/czctl/payloads/*.ir; do
        [[ -f "\$p" ]] || continue
        dest="/home/kali/ir/\$(basename "\$p")"
        [[ -e "\$dest" ]] || install -m 644 -o kali -g kali "\$p" "\$dest"
    done
fi

# Preserve the device's existing sudo policy, including a removed blanket grant.
install -m 440 etc/sudoers.d/czctl-helpers /etc/sudoers.d/czctl-helpers

# Upgrade / restore stock M5 APPLaunch (0.6.111+) if needed, keeping it strictly on-demand
if [[ -f camera-debs/applaunch.deb ]]; then
    want_lver="\$(dpkg-deb -f camera-debs/applaunch.deb Version 2>/dev/null || true)"
    cur_lver="\$(dpkg-query -W -f='\${Version}' applaunch 2>/dev/null || true)"
    if dpkg --compare-versions "\$cur_lver" lt "\$want_lver" || { [[ "\$cur_lver" == "\$want_lver" ]] &&
        { (( need_applaunch_reinstall )) || [[ ! -f /usr/share/APPLaunch/applications/zclaw.desktop ]]; }; }; then
        echo "[*] Installing stock M5 APPLaunch (\${want_lver}) ..."
        DEBIAN_FRONTEND=noninteractive dpkg -i --force-overwrite camera-debs/applaunch.deb >/dev/null || \
            DEBIAN_FRONTEND=noninteractive apt-get install -f -y --no-install-recommends >/dev/null || true
    fi
    systemctl disable cardputer-adb-hotplug.service adbd.service 2>/dev/null || true
    rm -f /etc/systemd/system/multi-user.target.wants/cardputer-adb-hotplug.service \
          /etc/systemd/system/multi-user.target.wants/adbd.service
fi

if [[ -d /usr/share/APPLaunch ]]; then
    /usr/bin/cz-ui-mode sanitize 2>/dev/null || true
    sync_kali_user_configs configure-kali-launcher.py
    install -d /etc/systemd/user /etc/systemd/user/APPLaunch.service.d
    install -m 644 rootfs-overlay/etc/systemd/user/APPLaunch.service.d/wait-for-udev.conf \
        /etc/systemd/user/APPLaunch.service.d/wait-for-udev.conf
    install -D -m 644 rootfs-overlay/usr/lib/systemd/system/applaunch-updater.service.d/90-cz-one-launcher.conf \
        /usr/lib/systemd/system/applaunch-updater.service.d/90-cz-one-launcher.conf
    install -D -m 644 rootfs-overlay/usr/lib/systemd/user/APPLaunch.service.d/90-cz-one-launcher.conf \
        /usr/lib/systemd/user/APPLaunch.service.d/90-cz-one-launcher.conf
    python3 gen-kali-splash.py \
        --emblem /usr/share/czctl/assets/emblem-kali.png \
        --bmp /usr/share/czctl/assets/splash.bmp \
        --rgb565 /usr/share/czctl/assets/splash.rgb565
    chmod 644 /usr/share/czctl/assets/splash.bmp /usr/share/czctl/assets/splash.rgb565
    install -m 644 /usr/share/czctl/assets/splash.bmp "\$_kali_boot/splash.bmp" 2>/dev/null || true
    if [[ "\$_kali_boot" != "/boot/firmware" && -f /boot/firmware/splash.bmp ]]; then
        install -m 644 /usr/share/czctl/assets/splash.bmp /boot/firmware/splash.bmp 2>/dev/null || true
    fi
elif [[ "\$RESET_CONFIGS" == "1" ]]; then
    sync_kali_user_configs ""
fi

# 7. Install isolated /opt/rpi-libcamera 0.8 runtime, cz-rpi-libcamera shim, CameraApp 1.0.4+ & wrapper
if [[ -d camera-debs/runtime ]]; then
    rm -rf /opt/rpi-libcamera
    mkdir -p /opt/rpi-libcamera /usr/lib/cz-kali
    for d in camera-debs/runtime/*.deb; do
        [[ -f "\$d" ]] && dpkg-deb -x "\$d" /opt/rpi-libcamera
    done
    if [[ -d /opt/rpi-libcamera/usr/share/doc ]]; then
        find /opt/rpi-libcamera/usr/share/doc -type f ! -name copyright -delete
        find /opt/rpi-libcamera/usr/share/doc -xtype l -delete
        find /opt/rpi-libcamera/usr/share/doc -depth -type d -empty -delete
    fi
    rm -rf /opt/rpi-libcamera/usr/share/lintian /opt/rpi-libcamera/usr/share/locale
    if [[ -f camera-debs/cz-rpi-libcamera.deb ]]; then
        DEBIAN_FRONTEND=noninteractive dpkg -i camera-debs/cz-rpi-libcamera.deb >/dev/null
    fi
    if ! dpkg-divert --list /usr/bin/camera_app 2>/dev/null | grep -q '/usr/bin/camera_app'; then
        if [[ -f /usr/bin/camera_app && -f /usr/lib/cz-kali/camera_app.real ]]; then
            rm -f /usr/bin/camera_app
        fi
        dpkg-divert --local --rename --divert /usr/lib/cz-kali/camera_app.real --add /usr/bin/camera_app
    fi
    if [[ -f camera-debs/camera-app.deb ]] &&
        dpkg --compare-versions "\$(dpkg-query -W -f='\${Version}' camera 2>/dev/null)" le "\$(dpkg-deb -f camera-debs/camera-app.deb Version)"; then
        DEBIAN_FRONTEND=noninteractive dpkg -i --force-overwrite camera-debs/camera-app.deb >/dev/null
    fi
    install -m 755 camera-debs/camera_app.wrapper /usr/bin/camera_app
    if [[ -x /opt/rpi-libcamera/usr/bin/rpicam-hello && -f camera-debs/rpicam.wrapper ]]; then
        install -m 755 camera-debs/rpicam.wrapper /usr/bin/rpicam-hello
        for rctool in still vid jpeg raw detect; do
            ln -sfn rpicam-hello "/usr/bin/rpicam-\$rctool"
        done
        for rctool in hello still vid jpeg raw detect; do
            ln -sfn "rpicam-\$rctool" "/usr/bin/libcamera-\$rctool"
        done
        ln -sfn /opt/rpi-libcamera/usr/lib/aarch64-linux-gnu/rpicam-apps-preview /usr/lib/aarch64-linux-gnu/rpicam-apps-preview
        ln -sfn /opt/rpi-libcamera/usr/lib/aarch64-linux-gnu/rpicam-apps-postproc /usr/lib/aarch64-linux-gnu/rpicam-apps-postproc
        ln -sfn /opt/rpi-libcamera/usr/share/rpi-camera-assets /usr/share/rpi-camera-assets
    fi
fi

# Purge retired X11/Xfce/matplotlib/Pi5-2712 bloat (~380 MiB) once on upgraded live devices
if deploy_migration_needed purge-mousepad-bloat; then
    keep_manual=()
    for kp in gpsd-tools python3-gps python3-pil python3-gi gir1.2-gtk-3.0; do
        dpkg-query -W -f='\${Status}' "\$kp" 2>/dev/null | grep -qx 'install ok installed' && keep_manual+=("\$kp")
    done
    (( \${#keep_manual[@]} > 0 )) && apt-mark manual "\${keep_manual[@]}" >/dev/null 2>&1 || true

    purge_list=()
    for bp in kali-menu kali-themes-common kali-wallpapers-2024 kali-wallpapers-2026 \
              python3-gi-cairo gpsd-clients python3-matplotlib python3-sympy python3-fonttools \
              python3-tk python3.14-tk libtk8.6 mousepad libgtksourceview-4-0 \
              libgtksourceview-4-common libxfce4ui-2-0 libxfce4ui-common xfconf \
              linux-image-rpi-2712 linux-headers-rpi-2712 linux-base-rpi-2712; do
        dpkg-query -W -f='\${Status}' "\$bp" 2>/dev/null | grep -qx 'install ok installed' && purge_list+=("\$bp")
    done
    while read -r k2712; do
        [[ -n "\$k2712" ]] && purge_list+=("\$k2712")
    done < <(dpkg-query -W -f='\${Package}\t\${Status}\n' 'linux-*+rpt-rpi-2712' 2>/dev/null | awk -F'\t' '\$2 == "install ok installed" {print \$1}')
    _purge_ok=1
    if (( \${#purge_list[@]} > 0 )); then
        echo "[*] Purging retired desktop/Pi5 bloat (\${purge_list[*]}) ..."
        DEBIAN_FRONTEND=noninteractive apt-get purge -y --autoremove --allow-change-held-packages "\${purge_list[@]}" || _purge_ok=0
        apt-get clean || true
    fi
    (( _purge_ok )) && mark_deploy_migration_done purge-mousepad-bloat
fi

# 8. Idle power, RAM/CPU hygiene & on-demand HDMI hotplug sync
sudo -u kali XDG_RUNTIME_DIR=/run/user/1000 \
    systemctl --user stop filter-chain.service mpris-proxy.service 2>/dev/null || true
ln -sfn /dev/null /etc/systemd/user/filter-chain.service
ln -sfn /dev/null /etc/systemd/user/mpris-proxy.service

# Stop & disable idle background pollers (iio-sensor-proxy IMU poller & unused ModemManager)
systemctl stop iio-sensor-proxy.service ModemManager.service 2>/dev/null || true
systemctl disable ModemManager.service iio-sensor-proxy.service 2>/dev/null || true
ln -sfn /dev/null /etc/systemd/system/iio-sensor-proxy.service
rm -f /etc/systemd/system/multi-user.target.wants/ModemManager.service \
      /etc/systemd/system/dbus-org.freedesktop.ModemManager1.service

# Stage declarative journald, NetworkManager, sysctl & Chromium low-RAM drop-ins
install -d -m 755 /usr/lib/systemd/journald.conf.d /usr/lib/NetworkManager/conf.d /usr/lib/sysctl.d /etc/chromium.d
if deploy_migration_needed apt-sources-https && [[ -x /usr/lib/apt/methods/https && -s /etc/ssl/certs/ca-certificates.crt ]]; then
    for apt_src in /etc/apt/sources.list /etc/apt/sources.list.d/*.list /etc/apt/sources.list.d/*.sources; do
        [[ -f "\$apt_src" ]] || continue
        sed -i -E 's#http://(http\.kali\.org|kali\.download)/kali#https://\1/kali#g' "\$apt_src"
    done
    mark_deploy_migration_done apt-sources-https
fi
if [[ -x /usr/bin/dumpcap ]]; then
    getent group wireshark >/dev/null && chgrp wireshark /usr/bin/dumpcap && chmod 0750 /usr/bin/dumpcap
    setcap cap_net_raw,cap_net_admin=eip /usr/bin/dumpcap 2>/dev/null || true
fi
if [[ -x /usr/bin/nmap ]]; then
    _nmap_bin="\$(readlink -f /usr/bin/nmap)"
    [[ -x "\$_nmap_bin" ]] && setcap cap_net_raw,cap_net_admin,cap_net_bind_service=eip "\$_nmap_bin" 2>/dev/null || true
fi
rm -f /etc/systemd/journald.conf.d/persist.conf
cleanup_legacy_vendor_etc_dropins
deploy_conffile rootfs-overlay/etc/chromium.d/50-cz-lowram etc/chromium.d/50-cz-lowram 0644
install -m 644 rootfs-overlay/usr/lib/sysctl.d/50-cz-network.conf /usr/lib/sysctl.d/50-cz-network.conf
install -m 644 rootfs-overlay/usr/lib/systemd/journald.conf.d/50-cz-volatile.conf /usr/lib/systemd/journald.conf.d/50-cz-volatile.conf
install -D -m 644 rootfs-overlay/usr/lib/systemd/system/systemd-timesyncd.service.d/50-cz-passive.conf \
    /usr/lib/systemd/system/systemd-timesyncd.service.d/50-cz-passive.conf
install -m 644 rootfs-overlay/usr/lib/NetworkManager/conf.d/20-wifi-powersave.conf /usr/lib/NetworkManager/conf.d/20-wifi-powersave.conf
install -m 644 rootfs-overlay/usr/lib/NetworkManager/conf.d/25-cz-privacy.conf /usr/lib/NetworkManager/conf.d/25-cz-privacy.conf
sysctl --system >/dev/null 2>&1 || sysctl -qw "net.ipv4.ping_group_range=0 2147483647" 2>/dev/null || true
[[ -x /usr/bin/ping ]] && command -v setcap >/dev/null 2>&1 && setcap cap_net_raw+ep /usr/bin/ping 2>/dev/null || true
systemctl restart systemd-journald.service 2>/dev/null || true
# Apply the new default only to an inherited profile. Keep explicit choices intact.
nmcli general reload conf 2>/dev/null || true
wifi_uuid=\$(nmcli -g GENERAL.CON-UUID device show wlan0 2>/dev/null || true)
if [[ -n "\$wifi_uuid" ]]; then
    case \$(nmcli -g 802-11-wireless.powersave connection show uuid "\$wifi_uuid" 2>/dev/null || true) in
        default|0) iw dev wlan0 set power_save off 2>/dev/null || true ;;
    esac
fi

# Boot config.txt DVFS & ACT LED tuning (preserves user's cz-cap-uart ON/OFF choice!)
install -d -m 755 /etc/default
for _bcfg in /boot/firmware/config.txt /boot/firmware/config.kali.txt /boot/firmware/kali/config.txt; do
    sync_boot_config_file "\$_bcfg"
done
/usr/bin/cz-cap-uart sync || true
/usr/bin/cz-board apply || true
patch_deploy_cmdline "\$_kali_boot/cmdline.txt"
[[ -w /sys/class/leds/ACT/trigger ]] && echo mmc0 > /sys/class/leds/ACT/trigger 2>/dev/null || true

install -d -m 755 /etc/default /etc/systemd/system/lightdm.service.d /etc/systemd/system/fb_load.service.d
for def_f in cz-hdmi-desktop cz-stealth; do
    if [[ ! -f "/etc/default/\$def_f" ]]; then
        install -m 644 "defaults-overlay/\$def_f" "/etc/default/\$def_f"
    fi
done
install -m 644 rootfs-overlay/etc/systemd/system/fb_load.service.d/kali-splash.conf \
    /etc/systemd/system/fb_load.service.d/kali-splash.conf

udevadm control --reload-rules 2>/dev/null || true
udevadm trigger --subsystem-match=drm --subsystem-match=graphics --subsystem-match=input --subsystem-match=backlight --subsystem-match=leds --subsystem-match=gpio --subsystem-match=misc --subsystem-match=usb 2>/dev/null || true
for udev_dir in /sys/bus/usb/devices/*; do
    [[ -f "\$udev_dir/idVendor" && -f "\$udev_dir/idProduct" ]] || continue
    vid="\$(cat "\$udev_dir/idVendor" 2>/dev/null || true)"
    pid="\$(cat "\$udev_dir/idProduct" 2>/dev/null || true)"
    if [[ "\$vid:\$pid" == "05e3:0610" ]]; then
        echo 0 > "\$udev_dir/power/autosuspend_delay_ms" 2>/dev/null || true
        echo auto > "\$udev_dir/power/control" 2>/dev/null || true
    elif [[ "\$vid:\$pid" == "0fe6:9900" ]]; then
        echo 500 > "\$udev_dir/power/autosuspend_delay_ms" 2>/dev/null || true
        echo auto > "\$udev_dir/power/control" 2>/dev/null || true
    fi
done
exec 9>&-
systemctl daemon-reload
systemctl start cz-boot-status.service || true
/usr/bin/cz-stealth apply >/dev/null 2>&1 || true
systemctl mask serial-getty@ttyS0.service 2>/dev/null || true
systemctl stop serial-getty@ttyS0.service 2>/dev/null || true
systemctl disable gpsd.service 2>/dev/null || true
systemctl enable gpsd.socket 2>/dev/null || true
systemctl stop gpsd.service 2>/dev/null || true
if [[ -f /lib/systemd/system/gpsd.socket || -f /usr/lib/systemd/system/gpsd.socket ]]; then
    systemctl start gpsd.socket 2>/dev/null || true
fi
systemctl try-restart cz-desktop-vnc.service cz-desktop-web.service || true
systemctl --no-block start cz-zcompdump.service 2>/dev/null || true
/usr/bin/cz-stealth apply >/dev/null 2>&1 || true
systemctl stop fb_load.service 2>/dev/null || true
/usr/bin/cz-hdmi-hotplug sync 2>/dev/null || true

if (( czctl_off )); then
    echo "[i] czctl.service is turned off on this device and stays off. To turn it on: sudo cz-ui-mode czctl"
else
    /usr/bin/cz-ui-mode "$UI_MODE"
fi
/usr/bin/cz-ui-mode status
free -m | awk 'NR==1 || NR==2 {print}'
REMOTE
cat "$REPO_ROOT/scripts/migrate-boot-stock-sudoers.sh" >> "$TMP_BUNDLE/_deploy_remote.sh"
cat "$REPO_ROOT/scripts/migrate-ext4-noinit-itable.sh" >> "$TMP_BUNDLE/_deploy_remote.sh"
chmod 755 "$TMP_BUNDLE/_deploy_remote.sh"
chmod -R go-w "$TMP_BUNDLE"
chmod 0440 "$TMP_BUNDLE/etc/sudoers.d/czctl-helpers"

echo "[*] Streaming Kali Cyberdeck bundle & deploying over SSH to $TARGET ..."
# Upload first, as the login user, into a folder only that user can open. Then run
# the deploy on a terminal of its own: when sudo on the device asks for the
# password (Settings -> Security -> sudo), it asks there.
REMOTE_DIR="$(tar --owner=0 --group=0 --numeric-owner -C "$TMP_BUNDLE" -czf - . | ssh "$TARGET" \
    'set -e; d=$(mktemp -d /var/tmp/cz-live-sync.XXXXXX); tar --no-same-owner -xzf - -C "$d"; echo "$d"')"
[[ "$REMOTE_DIR" == /var/tmp/cz-live-sync.* ]] || { echo "[!] Upload failed" >&2; exit 1; }
ssh -t "$TARGET" "sudo $REMOTE_DIR/_deploy_remote.sh; rc=\$?; sudo rm -rf $REMOTE_DIR; exit \$rc"
echo "[+] Live deployment complete!"
