#!/usr/bin/env bash
# deploy-live.sh: updates a running CardputerZero over SSH to the state of this folder.
#
#   1. Builds the shell when its sources changed.
#   2. Stages everything that the device must have, and asks the device what is missing or different.
#   3. Sends only that, and the packages of the steps that have to run again.
#   4. Runs _deploy_remote.sh on the device. It places the files and restarts what uses them.
#
# Usage:
#   ./scripts/deploy-live.sh kali@<cardputer-ip> [--fast] [--only TARGET] [--full] [--rebuild] [--skip-apt] [--keep-applaunch] [--reset-configs]
#
# --full sends, installs and restarts everything, changed or not.

set -euo pipefail
umask 022

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
source "$SCRIPT_DIR/lib/shell-stage.sh"
source "$SCRIPT_DIR/lib/timing.sh"
KMOD_DIR="${PREBUILT_KMOD_DIR:-$REPO_ROOT/work/prebuilt-kmod}"
CAM_CACHE_DIR="$REPO_ROOT/cache/camera"
source "$SCRIPT_DIR/lib/stock-configs.sh"
source "$SCRIPT_DIR/lib/drivers.sh"

parse_deploy_args() {
    TARGET=""
    FAST=0
    ONLY=""
    FULL=0
    REBUILD=0
    SKIP_APT=0
    RESET_CONFIGS=0
    UI_MODE="czctl"

    local arg usage="Usage: $0 kali@<cardputer-ip> [--fast] [--only TARGET] [--full] [--rebuild] [--skip-apt] [--keep-applaunch] [--reset-configs]"
    while (( $# )); do
        arg=$1
        shift
        case "$arg" in
            --fast) FAST=1 ;;
            --only)
                [[ -z "$ONLY" && $# -gt 0 ]] || { echo "$usage" >&2; exit 1; }
                ONLY=$(shell_target "$1") || exit 1
                shift ;;
            --full)           FULL=1 ;;
            --rebuild)        REBUILD=1 ;;
            --skip-apt)       SKIP_APT=1 ;;
            --keep-applaunch) UI_MODE="applaunch" ;;
            --reset-configs)  RESET_CONFIGS=1 ;;
            -h|--help)
                echo "$usage"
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

    if [[ -n "$ONLY" && ( "$FULL" == 1 || "$RESET_CONFIGS" == 1 || "$UI_MODE" != czctl ) ]]; then
        echo "--only cannot change global settings or be combined with --full" >&2
        exit 1
    fi
    if [[ -z "$TARGET" ]]; then
        echo "$usage" >&2
        exit 1
    fi
}
parse_deploy_args "$@"

PREBUILT_DIR=$(shell_stage)
build_args=()
profile=release
if (( FAST )); then
    build_args+=(--fast)
    profile=dev-opt
fi
need_build="$REBUILD"
if [[ -n "$ONLY" ]]; then
    build_args+=(--only "$ONLY")
    need_build=1
fi
for sb in czctl kali-usb-deck cz-deck cz-cap cz-sys cz-wardrive-mon cz-timesync cz-mesh-pipe cz-term cz-qr-scan cz-camera-engine cz-unleashed cz-jack-guard ov hev-socks5-tunnel zmx zmx.real; do
    [[ -x "$PREBUILT_DIR/bin/$sb" ]] || need_build=1
done
for ub in panel qemu-system-arm; do
    [[ -x "$PREBUILT_DIR/lib/cz-unleashed/$ub" ]] || need_build=1
done
if [[ "$need_build" -eq 0 ]]; then
    inputs="$("$SCRIPT_DIR/cz-shell-inputs.sh")"
    if [[ ! -f "$PREBUILT_DIR/.profile" || "$(<"$PREBUILT_DIR/.profile")" != "$profile" ||
          ! -f "$PREBUILT_DIR/.inputs.sha256" || "$inputs" != "$(<"$PREBUILT_DIR/.inputs.sha256")" ]]; then
        echo "[*] Staged shell inputs changed or unknown; rebuilding"
        need_build=1
    fi
fi
if [[ "$need_build" -eq 1 ]]; then
    PREBUILT_SHELL_DIR="$PREBUILT_DIR" "$REPO_ROOT/scripts/build-cz-shell.sh" "${build_args[@]}"
fi
timing "build"

WORK="$(mktemp -d)"
TMP_BUNDLE="$WORK/bundle"
FILES="$TMP_BUNDLE/files"
MANIFEST="$TMP_BUNDLE/manifest"
REMOTE_DIR=""
SSH=(ssh)

finish() {
    [[ -z "$REMOTE_DIR" ]] || "${SSH[@]}" "$TARGET" "rm -rf $REMOTE_DIR" </dev/null || true
    [[ ! -S "$WORK/ssh" ]] || "${SSH[@]}" -O exit "$TARGET" 2>/dev/null || true
    rm -rf "$WORK"
}
trap finish EXIT

send_bundle() {
    timing "staging"
    # One login for all calls below, unless the user's own ssh settings share it already.
    if ! ssh -G "$TARGET" | grep '^controlpath ' | grep -qvx 'controlpath none'; then
        SSH+=(-o ControlMaster=auto -o ControlPath="$WORK/ssh" -o ControlPersist=yes)
    fi
    if (( FULL )); then full=" --full"; else full=""; fi

    # Everything goes into a folder that only the login user can open.
    echo "[*] Asking $TARGET what it needs ..."
    needed="$(tar --owner=0 --group=0 --numeric-owner -C "$TMP_BUNDLE" -czf - live_files.py manifest | "${SSH[@]}" "$TARGET" \
        "set -e; d=\$(mktemp -d /var/tmp/cz-live-sync.XXXXXX); echo \$d; tar --no-same-owner -xzf - -C \$d; python3 -I \$d/live_files.py probe$full || { rm -rf \$d; exit 1; }")"
    [[ "${needed%%$'\n'*}" =~ ^/var/tmp/cz-live-sync\.[A-Za-z0-9]+$ ]] || { echo "[!] The device did not answer as expected" >&2; exit 1; }
    REMOTE_DIR="${BASH_REMATCH[0]}"
    if [[ -n "$ONLY" ]]; then
        local line
        while IFS= read -r line; do
            [[ -z "$line" || "$line" == "$REMOTE_DIR" || "$line" == "files/usr/bin/$ONLY" ]] && continue
            if [[ "$ONLY" == czctl && "$line" == files/usr/share/czctl/assets/remote/* && "$line" != *..* ]]; then
                continue
            fi
            echo "Unexpected file request for a scoped deploy: $line" >&2
            exit 1
        done <<< "$needed"
    fi
    timing "SSH probe"

    if grep -qx step:camera_app <<< "$needed"; then
        mkdir -p "$WORK/shim/DEBIAN" "$WORK/shim/usr/share/doc/cz-rpi-libcamera"
        mv "$TMP_BUNDLE/step/camera_app/control" "$WORK/shim/DEBIAN/control"
        printf 'Isolated Raspberry Pi libcamera runtime (/opt/rpi-libcamera).\n' > "$WORK/shim/usr/share/doc/cz-rpi-libcamera/README"
        dpkg-deb --root-owner-group -Zxz --build "$WORK/shim" "$TMP_BUNDLE/step/camera_app/cz-rpi-libcamera.deb" >/dev/null
    fi
    {
        find "$TMP_BUNDLE" -mindepth 1 -maxdepth 1 -printf '%P\n' | grep -vxE 'files|step|manifest|live_files\.py'
        sed -nE 's#^step:#step/#p; /^files\//p' <<< "$needed"
    } > "$WORK/send"
    files="$(sed -n 's#^files/##p' "$WORK/send")"
    steps="$(sed -n 's#^step/##p' "$WORK/send" | paste -sd' ')"
    if [[ -z "$files" ]]; then
        echo "[*] All files on the device are up to date"
    elif (( $(wc -l <<< "$files") <= 10 )); then
        printf '[*] Sending %s\n' $files
    else
        echo "[*] Sending $(wc -l <<< "$files") files"
    fi
    [[ -z "$steps" ]] || echo "[*] Steps to run: $steps"
    tar --owner=0 --group=0 --numeric-owner -C "$TMP_BUNDLE" -T "$WORK/send" -czf - |
        "${SSH[@]}" "$TARGET" "tar --no-same-owner -xzf - -C $REMOTE_DIR"

    timing "transfer"

    # On a terminal of its own: when sudo on the device asks for the password
    # (Settings -> Security -> sudo), it asks there.
    dir="$REMOTE_DIR"
    REMOTE_DIR=""
    "${SSH[@]}" -t "$TARGET" "sudo $dir/_deploy_remote.sh; rc=\$?; sudo rm -rf $dir; exit \$rc"
    timing "remote install"
    echo "[+] Live deployment complete!"
}

if [[ -n "$ONLY" ]]; then
    # No app/config pruning, package resolution, migrations, or version changes.
    install -D -m 755 "$PREBUILT_DIR/bin/$ONLY" "$FILES/usr/bin/$ONLY"
    if [[ "$ONLY" == cz-deck ]]; then
        # Old systems have a program with this name.
        cp -a "$PREBUILT_DIR/bin/kali-usb-deck" "$FILES/usr/bin/"
    fi
    if [[ "$ONLY" == czctl && -d "$PREBUILT_DIR/share/czctl/assets/remote" ]]; then
        mkdir -p "$FILES/usr/share/czctl/assets"
        cp -a "$PREBUILT_DIR/share/czctl/assets/remote" "$FILES/usr/share/czctl/assets/remote"
        find "$FILES/usr/share/czctl/assets/remote" -type d -exec chmod 755 {} +
        find "$FILES/usr/share/czctl/assets/remote" -type f -exec chmod 644 {} +
    fi
    cp -a "$SCRIPT_DIR/lib/live_files.py" "$TMP_BUNDLE/"
    {
        python3 -I "$TMP_BUNDLE/live_files.py" list "$FILES"
        if [[ "$ONLY" == czctl && -d "$FILES/usr/share/czctl/assets/remote" ]]; then
            printf 'd\t-\t-\t%s\n' usr/share/czctl/assets/remote
        fi
    } > "$MANIFEST"
    cat > "$TMP_BUNDLE/_deploy_remote.sh" <<'SCOPED'
#!/usr/bin/env bash
# Runs under sudo on the device. Accepts one /usr/bin executable, the link of cz-deck and the
# remote assets of czctl.
set -euo pipefail
cd "$(dirname "$0")"
exec 8>/run/cz-mtp-update.lock
flock -n 8 || { echo "MTP startup or another deployment is in progress." >&2; exit 1; }
if [[ -e /sys/kernel/config/usb_gadget/kali_cz/configs/c.1/ffs.mtp ]] ||
    systemctl is-active --quiet cz-mtp.service || pgrep -x umtprd >/dev/null; then
    echo "Finish MTP transfers and switch to USB Net before live deployment." >&2
    exit 1
fi
bin_path=""
has_deck_link=0
has_remote_assets=0
while IFS=$'\t' read -r kind mode digest path extra; do
    [[ -z "${extra:-}" ]]
    if [[ "$kind" == f && "$mode" == 0755 && "$path" =~ ^usr/bin/[a-z0-9-]+$ ]]; then
        [[ -z "$bin_path" ]]
        bin_path="$path"
    elif [[ "$kind $mode $digest $path" == "l - cz-deck usr/bin/kali-usb-deck" ]]; then
        has_deck_link=1
    elif [[ "$kind" == f && "$mode" == 0644 && "$path" =~ ^usr/share/czctl/assets/remote/[A-Za-z0-9._/-]+$ && "$path" != *..* ]]; then
        has_remote_assets=1
    elif [[ "$kind" == d && "$mode" == - && "$digest" == - && "$path" == usr/share/czctl/assets/remote ]]; then
        has_remote_assets=1
    else
        echo "Invalid scoped manifest entry: $kind $mode $path" >&2
        exit 1
    fi
    if [[ "$kind" == f ]]; then
        [[ "$digest" =~ ^[a-f0-9]{64}$ ]]
        if [[ -f "files/$path" ]]; then
            echo "$digest  files/$path" | sha256sum -c - >/dev/null
        else
            # The unprivileged probe said it was current. Check again under the lock.
            echo "$digest  /$path" | sha256sum -c - >/dev/null
        fi
    fi
done < manifest
[[ -n "$bin_path" ]]
if (( has_deck_link )) && [[ "$bin_path" != usr/bin/cz-deck ]]; then
    echo "The kali-usb-deck link is only valid with usr/bin/cz-deck" >&2
    exit 1
fi
if (( has_remote_assets )) && [[ "$bin_path" != usr/bin/czctl ]]; then
    echo "Remote assets are only valid for usr/bin/czctl scoped deploy" >&2
    exit 1
fi
changes=$(python3 -I ./live_files.py changed)
[[ -n "$changes" ]] || exit 0
python3 -I ./live_files.py place
# Interactive apps pick up the new executable on their next start.
case "$bin_path" in
    usr/bin/czctl)
        if grep -qx 'usr/bin/czctl' <<< "$changes" || grep -q '^usr/share/czctl/assets/remote/' <<< "$changes"; then
            systemctl try-restart czctl.service
        fi
        if grep -q '^usr/share/czctl/assets/remote/' <<< "$changes"; then
            systemctl try-restart cz-desktop-web.service 2>/dev/null || true
        fi
        ;;
    usr/bin/cz-mesh-pipe) systemctl try-restart cz-mesh-listen.service ;;
    usr/bin/cz-sys) systemctl try-restart cz-tunnel-ca-http.service cz-tunnel-portal-grace.service ;;
esac
SCOPED
    chmod 755 "$TMP_BUNDLE/_deploy_remote.sh"
    send_bundle
    exit 0
fi

# Ensure SHA256-verified M5 CameraApp, APPLaunch and RPi libcamera runtime debs are cached locally.
# The servers of Raspberry Pi and Debian take several seconds, so ask them once a day.
resolved="$CAM_CACHE_DIR/.resolved"
if (( FULL )) || [[ ! "$resolved" -nt "$REPO_ROOT/upstream.lock.json" || ! "$resolved" -nt "$REPO_ROOT/work/resolved-lock.json" ||
                    -z "$(find "$resolved" -mtime -1)" ]]; then
    python3 "$REPO_ROOT/scripts/resolve-upstream.py" resolve-camera \
        --lock-file "$REPO_ROOT/upstream.lock.json" \
        --cache-dir "$REPO_ROOT/cache"
    touch "$resolved"
fi
python3 "$REPO_ROOT/scripts/resolve-upstream.py" resolve-launcher \
    --lock-file "$REPO_ROOT/upstream.lock.json" \
    --cache-dir "$REPO_ROOT/cache"
CAMERA_APP_DEB="$(ls "$REPO_ROOT/cache/apps/active/"*[Cc]amera*_arm64.deb "$REPO_ROOT/cache/apps/locked/"*[Cc]amera*_arm64.deb 2>/dev/null | head -n1)"
[[ -n "$CAMERA_APP_DEB" && -f "$CAMERA_APP_DEB" ]] || { echo "ERROR: Camera app .deb missing in cache/apps" >&2; exit 1; }
APPLAUNCH_DEB="$(ls "$REPO_ROOT/cache/apps/active/applaunch_"*_arm64.deb "$REPO_ROOT/cache/apps/locked/applaunch_"*_arm64.deb 2>/dev/null | head -n1)"
[[ -n "$APPLAUNCH_DEB" && -f "$APPLAUNCH_DEB" ]] || { echo "ERROR: APPLaunch .deb missing in cache/apps" >&2; exit 1; }

# What goes on the device as it is. Everything in $FILES has its final path.
mkdir -p "$FILES/usr/bin" "$FILES/usr/lib" "$FILES/usr/local/bin" "$FILES/usr/share/doc" \
         "$FILES/usr/share/czctl/ota-tools" "$FILES/usr/share/czctl/payloads" "$FILES/usr/share/czctl/board" \
         "$FILES/etc/systemd/system" "$TMP_BUNDLE/conffiles/etc/default" "$TMP_BUNDLE/conffiles/etc/umtprd"

cp -a "$PREBUILT_DIR/bin/." "$FILES/usr/bin/"
cp -a "$PREBUILT_DIR/lib/cz-unleashed" "$FILES/usr/lib/cz-unleashed"
cp -a "$PREBUILT_DIR/share/doc/cz-unleashed" "$FILES/usr/share/doc/cz-unleashed"
cp -a "$REPO_ROOT/docs/flipper-zero-unleashed.md" "$FILES/usr/share/doc/cz-unleashed/README.md"
cp -a "$PREBUILT_DIR/share/czctl/." "$FILES/usr/share/czctl/"
find "$FILES/usr/share/czctl/apps" -type f \( -name '*.fap.sh' -o -name '*.AppImage' \) -exec chmod 0755 {} +
for s in cz-kali-menu cz-kali-pkgs cz-badusb cz-ui-mode cz-hw-status cz-hdmi-hotplug cz-desktop-session cz-desktop-ctl cz-desktop-bar cz-desktop-deps cz-tiling-tutorial gen-kali-wallpaper.py px cz-cap-uart monstart monstop cz-ov cz-term80 cz-keyboard-layout cz-browser cz-pkg cz-camera cz-session cz-nfc-cli cz-board cz-boot-status cz-harden; do
    cp -a "$REPO_ROOT/scripts/$s" "$FILES/usr/bin/$s"
done
cp -a "$REPO_ROOT/scripts/rpicam.wrapper" "$FILES/usr/bin/rpicam-hello"
for tool in still vid jpeg raw detect; do
    ln -s rpicam-hello "$FILES/usr/bin/rpicam-$tool"
done
for prog in "$FILES/usr/bin/cz-"* "$FILES/usr/bin/"{gen-kali-wallpaper.py,px,monstart,monstop}; do
    ln -s "../../bin/${prog##*/}" "$FILES/usr/local/bin/${prog##*/}"
done
for tool in hello still vid jpeg raw detect; do
    ln -s "rpicam-$tool" "$FILES/usr/bin/libcamera-$tool"
done
cp -a "$REPO_ROOT/scripts/"{gpspipe,bench-cma-stress.sh} "$FILES/usr/local/bin/"
mkdir -p "$FILES/usr/lib/aarch64-linux-gnu"
ln -s /opt/rpi-libcamera/usr/lib/aarch64-linux-gnu/rpicam-apps-{preview,postproc} "$FILES/usr/lib/aarch64-linux-gnu/"
ln -s /opt/rpi-libcamera/usr/share/rpi-camera-assets "$FILES/usr/share/rpi-camera-assets"

cp -a "$REPO_ROOT/overlays/payloads/." "$FILES/usr/share/czctl/payloads/"
cp -a "$REPO_ROOT/overlays/ota/ota-pub.pem" "$FILES/usr/share/czctl/ota-pub.pem"
cp -a "$REPO_ROOT/scripts/"{configure-kali-launcher,gen-kali-splash}.py "$REPO_ROOT/src/powerfail_suo.c" "$FILES/usr/share/czctl/ota-tools/"
ln -s czctl "$FILES/usr/share/flipctl"
for s in cz-v3-keys cz-v3-board cz-v3-headphones; do
    dtc -@ -q -I dts -O dtb -o "$FILES/usr/share/czctl/board/$s.dtbo" "$REPO_ROOT/overlays/boot/$s.dts"
done

while read -r path; do
    [[ -n "$path" ]] || continue
    mkdir -p "$FILES/$(dirname "$path")"
    cp -a "$REPO_ROOT/overlays/rootfs/$path" "$FILES/$path"
done <<'ROOTFS'
etc/NetworkManager/dispatcher.d/90-cz-tunnel
etc/apt/apt.conf.d/90cz-tunnel
etc/apt/apt.conf.d/91cz-zcompdump
etc/czctl/completion.zsh
etc/czctl/shell-integration.sh
etc/environment.d/50-cz-m5-store.conf
etc/initramfs-tools/conf.d/cz-slim.conf
etc/initramfs-tools/hooks/zz-cz-slim
etc/initramfs/post-update.d/zz-cz-firmware-sync
etc/kernel/postinst.d/zz-cz-firmware-sync
etc/modprobe.d/blacklist-rtlsdr.conf
etc/modprobe.d/cz-battery.conf
etc/nfc/devices.d/cardputerzero-cap.conf
etc/profile.d/cz-cli-qol.sh
etc/profile.d/cz-editor.sh
etc/profile.d/cz-tunnel.sh
etc/skel/.config/chawan/config.toml
etc/skel/.config/foot/foot.ini
etc/skel/.config/fuzzel/fuzzel.ini
etc/skel/.config/sway/config
etc/systemd/system/fb_load.service.d/kali-splash.conf
etc/systemd/system/gpsd.service.d/cz-gnss.conf
etc/systemd/system/sing-box.service.d/90-cz-lowram.conf
etc/systemd/system/tailscaled.service.d/90-cz-lowram.conf
etc/systemd/system/tor.service.d/90-cz-lowram.conf
etc/systemd/system/tor@default.service.d/90-cz-lowram.conf
etc/systemd/user/APPLaunch.service.d/wait-for-udev.conf
etc/tmpfiles.d/cz-nfc.conf
etc/tmpfiles.d/cz-tunnel.conf
etc/udev/rules.d/60-cz-rtlsdr.rules
etc/udev/rules.d/70-cardputerzero-peripherals.rules
etc/udev/rules.d/90-cz-tunnel-usb.rules
usr/lib/NetworkManager/conf.d/20-wifi-powersave.conf
usr/lib/NetworkManager/conf.d/25-cz-privacy.conf
usr/lib/czctl/apt-proxy-detect
usr/lib/czctl/chawan/cgi-bin/cz-help
usr/lib/czctl/chawan/cgi-bin/cz-search
usr/lib/czctl/zcompdump-refresh
usr/lib/modules-load.d/cardputerzero.conf
usr/lib/sysctl.d/50-cz-network.conf
usr/lib/systemd/journald.conf.d/50-cz-volatile.conf
usr/lib/systemd/system-shutdown/cz-cyw43439-reset
usr/lib/systemd/system/applaunch-updater.service.d/90-cz-one-launcher.conf
usr/lib/systemd/system/systemd-timesyncd.service.d/50-cz-passive.conf
usr/lib/systemd/user/APPLaunch.service.d/90-cz-one-launcher.conf
usr/share/czctl/assets/emblem-kali.png
usr/share/czctl/browser/start.html
usr/share/czctl/chawan/base.toml
usr/share/czctl/ov/config.yaml
usr/share/czctl/tealdeer/config.toml
usr/share/doc/hev-socks5-tunnel/copyright
usr/share/doc/ov/copyright
usr/share/doc/zmx/copyright
usr/share/wireplumber/wireplumber.conf.d/52-cardputerzero-soft-mixer.conf
ROOTFS
install -D -m 644 "$REPO_ROOT/overlays/rootfs/usr/lib/czctl/boot-layout.sh" "$FILES/usr/lib/czctl/boot-layout.sh"
"$REPO_ROOT/scripts/install-notices.sh" "$FILES/usr/share/doc/czctl"
install -D -m 644 -t "$FILES/usr/share/czctl/desktop" "$REPO_ROOT/overlays/desktop/"{sway-config,foot.ini,fuzzel.ini}
install -D -m 644 -t "$FILES/usr/share/applications" "$REPO_ROOT/overlays/desktop/cz-tiling-tutorial.desktop"

while read -r unit wants; do
    [[ -n "$unit" ]] || continue
    cp -a "$REPO_ROOT/$unit" "$FILES/etc/systemd/system/"
    [[ -n "$wants" ]] || continue
    mkdir -p "$FILES/etc/systemd/system/${wants%/*}"
    ln -s "/etc/systemd/system/${wants##*/}" "$FILES/etc/systemd/system/$wants"
done <<'UNITS'
overlays/systemd/cz-board.service multi-user.target.wants/cz-board.service
overlays/systemd/cz-boot-status.service sysinit.target.wants/cz-boot-status.service
overlays/systemd/cz-desktop-deps.service
overlays/systemd/cz-desktop-vnc.service
overlays/systemd/cz-desktop-web.service
overlays/systemd/cz-desktop.service
overlays/systemd/cz-hdmi-hotplug.service
overlays/systemd/cz-mesh-listen.service meshtasticd.service.wants/cz-mesh-listen.service
overlays/systemd/cz-splash.service sysinit.target.wants/cz-splash.service
overlays/systemd/cz-stealth.service multi-user.target.wants/cz-stealth.service
overlays/systemd/cz-tunnel-ca-http.service
overlays/systemd/cz-tunnel-dnsmasq@.service
overlays/systemd/cz-tunnel-hev@.service
overlays/systemd/cz-tunnel-ligolo@.service
overlays/systemd/cz-tunnel-portal-grace.service
overlays/systemd/cz-tunnel-redsocks@.service
overlays/systemd/cz-tunnel-singbox@.service
overlays/systemd/cz-tunnel-ssh@.service
overlays/systemd/cz-tunnel-tailscale@.service
overlays/systemd/cz-tunnel-tor@.service
overlays/systemd/cz-ui-ensure.service multi-user.target.wants/cz-ui-ensure.service
overlays/systemd/cz-vault-shutdown.service shutdown.target.wants/cz-vault-shutdown.service
overlays/systemd/cz-zcompdump.service
overlays/systemd/czctl.service
UNITS
ln -s /etc/systemd/system/czctl.service "$FILES/etc/systemd/system/flipctl.service"
cp -a "$REPO_ROOT/overlays/systemd/"{72-seat-cardputer-czctl,91-cz-hdmi-hotplug}.rules "$FILES/etc/udev/rules.d/"
# Takes effect when the port next registers: at the next boot.
install -D -m 644 -t "$FILES/etc/systemd/network" "$REPO_ROOT/overlays/systemd/10-cz-lan0.link"

# The drivers. A device with another kernel skips them, and builds powerfail_suo itself.
stage_drivers() {
    local kernel name dir board=()
    kernel="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["kernel"]["kver"])' "$REPO_ROOT/upstream.lock.json")"
    dir="$FILES/usr/lib/modules/$kernel/extra"
    mkdir -p "$dir"
    if check_driver "$KMOD_DIR/$kernel/powerfail_suo.ko" "$kernel" "$(powerfail_version "$REPO_ROOT/src/powerfail_suo.c")"; then
        cp -a "$KMOD_DIR/$kernel/powerfail_suo.ko" "$dir/"
    else
        echo "[!] The device has to build powerfail_suo.ko itself." >&2
    fi
    for name in "${BOARD_DRIVERS[@]}"; do
        board+=("$KMOD_DIR/$kernel/$name.ko")
        check_driver "${board[-1]}" "$kernel" || { echo "[!] Not sending the drivers of the board." >&2; return 0; }
    done
    cp -a "${board[@]}" "$dir/"
    cp -a "$KMOD_DIR/udev/"*.rules "$FILES/etc/udev/rules.d/"
    install -D -m 644 -t "$FILES/usr/lib/firmware" "$KMOD_DIR/cardputerzero,st7789v_lcd.bin"
}
stage_drivers

find "$FILES/usr/bin" "$FILES/usr/local/bin" -type f -exec chmod 755 {} +
find "$FILES" -type f -perm /111 -exec chmod 755 {} +
find "$FILES" -type f ! -perm /111 -exec chmod 644 {} +
cp -a "$SCRIPT_DIR/lib/live_files.py" "$TMP_BUNDLE/"
{
    python3 -I "$TMP_BUNDLE/live_files.py" list "$FILES"
    printf 'd\t-\t-\t%s\n' usr/share/czctl/apps usr/share/czctl/assets/remote
} > "$MANIFEST"

# What the script on the device merges, edits or keeps for later.
DEPLOY_GIT_REV="$(git -C "$REPO_ROOT" rev-parse --short=7 HEAD 2>/dev/null || echo unknown)"
DEPLOY_BUILD_NUM="${CZ_BUILD_NUM:-$(date -u +%s)}"
DEPLOY_VERSION="${CZ_VERSION:-v$(date -u +%Y.%m.%d)}"
DEPLOY_KABI="$(python3 -c 'import json; print(json.load(open("'"$REPO_ROOT/upstream.lock.json"'"))["kernel"]["kver"])' 2>/dev/null || echo 6.18.39+rpt-rpi-v8)"
cat > "$TMP_BUNDLE/cz-release" <<CZREL
CZ_VERSION="${DEPLOY_VERSION}"
CZ_BUILD_NUM="${DEPLOY_BUILD_NUM}"
CZ_COMMIT="${DEPLOY_GIT_REV}"
CZ_CHANNEL="release"
CZ_BUILD_DATE="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
CZ_IMAGE_EPOCH="1"
CZ_KERNEL_ABI="${DEPLOY_KABI}"
CZREL

for conffile in etc/chromium.d/50-cz-lowram etc/default/gpsd etc/default/zramswap etc/gtk-3.0/settings.ini \
                etc/initramfs-tools/modules etc/xdg/mimeapps.list; do
    install -D -m 644 "$REPO_ROOT/overlays/rootfs/$conffile" "$TMP_BUNDLE/conffiles/$conffile"
done
install -m 644 "$REPO_ROOT/overlays/desktop/earlyoom.default" "$TMP_BUNDLE/conffiles/etc/default/earlyoom"
install -m 644 "$REPO_ROOT/overlays/etc/umtprd/umtprd.conf" "$TMP_BUNDLE/conffiles/etc/umtprd/umtprd.conf"
cp -a "$REPO_ROOT/overlays/defaults" "$TMP_BUNDLE/defaults"
install -m 440 "$REPO_ROOT/overlays/etc/sudoers.d/czctl-helpers" "$TMP_BUNDLE/czctl-helpers"

# The slow steps of the device script. Each one runs again when this script or one of its files is new.
add_step() {
    local name="$1" dir="$TMP_BUNDLE/step/$1"
    shift
    mkdir -p "$dir"
    cp -a "$@" "$dir/"
    printf 's\t-\t%s\t%s\n' "$({ cat "$SCRIPT_DIR/deploy-live.sh"; cd "$dir"; sha256sum -- *; } | sha256sum | cut -d' ' -f1)" "$name" >> "$MANIFEST"
}
add_step native "$REPO_ROOT/src/"{Makefile,libcz_fb_lcd.c,libcz_mtp_gate.c,cz-splash.c}
add_step splash "$REPO_ROOT/scripts/gen-kali-splash.py" "$REPO_ROOT/overlays/rootfs/usr/share/czctl/assets/emblem-kali.png"
add_step wallpaper "$REPO_ROOT/scripts/gen-kali-wallpaper.py"
add_step camera_runtime "$CAM_CACHE_DIR/"*.deb

SONAME_VER="$(dpkg-deb --fsys-tarfile "$(ls "$CAM_CACHE_DIR/libcamera0."*.deb | head -n1)" | tar -t |
    sed -nE 's#.*/libcamera\.so\.(0\.[0-9]+\.[0-9]+)$#\1#p' | sort -V | tail -n1)"
SONAME_VER="${SONAME_VER:-0.8.0}"
ABI_XY="$(printf '%s' "$SONAME_VER" | cut -d. -f1-2)"
cat > "$WORK/control" <<SHIMEOF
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
add_step camera_app "$WORK/control" "$CAMERA_APP_DEB" "$REPO_ROOT/scripts/camera_app.wrapper"

mkdir -p "$TMP_BUNDLE/step/applaunch"
cp -a "$APPLAUNCH_DEB" "$TMP_BUNDLE/step/applaunch/applaunch.deb"
printf 'p\t-\t%s\tapplaunch\n' "$(dpkg-deb -f "$APPLAUNCH_DEB" Version)" >> "$MANIFEST"

fill_stock_configs > "$TMP_BUNDLE/_deploy_helpers.sh" <<'HELPERS'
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
    local src="$1" rel="$2" mode="${3:-0644}" root="${CZ_DEPLOY_ROOT:-}" sha
    # Starting Python takes a quarter of a second. It has nothing to do for a file that is ours already.
    if [[ "${RESET_CONFIGS:-0}" != "1" && ! -L "$root/$rel" ]] && cmp -s "$src" "$root/$rel" &&
        [[ "$(stat -c %04a "$root/$rel")" == "$mode" ]]; then
        sha="$(sha256sum < "$src")"
        ! grep -qxP "f\t$mode\t${sha%% *}\t\d+\t\d+\t\Q$rel\E" "$root/var/lib/cz-ota/installed.files" 2>/dev/null || return 0
    fi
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

@KNOWN_STOCK_SHA256@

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
cat "$REPO_ROOT/overlays/rootfs/usr/lib/czctl/boot-layout.sh" >> "$TMP_BUNDLE/_deploy_helpers.sh"
chmod 755 "$TMP_BUNDLE/_deploy_helpers.sh"

cat > "$TMP_BUNDLE/_deploy_remote.sh" <<REMOTE
#!/usr/bin/env bash
set -euo pipefail
umask 022
FULL="$FULL"
RESET_CONFIGS="$RESET_CONFIGS"
SKIP_APT="$SKIP_APT"
UI_MODE="$UI_MODE"
REMOTE
cat >> "$TMP_BUNDLE/_deploy_remote.sh" <<'REMOTE'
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
cd "$(dirname "$0")"
source ./_deploy_helpers.sh
if [[ "$RESET_CONFIGS" == "1" ]]; then
    clear_cz_new_sidecars
fi
visudo -cqf czctl-helpers

full=()
(( ! FULL )) || full=(--full)
changes="$(python3 -I ./live_files.py changed)"

# Some services restart only when a file of theirs is new. After a run that stopped halfway,
# the files are in place but nobody restarted them, so everything counts as new.
unfinished=/var/lib/cz-ota/live/unfinished
redo="$FULL"
[[ ! -e "$unfinished" ]] || redo=1
install -d -m 755 /var/lib/cz-ota/live
: > "$unfinished"

# changed REGEX: whether this run replaces a file, link or folder that starts like this.
changed() {
    (( redo )) || grep -qE "^($1)" <<< "$changes"
}

# needs STEP: whether the build machine sent this step.
needs() {
    [[ -d "step/$1" ]]
}

# step_is_done STEP RESULT...
step_is_done() {
    python3 -I ./live_files.py record "$@"
}

# uses_changes UNIT: whether a service runs a program or script that this run replaces.
uses_changes() {
    local procs pid word
    ! changed "etc/systemd/system/$1" || return 0
    procs="$(find "/sys/fs/cgroup/system.slice/$1" -name cgroup.procs -exec cat {} + 2>/dev/null)" || return 1
    for pid in $procs; do
        while read -r word; do
            [[ "$word" != /?* ]] || ! grep -qxF "${word#/}" <<< "$changes" || return 0
        done < <(readlink "/proc/$pid/exe"; tr '\0' '\n' < "/proc/$pid/cmdline" 2>/dev/null)
    done
    return 1
}

# set_units VERB UNIT...: systemctl enable, disable or mask. Each call takes a second, even when
# it has nothing to do.
set_units() {
    local verb="$1" unit state
    shift
    for unit; do
        state="$(systemctl is-enabled "$unit" 2>/dev/null || true)"
        case "$verb $state" in
            "enable enabled" | "disable disabled" | "disable masked" | "mask masked"* | *" not-found" | *" ") ;;
            *) systemctl "$verb" "$unit" 2>/dev/null || true ;;
        esac
    done
}

installed="$(dpkg-query -W -f='${db:Status-Status} ${Package}\n')"
is_installed() {
    grep -qxF "installed $1" <<< "$installed"
}

# Read before the install below puts the boot links back.
czctl_off=0
desktop_off=0
if [[ "$RESET_CONFIGS" != "1" ]]; then
    boot_unit_off czctl.service flipctl.service && czctl_off=1
    boot_unit_off cz-desktop.service && desktop_off=1
fi

# 1. Remove excluded standalone demo packages & undo legacy APPLaunch/ZClaw/splash diversions
for pkg in m5cardputerzero-music m5cardputerzero-piano m5cardputerzero-keyboard-guide; do
    ! is_installed "$pkg" || dpkg --purge "$pkg" 2>/dev/null || true
done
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
    orig_p="${leg_pair%%:*}"
    div_p="${leg_pair##*:}"
    if dpkg-divert --list "$orig_p" 2>/dev/null | grep -q "$orig_p"; then
        rm -f "$orig_p"
        dpkg-divert --local --rename --remove "$orig_p" || true
        need_applaunch_reinstall=1
    elif [[ -f "$div_p" ]]; then
        cp -a "$div_p" "$orig_p" || true
        rm -f "$div_p"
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
        is_installed "$pkg" || missing_pkgs+=("$pkg")
    done
    if is_installed chromium && ! is_installed chromium-headless-shell; then
        missing_pkgs+=(chromium-headless-shell)
    fi
    if [[ ${#missing_pkgs[@]} -gt 0 ]]; then
        echo "[*] Installing missing packages (${missing_pkgs[*]}) via APT ..."
        if DEBIAN_FRONTEND=noninteractive apt-get update -qq 2>/dev/null; then
            DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
                -o Dpkg::Options::="--force-confdef" \
                -o Dpkg::Options::="--force-confold" \
                "${missing_pkgs[@]}" || echo "[!] Warning: optional APT install failed; continuing."
            apt-get clean
        else
            echo "[!] Warning: APT offline; skipping optional package install (${missing_pkgs[*]})."
        fi
    fi
fi

for tool in cryptsetup e2fsck mkfs.ext4 losetup; do
    command -v "$tool" >/dev/null || { echo "Missing vault dependency: $tool" >&2; exit 1; }
done

# 3. Stop the LCD shell when it, an app in it or their data is about to change
# Older gadget helpers do not yet take the update lock.
check_mtp_idle
restart_ui=0
if changed 'usr/share/czctl/(apps|assets|payloads)/' || needs native || uses_changes czctl.service ||
    ! systemctl is-active --quiet czctl.service; then
    restart_ui=1
    systemctl stop czctl.service flipctl.service 2>/dev/null || true
    pkill -x czctl 2>/dev/null || true
    pkill -x flipctl 2>/dev/null || true
fi

# 4. Install the C framebuffer utilities, and every file and link of the manifest
if needs native; then
    make -C step/native install
    step_is_done native /usr/lib/cz-kali/libcz_fb_lcd.so /usr/lib/cz-kali/libcz_mtp_gate.so /usr/bin/cz-splash
fi
[[ -L /usr/share/flipctl ]] || rm -rf /usr/share/flipctl
if (( FULL )) || [[ -n "$changes" ]]; then
    python3 -I ./live_files.py place "${full[@]}"
fi
install -d -m 755 /usr/share/czctl
chown -R 0:0 /usr/share/czctl
chmod -R go-w /usr/share/czctl

# 5. The driver for the power switch. The kernel of the device decides whether it came with the files.
cz_resolve_boot_layout ""
_kali_boot="$CZ_BOOT_DIR"
if [[ "$CZ_BOOT_MODE" == "dualboot" ]]; then
    install -d -m 755 /etc/default
    printf '# Dual-boot os_prefix=kali/ isolation (zz-cz-firmware-sync manages /boot/firmware/kali)\nKERNEL=no\nINITRAMFS=no\n' > /etc/default/raspi-firmware
fi
kver="$(uname -r)"
pf_src=/usr/share/czctl/ota-tools/powerfail_suo.c
pf_ko="usr/lib/modules/$kver/extra/powerfail_suo.ko"
pf_want="$(sed -nE 's/^MODULE_VERSION\("([0-9]+)"\);$/\1/p' "$pf_src")"
pf_stamp="$(sha256sum < "$pf_src" | cut -d' ' -f1):$kver"
pf_loaded() { cat /sys/module/powerfail_suo/version 2>/dev/null || true; }
pf_reload=0
if grep -qF "$pf_ko" manifest; then
    ! changed "$pf_ko" || pf_reload=1
elif [[ "$pf_stamp" != "$(cat /var/lib/cz-ota/powerfail_suo.sha256 2>/dev/null || true)" || "$(pf_loaded)" != "$pf_want" ]] &&
    [[ -d "/usr/lib/modules/$kver/build" ]] && command -v make >/dev/null 2>&1; then
    echo "[*] Building powerfail_suo.ko for $kver ..."
    for _t in gcc gcc-ar gcc-nm gcc-ranlib; do
        if command -v "aarch64-linux-gnu-${_t}" >/dev/null 2>&1 && [[ ! -e "/usr/bin/aarch64-linux-gnu-${_t}-14" ]]; then
            ln -sf "aarch64-linux-gnu-${_t}" "/usr/bin/aarch64-linux-gnu-${_t}-14" 2>/dev/null || true
        fi
    done
    mkdir -p step/powerfail
    cp "$pf_src" step/powerfail/
    printf 'obj-m += powerfail_suo.o\n' > step/powerfail/Makefile
    make -C "/usr/lib/modules/$kver/build" M="$PWD/step/powerfail" modules >/dev/null 2>&1 ||
        { echo "[!] Failed to build the vault power-off driver." >&2; exit 1; }
    install -D -m 644 step/powerfail/powerfail_suo.ko "/$pf_ko"
    pf_reload=1
fi
if changed usr/lib/modules/ || (( pf_reload )); then
    depmod -a "$kver"
fi
if (( pf_reload )) || [[ "$(pf_loaded)" != "$pf_want" ]]; then
    modprobe -r powerfail_suo 2>/dev/null || rmmod powerfail_suo 2>/dev/null || true
    modprobe powerfail_suo || true
fi
[[ "$(pf_loaded)" == "$pf_want" ]] || {
    echo "Vault power-off support requires matching kernel headers and make." >&2
    exit 1
}
echo "$pf_stamp" > /var/lib/cz-ota/powerfail_suo.sha256
if grep '^usr/lib/modules/' <<< "$changes" | grep -vxF "$pf_ko" >/dev/null; then
    echo "[i] Restart the device to use the new drivers of the board."
fi
if [[ -d /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero ]]; then
    install -m 644 "$pf_src" /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/powerfail_suo.c
    if [[ -f /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/cardputerzero-v5-overlay.dts ]] && \
       grep -q 'debounce-ms = <500>;' /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/cardputerzero-v5-overlay.dts; then
        sed -i 's/debounce-ms = <500>;/debounce-ms = <150>;/' /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/cardputerzero-v5-overlay.dts
        if command -v dtc >/dev/null 2>&1 && [[ -n "$CZ_BOOT_OVERLAYS_DIR" ]]; then
            mkdir -p "$CZ_BOOT_OVERLAYS_DIR" 2>/dev/null || true
            [[ "$CZ_BOOT_MODE" == "dualboot" ]] && cz_ensure_kali_overlay_metadata "" "$kver"
            if [[ -w "$CZ_BOOT_OVERLAYS_DIR" ]]; then
                (cd /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero && \
                 make CONFIG_CARDPUTERO_V0_5=y cardputerzero-v5-overlay.dtbo >/dev/null 2>&1 && \
                 install -m 644 cardputerzero-v5-overlay.dtbo "$CZ_BOOT_OVERLAYS_DIR/cardputerzero-v5-overlay.dtbo") || true
            fi
        fi
    fi
fi

# 6. Small migrations, retired files and the boot folder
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
rm -f "$_kali_boot/kernel_2712.img" "$_kali_boot/initramfs_2712"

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
sed -i 's/^# name = "Boot Stock OS"$/# name = "Boot Original OS"/' \
    /home/kali/Apps/System/boot-stock-os.fap.sh 2>/dev/null || true
if deploy_migration_needed shell-integration-rc; then
    for _rc in /etc/zsh/zshrc /etc/bash.bashrc; do
        if [[ -f "$_rc" ]] && ! grep -qF '/etc/czctl/shell-integration.sh' "$_rc"; then
            printf '\n# CardputerZero CLI QoL (OSC 133 semantic prompts & cz-ov pager)\n[ -r /etc/czctl/shell-integration.sh ] && . /etc/czctl/shell-integration.sh\n' >> "$_rc"
        fi
    done
    mark_deploy_migration_done shell-integration-rc
fi

# 7. Configs that the user may have edited, and what older releases kept in /etc
old_settings() {
    ls /etc/NetworkManager/conf.d/{20-wifi-powersave,25-cz-privacy}.conf /etc/sysctl.d/50-cz-network.conf \
       /etc/systemd/journald.conf.d/{persist,volatile}.conf 2>/dev/null || true
}
settings_before="$(old_settings)"
earlyoom_before="$(cat /etc/default/earlyoom 2>/dev/null || true)"
rm -f /etc/systemd/journald.conf.d/persist.conf
cleanup_legacy_vendor_etc_dropins
while read -r conffile; do
    deploy_conffile "conffiles/$conffile" "$conffile" 0644
done < <(cd conffiles && find etc -type f | sort)
for def_f in cz-hdmi-desktop cz-stealth; do
    [[ -f "/etc/default/$def_f" ]] || install -m 644 "defaults/$def_f" "/etc/default/$def_f"
done
install -m 644 cz-release /etc/cz-release
# Preserve the device's existing sudo policy, including a removed blanket grant.
install -m 440 czctl-helpers /etc/sudoers.d/czctl-helpers
if [[ "$RESET_CONFIGS" == "1" ]]; then
    /usr/bin/cz-desktop-ctl ensure-xdg --reset
else
    /usr/bin/cz-desktop-ctl ensure-xdg
fi
install -d -m 755 /run/cz-tunnel /etc/cz-hooks/tunnel-event.d
install -d -m 755 -o kali -g kali /run/cz-nfc 2>/dev/null || install -d -m 755 /run/cz-nfc
if needs wallpaper && /usr/bin/gen-kali-wallpaper.py >/dev/null 2>&1; then
    step_is_done wallpaper /usr/share/czctl/assets/kali-sway-wallpaper.png /usr/share/czctl/assets/startpage.html
fi

# 8. Services
reload_units=0
! changed 'etc/systemd/|usr/lib/systemd/' || reload_units=1
rm -f /etc/systemd/system/multi-user.target.wants/flipctl.service \
      /etc/systemd/system/graphical.target.wants/flipctl.service \
      /etc/systemd/system/sysinit.target.wants/fb_load.service \
      /etc/udev/rules.d/72-seat-cardputer-flipctl.rules
# start_at_boot UNIT TARGET
start_at_boot() {
    local link="/etc/systemd/system/$2.wants/$1"
    [[ ! -L "$link" ]] || return 0
    install -d -m 755 "${link%/*}"
    ln -s "/etc/systemd/system/$1" "$link"
    reload_units=1
}
(( czctl_off )) || start_at_boot czctl.service sysinit.target
if (( ! desktop_off )); then
    start_at_boot cz-desktop.service graphical.target
    systemctl stop lightdm.service 2>/dev/null || true
    set_units disable lightdm.service
fi
set_units disable redsocks.service
set_units enable seatd.service earlyoom.service
if (( redo )) || [[ "$earlyoom_before" != "$(cat /etc/default/earlyoom)" ]]; then
    systemctl restart seatd.service earlyoom.service 2>/dev/null || true
else
    systemctl start seatd.service earlyoom.service 2>/dev/null || true
fi
modprobe uinput 2>/dev/null || true

if [[ -f "$_kali_boot/kernel8.img" ]] && command -v gzip >/dev/null 2>&1 && gzip -t "$_kali_boot/kernel8.img" 2>/dev/null; then
    echo "[*] Uncompressing $_kali_boot/kernel8.img to skip 2.5s VideoCore VPU gunzip ..."
    if gzip -dc "$_kali_boot/kernel8.img" > "$_kali_boot/kernel8.img.raw" && [[ -s "$_kali_boot/kernel8.img.raw" ]]; then
        mv -f "$_kali_boot/kernel8.img.raw" "$_kali_boot/kernel8.img"
    else
        rm -f "$_kali_boot/kernel8.img.raw"
    fi
fi
if [[ -f "$_kali_boot/initramfs8" ]] && command -v update-initramfs >/dev/null 2>&1; then
    _ird_sz="$(stat -c '%s' "$_kali_boot/initramfs8" 2>/dev/null || echo 0)"
    if (( _ird_sz > 12582912 )); then
        echo "[*] Rebuilding slim initramfs8 for $(uname -r) into $_kali_boot/initramfs8 ..."
        update-initramfs -u -k "$(uname -r)" >/dev/null
        [[ -f "/boot/initrd.img-$(uname -r)" ]] && cp -f "/boot/initrd.img-$(uname -r)" "$_kali_boot/initramfs8"
    fi
fi

# 9. Seed kali user directories, BadUSB .duck & IR .ir files, launcher layout & splash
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
        [[ -f "$p" ]] || continue
        dest="/home/kali/payloads/$(basename "$p")"
        [[ -e "$dest" ]] || install -m 644 -o kali -g kali "$p" "$dest"
    done
    for p in /usr/share/czctl/payloads/*.ir; do
        [[ -f "$p" ]] || continue
        dest="/home/kali/ir/$(basename "$p")"
        [[ -e "$dest" ]] || install -m 644 -o kali -g kali "$p" "$dest"
    done
fi

# Upgrade / restore stock M5 APPLaunch (0.6.111+) if needed, keeping it strictly on-demand
if needs applaunch; then
    want_lver="$(dpkg-deb -f step/applaunch/applaunch.deb Version)"
    cur_lver="$(dpkg-query -W -f='${Version}' applaunch 2>/dev/null || true)"
    if dpkg --compare-versions "$cur_lver" lt "$want_lver" || { [[ "$cur_lver" == "$want_lver" ]] &&
        { (( FULL || need_applaunch_reinstall )) || [[ ! -f /usr/share/APPLaunch/applications/zclaw.desktop ]]; }; }; then
        echo "[*] Installing stock M5 APPLaunch (${want_lver}) ..."
        DEBIAN_FRONTEND=noninteractive dpkg -i --force-overwrite step/applaunch/applaunch.deb >/dev/null || \
            DEBIAN_FRONTEND=noninteractive apt-get install -f -y --no-install-recommends >/dev/null || true
    fi
fi
set_units disable cardputer-adb-hotplug.service adbd.service
rm -f /etc/systemd/system/multi-user.target.wants/cardputer-adb-hotplug.service \
      /etc/systemd/system/multi-user.target.wants/adbd.service

if [[ -d /usr/share/APPLaunch ]]; then
    # Rendering the return card takes about 8 seconds. The updater uses the same record.
    launcher_py=/usr/share/czctl/ota-tools/configure-kali-launcher.py
    launcher_record=/var/lib/cz-ota/launcher.sha256
    launcher_sum="$(sha256sum < "$launcher_py" | cut -d' ' -f1)"
    if (( redo )) || [[ "$RESET_CONFIGS" == "1" || ! -f /usr/share/APPLaunch/applications/kali-czctl.desktop ||
                        "$launcher_sum" != "$(cat "$launcher_record" 2>/dev/null || true)" ||
                        /var/lib/dpkg/info/applaunch.list -nt "$launcher_record" ]]; then
        /usr/bin/cz-ui-mode sanitize 2>/dev/null || true
        sync_kali_user_configs "$launcher_py"
        echo "$launcher_sum" > "$launcher_record"
    fi
elif [[ "$RESET_CONFIGS" == "1" ]]; then
    sync_kali_user_configs ""
fi

splash=/usr/share/czctl/assets/splash
if needs splash; then
    python3 step/splash/gen-kali-splash.py --emblem step/splash/emblem-kali.png --bmp "$splash.bmp" --rgb565 "$splash.rgb565"
    chmod 644 "$splash.bmp" "$splash.rgb565"
    step_is_done splash "$splash.bmp" "$splash.rgb565"
fi
cmp -s "$splash.bmp" "$_kali_boot/splash.bmp" || install -m 644 "$splash.bmp" "$_kali_boot/splash.bmp" 2>/dev/null || true

# 10. Isolated /opt/rpi-libcamera runtime, cz-rpi-libcamera shim, CameraApp & wrapper
if needs camera_runtime; then
    rm -rf /opt/rpi-libcamera
    mkdir -p /opt/rpi-libcamera
    for d in step/camera_runtime/*.deb; do
        dpkg-deb -x "$d" /opt/rpi-libcamera
    done
    if [[ -d /opt/rpi-libcamera/usr/share/doc ]]; then
        find /opt/rpi-libcamera/usr/share/doc -type f ! -name copyright -delete
        find /opt/rpi-libcamera/usr/share/doc -xtype l -delete
        find /opt/rpi-libcamera/usr/share/doc -depth -type d -empty -delete
    fi
    rm -rf /opt/rpi-libcamera/usr/share/lintian /opt/rpi-libcamera/usr/share/locale
    step_is_done camera_runtime /opt/rpi-libcamera
fi
if needs camera_app; then
    DEBIAN_FRONTEND=noninteractive dpkg -i step/camera_app/cz-rpi-libcamera.deb >/dev/null
    if ! dpkg-divert --list /usr/bin/camera_app 2>/dev/null | grep -q '/usr/bin/camera_app'; then
        if [[ -f /usr/bin/camera_app && -f /usr/lib/cz-kali/camera_app.real ]]; then
            rm -f /usr/bin/camera_app
        fi
        dpkg-divert --local --rename --divert /usr/lib/cz-kali/camera_app.real --add /usr/bin/camera_app
    fi
    camera_deb="$(ls step/camera_app/[Cc]amera*.deb)"
    if dpkg --compare-versions "$(dpkg-query -W -f='${Version}' camera 2>/dev/null)" le "$(dpkg-deb -f "$camera_deb" Version)"; then
        DEBIAN_FRONTEND=noninteractive dpkg -i --force-overwrite "$camera_deb" >/dev/null
    fi
    install -m 755 step/camera_app/camera_app.wrapper /usr/bin/camera_app
    step_is_done camera_app /usr/bin/camera_app /usr/lib/cz-kali/camera_app.real /var/lib/dpkg/info/cz-rpi-libcamera.list
fi

# Purge retired X11/Xfce/matplotlib/Pi5-2712 bloat (~380 MiB) once on upgraded live devices
if deploy_migration_needed purge-mousepad-bloat; then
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
    _purge_ok=1
    if (( ${#purge_list[@]} > 0 )); then
        echo "[*] Purging retired desktop/Pi5 bloat (${purge_list[*]}) ..."
        DEBIAN_FRONTEND=noninteractive apt-get purge -y --autoremove --allow-change-held-packages "${purge_list[@]}" || _purge_ok=0
        apt-get clean || true
    fi
    (( _purge_ok )) && mark_deploy_migration_done purge-mousepad-bloat
fi

# 11. Idle power, RAM/CPU hygiene & on-demand HDMI hotplug sync
sudo -u kali XDG_RUNTIME_DIR=/run/user/1000 \
    systemctl --user stop filter-chain.service mpris-proxy.service 2>/dev/null || true
ln -sfn /dev/null /etc/systemd/user/filter-chain.service
ln -sfn /dev/null /etc/systemd/user/mpris-proxy.service

# Stop & disable idle background pollers (iio-sensor-proxy IMU poller & unused ModemManager)
systemctl stop iio-sensor-proxy.service ModemManager.service 2>/dev/null || true
set_units disable ModemManager.service iio-sensor-proxy.service
ln -sfn /dev/null /etc/systemd/system/iio-sensor-proxy.service
rm -f /etc/systemd/system/multi-user.target.wants/ModemManager.service \
      /etc/systemd/system/dbus-org.freedesktop.ModemManager1.service
if deploy_migration_needed apt-sources-https && [[ -x /usr/lib/apt/methods/https && -s /etc/ssl/certs/ca-certificates.crt ]]; then
    for apt_src in /etc/apt/sources.list /etc/apt/sources.list.d/*.list /etc/apt/sources.list.d/*.sources; do
        [[ -f "$apt_src" ]] || continue
        sed -i -E 's#http://(http\.kali\.org|kali\.download)/kali#https://\1/kali#g' "$apt_src"
    done
    mark_deploy_migration_done apt-sources-https
fi
if [[ -x /usr/bin/dumpcap ]]; then
    getent group wireshark >/dev/null && chgrp wireshark /usr/bin/dumpcap && chmod 0750 /usr/bin/dumpcap
    setcap cap_net_raw,cap_net_admin=eip /usr/bin/dumpcap 2>/dev/null || true
fi
if [[ -x /usr/bin/nmap ]]; then
    _nmap_bin="$(readlink -f /usr/bin/nmap)"
    [[ -x "$_nmap_bin" ]] && setcap cap_net_raw,cap_net_admin,cap_net_bind_service=eip "$_nmap_bin" 2>/dev/null || true
fi
[[ -x /usr/bin/ping ]] && command -v setcap >/dev/null 2>&1 && setcap cap_net_raw+ep /usr/bin/ping 2>/dev/null || true

if changed usr/share/wireplumber/; then
    sudo -u kali XDG_RUNTIME_DIR=/run/user/1000 systemctl --user try-restart wireplumber.service || true
fi

new_settings=0
if changed 'usr/lib/(NetworkManager|sysctl\.d|systemd/journald\.conf\.d)/' || [[ "$settings_before" != "$(old_settings)" ]]; then
    new_settings=1
    sysctl --system >/dev/null 2>&1 || sysctl -qw "net.ipv4.ping_group_range=0 2147483647" 2>/dev/null || true
    systemctl restart systemd-journald.service 2>/dev/null || true
    # Apply the new default only to an inherited profile. Keep explicit choices intact.
    nmcli general reload conf 2>/dev/null || true
    wifi_uuid=$(nmcli -g GENERAL.CON-UUID device show wlan0 2>/dev/null || true)
    if [[ -n "$wifi_uuid" ]]; then
        case $(nmcli -g 802-11-wireless.powersave connection show uuid "$wifi_uuid" 2>/dev/null || true) in
            default|0) iw dev wlan0 set power_save off 2>/dev/null || true ;;
        esac
    fi
fi

# Boot config.txt DVFS & ACT LED tuning (preserves user's cz-cap-uart ON/OFF choice!)
install -d -m 755 /etc/default
for _bcfg in "${CZ_BOOT_SYNC_CONFIGS[@]}"; do
    sync_boot_config_file "$_bcfg"
done
/usr/bin/cz-cap-uart sync || true
/usr/bin/cz-board apply || true
patch_deploy_cmdline "$CZ_BOOT_CMDLINE"
[[ -w /sys/class/leds/ACT/trigger ]] && echo mmc0 > /sys/class/leds/ACT/trigger 2>/dev/null || true

if changed 'etc/udev/|usr/lib/modules/'; then
    udevadm control --reload-rules 2>/dev/null || true
    udevadm trigger --subsystem-match=drm --subsystem-match=graphics --subsystem-match=input --subsystem-match=backlight --subsystem-match=leds --subsystem-match=gpio --subsystem-match=misc --subsystem-match=usb 2>/dev/null || true
fi
for udev_dir in /sys/bus/usb/devices/*; do
    [[ -f "$udev_dir/idVendor" && -f "$udev_dir/idProduct" ]] || continue
    vid="$(cat "$udev_dir/idVendor" 2>/dev/null || true)"
    pid="$(cat "$udev_dir/idProduct" 2>/dev/null || true)"
    if [[ "$vid:$pid" == "05e3:0610" ]]; then
        echo 0 > "$udev_dir/power/autosuspend_delay_ms" 2>/dev/null || true
        echo auto > "$udev_dir/power/control" 2>/dev/null || true
    elif [[ "$vid:$pid" == "0fe6:9900" ]]; then
        echo 500 > "$udev_dir/power/autosuspend_delay_ms" 2>/dev/null || true
        echo auto > "$udev_dir/power/control" 2>/dev/null || true
    fi
done
exec 9>&-
if (( reload_units )); then
    systemctl daemon-reload
fi
systemctl start cz-boot-status.service || true
set_units mask serial-getty@ttyS0.service
systemctl stop serial-getty@ttyS0.service 2>/dev/null || true
set_units disable gpsd.service
set_units enable gpsd.socket
if (( restart_ui )) || changed etc/systemd/system/gpsd; then
    systemctl stop gpsd.service 2>/dev/null || true
fi
if [[ -f /lib/systemd/system/gpsd.socket || -f /usr/lib/systemd/system/gpsd.socket ]]; then
    systemctl start gpsd.socket 2>/dev/null || true
fi
for unit in cz-desktop-vnc.service cz-desktop-web.service; do
    if changed usr/share/czctl/assets/remote/ || uses_changes "$unit"; then
        systemctl try-restart "$unit" || true
    fi
done
systemctl --no-block start cz-zcompdump.service 2>/dev/null || true
if systemctl is-active --quiet meshtasticd.service &&
    systemctl is-enabled --quiet cz-mesh-listen.service &&
    { ! systemctl is-active --quiet cz-mesh-listen.service || uses_changes cz-mesh-listen.service; }; then
    systemctl restart cz-mesh-listen.service || true
fi
if (( new_settings || reload_units )) || changed 'usr/bin/cz-(stealth|share|sys|tunnel)'; then
    /usr/bin/cz-stealth apply >/dev/null 2>&1 || true
fi
systemctl stop fb_load.service 2>/dev/null || true
/usr/bin/cz-hdmi-hotplug sync 2>/dev/null || true

if (( czctl_off )); then
    echo "[i] czctl.service is turned off on this device and stays off. To turn it on: sudo cz-ui-mode czctl"
elif (( restart_ui )) || [[ "$UI_MODE" != czctl ]]; then
    /usr/bin/cz-ui-mode "$UI_MODE"
fi
/usr/bin/cz-ui-mode status
free -m | awk 'NR==1 || NR==2 {print}'
REMOTE
cat "$REPO_ROOT/scripts/migrate-boot-stock-sudoers.sh" "$REPO_ROOT/scripts/migrate-ext4-noinit-itable.sh" \
    "$REPO_ROOT/scripts/migrate-backlight-init.sh" - \
    >> "$TMP_BUNDLE/_deploy_remote.sh" <<< 'rm -f "$unfinished"'
chmod 755 "$TMP_BUNDLE/_deploy_remote.sh"
chmod -R go-w "$TMP_BUNDLE"

send_bundle
