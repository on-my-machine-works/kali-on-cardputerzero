#!/usr/bin/env bash
# ==============================================================================
# build.sh
#
# Custom Kali Linux Cyberdeck Edition ARM64 Image Builder for M5Stack CardputerZero (v5/CM0)
#
# Follows & adapts the official Kali Linux Custom Raspberry Pi Image workflow:
#   01. Bootstrap a clean ARM64 Kali Rolling rootfs (mmdebstrap / debootstrap)
#   02. Create a sparse disk image (.img)
#   03. Partition (MBR: 512MiB FAT32 /boot/firmware + ext4 /) & loop-mount
#   04. Populate rootfs, install CM0 bootloader + RPi 6.18.39 kernel + Wi-Fi/BT fw
#   05. Compile all M5Stack CardputerZero kernel modules & DT overlays from source,
#       install Kali tools + HDMI LXDE + native 320x170 Kali Cyberdeck Shell (czctl) +
#       21 app launchers (cz-deck, cz-term, cz-unleashed) + Flipper App Store + composite USB-C OTG Arsenal + APPLaunch integration,
#       run automated verification, zerofree & compress.
#
# Usage:
#   sudo ./build.sh                                    # Run full pipeline (ext4)
#   sudo ./build.sh verify                             # Run verification suite
#   sudo FLASH_DEV=/dev/sdX ./build.sh flash
#   sudo DEPLOY_SSH_DEV=/dev/sdX ./build.sh deploy-ssh
# ==============================================================================

set -euo pipefail
umask 022

install_rootfs_overlay() {
    local src_root="$1" dst_root="$2" rel dst_dir mode
    while IFS= read -r -d '' f; do
        rel="${f#"$src_root"/}"
        dst_dir="$dst_root/$(dirname "$rel")"
        [[ -d "$dst_dir" ]] || mkdir -p -m 755 "$dst_dir"
        mode=644
        [[ -x "$f" ]] && mode=755
        install -m "$mode" -o 0 -g 0 "$f" "$dst_root/$rel"
    done < <(find "$src_root" -type f ! -path '*/__pycache__/*' ! -name '*.pyc' -print0)
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/scripts/lib/release-shell.sh"
CACHE_DIR="${CACHE_DIR:-$SCRIPT_DIR/cache}"
WORK_DIR="${WORK_DIR:-$SCRIPT_DIR/work}"
ROOTFS_STAGE_DIR="$WORK_DIR/rootfs"
MNT_ROOT="$WORK_DIR/mnt_root"
MNT_BOOT="$WORK_DIR/mnt_boot"
PREBUILT_SHELL_DIR="${PREBUILT_SHELL_DIR:-$WORK_DIR/prebuilt-shell}"
OUT_DIR="${OUT_DIR:-$SCRIPT_DIR/output}"

IMG_NAME="${IMG_NAME:-kali-cardputerzero-arm64.img}"
OUT_IMG="$OUT_DIR/$IMG_NAME"
IMG_SIZE="${IMG_SIZE:-7G}"
BOOT_MB="${BOOT_MB:-512}"
AUTO_SHRINK="${AUTO_SHRINK:-1}"
SHRINK_HEADROOM_MB="${SHRINK_HEADROOM_MB:-384}"
CZ_HOSTNAME="${CZ_HOSTNAME:-kali-cardputerzero}"
WIFI_REGDOM="${WIFI_REGDOM:-US}"

KALI_MIRROR="${KALI_MIRROR:-https://kali.download/kali}"
LOCK_FILE="${LOCK_FILE:-$SCRIPT_DIR/upstream.lock.json}"
M5_UPDATE_MODE="${M5_UPDATE_MODE:-auto}"
RPI_LIBCAMERA_DIR="/opt/rpi-libcamera"

KVER=""
KERNEL_HOLD_PKGS=""
DTOVERLAYS_CANDIDATE=""
DTOVERLAYS_LOCKED=""

load_resolved_env() {
    if [[ -f "$WORK_DIR/resolved-env.sh" ]]; then
        # shellcheck disable=SC1091
        source "$WORK_DIR/resolved-env.sh"
    else
        eval "$(python3 - "$LOCK_FILE" <<'PY'
import json, sys
lock = json.load(open(sys.argv[1], encoding="utf-8"))
kver = lock["kernel"]["kver"]
kb = kver.split("+", 1)[0]
hold = (
    f"linux-image-{kver} linux-image-rpi-v8 "
    f"linux-headers-{kver} linux-headers-rpi-v8 "
    f"linux-headers-{kb}+rpt-common-rpi "
    f"linux-kbuild-{kb}+rpt "
    f"linux-base-{kver} linux-base-rpi-v8"
)
dto = lock["dtoverlays"]["commit"]
print(f'KVER="{kver}"')
print(f'KERNEL_HOLD_PKGS="{hold}"')
print(f'DTOVERLAYS_CANDIDATE="{dto}"')
print(f'DTOVERLAYS_LOCKED="{dto}"')
PY
)"
    fi
}
load_resolved_env

LOOP_DEV=""
CHROOT_UP=0
CHECK_DONE=0
CHROOT_RESOLV_LINK=""
CHROOT_RESOLV_SAVED=0
HOST_ARCH="$(uname -m)"

# ─── Logging ─────────────────────────────────────────────────────────────────
if [[ -t 2 ]]; then
    C_INFO=$'\033[1;36m'; C_OK=$'\033[1;32m'; C_WARN=$'\033[1;33m'; C_ERR=$'\033[1;31m'; C_RST=$'\033[0m'
else
    C_INFO=""; C_OK=""; C_WARN=""; C_ERR=""; C_RST=""
fi
log()  { echo "${C_INFO}[*]${C_RST} $*" >&2; }
ok()   { echo "${C_OK}[+]${C_RST} $*" >&2; }
warn() { echo "${C_WARN}[!]${C_RST} $*" >&2; }
err()  { echo "${C_ERR}[X]${C_RST} $*" >&2; exit 1; }

require_root() {
    if [[ $EUID -ne 0 ]]; then
        exec sudo -E "$BASH" "$0" "$@"
    fi
}

# ─── Chroot & Mount Lifecycle ────────────────────────────────────────────────
chroot_up() {
    (( CHROOT_UP )) && return 0
    if [[ "$HOST_ARCH" != "aarch64" ]]; then
        [[ -x /usr/bin/qemu-aarch64-static && -e /proc/sys/fs/binfmt_misc/qemu-aarch64 ]] \
            || err "Non-aarch64 host ($HOST_ARCH) requires qemu-user-static + binfmt_misc"
        cp -f /usr/bin/qemu-aarch64-static "$MNT_ROOT/usr/bin/"
    fi

    local r="$MNT_ROOT/etc/resolv.conf"
    if [[ -L "$r" ]]; then
        CHROOT_RESOLV_LINK="$(readlink "$r")"
        rm -f "$r"
    elif [[ -f "$r" ]]; then
        cp -a "$r" "$r.build-bak"
        CHROOT_RESOLV_SAVED=1
    fi
    cat /etc/resolv.conf > "$r"

    printf '#!/bin/sh\nexit 101\n' > "$MNT_ROOT/usr/sbin/policy-rc.d"
    chmod 755 "$MNT_ROOT/usr/sbin/policy-rc.d"

    mount --bind /dev     "$MNT_ROOT/dev"
    mount --bind /dev/pts "$MNT_ROOT/dev/pts"
    mount -t proc proc    "$MNT_ROOT/proc"
    mount -t sysfs sysfs  "$MNT_ROOT/sys"
    mkdir -p "$MNT_ROOT/boot/firmware"
    mount --bind "$MNT_BOOT" "$MNT_ROOT/boot/firmware"
    CHROOT_UP=1
}

chroot_down() {
    (( CHROOT_UP )) || return 0
    local m
    for m in boot/firmware sys proc dev/pts dev; do
        if mountpoint -q "$MNT_ROOT/$m" 2>/dev/null; then
            umount "$MNT_ROOT/$m" 2>/dev/null || umount -l "$MNT_ROOT/$m" 2>/dev/null || true
        fi
    done
    rm -f "$MNT_ROOT/usr/sbin/policy-rc.d"
    [[ "$HOST_ARCH" != "aarch64" ]] && rm -f "$MNT_ROOT/usr/bin/qemu-aarch64-static" || true

    local r="$MNT_ROOT/etc/resolv.conf"
    if [[ -n "$CHROOT_RESOLV_LINK" ]]; then
        rm -f "$r"; ln -s "$CHROOT_RESOLV_LINK" "$r"
    elif (( CHROOT_RESOLV_SAVED )); then
        mv -f "$r.build-bak" "$r"
    fi
    CHROOT_RESOLV_LINK=""; CHROOT_RESOLV_SAVED=0; CHROOT_UP=0
}

run_chroot() {
    chroot_up
    chroot "$MNT_ROOT" /usr/bin/env -i \
        DEBIAN_FRONTEND=noninteractive \
        HOME=/root \
        PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
        LC_ALL=C.UTF-8 \
        LANG=C.UTF-8 \
        TERM=dumb \
        KVER="$KVER" \
        KERNEL_HOLD_PKGS="$KERNEL_HOLD_PKGS" \
        RPI_LIBCAMERA_DIR="$RPI_LIBCAMERA_DIR" \
        bash -e -s -- "$@"
}

unmount_tree() {
    local target="$1"
    if [[ -d "$target" ]] && findmnt -rno TARGET --submounts "$target" >/dev/null 2>&1; then
        while read -r mp; do
            [[ -n "$mp" ]] || continue
            umount "$mp" 2>/dev/null || umount -l "$mp" 2>/dev/null || true
        done < <(findmnt -rno TARGET --submounts "$target" | awk '{ print length, $0 }' | sort -rn | cut -d' ' -f2-)
    fi
    if mountpoint -q "$target" 2>/dev/null; then
        sync
        umount "$target" 2>/dev/null || umount -l "$target" 2>/dev/null || true
    fi
}

unmount_image() {
    chroot_down
    unmount_tree "$MNT_ROOT"
    unmount_tree "$MNT_BOOT"
    if [[ -f "$OUT_IMG" ]]; then
        while read -r lp; do
            [[ -n "$lp" ]] && losetup -d "$lp" 2>/dev/null || true
        done < <(losetup -j "$OUT_IMG" 2>/dev/null | cut -d: -f1)
    fi
    LOOP_DEV=""
}

trap unmount_image EXIT

dpkg_installed() {
    awk -v pkg="$1" '/^Package: /{p=($2==pkg)} p && /^Status: .* installed$/{f=1} END{exit !f}' \
        "$MNT_ROOT/var/lib/dpkg/status"
}

dpkg_held() {
    awk -v pkg="$1" '/^Package: /{p=($2==pkg)} p && /^Status: hold ok installed$/{h=1} END{exit !h}' \
        "$MNT_ROOT/var/lib/dpkg/status"
}

kernel_img_version() {
    { zcat "$MNT_BOOT/kernel8.img" 2>/dev/null || cat "$MNT_BOOT/kernel8.img"; } \
        | strings 2>/dev/null | grep -m1 'Linux version' | awk '{print $3}' || true
}

# ─── Check Host Dependencies & Prebuild Cortex-A53 Shell ─────────────────────
stage_check() {
    (( CHECK_DONE )) && return 0

    if [[ -n "${SUDO_USER:-}" && "$SUDO_USER" != "root" ]]; then
        local sudo_home
        sudo_home="$(getent passwd "$SUDO_USER" | cut -d: -f6 || true)"
        if [[ -n "$sudo_home" && -d "$sudo_home/.cargo/bin" && ":$PATH:" != *":$sudo_home/.cargo/bin:"* ]]; then
            export PATH="$sudo_home/.cargo/bin:$PATH"
        fi
    fi

    log "Checking host build tools (Host arch: $HOST_ARCH)"
    local req=(parted partprobe sfdisk losetup mkfs.vfat mkfs.ext4 e2fsck resize2fs dumpe2fs blkid
               numfmt truncate rsync xz zstd ar tar dpkg-deb curl git sha256sum dtc strings python3
               objdump readelf cargo rustc pkg-config)
    local missing=()
    for c in "${req[@]}"; do command -v "$c" >/dev/null 2>&1 || missing+=("$c"); done
    pkg-config --exists libzstd || missing+=("libzstd-dev")
    if ! command -v mmdebstrap >/dev/null 2>&1 && ! command -v debootstrap >/dev/null 2>&1; then
        missing+=("mmdebstrap/debootstrap")
    fi
    if [[ "$HOST_ARCH" != "aarch64" ]]; then
        [[ -x /usr/bin/qemu-aarch64-static && -e /proc/sys/fs/binfmt_misc/qemu-aarch64 ]] \
            || missing+=("qemu-user-static+binfmt-support")
        command -v arch-test >/dev/null 2>&1 || missing+=("arch-test")
        command -v aarch64-linux-gnu-gcc >/dev/null 2>&1 || missing+=("gcc-aarch64-linux-gnu")
        command -v aarch64-linux-gnu-objdump >/dev/null 2>&1 || missing+=("binutils-aarch64-linux-gnu")
    fi
    if [[ ${#missing[@]} -ne 0 ]]; then
        err "Missing host tools: ${missing[*]}
Install on Debian/Ubuntu/Kali with:
  sudo apt update && sudo apt install -y parted dosfstools e2fsprogs util-linux rsync xz-utils zstd binutils dpkg curl git ca-certificates device-tree-compiler python3 mmdebstrap debootstrap zerofree pkg-config libzstd-dev libudev-dev libdrm-dev libgbm-dev libwayland-dev libxkbcommon-dev libfontconfig1-dev cargo rustc$( [[ "$HOST_ARCH" != "aarch64" ]] && printf ' qemu-user-static binfmt-support arch-test gcc-aarch64-linux-gnu g++-aarch64-linux-gnu binutils-aarch64-linux-gnu' )"
    fi

    # Build Cortex-A53 czctl shell & Wayland apps as invoking user before entering root stages
    local need_shell=0
    local req_shell_bins=(czctl kali-usb-deck cz-deck cz-cap cz-sys cz-wardrive-mon cz-timesync cz-mesh-pipe cz-term cz-qr-scan cz-camera-engine cz-unleashed cz-jack-guard ov hev-socks5-tunnel zmx zmx.real)
    [[ "${FORCE_SHELL_BUILD:-0}" == "1" ]] && need_shell=1
    for sb in "${req_shell_bins[@]}"; do
        [[ -x "$PREBUILT_SHELL_DIR/bin/$sb" ]] || need_shell=1
    done
    for ub in panel qemu-system-arm; do
        [[ -x "$PREBUILT_SHELL_DIR/lib/cz-unleashed/$ub" ]] || need_shell=1
    done
    if (( need_shell )); then
        log "Building Cortex-A53 czctl shell, cz-deck & cz-term into $PREBUILT_SHELL_DIR"
        mkdir -p "$WORK_DIR"
        if [[ -n "${SUDO_USER:-}" && "$SUDO_USER" != "root" ]]; then
            chown "${SUDO_UID:-$SUDO_USER}:${SUDO_GID:-$SUDO_USER}" "$WORK_DIR" 2>/dev/null || true
            sudo -u "$SUDO_USER" env PATH="$PATH" PREBUILT_SHELL_DIR="$PREBUILT_SHELL_DIR" \
                "$SCRIPT_DIR/scripts/build-cz-shell.sh"
        else
            PREBUILT_SHELL_DIR="$PREBUILT_SHELL_DIR" "$SCRIPT_DIR/scripts/build-cz-shell.sh"
        fi
    fi

    verify_release_shell "$PREBUILT_SHELL_DIR" "$SCRIPT_DIR/scripts" "${CZ_VERSION:-}"
    CHECK_DONE=1
    ok "Host environment & Cortex-A53 czctl binaries verified"
}

# ─── Resolve & Verify Upstream Inputs ────────────────────────────────────────
stage_fetch() {
    if [[ "${FORCE_FETCH:-0}" != "1" \
       && -f "$WORK_DIR/resolved-env.sh" \
       && -f "$WORK_DIR/apps-manifest.txt" \
       && -f "$WORK_DIR/resolved-lock.json" ]]; then
        load_resolved_env
        return 0
    fi
    log "Resolving and verifying upstream packages & sources (mode: $M5_UPDATE_MODE)"
    python3 "$SCRIPT_DIR/scripts/resolve-upstream.py" resolve \
        --lock-file "$LOCK_FILE" \
        --cache-dir "$CACHE_DIR" \
        --work-dir "$WORK_DIR" \
        --mode "$M5_UPDATE_MODE"
    load_resolved_env
    ok "Upstream kernel ($KVER), firmware, drivers, camera runtime, and M5 packages ready"
}

# ─── Bootstrap Kali Linux ARM64 Rootfs ───────────────────────────────────────
stage_rootfs() {
    if [[ -f "$ROOTFS_STAGE_DIR/.bootstrapped" ]]; then
        ok "Kali ARM64 rootfs already bootstrapped at $ROOTFS_STAGE_DIR"
        return 0
    fi
    log "Bootstrapping fresh Kali Rolling arm64 rootfs into $ROOTFS_STAGE_DIR"
    rm -rf "$ROOTFS_STAGE_DIR"
    mkdir -p "$ROOTFS_STAGE_DIR"

    local keyring="$CACHE_DIR/keyring/kali-archive-keyring.gpg"
    local base_pkgs="kali-archive-keyring,ca-certificates,apt-transport-https,systemd,systemd-sysv,linux-sysctl-defaults,udev,dbus,locales,sudo,bash,zsh,eatmydata,initramfs-tools,kmod,iproute2,iputils-ping,libcap2-bin,procps,parted,e2fsprogs,dosfstools,rsync,curl,gnupg"

    if command -v mmdebstrap >/dev/null 2>&1; then
        mmdebstrap \
            --architectures=arm64 \
            --variant=minbase \
            --components="main,contrib,non-free,non-free-firmware" \
            --keyring="$keyring" \
            --include="$base_pkgs" \
            kali-rolling "$ROOTFS_STAGE_DIR" "$KALI_MIRROR"
    else
        ln -sf sid /usr/share/debootstrap/scripts/kali-rolling 2>/dev/null || true
        debootstrap \
            --arch=arm64 \
            --components=main,contrib,non-free,non-free-firmware \
            --keyring="$keyring" \
            --include="$base_pkgs" \
            kali-rolling "$ROOTFS_STAGE_DIR" "$KALI_MIRROR"
    fi

    if [[ ! -f "$ROOTFS_STAGE_DIR/usr/share/keyrings/kali-archive-keyring.gpg" ]]; then
        cp --remove-destination "$keyring" "$ROOTFS_STAGE_DIR/etc/apt/trusted.gpg.d/kali-archive-keyring.gpg"
    fi
    cat > "$ROOTFS_STAGE_DIR/etc/apt/sources.list" <<EOF
deb https://http.kali.org/kali kali-rolling main contrib non-free non-free-firmware
EOF

    mkdir -p "$ROOTFS_STAGE_DIR/etc/initramfs-tools/conf.d"
    echo "RESUME=none" > "$ROOTFS_STAGE_DIR/etc/initramfs-tools/conf.d/resume"

    touch "$ROOTFS_STAGE_DIR/.bootstrapped"
    ok "Kali Rolling arm64 base rootfs created"
}

# ─── Create, Partition, Format & Populate Image File ─────────────────────────
stage_image() {
    if [[ -f "$OUT_IMG" && -f "$OUT_IMG.populated" ]]; then
        ok "Disk image $OUT_IMG already created and populated"
        return 0
    fi
    [[ -f "$ROOTFS_STAGE_DIR/.bootstrapped" ]] || stage_rootfs

    unmount_image
    mkdir -p "$OUT_DIR" "$MNT_ROOT" "$MNT_BOOT"
    rm -f "$OUT_IMG" "$OUT_IMG.populated"

    log "Creating sparse image $OUT_IMG ($IMG_SIZE, ext4)"
    truncate -s "$IMG_SIZE" "$OUT_IMG"

    log "Partitioning $OUT_IMG (MBR: ${BOOT_MB}MiB FAT32 /boot/firmware + ext4 /)"
    parted --script "$OUT_IMG" \
        mklabel msdos \
        mkpart primary fat32 1MiB "$((BOOT_MB + 1))MiB" \
        set 1 boot on \
        set 1 lba on \
        mkpart primary ext4 "$((BOOT_MB + 1))MiB" 100%

    LOOP_DEV="$(losetup -fP --show "$OUT_IMG")"
    partprobe "$LOOP_DEV" || true
    udevadm settle 2>/dev/null || sleep 1

    log "Formatting partitions (${LOOP_DEV}p1=FAT32, ${LOOP_DEV}p2=ext4)"
    mkfs.vfat -F 32 -n BOOT "${LOOP_DEV}p1" >/dev/null

    local boot_puuid root_puuid
    boot_puuid="$(blkid -s PARTUUID -o value "${LOOP_DEV}p1")"
    root_puuid="$(blkid -s PARTUUID -o value "${LOOP_DEV}p2")"

    mkfs.ext4 -F -L ROOTFS -O ^metadata_csum_seed "${LOOP_DEV}p2" >/dev/null
    mount -o noatime "${LOOP_DEV}p2" "$MNT_ROOT"
    mkdir -p "$MNT_ROOT/boot/firmware"
    mount "${LOOP_DEV}p1" "$MNT_BOOT"

    log "Copying Kali rootfs into mounted ext4 image via rsync"
    rsync -HPaAXvz -q --exclude='.bootstrapped' --exclude='/boot/firmware/*' \
        "$ROOTFS_STAGE_DIR/" "$MNT_ROOT/"

    cat > "$MNT_ROOT/etc/fstab" <<EOF
proc            /proc           proc    defaults          0       0
PARTUUID=${boot_puuid}  /boot/firmware  vfat    defaults          0       2
PARTUUID=${root_puuid}  /               ext4    defaults,noatime,noinit_itable  0       1
EOF

    if [[ ! -L "$MNT_ROOT/boot/overlays" ]]; then
        ln -sf firmware/overlays "$MNT_ROOT/boot/overlays"
    fi

    touch "$OUT_IMG.populated"
    ok "Image partitioned, formatted (ext4) & populated (ROOT PARTUUID=$root_puuid)"
}

stage_mount() {
    [[ -f "$OUT_IMG" ]] || stage_image
    if mountpoint -q "$MNT_ROOT" && mountpoint -q "$MNT_BOOT"; then
        local src_dev
        src_dev="$(findmnt -no SOURCE "$MNT_ROOT")"
        src_dev="${src_dev%%\[*}"
        LOOP_DEV="$(sed 's/p[0-9]*$//' <<< "$src_dev")"
        return 0
    fi
    mkdir -p "$MNT_ROOT" "$MNT_BOOT"
    local cur_img_bytes want_img_bytes
    cur_img_bytes="$(stat -c '%s' "$OUT_IMG")"
    want_img_bytes="$(numfmt --from=iec "$IMG_SIZE")"
    if (( cur_img_bytes < want_img_bytes )); then
        log "Re-expanding previously shrunk $OUT_IMG ($((cur_img_bytes / 1048576)) MiB -> $IMG_SIZE) for incremental build"
        truncate -s "$IMG_SIZE" "$OUT_IMG"
        echo ", +" | sfdisk --no-reread -N 2 "$OUT_IMG" >/dev/null
        LOOP_DEV="$(losetup -fP --show "$OUT_IMG")"
        partprobe "$LOOP_DEV" || true
        udevadm settle 2>/dev/null || sleep 1
        e2fsck -f -y "${LOOP_DEV}p2" >/dev/null 2>&1 || true
        resize2fs "${LOOP_DEV}p2" >/dev/null
    else
        LOOP_DEV="$(losetup -fP --show "$OUT_IMG")"
        partprobe "$LOOP_DEV" || true
        udevadm settle 2>/dev/null || sleep 1
    fi
    mount -o noatime "${LOOP_DEV}p2" "$MNT_ROOT"
    mkdir -p "$MNT_ROOT/boot/firmware"
    mount "${LOOP_DEV}p1" "$MNT_BOOT"
    ok "Image loop-mounted on $LOOP_DEV (ext4)"
}

# ─── Install CM0 Bootloader, 6.18.39 Kernel & Wireless Firmware ──────────────
stage_kernel() {
    log "Installing Raspberry Pi CM0 bootloader, kernel $KVER & Broadcom/Cypress firmware"

    if [[ "$(kernel_img_version)" == "$KVER" ]] \
       && dpkg_installed "linux-image-$KVER" \
       && dpkg_installed "linux-headers-$KVER" \
       && [[ -f "$MNT_BOOT/bootcode.bin" ]] \
       && [[ -f "$MNT_BOOT/bcm2710-rpi-cm0.dtb" ]]; then
        ok "Kernel $KVER & CM0 boot firmware already installed"
    else
        local stage="$MNT_ROOT/var/cache/cz-build/kernel"
        mkdir -p "$stage" "$MNT_ROOT/etc/apt/preferences.d"
        cp "$CACHE_DIR/kernel/"*.deb "$stage/"
        cp "$CACHE_DIR/bsp/raspi-firmware_"*.deb "$stage/"
        install -m 644 "$CACHE_DIR/pigen/kernel.pref" "$MNT_ROOT/etc/apt/preferences.d/cardputerzero-kernel"

        install -m 644 "$SCRIPT_DIR/overlays/rootfs/etc/kernel-img.conf" "$MNT_ROOT/etc/kernel-img.conf"
        install -d -m 755 "$MNT_ROOT/etc/initramfs-tools/conf.d" "$MNT_ROOT/etc/initramfs-tools/hooks"
        install -m 644 "$SCRIPT_DIR/overlays/rootfs/etc/initramfs-tools/conf.d/cz-slim.conf" \
            "$MNT_ROOT/etc/initramfs-tools/conf.d/cz-slim.conf"
        install -m 644 "$SCRIPT_DIR/overlays/rootfs/etc/initramfs-tools/modules" \
            "$MNT_ROOT/etc/initramfs-tools/modules"
        install -m 755 "$SCRIPT_DIR/overlays/rootfs/etc/initramfs-tools/hooks/zz-cz-slim" \
            "$MNT_ROOT/etc/initramfs-tools/hooks/zz-cz-slim"

        run_chroot <<'CHROOT'
export APT_LISTCHANGES_FRONTEND=none
# Use fast Cloudflare mirror during build, restore https://http.kali.org/kali before verify/finalize
echo "deb https://kali.download/kali kali-rolling main contrib non-free non-free-firmware" > /etc/apt/sources.list
apt-get update -qq

# Bridge RPi 6.18 DTB directory layout for z50-raspi-firmware hook
[ -e "/usr/lib/linux-image-$KVER" ] || ln -s "modules/$KVER/dtb" "/usr/lib/linux-image-$KVER"

eatmydata apt-get install -y --no-install-recommends \
    --allow-downgrades --allow-change-held-packages \
    /var/cache/cz-build/kernel/*.deb

# Populate /boot/firmware with RPi GPU bootloader (bootcode.bin, start*.elf, fixup*.dat)
if [ -d /usr/lib/raspi-firmware ]; then
    cp -a /usr/lib/raspi-firmware/* /boot/firmware/
    rm -f /boot/firmware/kernel_2712.img /boot/firmware/initramfs_2712
fi

# Populate uncompressed kernel8.img (skips 2.5s of 250 MHz VideoCore VPU gunzip), initramfs8 fallback, DTBs & overlays
gzip -dc "/boot/vmlinuz-$KVER" > /boot/firmware/kernel8.img 2>/dev/null || cp -f "/boot/vmlinuz-$KVER" /boot/firmware/kernel8.img
cp -f /usr/lib/modules/"$KVER"/dtb/broadcom/*.dtb /boot/firmware/
mkdir -p /boot/firmware/overlays
cp -f /usr/lib/modules/"$KVER"/dtb/overlays/*.dtbo /boot/firmware/overlays/
for extra_ovl in overlay_map.dtb README; do
    if [ -f "/usr/lib/modules/$KVER/dtb/overlays/$extra_ovl" ]; then
        cp -f "/usr/lib/modules/$KVER/dtb/overlays/$extra_ovl" /boot/firmware/overlays/
    elif [ -f "/usr/lib/raspi-firmware/overlays/$extra_ovl" ]; then
        cp -f "/usr/lib/raspi-firmware/overlays/$extra_ovl" /boot/firmware/overlays/
    fi
    [ -f "/boot/firmware/overlays/$extra_ovl" ]
done

update-initramfs -c -k "$KVER" || update-initramfs -u -k "$KVER"
cp -f "/boot/initrd.img-$KVER" /boot/firmware/initramfs8

apt-mark hold $KERNEL_HOLD_PKGS raspi-firmware
rm -rf /var/cache/cz-build/kernel
CHROOT
    fi

    # Install CM0 Wi-Fi (BCM43439 SDIO NVRAM boardflags3=0x04000000) & Bluetooth (BCM4343A2.hcd)
    local tmpfw
    tmpfw="$(mktemp -d)"
    dpkg-deb -x "$CACHE_DIR/bsp/firmware-brcm80211_"*.deb "$tmpfw/wifi"
    dpkg-deb -x "$CACHE_DIR/bsp/bluez-firmware_"*.deb     "$tmpfw/bt"
    dpkg-deb -x "$CACHE_DIR/bsp/pi-bluetooth_"*.deb       "$tmpfw/pibt"
    dpkg-deb -x "$CACHE_DIR/bsp/raspberrypi-sys-mods_"*.deb "$tmpfw/sysmods"

    mkdir -p "$MNT_ROOT/usr/lib/firmware/brcm" \
             "$MNT_ROOT/usr/lib/firmware/cypress" \
             "$MNT_ROOT/usr/lib/firmware/synaptics"

    cp -a --remove-destination "$tmpfw/wifi/usr/lib/firmware/cypress/." "$MNT_ROOT/usr/lib/firmware/cypress/"
    cp -a --remove-destination "$tmpfw/wifi/usr/lib/firmware/brcm/."    "$MNT_ROOT/usr/lib/firmware/brcm/"
    cp -a --remove-destination "$tmpfw/bt/usr/lib/firmware/brcm/."      "$MNT_ROOT/usr/lib/firmware/brcm/"
    cp -a --remove-destination "$tmpfw/bt/usr/lib/firmware/synaptics/." "$MNT_ROOT/usr/lib/firmware/synaptics/"

    # Install pi-bluetooth scripts, udev rules & systemd units (btuart, bthelper, hciuart.service)
    install -d "$MNT_ROOT/usr/bin" "$MNT_ROOT/usr/lib/systemd/system" "$MNT_ROOT/usr/lib/udev/rules.d"
    install -m 755 "$tmpfw/pibt/usr/bin/btuart"   "$MNT_ROOT/usr/bin/btuart"
    install -m 755 "$tmpfw/pibt/usr/bin/bthelper" "$MNT_ROOT/usr/bin/bthelper"
    install -m 644 "$tmpfw/pibt/lib/systemd/system/hciuart.service"   "$MNT_ROOT/usr/lib/systemd/system/"
    install -m 644 "$tmpfw/pibt/lib/systemd/system/bthelper@.service" "$MNT_ROOT/usr/lib/systemd/system/"
    install -m 644 "$tmpfw/pibt/lib/udev/rules.d/90-pi-bluetooth.rules" "$MNT_ROOT/usr/lib/udev/rules.d/"

    # Install Raspberry Pi hardware udev rules (serial0/serial1, backlight, dma_heap, spi/i2c/gpio, DT i2cprobe)
    for rule in 10-vc.rules 15-i2c-modprobe.rules 60-backlight.rules 60-dma-heap.rules \
                60-gpiochip4.rules 60-i2c-aliases.rules 60-piolib.rules 61-drm.rules 99-com.rules; do
        [[ -f "$tmpfw/sysmods/usr/lib/udev/rules.d/$rule" ]] && \
            install -m 644 "$tmpfw/sysmods/usr/lib/udev/rules.d/$rule" "$MNT_ROOT/usr/lib/udev/rules.d/$rule"
    done
    if [[ -f "$tmpfw/sysmods/usr/lib/raspberrypi-sys-mods/i2cprobe" ]]; then
        install -d "$MNT_ROOT/usr/lib/raspberrypi-sys-mods"
        install -m 755 "$tmpfw/sysmods/usr/lib/raspberrypi-sys-mods/i2cprobe" \
            "$MNT_ROOT/usr/lib/raspberrypi-sys-mods/i2cprobe"
    fi

    rm -rf "$tmpfw"
    ok "CM0 kernel, bootloader, Wi-Fi/BT firmware, and RPi udev rules installed"
}

# ─── Compile CardputerZero Kernel Modules & Overlays ─────────────────────────
build_dtoverlays_commit() {
    local commit="$1" src="$MNT_ROOT/usr/src/m5stack-linux-dtoverlays"
    rm -rf "$src" "$MNT_ROOT/usr/src/pigpio"
    mkdir -p "$src" "$MNT_ROOT/usr/src/pigpio"
    tar -xzf "$CACHE_DIR/src/m5stack-linux-dtoverlays-${commit}.tar.gz" --strip-components=1 -C "$src"
    tar -xzf "$CACHE_DIR/src/pigpio.tar.gz" --strip-components=1 -C "$MNT_ROOT/usr/src/pigpio"

    # Install hardened synchronous powerfail_suo driver & snappy 150 ms DT debounce
    install -m 0644 "$SCRIPT_DIR/src/powerfail_suo.c" "$src/modules/CardputerZero/powerfail_suo.c"
    if [[ -f "$src/modules/CardputerZero/cardputerzero-v5-overlay.dts" ]]; then
        sed -i 's/debounce-ms = <500>;/debounce-ms = <150>;/' "$src/modules/CardputerZero/cardputerzero-v5-overlay.dts"
    fi

    run_chroot <<'CHROOT'
eatmydata apt-get install -y --no-install-recommends build-essential device-tree-compiler kmod

# Bridge RPi 6.18 headers' gcc-14 compiler name to Kali's default gcc toolchain if gcc-14 is absent
for _t in gcc gcc-ar gcc-nm gcc-ranlib; do
    [ -e "/usr/bin/aarch64-linux-gnu-${_t}-14" ] || \
        ln -sf "aarch64-linux-gnu-${_t}" "/usr/bin/aarch64-linux-gnu-${_t}-14"
done

mkdir -p /usr/share/keymaps /etc/udev/rules.d /usr/lib/udev/rules.d /usr/lib/tmpfiles.d \
         /etc/systemd/system/sysinit.target.wants /usr/lib/firmware /usr/sbin \
         /boot/firmware/overlays "/usr/lib/modules/$KVER/extra"

# A reused rootfs can hold modules and rules an older commit installed under other
# names. Two battery drivers would then match the same gauge.
rm -f "/usr/lib/modules/$KVER/extra/"*.ko /etc/udev/rules.d/99-cardputer*-keyboard.rules

# Build & install all CardputerZero v5 (and v3 fallback) modules + overlays
cd /usr/src/m5stack-linux-dtoverlays/modules/CardputerZero
make KERNELDIR="/usr/lib/modules/$KVER/build" EXTRADIR="/usr/lib/modules/$KVER/extra" \
     ARCH=arm64 CONFIG_CARDPUTERO_V0_5=y -j"$(nproc)" all
make KERNELDIR="/usr/lib/modules/$KVER/build" EXTRADIR="/usr/lib/modules/$KVER/extra" \
     ARCH=arm64 CONFIG_CARDPUTERO_V0_5=y install
make ROOTFSPATH= install_led_permissions

# Also build standalone rx8130-overlay.dtbo for reference/debugging
make -C /usr/src/m5stack-linux-dtoverlays/modules/rx8130 install

depmod -a "$KVER"

# Build & install pigpio (libpigpio.so, pigpiod, pigs + Python module) for GPIO PWM control
cd /usr/src/pigpio
sed -i '/setup\.py install/d' Makefile
make -j"$(nproc)" CC="gcc -std=gnu17" STRIP=strip
make install
install -D -m 644 pigpio.py /usr/lib/python3/dist-packages/pigpio.py
ldconfig
rm -rf /usr/src/pigpio
CHROOT
    local pf_sha
    pf_sha="$(sha256sum "$SCRIPT_DIR/src/powerfail_suo.c" | awk '{print substr($1,1,12)}')"
    echo "$commit:$KVER:$pf_sha" > "$src/.built-commit"
}

stage_drivers() {
    load_resolved_env
    log "Building M5Stack CardputerZero v5 kernel drivers, DT overlays & pigpio"
    local src="$MNT_ROOT/usr/src/m5stack-linux-dtoverlays"
    local target_commit="$DTOVERLAYS_CANDIDATE"
    local pf_sha
    pf_sha="$(sha256sum "$SCRIPT_DIR/src/powerfail_suo.c" | awk '{print substr($1,1,12)}')"

    if [[ "$(cat "$src/.built-commit" 2>/dev/null || true)" == "$target_commit:$KVER:$pf_sha" \
       && -f "$MNT_ROOT/usr/lib/modules/$KVER/extra/panel-mipi-dbi-m.ko" \
       && -f "$MNT_BOOT/overlays/cardputerzero-v5-overlay.dtbo" \
       && -x "$MNT_ROOT/usr/local/bin/pigpiod" ]]; then
        ok "CardputerZero drivers (${target_commit:0:7}) & pigpio already built"
    else
        if ! build_dtoverlays_commit "$target_commit"; then
            if [[ "$target_commit" != "$DTOVERLAYS_LOCKED" ]]; then
                python3 "$SCRIPT_DIR/scripts/resolve-upstream.py" record-fallback \
                    --lock-file "$LOCK_FILE" \
                    --work-dir "$WORK_DIR" \
                    --component dtoverlays \
                    --reason "\`m5stack-linux-dtoverlays\` \`${target_commit:0:7}\` failed to compile against \`$KVER\`; reverted to locked \`${DTOVERLAYS_LOCKED:0:7}\`"
                build_dtoverlays_commit "$DTOVERLAYS_LOCKED"
            else
                err "Failed to compile m5stack-linux-dtoverlays ($target_commit) against $KVER"
            fi
        fi
    fi

    # The LCD pulses GPIO5 for each frame after this command (TEON, 1 parameter). The driver sends
    # the file at boot and at each LCD reset, and `cz-cap check-lcd` looks for the pulses.
    local lcd_init="$MNT_ROOT/usr/lib/firmware/cardputerzero,st7789v_lcd.bin"
    if [[ "$(tail -c 3 "$lcd_init" | od -An -tx1 | tr -d ' ')" != 350100 ]]; then
        printf '\x35\x01\x00' >> "$lcd_init"
    fi

    # Export the drivers, their keyboard rules, the LCD init file & the 150 ms DT overlay for build-ota-bundle.sh
    rm -rf "$WORK_DIR/prebuilt-kmod"
    mkdir -p "$WORK_DIR/prebuilt-kmod/$KVER" "$WORK_DIR/prebuilt-kmod/udev"
    cp -f "$lcd_init" "$WORK_DIR/prebuilt-kmod/"
    cp -f "$MNT_ROOT/usr/lib/modules/$KVER/extra/"*.ko "$WORK_DIR/prebuilt-kmod/$KVER/"
    cp -f "$MNT_ROOT/etc/udev/rules.d/"99-cardputer*-keyboard.rules "$WORK_DIR/prebuilt-kmod/udev/"
    # For the driver source archive in the release
    cut -d: -f1 "$src/.built-commit" > "$WORK_DIR/prebuilt-kmod/source-commit"
    if [[ -f "$MNT_BOOT/overlays/cardputerzero-v5-overlay.dtbo" ]]; then
        cp -f "$MNT_BOOT/overlays/cardputerzero-v5-overlay.dtbo" "$WORK_DIR/prebuilt-kmod/cardputerzero-v5-overlay.dtbo"
    fi

    # Hardware udev rules:
    #  1) Isolate internal I2C TCA8418 keypad onto seat1 so X11/LightDM never grabs it
    #  2) Strip master-of-seat from internal SPI ST7789 DRM card so APPLaunch owns /dev/fb_lcd
    #  3) Grant non-root video/i2c access to LIRC IR TX/RX (/dev/lirc*) and RTC (/dev/rtc*)
    #  4) Sync system clock from hardware Epson RX8130CE RTC at boot when /dev/rtc0 appears
    install -d "$MNT_ROOT/etc/udev/rules.d" "$MNT_ROOT/usr/lib/udev/rules.d" "$MNT_ROOT/etc/modules-load.d" "$MNT_ROOT/etc/modprobe.d"
    install -m 644 "$SCRIPT_DIR/overlays/rootfs/etc/modprobe.d/blacklist-rtlsdr.conf" \
        "$MNT_ROOT/etc/modprobe.d/blacklist-rtlsdr.conf"
    install -m 644 "$SCRIPT_DIR/overlays/rootfs/etc/udev/rules.d/60-cz-rtlsdr.rules" \
        "$MNT_ROOT/etc/udev/rules.d/60-cz-rtlsdr.rules"
    install -m 644 "$SCRIPT_DIR/overlays/rootfs/etc/udev/rules.d/99-ignore-i2c-key.rules" \
        "$MNT_ROOT/etc/udev/rules.d/99-ignore-i2c-key.rules"
    install -m 644 "$SCRIPT_DIR/overlays/rootfs/usr/lib/udev/rules.d/zz-cardputerzero-hdmi-display.rules" \
        "$MNT_ROOT/usr/lib/udev/rules.d/zz-cardputerzero-hdmi-display.rules"
    install -m 644 "$SCRIPT_DIR/overlays/rootfs/etc/udev/rules.d/70-cardputerzero-peripherals.rules" \
        "$MNT_ROOT/etc/udev/rules.d/70-cardputerzero-peripherals.rules"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/72-seat-cardputer-czctl.rules" \
        "$MNT_ROOT/etc/udev/rules.d/72-seat-cardputer-czctl.rules"
    # The built-in Ethernet port is lan0 whatever else is plugged in at boot.
    install -d "$MNT_ROOT/etc/systemd/network"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/10-cz-lan0.link" "$MNT_ROOT/etc/systemd/network/10-cz-lan0.link"
    install -D -m 644 "$SCRIPT_DIR/overlays/rootfs/usr/lib/modules-load.d/cardputerzero.conf" \
        "$MNT_ROOT/usr/lib/modules-load.d/cardputerzero.conf"
    install -d "$MNT_ROOT/usr/lib/systemd/system-shutdown"
    install -m 755 "$SCRIPT_DIR/overlays/rootfs/usr/lib/systemd/system-shutdown/cz-cyw43439-reset" \
        "$MNT_ROOT/usr/lib/systemd/system-shutdown/cz-cyw43439-reset"

    # Install fb_load Kali splash override without enabling fb_load.service at boot
    # (early sysinit.target czctl.service paints the live panel directly with zero DRM handoff delay)
    if [[ -f "$MNT_ROOT/etc/systemd/system/fb_load.service" ]]; then
        install -d "$MNT_ROOT/etc/systemd/system/sysinit.target.wants" \
                   "$MNT_ROOT/etc/systemd/system/fb_load.service.d"
        rm -f "$MNT_ROOT/etc/systemd/system/sysinit.target.wants/fb_load.service"
        install -m 644 "$SCRIPT_DIR/overlays/rootfs/etc/systemd/system/fb_load.service.d/kali-splash.conf" \
            "$MNT_ROOT/etc/systemd/system/fb_load.service.d/kali-splash.conf"
    fi

    ok "All CardputerZero kernel drivers, DTBOs, udev rules & pigpio installed"
}

# ─── Install Kali Packages, Desktop, Audio & USB Wi-Fi DKMS ──────────────────
PACKAGES_STAMP="/var/lib/cz-kali/packages.v2"

stage_packages() {
    if [[ -f "$MNT_ROOT$PACKAGES_STAMP" ]]; then
        ok "Kali & system packages already installed"
        return 0
    fi
    log "Installing Kali packages, LXDE HDMI desktop, sway Wayland host, PipeWire & Realtek DKMS"

    run_chroot <<'CHROOT'
export APT_LISTCHANGES_FRONTEND=none
apt-get update -qq

# Create 'kali' user (UID 1000 / GID 1000) and system groups BEFORE apt-get install
# so package preconfigure scripts (e.g. kismet-capture-common, lightdm) see user 'kali'
for grp in gpio spi i2c input video audio dialout plugdev netdev render bluetooth wireshark kismet; do
    getent group "$grp" >/dev/null || groupadd --system "$grp"
done
if ! getent passwd kali >/dev/null; then
    getent group kali >/dev/null || groupadd -g 1000 kali
    useradd -m -u 1000 -g 1000 -s /usr/bin/zsh kali
fi

# Pre-seed debconf for non-interactive Wireshark/Kismet/console installs
# (leave kismet install-users empty in debconf; we add kali to 'kismet' group directly)
echo RESET kismet-capture-common/install-users | debconf-communicate 2>/dev/null || true
cat <<'DEBCONF' | debconf-set-selections
console-common console-data/keymap/policy select Select keymap from full list
console-common console-data/keymap/full select en-latin1-nodeadkeys
kismet-capture-common kismet-capture-common/install-users string
kismet-capture-common kismet-capture-common/install-setuid boolean true
wireshark-common wireshark-common/install-setuid boolean true
DEBCONF

rm -f /var/lib/dpkg/lock-frontend /var/lib/dpkg/lock /var/cache/apt/archives/lock
dpkg --configure -a || true

eatmydata apt-get install -y --no-install-recommends \
    -o Dpkg::Options::="--force-confdef" \
    -o Dpkg::Options::="--force-confold" \
    apt-transport-https \
    ca-certificates \
    kali-defaults \
    zsh-autosuggestions \
    zsh-syntax-highlighting \
    openssh-server \
    openssh-client \
    network-manager \
    wpasupplicant \
    wireless-tools \
    iw \
    rfkill \
    wireless-regdb \
    bluez \
    bluez-tools \
    systemd-timesyncd \
    util-linux-extra \
    zram-tools \
    cloud-guest-utils \
    zstd \
    fuse3 \
    sway \
    umtp-responder \
    usbip \
    iperf3 \
    parted \
    psmisc \
    cryptsetup-bin e2fsprogs mount \
    less \
    vim \
    tmux \
    btop \
    htop \
    fastfetch \
    jq \
    unzip \
    zip \
    p7zip-full \
    file \
    usbutils \
    pciutils \
    ethtool \
    usb-modeswitch \
    v4l-utils \
    libexif12 \
    i2c-tools \
    spi-tools \
    gpiod \
    python3 \
    python-is-python3 \
    python3-gi \
    gir1.2-gtk-3.0 \
    python3-pil \
    python3-spidev \
    python3-smbus2 \
    python3-libgpiod \
    python3-serial \
    minicom \
    picocom \
    tio \
    fbset \
    xdg-user-dirs \
    fonts-noto-cjk \
    fonts-dejavu-core \
    adbd \
    pipewire \
    pipewire-bin \
    libsndfile1 \
    pipewire-alsa \
    pipewire-pulse \
    wireplumber \
    pulseaudio-utils \
    alsa-utils \
    rtkit \
    swaybg \
    foot \
    fuzzel \
    xwayland \
    wayvnc \
    grim \
    wl-clipboard \
    seatd \
    netsurf-gtk \
    earlyoom \
    polkitd \
    libdw1t64 \
    libgnutls30t64 \
    liblttng-ust1t64 \
    libudev1 \
    libyaml-0-2 \
    libcjson1 \
    libpulse0 \
    libv4l-0t64 \
    ffmpeg \
    libfmt10 \
    libfreetype6 \
    libpng16-16t64 \
    libjpeg62-turbo \
    libturbojpeg0 \
    gpsd \
    gpsd-tools \
    python3-gps \
    kali-tweaks \
    python3-requests \
    python3-scapy \
    aircrack-ng \
    wifite \
    bully \
    cowpatty \
    hcxdumptool \
    hcxtools \
    kismet \
    bettercap \
    bettercap-caplets \
    nmap \
    bind9-dnsutils \
    mtr-tiny \
    isc-dhcp-client \
    arp-scan \
    tcpdump \
    tshark \
    netcat-traditional \
    socat \
    macchanger \
    mdk4 \
    reaver \
    pixiewps \
    dnsmasq \
    hostapd \
    smbclient \
    libnfc-bin \
    libnfc-examples \
    mfoc \
    mfcuk \
    rtl-sdr \
    rtl-433 \
    flashrom \
    binwalk \
    qrencode \
    libzbar0t64 \
    proxychains4 \
    wireguard-tools \
    nftables \
    redsocks \
    microsocks \
    wget \
    firmware-atheros \
    firmware-realtek \
    firmware-mediatek \
    dkms \
    realtek-rtl88xxau-dkms

# Patch & compile realtek-rtl88xxau-dkms (88XXau.ko) against RPi Linux 6.18
cat > /tmp/rtw_compat_6_16.h <<'COMPAT'
#ifndef RTW_COMPAT_6_16_H
#define RTW_COMPAT_6_16_H
#include <linux/version.h>
#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 16, 0)
# ifndef from_timer
#  define from_timer(var, cb, field) timer_container_of(var, cb, field)
# endif
# ifndef del_timer_sync
#  define del_timer_sync(t) timer_delete_sync(t)
# endif
#endif
#endif
COMPAT

cat > /tmp/patch_cfg80211.py <<'PYPATCH'
import sys
p = sys.argv[1]
with open(p) as f: c = f.read()
for old, new in [
    ('cfg80211_rtw_set_wiphy_params(struct wiphy *wiphy, u32 changed)',
     'cfg80211_rtw_set_wiphy_params(struct wiphy *wiphy, int radio_idx __maybe_unused, u32 changed)'),
    ('#endif\n#if (LINUX_VERSION_CODE >= KERNEL_VERSION(2, 6, 36)) || defined(COMPAT_KERNEL_RELEASE)\n\tenum nl80211_tx_power_setting type, int mbm)',
     '#endif\n\tint radio_idx __maybe_unused,\n#if (LINUX_VERSION_CODE >= KERNEL_VERSION(2, 6, 36)) || defined(COMPAT_KERNEL_RELEASE)\n\tenum nl80211_tx_power_setting type, int mbm)'),
    ('#endif\n#if (LINUX_VERSION_CODE >= KERNEL_VERSION(6, 14, 0))\n\tunsigned int link_id,',
     '#endif\n\tint radio_idx __maybe_unused,\n#if (LINUX_VERSION_CODE >= KERNEL_VERSION(6, 14, 0))\n\tunsigned int link_id,'),
]:
    if old in c: c = c.replace(old, new, 1)
with open(p, 'w') as f: f.write(c)
PYPATCH

rtl_src=$(ls -d /usr/src/*rtl88xxau-* 2>/dev/null | sort -V | tail -1 || true)
if [ -n "$rtl_src" ]; then
    for _t in gcc gcc-ar gcc-nm gcc-ranlib; do
        [ -e "/usr/bin/aarch64-linux-gnu-${_t}-14" ] || \
            ln -sf "aarch64-linux-gnu-${_t}" "/usr/bin/aarch64-linux-gnu-${_t}-14"
    done
    sed -i 's/^EXTRA_CFLAGS\b/ccflags-y/g; s/^EXTRA_LDFLAGS\b/ldflags-y/g' "$rtl_src/Makefile"
    cp /tmp/rtw_compat_6_16.h "$rtl_src/include/"
    grep -q 'rtw_compat_6_16.h' "$rtl_src/include/osdep_service_linux.h" || \
        sed -i '/#define __OSDEP_LINUX_SERVICE_H_/a #include "rtw_compat_6_16.h"' "$rtl_src/include/osdep_service_linux.h"
    python3 /tmp/patch_cfg80211.py "$rtl_src/os_dep/linux/ioctl_cfg80211.c"
    sed -i '/BUILD_EXCLUSIVE_KERNEL/d' "$rtl_src/dkms.conf"
    dname=$(awk -F'"' '/^PACKAGE_NAME/{print $2; exit}' "$rtl_src/dkms.conf")
    dver=$(awk -F'"' '/^PACKAGE_VERSION/{print $2; exit}' "$rtl_src/dkms.conf")
    dkms add -m "$dname" -v "$dver" 2>/dev/null || true
    if ! dkms install --force -m "$dname" -v "$dver" -k "$KVER"; then
        (cd "$rtl_src" && make -j"$(nproc)" KVER="$KVER" KSRC="/usr/lib/modules/$KVER/build")
        mkdir -p "/usr/lib/modules/$KVER/updates/dkms"
        cp "$(find "$rtl_src" -name '88XXau.ko' | head -1)" "/usr/lib/modules/$KVER/updates/dkms/88XXau.ko"
    fi
    depmod -a "$KVER"
fi
rm -f /tmp/rtw_compat_6_16.h /tmp/patch_cfg80211.py

# Create 'kali' user at UID 1000 / GID 1000 (required by APPLaunch user unit)
for grp in gpio spi i2c input video audio dialout plugdev netdev render bluetooth wireshark kismet; do
    getent group "$grp" >/dev/null || groupadd --system "$grp"
done
if ! getent passwd kali >/dev/null; then
    getent group kali >/dev/null || groupadd -g 1000 kali
    useradd -m -u 1000 -g 1000 -s /usr/bin/zsh kali
fi
usermod -s /usr/bin/zsh kali
for grp in sudo users adm dialout cdrom audio video plugdev games input gpio spi i2c netdev render bluetooth wireshark kismet; do
    getent group "$grp" >/dev/null && usermod -aG "$grp" kali
done
echo 'kali:kali' | chpasswd
cat > /etc/sudoers.d/kali-nopasswd <<'SUDOEOF'
Defaults secure_path="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
kali ALL=(ALL) NOPASSWD:ALL
SUDOEOF
chmod 440 /etc/sudoers.d/kali-nopasswd
install -d -m 700 -o 1000 -g 1000 /home/kali/.ssh
if [ -f /etc/skel/.zshrc ]; then
    cp -f /etc/skel/.zshrc /home/kali/.zshrc
    chown 1000:1000 /home/kali/.zshrc
fi
for _rc in /etc/zsh/zshrc /etc/bash.bashrc; do
    if [ -f "$_rc" ] && ! grep -qF '/etc/czctl/shell-integration.sh' "$_rc"; then
        printf '\n# CardputerZero CLI QoL (OSC 133 semantic prompts & cz-ov pager)\n[ -r /etc/czctl/shell-integration.sh ] && . /etc/czctl/shell-integration.sh\n' >> "$_rc"
    fi
done

# Narrow unprivileged packet-capture capabilities for Deck Suite (cz-pktlens, cz-jack, cz-netmap)
if [ -x /usr/bin/dumpcap ]; then
    getent group wireshark >/dev/null && chgrp wireshark /usr/bin/dumpcap && chmod 0750 /usr/bin/dumpcap
    setcap cap_net_raw,cap_net_admin=eip /usr/bin/dumpcap 2>/dev/null || true
fi
if [ -x /usr/bin/nmap ]; then
    _nmap_bin="$(readlink -f /usr/bin/nmap)"
    [ -x "$_nmap_bin" ] && setcap cap_net_raw,cap_net_admin,cap_net_bind_service=eip "$_nmap_bin" 2>/dev/null || true
fi

# Set locales & wireless regdb
sed -i 's/^# *en_US.UTF-8 UTF-8/en_US.UTF-8 UTF-8/' /etc/locale.gen
locale-gen en_US.UTF-8
update-locale LANG=en_US.UTF-8
update-alternatives --set regulatory.db /lib/firmware/regulatory.db-upstream 2>/dev/null || true
update-alternatives --set x-terminal-emulator /usr/bin/foot 2>/dev/null || true
if [ -x /usr/bin/netsurf-gtk ]; then
    update-alternatives --install /usr/bin/x-www-browser x-www-browser /usr/bin/netsurf-gtk 50 2>/dev/null || true
    update-alternatives --install /usr/bin/gnome-www-browser gnome-www-browser /usr/bin/netsurf-gtk 50 2>/dev/null || true
fi

# Do not let dnsmasq/hostapd/redsocks/ModemManager/iio-sensor-proxy or any rtl* unit auto-start at boot (saves idle RAM & CPU/I2C/USB wakeups)
systemctl disable dnsmasq.service hostapd.service redsocks.service ModemManager.service iio-sensor-proxy.service rtl-433.service rtl_433.service rtl_tcp.service 2>/dev/null || true

# Enable core system services
systemctl set-default graphical.target
systemctl enable NetworkManager.service ssh.service bluetooth.service hciuart.service \
                 rtkit-daemon.service zramswap.service seatd.service earlyoom.service systemd-timesyncd.service

# Hold firmware packages so apt upgrade cannot overwrite CM0 Wi-Fi/BT firmware
for pkg in firmware-brcm80211 firmware-nexmon kali-linux-firmware; do
    if dpkg-query -W -f='${Status}' "$pkg" 2>/dev/null | grep -q 'install ok installed'; then
        apt-mark hold "$pkg"
    fi
done

mkdir -p /var/cache/cz-desktop-ota
for dp in seatd swaybg grim wl-clipboard earlyoom; do
    cp -f /var/cache/apt/archives/${dp}_*.deb /var/cache/cz-desktop-ota/ 2>/dev/null || true
done

apt-get clean
CHROOT

    mkdir -p "$CACHE_DIR/desktop-ota" "$MNT_ROOT/var/lib/cz-ota"
    cp -f "$MNT_ROOT/var/cache/cz-desktop-ota/"*.deb "$CACHE_DIR/desktop-ota/" 2>/dev/null || true
    rm -rf "$MNT_ROOT/var/cache/cz-desktop-ota"
    touch "$MNT_ROOT/var/lib/cz-ota/sway-desktop-deps.ok"
    mkdir -p "$MNT_ROOT$(dirname "$PACKAGES_STAMP")"
    echo "1" > "$MNT_ROOT$PACKAGES_STAMP"
    ok "Kali packages, Sway desktop, PipeWire, and 88XXau USB Wi-Fi driver installed"
}

# ─── Install APPLaunch, Official Hardware Apps & Camera ──────────────────────
stage_apps() {
    load_resolved_env
    log "Installing CardputerZero APPLaunch (with AppStore), hardware apps & RPi libcamera"

    # 1. Unpack isolated Raspberry Pi libcamera runtime tree first so CameraApp ldd checks can resolve against it
    local camstage="$MNT_ROOT/var/cache/cz-build/camera" cam_args=() f
    rm -rf "$camstage"
    mkdir -p "$camstage"
    for f in "$CACHE_DIR/camera/"*.deb; do
        cp "$f" "$camstage/"
        cam_args+=("/var/cache/cz-build/camera/$(basename "$f")")
    done

    run_chroot "${cam_args[@]}" <<'CHROOT'
rm -rf "$RPI_LIBCAMERA_DIR"
mkdir -p "$RPI_LIBCAMERA_DIR" /usr/lib/cz-kali
for d in "$@"; do dpkg-deb -x "$d" "$RPI_LIBCAMERA_DIR"; done
if [ -d "$RPI_LIBCAMERA_DIR/usr/share/doc" ]; then
    find "$RPI_LIBCAMERA_DIR/usr/share/doc" -type f ! -name copyright -delete
    find "$RPI_LIBCAMERA_DIR/usr/share/doc" -xtype l -delete
    find "$RPI_LIBCAMERA_DIR/usr/share/doc" -depth -type d -empty -delete
fi
rm -rf "$RPI_LIBCAMERA_DIR/usr/share/lintian" "$RPI_LIBCAMERA_DIR/usr/share/locale" /var/cache/cz-build/camera

# Build & install cz-rpi-libcamera virtual provider so M5 CameraApp's libcamera0.x
# dpkg dependency is satisfied cleanly without conflicting with Kali system libraries
soname_ver="$(basename "$(ls "$RPI_LIBCAMERA_DIR/usr/lib/aarch64-linux-gnu/libcamera.so."0.*.* 2>/dev/null | sort -V | tail -n1)" 2>/dev/null | sed 's/^libcamera\.so\.//')"
soname_ver="${soname_ver:-0.8.0}"
abi_xy="$(printf '%s' "$soname_ver" | cut -d. -f1-2)"
shim_dir="$(mktemp -d)"
mkdir -p "$shim_dir/DEBIAN" "$shim_dir/usr/share/doc/cz-rpi-libcamera"
cat > "$shim_dir/DEBIAN/control" <<EOF
Package: cz-rpi-libcamera
Version: ${soname_ver}-3
Section: libs
Priority: optional
Architecture: arm64
Maintainer: Lwrless <Lwrless@users.noreply.github.com>
Depends: libc6, libdw1t64, libgcc-s1, libgnutls30t64, liblttng-ust1t64, libstdc++6, libudev1, libyaml-0-2
Provides: libcamera${abi_xy} (= ${soname_ver}), libcamera0.8 (= 0.8.0), libcamera0.7 (= 0.7.2), libcamera-ipa (= ${soname_ver}), librpicam-app1 (= 1.15.0), rpicam-apps-core (= 1.15.0), rpicam-apps-lite (= 1.15.0), libcamera-apps-lite (= 1.15.0)
Description: Isolated Raspberry Pi libcamera & rpicam-apps runtime virtual provider
 Satisfies M5 CameraApp and rpicam-apps-lite dpkg dependencies via /opt/rpi-libcamera
 without conflicting with Kali Rolling system Boost, Abseil, FFmpeg, or libcamera packages.
EOF
printf 'Isolated Raspberry Pi libcamera runtime (%s).\n' "$RPI_LIBCAMERA_DIR" > "$shim_dir/usr/share/doc/cz-rpi-libcamera/README"
dpkg-deb --root-owner-group -Zxz --build "$shim_dir" /tmp/cz-rpi-libcamera.deb >/dev/null
dpkg -i /tmp/cz-rpi-libcamera.deb >/dev/null
rm -rf "$shim_dir" /tmp/cz-rpi-libcamera.deb

# Register /usr/bin/camera_app diversion up front so dpkg unpacks straight to camera_app.real
if ! dpkg-divert --list /usr/bin/camera_app | grep -q '/usr/bin/camera_app'; then
    if [ -f /usr/bin/camera_app ] && [ -f /usr/lib/cz-kali/camera_app.real ]; then
        rm -f /usr/bin/camera_app
    fi
    dpkg-divert --local --rename --divert /usr/lib/cz-kali/camera_app.real --add /usr/bin/camera_app
fi
CHROOT

    # 2. Install raspi-utils & M5 apps with per-package ldd verification and lockfile fallback
    local stage="$MNT_ROOT/var/cache/cz-build/apps"
    rm -rf "$stage"
    mkdir -p "$stage/active" "$stage/locked" "$MNT_ROOT/usr/src/cz-kali"
    cp -f "$SCRIPT_DIR/src/Makefile" "$SCRIPT_DIR/src/libcz_fb_lcd.c" "$SCRIPT_DIR/src/libcz_mtp_gate.c" "$SCRIPT_DIR/src/cz-splash.c" "$MNT_ROOT/usr/src/cz-kali/"

    local bsp_install=()
    for pkg in raspi-utils-core raspi-utils-dt libgpiolib0 libdtovl0; do
        f="$(ls "$CACHE_DIR/bsp/${pkg}_"*.deb | head -1)"
        cp "$f" "$stage/"
        bsp_install+=("/var/cache/cz-build/apps/$(basename "$f")")
    done

    run_chroot "${bsp_install[@]}" <<'CHROOT'
export APT_LISTCHANGES_FRONTEND=none
apt-get update -qq
eatmydata apt-get install -y --no-install-recommends -o Dpkg::Options::="--force-overwrite" "$@"
CHROOT

    local slug pkg_name active_deb locked_deb
    while IFS='|' read -r slug pkg_name active_deb locked_deb; do
        [[ -z "$slug" ]] && continue
        cp "$active_deb" "$stage/active/"
        cp "$locked_deb" "$stage/locked/"
        local ch_active="/var/cache/cz-build/apps/active/$(basename "$active_deb")"
        local ch_locked="/var/cache/cz-build/apps/locked/$(basename "$locked_deb")"

        if ! run_chroot "$slug" "$pkg_name" "$ch_active" <<'CHROOT'
s="$1"; p="$2"; deb="$3"
export APT_LISTCHANGES_FRONTEND=none
eatmydata apt-get install -y --no-install-recommends --allow-downgrades -o Dpkg::Options::="--force-overwrite" "$deb"
ld_extra=""
[ "$s" = "camera" ] && ld_extra="$RPI_LIBCAMERA_DIR/usr/lib/aarch64-linux-gnu"
bins="$(dpkg -L "$p" 2>/dev/null | grep -E '^/usr/(bin|sbin|share/.*/bin)/' || true)"
[ "$s" = "camera" ] && [ -f /usr/lib/cz-kali/camera_app.real ] && bins="$bins /usr/lib/cz-kali/camera_app.real"
for bin in $bins; do
    [ -f "$bin" ] && [ -x "$bin" ] || continue
    if file "$bin" | grep -q 'ELF 64-bit'; then
        if LD_LIBRARY_PATH="$ld_extra" ldd -r "$bin" 2>&1 | grep -qE 'not found|undefined symbol'; then
            exit 1
        fi
    fi
done
CHROOT
        then
            if [[ "$active_deb" != "$locked_deb" ]]; then
                python3 "$SCRIPT_DIR/scripts/resolve-upstream.py" record-fallback \
                    --lock-file "$LOCK_FILE" \
                    --work-dir "$WORK_DIR" \
                    --component "app:$slug" \
                    --reason "\`$slug\` (\`$(basename "$active_deb")\`) failed install or chroot \`ldd\` check; reverted to locked \`$(basename "$locked_deb")\`"
                run_chroot "$ch_locked" <<'CHROOT'
export APT_LISTCHANGES_FRONTEND=none
eatmydata apt-get install -y --no-install-recommends --allow-downgrades -o Dpkg::Options::="--force-overwrite" "$1"
CHROOT
            else
                err "Failed to install or verify M5 package $slug ($(basename "$active_deb"))"
            fi
        fi
    done < "$WORK_DIR/apps-manifest.txt"

    run_chroot <<'CHROOT'
# Remove excluded standalone demo packages if present (keep stock APPLaunch & ZClaw intact)
dpkg --purge \
    m5cardputerzero-music \
    m5cardputerzero-piano \
    m5cardputerzero-keyboard-guide 2>/dev/null || true
rm -f /usr/share/APPLaunch/applications/music.desktop \
      /usr/share/APPLaunch/applications/piano.desktop \
      /usr/share/APPLaunch/applications/keyboard-guide.desktop

# Clean up any legacy APPLaunch / ZClaw diversions if re-running stage_apps over an older work tree
mkdir -p /usr/lib/cz-kali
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
    fi
    rm -f "$div_p"
done

if ! dpkg-divert --list /usr/bin/camera_app | grep -q '/usr/bin/camera_app'; then
    dpkg-divert --local --rename --divert /usr/lib/cz-kali/camera_app.real --add /usr/bin/camera_app
fi

# Build libcz_fb_lcd.so framebuffer redirect helper and early C splash binary
make -C /usr/src/cz-kali install-shim install-splash

# Keep ADB off by default at boot (can be toggled in APPLaunch -> Settings -> ADB)
systemctl disable cardputer-adb-hotplug.service adbd.service 2>/dev/null || true
rm -f /etc/systemd/system/multi-user.target.wants/cardputer-adb-hotplug.service \
      /etc/systemd/system/multi-user.target.wants/adbd.service

rm -rf /var/cache/cz-build/apps /usr/src/cz-kali
apt-get clean
CHROOT

    # Enable systemd user lingering for kali (UID 1000) for PipeWire, while keeping
    # APPLaunch.service strictly on-demand (applaunch postinst enables it offline; strip that link)
    install -d "$MNT_ROOT/var/lib/systemd/linger"
    : > "$MNT_ROOT/var/lib/systemd/linger/kali"
    rm -f "$MNT_ROOT/etc/systemd/user/default.target.wants/APPLaunch.service" \
          "$MNT_ROOT/home/kali/.config/systemd/user/default.target.wants/APPLaunch.service"

    # Prevent race between APPLaunch startup and udev creating keypad/LCD nodes,
    # export LV_LINUX_FBDEV_DEVICE=/dev/fb_lcd to all child LVGL apps, and stop
    # fb_load (--keep-open) once APPLaunch takes over the LCD
    install -d "$MNT_ROOT/etc/systemd/user/APPLaunch.service.d"
    install -m 644 "$SCRIPT_DIR/overlays/rootfs/etc/systemd/user/APPLaunch.service.d/wait-for-udev.conf" \
        "$MNT_ROOT/etc/systemd/user/APPLaunch.service.d/wait-for-udev.conf"
    install -D -m 644 "$SCRIPT_DIR/overlays/rootfs/usr/lib/systemd/system/applaunch-updater.service.d/90-cz-one-launcher.conf" \
        "$MNT_ROOT/usr/lib/systemd/system/applaunch-updater.service.d/90-cz-one-launcher.conf"
    install -D -m 644 "$SCRIPT_DIR/overlays/rootfs/usr/lib/systemd/user/APPLaunch.service.d/90-cz-one-launcher.conf" \
        "$MNT_ROOT/usr/lib/systemd/user/APPLaunch.service.d/90-cz-one-launcher.conf"

    # Ensure /opt/rpi-libcamera matches camera_app.real's exact libcamera SONAME (e.g. if camera fell back to 1.0.3 / 0.7)
    if [[ -x "$MNT_ROOT/usr/lib/cz-kali/camera_app.real" ]]; then
        local cam_soname ipa_soname
        cam_soname="$(readelf -d "$MNT_ROOT/usr/lib/cz-kali/camera_app.real" 2>/dev/null | grep -oE 'libcamera\.so\.[0-9]+\.[0-9]+' | head -n1 || true)"
        ipa_soname="$(readelf -d "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/lib/aarch64-linux-gnu/libcamera/ipa/ipa_rpi_vc4.so" 2>/dev/null | grep -oE 'libcamera\.so\.[0-9]+\.[0-9]+' | head -n1 || true)"
        if [[ "$cam_soname" == "libcamera.so.0.7" ]] && { [[ "$ipa_soname" != "libcamera.so.0.7" ]] || compgen -G "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/lib/aarch64-linux-gnu/libcamera*.so.0.8*" >/dev/null; }; then
            log "Aligning $RPI_LIBCAMERA_DIR to libcamera.so.0.7 (0.7.2+rpt20261009-1) for camera_app.real"
            local rpi_pool="https://archive.raspberrypi.com/debian/pool/main/libc/libcamera"
            local deb07="libcamera0.7_0.7.2+rpt20261009-1_arm64.deb"
            local sha07="371424b861f0a6611babab81561c66e7c8cb8160798fe31a2f011826673ff549"
            local ipa07="libcamera-ipa_0.7.2+rpt20261009-1_arm64.deb"
            local sha_ipa07="0ee197e03669f755dc437d5a1784b10eb12369fad299f5ef87dbc1bbc43a386f"
            mkdir -p "$CACHE_DIR/camera"
            local p d s
            for p in "$deb07:$sha07" "$ipa07:$sha_ipa07"; do
                d="${p%%:*}"; s="${p##*:}"
                if [[ ! -f "$CACHE_DIR/camera/$d" ]] || [[ "$(sha256sum "$CACHE_DIR/camera/$d" | awk '{print $1}')" != "$s" ]]; then
                    curl -fsSL --retry 3 -o "$CACHE_DIR/camera/$d" "$rpi_pool/$d"
                fi
                [[ "$(sha256sum "$CACHE_DIR/camera/$d" | awk '{print $1}')" == "$s" ]] || err "SHA256 mismatch for $d"
            done
            rm -rf "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/lib/aarch64-linux-gnu/libcamera"*.so.0.8* \
                   "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/bin/rpicam-"* \
                   "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/lib/aarch64-linux-gnu/librpicam_app.so"* \
                   "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/lib/aarch64-linux-gnu/rpicam-apps-preview" \
                   "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/lib/aarch64-linux-gnu/rpicam-apps-postproc" \
                   "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/share/rpi-camera-assets"
            dpkg-deb -x "$CACHE_DIR/camera/$deb07" "$MNT_ROOT$RPI_LIBCAMERA_DIR"
            dpkg-deb -x "$CACHE_DIR/camera/$ipa07" "$MNT_ROOT$RPI_LIBCAMERA_DIR"
            if [[ -d "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/share/doc" ]]; then
                find "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/share/doc" -type f ! -name copyright -delete
                find "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/share/doc" -xtype l -delete
                find "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/share/doc" -depth -type d -empty -delete
            fi
            rm -rf "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/share/lintian"
        fi
    fi

    install -m 755 "$SCRIPT_DIR/scripts/camera_app.wrapper" "$MNT_ROOT/usr/bin/camera_app"
    if [[ -x "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/bin/rpicam-hello" ]]; then
        install -m 755 "$SCRIPT_DIR/scripts/rpicam.wrapper" "$MNT_ROOT/usr/bin/rpicam-hello"
        local rctool
        for rctool in still vid jpeg raw detect; do
            ln -sfn rpicam-hello "$MNT_ROOT/usr/bin/rpicam-$rctool"
        done
        for rctool in hello still vid jpeg raw detect; do
            ln -sfn "rpicam-$rctool" "$MNT_ROOT/usr/bin/libcamera-$rctool"
        done
        ln -sfn "$RPI_LIBCAMERA_DIR/usr/lib/aarch64-linux-gnu/rpicam-apps-preview" "$MNT_ROOT/usr/lib/aarch64-linux-gnu/rpicam-apps-preview"
        ln -sfn "$RPI_LIBCAMERA_DIR/usr/lib/aarch64-linux-gnu/rpicam-apps-postproc" "$MNT_ROOT/usr/lib/aarch64-linux-gnu/rpicam-apps-postproc"
        ln -sfn "$RPI_LIBCAMERA_DIR/usr/share/rpi-camera-assets" "$MNT_ROOT/usr/share/rpi-camera-assets"
    fi

    # Remove retired pi-gen X11 fb-mirror launcher if present from older cache/rootfs
    rm -f "$MNT_ROOT/usr/bin/fb-mirror.py" "$MNT_ROOT/usr/share/applications/fb-mirror.desktop"

    # Optional M5Stack CardputerZero community APT repository reference
    install -d "$MNT_ROOT/etc/apt/sources.list.d"
    install -m 644 "$SCRIPT_DIR/overlays/rootfs/etc/apt/sources.list.d/cardputerzero-apps.list" \
        "$MNT_ROOT/etc/apt/sources.list.d/cardputerzero-apps.list"

    ok "APPLaunch, AppStore, M5 hardware apps & IMX219 camera wrapper installed"
}

# ─── Build 320x170 Shell, Wayland Apps, LCD Utilities & Launcher ─────────────
stage_launcher() {
    verify_release_shell "$PREBUILT_SHELL_DIR" "$SCRIPT_DIR/scripts" "${CZ_VERSION:-}"
    log "Installing Kali Cyberdeck Shell (czctl), 21 app launchers, multicall cz-deck & cz-sys, C utilities & APPLaunch"

    install -d -m 755 "$MNT_ROOT/usr/bin" \
                      "$MNT_ROOT/usr/local/bin" \
                      "$MNT_ROOT/usr/local/sbin" \
                      "$MNT_ROOT/usr/src/cz-kali" \
                      "$MNT_ROOT/usr/share/czctl/assets" \
                      "$MNT_ROOT/usr/share/czctl/apps" \
                      "$MNT_ROOT/usr/share/czctl/payloads" \
                      "$MNT_ROOT/etc/umtprd" \
                      "$MNT_ROOT/etc/systemd/system/multi-user.target.wants" \
                      "$MNT_ROOT/etc/systemd/system/graphical.target.wants" \
                      "$MNT_ROOT/usr/share/APPLaunch/applications" \
                      "$MNT_ROOT/usr/share/APPLaunch/share/images"

    install -d -m 755 -o 1000 -g 1000 \
        "$MNT_ROOT/home/kali/Apps" \
        "$MNT_ROOT/home/kali/isos" \
        "$MNT_ROOT/home/kali/payloads" \
        "$MNT_ROOT/home/kali/ir" \
        "$MNT_ROOT/home/kali/captures" \
        "$MNT_ROOT/home/kali/Recordings" \
        "$MNT_ROOT/home/kali/Videos" \
        "$MNT_ROOT/home/kali/Pictures"

    install -d -m 755 "$MNT_ROOT/usr/bin" "$MNT_ROOT/usr/local/bin" "$MNT_ROOT/etc/sudoers.d"
    install -m 440 "$SCRIPT_DIR/overlays/etc/sudoers.d/czctl-helpers" "$MNT_ROOT/etc/sudoers.d/czctl-helpers"
    for s in cz-badusb cz-ui-mode cz-hw-status \
             cz-hdmi-hotplug cz-desktop-session cz-desktop-ctl cz-desktop-bar \
             cz-desktop-deps cz-tiling-tutorial gen-kali-wallpaper.py \
             px cz-cap-uart cz-kali-menu cz-kali-pkgs cz-ov cz-term80 cz-browser cz-pkg \
             cz-keyboard-layout cz-camera cz-session cz-nfc-cli cz-board cz-boot-status cz-harden; do
        install -m 755 "$SCRIPT_DIR/scripts/$s" "$MNT_ROOT/usr/bin/$s"
        ln -sfn "../../bin/$s" "$MNT_ROOT/usr/local/bin/$s"
    done
    # cz-board copies these to the boot partition of a V0.3 board
    install -d -m 755 "$MNT_ROOT/usr/share/czctl/board"
    for s in cz-v3-keys cz-v3-board cz-v3-headphones; do
        dtc -@ -q -I dts -O dtb -o "$MNT_ROOT/usr/share/czctl/board/$s.dtbo" "$SCRIPT_DIR/overlays/boot/$s.dts"
    done
    install -m 755 "$SCRIPT_DIR/scripts/gpspipe" "$MNT_ROOT/usr/local/bin/gpspipe"
    install -m 755 "$SCRIPT_DIR/scripts/bench-cma-stress.sh" "$MNT_ROOT/usr/local/bin/bench-cma-stress.sh"

    cp -f "$SCRIPT_DIR/src/Makefile" \
          "$SCRIPT_DIR/src/cz-splash.c" \
          "$MNT_ROOT/usr/src/cz-kali/"

    run_chroot <<'CHROOT'
set -e
make -C /usr/src/cz-kali install-apps
rm -rf /usr/src/cz-kali
CHROOT

    # Install Cortex-A53 prebuilt binaries + Flipper Zero Unleashed runtime + compatibility symlinks
    local shell_bins=(czctl cz-deck cz-cap cz-sys cz-wardrive-mon cz-timesync cz-mesh-pipe cz-term cz-qr-scan cz-camera-engine cz-unleashed cz-jack-guard ov hev-socks5-tunnel zmx zmx.real)
    for sb in "${shell_bins[@]}"; do
        install -m 755 "$PREBUILT_SHELL_DIR/bin/$sb" "$MNT_ROOT/usr/bin/$sb"
        [[ "$sb" == cz-* ]] && ln -sfn "../../bin/$sb" "$MNT_ROOT/usr/local/bin/$sb"
    done
    for tool in cz-boot-config cz-flipper-gadget cz-ota cz-share cz-stealth cz-tunnel cz-usb-gadget cz-vault; do
        ln -sfn cz-sys "$MNT_ROOT/usr/bin/$tool"
        ln -sfn "../../bin/$tool" "$MNT_ROOT/usr/local/bin/$tool"
    done
    install -d -m 755 "$MNT_ROOT/usr/lib/cz-unleashed" "$MNT_ROOT/usr/share/doc/cz-unleashed"
    install -m 755 "$PREBUILT_SHELL_DIR/lib/cz-unleashed/panel" "$MNT_ROOT/usr/lib/cz-unleashed/panel"
    install -m 755 "$PREBUILT_SHELL_DIR/lib/cz-unleashed/qemu-system-arm" "$MNT_ROOT/usr/lib/cz-unleashed/qemu-system-arm"
    for udoc in "$PREBUILT_SHELL_DIR/share/doc/cz-unleashed/"*; do
        [[ -f "$udoc" ]] && install -m 644 "$udoc" "$MNT_ROOT/usr/share/doc/cz-unleashed/$(basename "$udoc")"
    done
    [[ -f "$SCRIPT_DIR/docs/flipper-zero-unleashed.md" ]] && \
        install -m 644 "$SCRIPT_DIR/docs/flipper-zero-unleashed.md" "$MNT_ROOT/usr/share/doc/cz-unleashed/README.md"
    ln -sfn czctl "$MNT_ROOT/usr/bin/flipctl"
    ln -sfn cz-deck "$MNT_ROOT/usr/bin/kali-usb-deck"
    ln -sfn cz-term "$MNT_ROOT/usr/bin/cz-flipper-term"
    ln -sfn ../../bin/cz-flipper-term "$MNT_ROOT/usr/local/bin/cz-flipper-term"
    for deck_app in cz-nfc cz-subghz cz-wardrive cz-loramon cz-mesh cz-probe cz-radio; do
        ln -sfn cz-deck "$MNT_ROOT/usr/bin/$deck_app"
        ln -sfn "../../bin/$deck_app" "$MNT_ROOT/usr/local/bin/$deck_app"
    done

    # Install Wayland .fap.sh bundles, :8899 Web KVM assets, payloads & /usr/share/flipctl symlink
    rm -rf "$MNT_ROOT/usr/share/czctl/assets/remote" "$MNT_ROOT/usr/share/czctl/apps" "$MNT_ROOT/usr/share/flipctl"
    install -d -m 755 -o 0 -g 0 "$MNT_ROOT/usr/share/czctl" "$MNT_ROOT/usr/share/czctl/apps"
    cp -a --no-preserve=ownership "$PREBUILT_SHELL_DIR/share/czctl/assets/remote" "$MNT_ROOT/usr/share/czctl/assets/remote"
    cp -a --no-preserve=ownership "$PREBUILT_SHELL_DIR/share/czctl/apps/." "$MNT_ROOT/usr/share/czctl/apps/"
    chown -R 0:0 "$MNT_ROOT/usr/share/czctl"
    chmod -R go-w "$MNT_ROOT/usr/share/czctl"
    find "$MNT_ROOT/usr/share/czctl/apps" -type f \( -name '*.fap.sh' -o -name '*.AppImage' \) -exec chmod 0755 {} +
    install -m 644 "$SCRIPT_DIR/overlays/payloads/"* "$MNT_ROOT/usr/share/czctl/payloads/"
    install -m 644 "$SCRIPT_DIR/overlays/ota/ota-pub.pem" "$MNT_ROOT/usr/share/czctl/ota-pub.pem"
    install -d -m 755 "$MNT_ROOT/usr/share/czctl/ota-tools"
    install -m 755 "$SCRIPT_DIR/scripts/configure-kali-launcher.py" "$MNT_ROOT/usr/share/czctl/ota-tools/configure-kali-launcher.py"
    install -m 755 "$SCRIPT_DIR/scripts/gen-kali-splash.py" "$MNT_ROOT/usr/share/czctl/ota-tools/gen-kali-splash.py"
    install -m 644 "$SCRIPT_DIR/src/powerfail_suo.c" "$MNT_ROOT/usr/share/czctl/ota-tools/powerfail_suo.c"
    ln -sfn czctl "$MNT_ROOT/usr/share/flipctl"
    install -m 644 "$SCRIPT_DIR/overlays/etc/umtprd/umtprd.conf" "$MNT_ROOT/etc/umtprd/umtprd.conf"

    "$SCRIPT_DIR/scripts/install-notices.sh" "$MNT_ROOT/usr/share/doc/czctl"

    for p in "$MNT_ROOT/usr/share/czctl/payloads/"*.duck; do
        [[ -f "$p" ]] && install -m 644 -o 1000 -g 1000 "$p" "$MNT_ROOT/home/kali/payloads/$(basename "$p")"
    done
    for p in "$MNT_ROOT/usr/share/czctl/payloads/"*.ir; do
        [[ -f "$p" ]] && install -m 644 -o 1000 -g 1000 "$p" "$MNT_ROOT/home/kali/ir/$(basename "$p")"
    done

    # Install czctl.service, cz-desktop.service, cz-desktop-vnc.service, cz-stealth.service, cz-ui-ensure.service
    install -d -m 755 "$MNT_ROOT/usr/share/czctl/desktop" "$MNT_ROOT/usr/share/applications" "$MNT_ROOT/etc/default"
    install -m 644 "$SCRIPT_DIR/overlays/desktop/sway-config" "$MNT_ROOT/usr/share/czctl/desktop/sway-config"
    install -m 644 "$SCRIPT_DIR/overlays/desktop/foot.ini" "$MNT_ROOT/usr/share/czctl/desktop/foot.ini"
    install -m 644 "$SCRIPT_DIR/overlays/desktop/fuzzel.ini" "$MNT_ROOT/usr/share/czctl/desktop/fuzzel.ini"
    install -m 644 "$SCRIPT_DIR/overlays/desktop/earlyoom.default" "$MNT_ROOT/etc/default/earlyoom"
    install -m 644 "$SCRIPT_DIR/overlays/desktop/cz-tiling-tutorial.desktop" "$MNT_ROOT/usr/share/applications/cz-tiling-tutorial.desktop"
    python3 "$SCRIPT_DIR/scripts/gen-kali-wallpaper.py" \
        "$MNT_ROOT/usr/share/czctl/assets/kali-sway-wallpaper.png" \
        "$MNT_ROOT/usr/share/czctl/assets/startpage.html"

    install -m 644 "$SCRIPT_DIR/overlays/systemd/czctl.service" "$MNT_ROOT/etc/systemd/system/czctl.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-desktop.service" "$MNT_ROOT/etc/systemd/system/cz-desktop.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-desktop-vnc.service" "$MNT_ROOT/etc/systemd/system/cz-desktop-vnc.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-desktop-web.service" "$MNT_ROOT/etc/systemd/system/cz-desktop-web.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-desktop-deps.service" "$MNT_ROOT/etc/systemd/system/cz-desktop-deps.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-stealth.service" "$MNT_ROOT/etc/systemd/system/cz-stealth.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-zcompdump.service" "$MNT_ROOT/etc/systemd/system/cz-zcompdump.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-board.service" "$MNT_ROOT/etc/systemd/system/cz-board.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-ui-ensure.service" "$MNT_ROOT/etc/systemd/system/cz-ui-ensure.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-vault-shutdown.service" "$MNT_ROOT/etc/systemd/system/cz-vault-shutdown.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-mesh-listen.service" "$MNT_ROOT/etc/systemd/system/cz-mesh-listen.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-boot-status.service" "$MNT_ROOT/etc/systemd/system/cz-boot-status.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-splash.service" "$MNT_ROOT/etc/systemd/system/cz-splash.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-tunnel-ssh@.service" "$MNT_ROOT/etc/systemd/system/cz-tunnel-ssh@.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-tunnel-tor@.service" "$MNT_ROOT/etc/systemd/system/cz-tunnel-tor@.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-tunnel-hev@.service" "$MNT_ROOT/etc/systemd/system/cz-tunnel-hev@.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-tunnel-redsocks@.service" "$MNT_ROOT/etc/systemd/system/cz-tunnel-redsocks@.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-tunnel-dnsmasq@.service" "$MNT_ROOT/etc/systemd/system/cz-tunnel-dnsmasq@.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-tunnel-ca-http.service" "$MNT_ROOT/etc/systemd/system/cz-tunnel-ca-http.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-tunnel-portal-grace.service" "$MNT_ROOT/etc/systemd/system/cz-tunnel-portal-grace.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-tunnel-singbox@.service" "$MNT_ROOT/etc/systemd/system/cz-tunnel-singbox@.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-tunnel-ligolo@.service" "$MNT_ROOT/etc/systemd/system/cz-tunnel-ligolo@.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-tunnel-tailscale@.service" "$MNT_ROOT/etc/systemd/system/cz-tunnel-tailscale@.service"
    ln -sfn /etc/systemd/system/czctl.service "$MNT_ROOT/etc/systemd/system/flipctl.service"
    ln -sfn /etc/systemd/system/cz-desktop.service "$MNT_ROOT/etc/systemd/system/graphical.target.wants/cz-desktop.service"
    ln -sfn /etc/systemd/system/cz-desktop-deps.service "$MNT_ROOT/etc/systemd/system/multi-user.target.wants/cz-desktop-deps.service"
    ln -sfn /etc/systemd/system/cz-stealth.service "$MNT_ROOT/etc/systemd/system/multi-user.target.wants/cz-stealth.service"
    ln -sfn /etc/systemd/system/cz-ui-ensure.service "$MNT_ROOT/etc/systemd/system/multi-user.target.wants/cz-ui-ensure.service"
    ln -sfn /etc/systemd/system/cz-board.service "$MNT_ROOT/etc/systemd/system/multi-user.target.wants/cz-board.service"
    install -d -m 755 "$MNT_ROOT/etc/systemd/system/meshtasticd.service.wants"
    ln -sfn /etc/systemd/system/cz-mesh-listen.service "$MNT_ROOT/etc/systemd/system/meshtasticd.service.wants/cz-mesh-listen.service"
    install -d -m 755 "$MNT_ROOT/etc/systemd/system/shutdown.target.wants"
    ln -sfn /etc/systemd/system/cz-vault-shutdown.service "$MNT_ROOT/etc/systemd/system/shutdown.target.wants/cz-vault-shutdown.service"
    install -m 644 "$SCRIPT_DIR/overlays/defaults/cz-stealth" "$MNT_ROOT/etc/default/cz-stealth"
    install -m 644 "$SCRIPT_DIR/overlays/defaults/cz-cap-uart" "$MNT_ROOT/etc/default/cz-cap-uart"
    local git_rev build_num rel_ver rel_ch
    git_rev="$(git -C "$SCRIPT_DIR" rev-parse --short=7 HEAD 2>/dev/null || echo unknown)"
    build_num="${CZ_BUILD_NUM:-$(date -u +%s)}"
    rel_ver="${CZ_VERSION:-v$(date -u +%Y.%m.%d)}"
    if [[ -n "${CZ_CHANNEL:-}" ]]; then
        rel_ch="$CZ_CHANNEL"
    elif [[ "$rel_ver" == weekly-* || "$rel_ver" == nightly-* ]]; then
        rel_ch="nightly"
    else
        rel_ch="release"
    fi
    cat > "$MNT_ROOT/etc/cz-release" <<EOF
CZ_VERSION="${rel_ver}"
CZ_BUILD_NUM="${build_num}"
CZ_COMMIT="${git_rev}"
CZ_CHANNEL="${rel_ch}"
CZ_BUILD_DATE="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
CZ_IMAGE_EPOCH="1"
CZ_KERNEL_ABI="${KVER:-6.18.39+rpt-rpi-v8}"
EOF
    install -d -m 755 "$MNT_ROOT/etc/systemd/system/sysinit.target.wants"
    rm -f "$MNT_ROOT/home/kali/.config/systemd/user/default.target.wants/APPLaunch.service" \
          "$MNT_ROOT/etc/systemd/user/default.target.wants/APPLaunch.service" \
          "$MNT_ROOT/etc/systemd/system/sysinit.target.wants/fb_load.service"
    ln -sfn /etc/systemd/system/cz-splash.service "$MNT_ROOT/etc/systemd/system/sysinit.target.wants/cz-splash.service"
    ln -sfn /etc/systemd/system/cz-boot-status.service "$MNT_ROOT/etc/systemd/system/sysinit.target.wants/cz-boot-status.service"
    ln -sfn /etc/systemd/system/czctl.service "$MNT_ROOT/etc/systemd/system/sysinit.target.wants/czctl.service"
    ln -sfn /etc/systemd/system/czctl.service "$MNT_ROOT/etc/systemd/system/multi-user.target.wants/czctl.service"
    ln -sfn /etc/systemd/system/czctl.service "$MNT_ROOT/etc/systemd/system/graphical.target.wants/czctl.service"

    # Install Kali monstart / monstop wireless monitor mode helpers
    for s in monstart monstop; do
        install -m 755 "$SCRIPT_DIR/scripts/$s" "$MNT_ROOT/usr/bin/$s"
        ln -sfn "../../bin/$s" "$MNT_ROOT/usr/local/bin/$s"
    done

    # Configure stock M5 APPLaunch + crisp Kali Cyberdeck return card (kali-czctl.desktop)
    python3 "$SCRIPT_DIR/scripts/configure-kali-launcher.py" "$MNT_ROOT"
    chown -R 1000:1000 "$MNT_ROOT/home/kali/.config"

    ok "czctl shell, 21 app launchers, multicall cz-deck & cz-sys, USB OTG Arsenal, C utilities & on-demand stock M5 APPLaunch installed"
}

patch_cmdline_tokens() {
    local cmd_file="$1"
    [[ -f "$cmd_file" && -w "$cmd_file" ]] || return 0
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

# ─── Boot Partition Configuration (config.txt, cmdline.txt, splash) ───────────
stage_boot() {
    log "Writing /boot/firmware/config.txt, cmdline.txt & Kali Linux LCD boot splash"

    install -d -m 755 "$MNT_ROOT/usr/share/czctl/assets"
    python3 "$SCRIPT_DIR/scripts/gen-kali-splash.py" \
        --emblem "$SCRIPT_DIR/overlays/rootfs/usr/share/czctl/assets/emblem-kali.png" \
        --bmp "$MNT_BOOT/splash.bmp" \
        --rgb565 "$MNT_ROOT/usr/share/czctl/assets/splash.rgb565"
    chmod 644 "$MNT_BOOT/splash.bmp" "$MNT_ROOT/usr/share/czctl/assets/splash.rgb565"
    install -m 644 "$MNT_BOOT/splash.bmp" "$MNT_ROOT/usr/share/czctl/assets/splash.bmp"

    # Ensure fb_load.service renders /boot/firmware/splash.bmp onto /dev/dri/cardputer-zero-internal
    install -d "$MNT_ROOT/etc/systemd/system/fb_load.service.d"
    install -m 644 "$SCRIPT_DIR/overlays/rootfs/etc/systemd/system/fb_load.service.d/kali-splash.conf" \
        "$MNT_ROOT/etc/systemd/system/fb_load.service.d/kali-splash.conf"
    install -m 644 "$SCRIPT_DIR/overlays/boot/config.txt" "$MNT_BOOT/config.txt"

    local root_puuid
    root_puuid="$(blkid -s PARTUUID -o value "${LOOP_DEV}p2")"
    # Important:
    # - NO console=serial0,115200 / console=ttyS0: keeps /dev/ttyS0 free for the LoRa+GNSS Cap
    # - fbcon=map:99: keeps kernel fbcon off /dev/fb_lcd so czctl / APPLaunch owns LCD cleanly
    cat > "$MNT_BOOT/cmdline.txt" <<EOF
console=tty1 root=PARTUUID=${root_puuid} rootfstype=ext4 fsck.repair=yes rootwait quiet loglevel=3 logo.nologo vt.global_cursor_default=0 fbcon=map:99 consoleblank=0 modules-load=dwc2 cfg80211.ieee80211_regdom=${WIFI_REGDOM}
EOF
    patch_cmdline_tokens "$MNT_BOOT/cmdline.txt"

    for f in config.txt cmdline.txt; do
        printf "DO NOT EDIT THIS FILE\n\nThe active boot configuration is at /boot/firmware/%s\n" "$f" \
            > "$MNT_ROOT/boot/$f"
    done

    ok "Boot partition configured (ROOT PARTUUID=$root_puuid, ext4)"
}

# ─── Hardware, Audio, Display, Low-RAM & System Configs ──────────────────────
stage_configs() {
    log "Applying PipeWire/WirePlumber, Xorg/HDMI, console, low-RAM & peripheral configs"

    # 1. PipeWire + WirePlumber RTKit & Default Volume & ES8389 Priority
    for dir in pipewire.conf.d pipewire-pulse.conf.d client.conf.d; do
        install -d "$MNT_ROOT/etc/pipewire/$dir"
        install -m 644 "$CACHE_DIR/pigen/20-rtkit-direct.conf" \
            "$MNT_ROOT/etc/pipewire/$dir/20-rtkit-direct.conf"
    done
    rm -rf "$MNT_ROOT/etc/pipewire/filter-chain.conf.d" \
           "$MNT_ROOT/home/kali/.config/systemd/user/filter-chain.service.d"
    install -d "$MNT_ROOT/etc/systemd/system/user@1000.service.d"
    install -m 644 "$CACHE_DIR/pigen/20-rtkit-order.conf" \
        "$MNT_ROOT/etc/systemd/system/user@1000.service.d/20-rtkit-order.conf"

    for svc in pipewire pipewire-pulse; do
        local dropin="$MNT_ROOT/home/kali/.config/systemd/user/${svc}.service.d"
        install -d -m 755 -o 1000 -g 1000 "$dropin"
        install -m 644 -o 1000 -g 1000 "$CACHE_DIR/pigen/20-audio-rlimits.conf" \
            "$dropin/20-audio-rlimits.conf"
    done

    # Mask unused PipeWire DSP filter-chain & Bluetooth MPRIS proxy user daemons (~8-12 MiB RAM)
    install -d "$MNT_ROOT/etc/systemd/user"
    rm -f "$MNT_ROOT/etc/systemd/user/default.target.wants/filter-chain.service" \
          "$MNT_ROOT/etc/systemd/user/default.target.wants/mpris-proxy.service"
    ln -sfn /dev/null "$MNT_ROOT/etc/systemd/user/filter-chain.service"
    ln -sfn /dev/null "$MNT_ROOT/etc/systemd/user/mpris-proxy.service"

    # Stage declarative /etc, /usr/lib/udev, and hook drop-ins from overlays/rootfs
    rm -rf "$MNT_ROOT/etc/systemd/journald.conf.d/persist.conf" \
           "$MNT_ROOT/etc/modules-load.d/rtw88xxau.conf"
    install_rootfs_overlay "$SCRIPT_DIR/overlays/rootfs" "$MNT_ROOT"
    install -d -m 755 -o root -g root "$MNT_ROOT/etc/cz-hooks" "$MNT_ROOT/etc/cz-hooks/tunnel-event.d"
    install -D -m 644 "$SCRIPT_DIR/overlays/rootfs/usr/lib/czctl/boot-layout.sh" "$MNT_ROOT/usr/lib/czctl/boot-layout.sh"

    install -d "$MNT_ROOT/etc/wireplumber/wireplumber.conf.d"
    install -m 644 "$CACHE_DIR/pigen/50-cardputerzero-default-volume.conf" \
        "$MNT_ROOT/etc/wireplumber/wireplumber.conf.d/50-cardputerzero-default-volume.conf"

    # Mask systemd-backlight auto-restore, iio-sensor-proxy, and D-Bus ModemManager auto-activation
    ln -sfn /dev/null "$MNT_ROOT/etc/systemd/system/systemd-backlight@backlight:backlight.service"
    ln -sfn /dev/null "$MNT_ROOT/etc/systemd/system/iio-sensor-proxy.service"
    rm -f "$MNT_ROOT/etc/systemd/system/multi-user.target.wants/ModemManager.service" \
          "$MNT_ROOT/etc/systemd/system/dbus-org.freedesktop.ModemManager1.service"

    # 2. Console Safety & HDMI VT2..VT6 Mapping:
    rm -rf "$MNT_ROOT/etc/systemd/system/getty@tty1.service.d"
    rm -f  "$MNT_ROOT/etc/systemd/system/getty.target.wants/getty@tty1.service"
    ln -sfn /dev/null "$MNT_ROOT/etc/systemd/system/getty@tty1.service"
    ln -sfn /dev/null "$MNT_ROOT/etc/systemd/system/autovt@tty1.service"

    install -d -m 755 "$MNT_ROOT/usr/sbin" "$MNT_ROOT/usr/local/sbin"
    install -m 755 "$SCRIPT_DIR/scripts/cz-hdmi-console" "$MNT_ROOT/usr/sbin/cz-hdmi-console"
    ln -sfn "../../sbin/cz-hdmi-console" "$MNT_ROOT/usr/local/sbin/cz-hdmi-console"

    # On-demand Kali Sway Wayland desktop policy & hotplug unit
    install -d -m 755 "$MNT_ROOT/etc/default"
    install -m 644 "$SCRIPT_DIR/overlays/defaults/cz-hdmi-desktop" "$MNT_ROOT/etc/default/cz-hdmi-desktop"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/cz-hdmi-hotplug.service" "$MNT_ROOT/etc/systemd/system/cz-hdmi-hotplug.service"
    install -m 644 "$SCRIPT_DIR/overlays/systemd/91-cz-hdmi-hotplug.rules" "$MNT_ROOT/etc/udev/rules.d/91-cz-hdmi-hotplug.rules"

    # 4. Glycin Sandbox Bypass & Thumbnailer Diversion + 512MB RAM Diet
    install -d "$MNT_ROOT/etc/environment.d" "$MNT_ROOT/etc/profile.d"
    echo "GLYCIN_SANDBOX_MECHANISM=not-sandboxed" > "$MNT_ROOT/etc/environment.d/glycin-nosandbox.conf"
    echo "export GLYCIN_SANDBOX_MECHANISM=not-sandboxed" > "$MNT_ROOT/etc/profile.d/glycin-nosandbox.sh"
    if ! grep -q '^GLYCIN_SANDBOX_MECHANISM=' "$MNT_ROOT/etc/environment" 2>/dev/null; then
        echo "GLYCIN_SANDBOX_MECHANISM=not-sandboxed" >> "$MNT_ROOT/etc/environment"
    fi

    run_chroot <<'CHROOT'
for f in $(ls /usr/share/thumbnailers/glycin-*.thumbnailer 2>/dev/null); do
    [ -e "$f" ] && dpkg-divert --rename --divert "$f.disabled" --add "$f" || true
done

for f in blueman.desktop orca-autostart.desktop onboard-autostart.desktop \
         geoclue-demo-agent.desktop print-applet.desktop xiccd.desktop \
         xcape-super-key-bind.desktop pkcs11-register.desktop \
         gnome-keyring-pkcs11.desktop gnome-keyring-secrets.desktop; do
    p="/etc/xdg/autostart/$f"
    [ -f "$p" ] && ! grep -q "^Hidden=true" "$p" && echo "Hidden=true" >> "$p" || true
done

# Free /dev/ttyS0 for LoRa+GNSS Cap; keep gpsd socket-activated only
systemctl mask serial-getty@ttyS0.service
systemctl disable gpsd.service 2>/dev/null || true
systemctl enable gpsd.socket
CHROOT

    # Pre-seed systemd-rfkill unblocked & set BlueZ AutoEnable=false at boot
    install -d "$MNT_ROOT/var/lib/systemd/rfkill"
    for addr in 107d50c000.serial 3f215040.serial 3f201000.serial 20215040.serial fe215040.serial soc; do
        echo 0 > "$MNT_ROOT/var/lib/systemd/rfkill/platform-${addr}:bluetooth"
    done
    if [[ -f "$MNT_ROOT/etc/bluetooth/main.conf" ]]; then
        if grep -qE '^#?[[:space:]]*AutoEnable[[:space:]]*=' "$MNT_ROOT/etc/bluetooth/main.conf"; then
            sed -i -E 's/^#?[[:space:]]*AutoEnable[[:space:]]*=.*/AutoEnable=false/' "$MNT_ROOT/etc/bluetooth/main.conf"
        else
            printf '\n[Policy]\nAutoEnable=false\n' >> "$MNT_ROOT/etc/bluetooth/main.conf"
        fi
        if grep -qE '^#?[[:space:]]*DeviceID[[:space:]]*=' "$MNT_ROOT/etc/bluetooth/main.conf"; then
            sed -i -E 's/^#?[[:space:]]*DeviceID[[:space:]]*=.*/DeviceID = false/' "$MNT_ROOT/etc/bluetooth/main.conf"
        elif grep -q '^\[General\]' "$MNT_ROOT/etc/bluetooth/main.conf"; then
            sed -i '/^\[General\]/a DeviceID = false' "$MNT_ROOT/etc/bluetooth/main.conf"
        else
            printf '\n[General]\nDeviceID = false\n' >> "$MNT_ROOT/etc/bluetooth/main.conf"
        fi
    else
        install -d "$MNT_ROOT/etc/bluetooth"
        printf '[General]\nDeviceID = false\n\n[Policy]\nAutoEnable=false\n' > "$MNT_ROOT/etc/bluetooth/main.conf"
    fi

    ok "All hardware, audio, display, low-RAM & peripheral configs staged"
}

# ─── Network, Hostname & First-Boot Provisioning Tweaks ──────────────────────
stage_tweaks() {
    log "Configuring NetworkManager, hostname ($CZ_HOSTNAME), first-boot resize & SSH keygen"

    run_chroot <<'CHROOT'
set -e
if [ -x /usr/bin/ping ] && command -v setcap >/dev/null 2>&1; then
    setcap cap_net_raw+ep /usr/bin/ping || true
fi
CHROOT
    ln -sfn /dev/null "$MNT_ROOT/etc/systemd/system/networking.service"

    # Hostname & /etc/hosts
    echo "$CZ_HOSTNAME" > "$MNT_ROOT/etc/hostname"
    cat > "$MNT_ROOT/etc/hosts" <<EOF
127.0.0.1	localhost
127.0.1.1	${CZ_HOSTNAME}
::1		localhost ip6-localhost ip6-loopback
ff02::1		ip6-allnodes
ff02::2		ip6-allrouters
EOF

    # First-boot SD card root partition & ext4 online expansion + SSH host keygen
    install -d -m 755 "$MNT_ROOT/usr/sbin" "$MNT_ROOT/usr/local/sbin" "$MNT_ROOT/etc/systemd/system/multi-user.target.wants"
    install -m 755 "$SCRIPT_DIR/scripts/cz-firstboot-resize.sh" "$MNT_ROOT/usr/sbin/cz-firstboot-resize.sh"
    ln -sfn "../../sbin/cz-firstboot-resize.sh" "$MNT_ROOT/usr/local/sbin/cz-firstboot-resize.sh"
    ln -sfn /etc/systemd/system/cz-firstboot-resize.service \
        "$MNT_ROOT/etc/systemd/system/multi-user.target.wants/cz-firstboot-resize.service"
    ln -sfn /etc/systemd/system/cz-firstboot-sshkeys.service \
        "$MNT_ROOT/etc/systemd/system/multi-user.target.wants/cz-firstboot-sshkeys.service"

    # Suppress verbose Kali login banner so 45x10 LCD Zsh opens to a clean prompt
    : > "$MNT_ROOT/etc/skel/.hushlogin"
    install -m 644 -o 1000 -g 1000 "$MNT_ROOT/etc/skel/.hushlogin" "$MNT_ROOT/home/kali/.hushlogin"

    install -d -m 755 -o 1000 -g 1000 \
        "$MNT_ROOT/home/kali/.config" \
        "$MNT_ROOT/home/kali/.config/sway" \
        "$MNT_ROOT/home/kali/.config/foot" \
        "$MNT_ROOT/home/kali/.config/fuzzel" \
        "$MNT_ROOT/home/kali/.config/chawan"
    install -m 644 -o 1000 -g 1000 "$MNT_ROOT/etc/skel/.config/sway/config" "$MNT_ROOT/home/kali/.config/sway/config"
    install -m 644 -o 1000 -g 1000 "$MNT_ROOT/etc/skel/.config/foot/foot.ini" "$MNT_ROOT/home/kali/.config/foot/foot.ini"
    install -m 644 -o 1000 -g 1000 "$MNT_ROOT/etc/skel/.config/fuzzel/fuzzel.ini" "$MNT_ROOT/home/kali/.config/fuzzel/fuzzel.ini"
    install -m 644 -o 1000 -g 1000 "$MNT_ROOT/etc/skel/.config/chawan/config.toml" "$MNT_ROOT/home/kali/.config/chawan/config.toml"

    # Point shipped APT configuration to official HTTPS GeoIP load-balanced mirror
    cat > "$MNT_ROOT/etc/apt/sources.list" <<'EOF'
deb https://http.kali.org/kali kali-rolling main contrib non-free non-free-firmware
EOF

    # Fresh images already include these migrations.
    install -d -m 755 "$MNT_ROOT/var/lib/cz-ota/migrations"
    for _mig in \
        v014-conffile-rescue \
        purge-mousepad-bloat \
        apt-sources-https \
        bt-deviceid-off \
        retire-legacy-user-apps \
        shell-integration-rc; do
        printf '1\n' > "$MNT_ROOT/var/lib/cz-ota/migrations/${_mig}.done"
    done

    # Restore critical directory permissions defensively
    chmod 755 "$MNT_ROOT" "$MNT_ROOT/usr" "$MNT_ROOT/usr/bin" "$MNT_ROOT/usr/sbin" \
              "$MNT_ROOT/usr/lib" "$MNT_ROOT/etc" "$MNT_ROOT/var" "$MNT_ROOT/var/lib" \
              "$MNT_ROOT/run" "$MNT_ROOT/home"
    chmod 1777 "$MNT_ROOT/tmp"

    ok "First-boot services, NetworkManager & hostname configured"
}

# ─── Comprehensive Automated Hardware & System Verification ──────────────────
VERIFY_ERRS=0
VERIFY_PASS=0
vpass() { VERIFY_PASS=$((VERIFY_PASS + 1)); }
vfail() { warn "FAIL: $1"; VERIFY_ERRS=$((VERIFY_ERRS + 1)); }
vcheck() { if eval "$1"; then vpass; else vfail "$2"; fi; }

# Apps keep packet buffers and firmware dumps in /tmp.
tmp_in_ram() {
    local root="$1" dir unit="" wanted=""
    for dir in "$root"/{etc,usr/lib}/systemd/system; do
        [[ -L "$dir/local-fs.target.wants/tmp.mount" ]] && wanted=1
        # The first one counts. A mask is a link to /dev/null.
        [[ -z "$unit" && ( -e "$dir/tmp.mount" || -L "$dir/tmp.mount" ) ]] && unit="$dir/tmp.mount"
    done
    [[ -n "$wanted" && -f "$unit" ]] && grep -qx 'Type=tmpfs' "$unit" || return 1
    # A line in fstab goes before the unit in /usr/lib.
    ! grep -qE '^[^#[:space:]]+[[:space:]]+/tmp/?[[:space:]]' "$root/etc/fstab"
}

stage_verify() {
    log "Running comprehensive hardware & OS verification suite on image"
    VERIFY_ERRS=0
    VERIFY_PASS=0

    # Run dynamic linker & module vermagic checks inside chroot first
    chroot_up
    local chroot_report
    chroot_report="$(run_chroot <<'CHROOT'
set -e
# 1. Check APPLaunch shared libraries
if ldd /usr/share/APPLaunch/bin/M5CardputerZero-APPLaunch | grep -q 'not found'; then
    echo "LDD_FAIL:M5CardputerZero-APPLaunch"
fi
# 2. Check AppStore shared libraries
if [ -x /usr/share/APPLaunch/bin/M5CardputerZero-AppStore ]; then
    if ldd /usr/share/APPLaunch/bin/M5CardputerZero-AppStore | grep -q 'not found'; then
        echo "LDD_FAIL:M5CardputerZero-AppStore"
    fi
fi
# 3. Check framebuffer shim + native 320x170 Kali C binaries + Cortex-A53 shell/app binaries
if ldd /usr/lib/cz-kali/libcz_fb_lcd.so | grep -q 'not found'; then
    echo "LDD_FAIL:libcz_fb_lcd.so"
fi
for app in cz-term cz-splash; do
    if ldd "/usr/bin/$app" | grep -q 'not found'; then
        echo "LDD_FAIL:$app"
    fi
    CZ_DUMP_PPM=/tmp/cz_verify.ppm "/usr/bin/$app"
    if ! head -n 2 /tmp/cz_verify.ppm | tr '\n' ' ' | grep -q '^P6 320 170 ' || [ "$(stat -c '%s' /tmp/cz_verify.ppm)" != "163215" ]; then
        echo "RENDER_FAIL:$app"
    fi
    rm -f /tmp/cz_verify.ppm
done
for sb in czctl cz-deck cz-term; do
    if ldd "/usr/bin/$sb" | grep -q 'not found'; then
        echo "LDD_FAIL:$sb"
    fi
done
for ub in /usr/lib/cz-unleashed/panel /usr/lib/cz-unleashed/qemu-system-arm; do
    if ldd "$ub" | grep -q 'not found'; then
        echo "LDD_FAIL:$ub"
    fi
done
echo "LCD_REDIRECT_OK" > /tmp/cz_fake_lcd
redir_out=$(CZ_FORCE_FB_LCD=1 CZ_FB_TARGET=/tmp/cz_fake_lcd LD_PRELOAD=/usr/lib/cz-kali/libcz_fb_lcd.so \
    python3 -c 'import os, subprocess; fd=os.open("/dev/fb0", os.O_RDWR); d=os.read(fd, 32).decode().strip(); os.close(fd); c=subprocess.check_output(["/bin/sh","-c","printf %s \"${LD_PRELOAD:-CLEAN}\""]).decode(); print(f"{d}:{c}")')
rm -f /tmp/cz_fake_lcd
if [ "$redir_out" != "LCD_REDIRECT_OK:CLEAN" ]; then
    echo "FB_REDIRECT_FAIL:$redir_out"
fi
# 4. Check CameraApp + every ELF and dlopen'd IPA/rpicam plugin inside /opt/rpi-libcamera + dpkg dependency health
RPI_L="$RPI_LIBCAMERA_DIR/usr/lib/aarch64-linux-gnu"
if LD_LIBRARY_PATH="$RPI_L" ldd -r /usr/lib/cz-kali/camera_app.real 2>&1 | grep -qE 'not found|undefined symbol'; then
    echo "LDD_FAIL:camera_app.real"
fi
while IFS= read -r -d '' rpi_elf; do
    if file "$rpi_elf" | grep -q 'ELF 64-bit'; then
        rpi_ldd_out=""
        case "$rpi_elf" in
            */rpicam-apps-preview/*.so|*/rpicam-apps-postproc/*.so)
                if [ -f "$RPI_L/librpicam_app.so.1" ]; then
                    rpi_ldd_out="$(LD_LIBRARY_PATH="$RPI_L" LD_PRELOAD="$RPI_L/librpicam_app.so.1" ldd -r "$rpi_elf" 2>&1 || true)"
                else
                    rpi_ldd_out="$(LD_LIBRARY_PATH="$RPI_L" ldd -r "$rpi_elf" 2>&1 || true)"
                fi
                ;;
            *)
                rpi_ldd_out="$(LD_LIBRARY_PATH="$RPI_L" ldd -r "$rpi_elf" 2>&1 || true)"
                ;;
        esac
        if printf '%s\n' "$rpi_ldd_out" | grep -qE 'not found|undefined symbol'; then
            echo "LDD_FAIL:$rpi_elf"
        fi
    fi
done < <(find "$RPI_LIBCAMERA_DIR" -type f -print0)
if ! LD_LIBRARY_PATH="$RPI_L" python3 -c "import ctypes, glob; L='$RPI_L'; [ctypes.CDLL(p, mode=ctypes.RTLD_GLOBAL) for p in sorted(glob.glob(L+'/libcamera-base.so.*')) + sorted(glob.glob(L+'/libcamera.so.*')) + [L+'/libcamera/ipa/ipa_rpi_vc4.so'] + sorted(glob.glob(L+'/librpicam_app.so.*')) + sorted(glob.glob(L+'/rpicam-apps-preview/*.so')) + sorted(glob.glob(L+'/rpicam-apps-postproc/*.so'))]"; then
    echo "LDD_FAIL:dlopen_ipa_rpi_vc4"
fi
if ! apt-get check >/dev/null 2>&1; then
    echo "LDD_FAIL:apt_get_check"
fi
# 5. Check vermagic of every compiled CardputerZero .ko module
for ko in /usr/lib/modules/"$KVER"/extra/*.ko; do
    vm=$(modinfo -F vermagic "$ko" | awk '{print $1}')
    if [ "$vm" != "$KVER" ]; then
        echo "VERMAGIC_FAIL:$ko:$vm"
    fi
done
# 6. Verify RX8130 RTC kernel support exists in RPi 6.18 modules.alias
if ! grep -q 'rx8130' /usr/lib/modules/"$KVER"/modules.alias; then
    echo "RTC_ALIAS_FAIL"
fi
echo "CHROOT_CHECKS_DONE"
CHROOT
)"
    chroot_down

    [[ "$chroot_report" == *"CHROOT_CHECKS_DONE"* ]] && vpass || vfail "chroot verification aborted"
    for bad in $(grep -E '^(LDD_FAIL|VERMAGIC_FAIL|RTC_ALIAS_FAIL|RENDER_FAIL|FB_REDIRECT_FAIL)' <<< "$chroot_report" || true); do
        vfail "Binary/Module check failed: $bad"
    done
    if ! grep -qE '^(LDD_FAIL|VERMAGIC_FAIL|RTC_ALIAS_FAIL|RENDER_FAIL|FB_REDIRECT_FAIL)' <<< "$chroot_report"; then
        ok "ldd library resolution, native 320x170 C apps, fb_lcd shim & module vermagic ($KVER) verified inside chroot"
        VERIFY_PASS=$((VERIFY_PASS + 12))
    fi

    # Bootloader, Kernel, DTBs & Overlays
    for f in bootcode.bin start.elf fixup.dat kernel8.img initramfs8 bcm2710-rpi-cm0.dtb splash.bmp \
             overlays/README overlays/overlay_map.dtb \
             overlays/vc4-kms-v3d.dtbo overlays/imx219.dtbo overlays/dwc2.dtbo \
             overlays/gpio-ir.dtbo overlays/gpio-ir-tx.dtbo \
             overlays/cardputerzero-v5-overlay.dtbo overlays/cardputerzero-v3-overlay.dtbo \
             overlays/bq27220_v5.dtbo overlays/bmi270_bmm150_overlay.dtbo \
             overlays/spi0-spidev2-gpio22-overlay.dtbo overlays/rx8130-overlay.dtbo; do
        vcheck "[[ -f '$MNT_BOOT/$f' ]]" "Missing boot file: /boot/firmware/$f"
    done
    vcheck "[[ '$(kernel_img_version)' == '$KVER' ]]" "kernel8.img version mismatch (expected $KVER)"
    vcheck "[[ -d '$MNT_ROOT/usr/lib/modules/$KVER' ]]" "Missing /usr/lib/modules/$KVER"

    for p in $KERNEL_HOLD_PKGS raspi-firmware; do
        vcheck "dpkg_held '$p'" "Package not installed+held: $p"
    done
    vcheck "! dpkg_installed brcmfmac-nexmon-dkms && ! dpkg_installed linux-image-rpi-2712 && [[ ! -e '$MNT_BOOT/kernel_2712.img' ]]" "Forbidden brcmfmac-nexmon-dkms or unused Pi 5 rpi-2712 kernel present"
    vcheck "dpkg_installed gpsd-tools && dpkg_installed python3-gps && dpkg_installed python3-pil && ! dpkg_installed kali-themes-common && ! dpkg_installed kali-menu && ! dpkg_installed mousepad && ! dpkg_installed gpsd-clients && [[ -x '$MNT_ROOT/usr/bin/cz-term80' && -x '$MNT_ROOT/usr/local/bin/gpspipe' && -f '$MNT_ROOT/etc/gtk-3.0/settings.ini' && ! -e '$MNT_ROOT/usr/bin/fb-mirror.py' && ! -e '$MNT_ROOT/usr/share/applications/fb-mirror.desktop' ]]" "Retired X11/Xfce/fb-mirror bloat still present or headless shims/GTK3 dark config missing"

    # Boot config.txt & cmdline.txt
    for line in "dtparam=i2c_arm=on" "dtparam=i2s=on" "dtparam=spi=on" "dtparam=audio=off" \
                "dtparam=act_led_trigger=mmc0" "auto_initramfs=0" \
                "display_auto_detect=0" "ignore_lcd=1" "force_eeprom_read=0" "disable_splash=1" \
                "enable_tvout=0" "boot_delay=0" "disable_poe_fan=1" "initial_turbo=20" "core_freq_min=150" "over_voltage_min=-2" \
                "dtoverlay=imx219" "dtoverlay=vc4-kms-v3d,cma-64" "enable_uart=0" "dtoverlay=dwc2" \
                "dtoverlay=cardputerzero-v5-overlay" "dtoverlay=bq27220_v5" "dtoverlay=bmi270_bmm150_overlay" \
                "dtoverlay=gpio-ir,gpio_pin=13,gpio_pull=up" "dtoverlay=gpio-ir-tx,gpio_pin=12"; do
        vcheck "grep -qxF '$line' '$MNT_BOOT/config.txt'" "config.txt missing: $line"
    done
    vcheck "! grep -qxF 'arm_boost=1' '$MNT_BOOT/config.txt'" "config.txt must not set arm_boost=1 (raises idle core voltage floor)"
    vcheck "grep -q 'root=PARTUUID=' '$MNT_BOOT/cmdline.txt'" "cmdline.txt missing root=PARTUUID"
    vcheck "grep -qw 'fbcon=map:99' '$MNT_BOOT/cmdline.txt'" "cmdline.txt missing fbcon=map:99"
    vcheck "! grep -qE 'console=(serial0|ttyS0)' '$MNT_BOOT/cmdline.txt'" "cmdline.txt must not claim serial0/ttyS0"

    # CardputerZero Out-of-Tree Kernel Modules & Firmware Blobs
    for m in panel-mipi-dbi-m st7789v_m5stack pwm_bl_m5stack tca8418_keypad_m5stack \
             es8389_m5stack simple-amplifier cardputerzero-audio \
             m5_bq27xxx_battery m5_bq27xxx_battery_i2c m5ioe1 gpio-forwarder powerfail_suo \
             bmi270_core bmi270_i2c bmc150_magn bmc150_magn_bmi270; do
        vcheck "[[ -f '$MNT_ROOT/usr/lib/modules/$KVER/extra/$m.ko' ]]" "Missing CZ module: $m.ko"
    done
    vcheck "grep -q 'extra/panel-mipi-dbi-m.ko' '$MNT_ROOT/usr/lib/modules/$KVER/modules.dep'" "depmod missing CZ extra modules"
    vcheck "[[ \"\$(tail -c 3 '$MNT_ROOT/usr/lib/firmware/cardputerzero,st7789v_lcd.bin' | od -An -tx1 | tr -d ' ')\" == 350100 ]]" "ST7789v3 panel init firmware missing, or without TEON for cz-cap check-lcd"
    vcheck "[[ -f '$MNT_ROOT/usr/lib/firmware/bmi270-init-data.fw' ]]" "Missing BMI270 IMU firmware"
    vcheck "[[ -x '$MNT_ROOT/usr/sbin/fb_load' ]]" "Missing fb_load splash binary"
    vcheck "[[ -x '$MNT_ROOT/usr/local/bin/pigpiod' ]]" "Missing pigpiod GPIO PWM daemon"

    # CM0 Wi-Fi, Bluetooth & External USB Wi-Fi Monitor/Injection
    vcheck "grep -q '^boardflags3=0x04000000' '$MNT_ROOT/usr/lib/firmware/cypress/cyfmac43439-sdio.txt'" "Wrong/missing CM0 BCM43439 Wi-Fi NVRAM"
    vcheck "[[ -e '$MNT_ROOT/usr/lib/firmware/brcm/brcmfmac43439-sdio.raspberrypi,0-compute-module.bin' ]]" "Missing CM0 brcmfmac43439 SDIO firmware"
    vcheck "[[ -e '$MNT_ROOT/usr/lib/firmware/brcm/BCM4343A2.raspberrypi,0-compute-module.hcd' ]]" "Missing CM0 BCM4343A2 Bluetooth HCD firmware"
    vcheck "[[ -x '$MNT_ROOT/usr/bin/btuart' ]]" "Missing btuart Bluetooth attach helper"
    vcheck "find '$MNT_ROOT/usr/lib/modules/$KVER' -name '88XXau.ko*' | grep -q ." "Missing patched 88XXau.ko USB Wi-Fi driver"

    # Udev Rules, Permissions & User Groups
    for r in etc/udev/rules.d/60-cz-rtlsdr.rules \
             etc/udev/rules.d/99-cardputer-zero-lcd.rules \
             etc/udev/rules.d/99-cardputer-keyboard.rules \
             etc/udev/rules.d/99-ignore-i2c-key.rules \
             etc/udev/rules.d/70-cardputerzero-peripherals.rules \
             etc/udev/rules.d/90-cz-hdmi-console.rules \
             etc/udev/rules.d/91-cz-hdmi-hotplug.rules \
             usr/lib/udev/rules.d/zz-cardputerzero-hdmi-display.rules \
             usr/lib/udev/rules.d/60-cardputerzero-leds.rules \
             usr/lib/udev/rules.d/99-com.rules \
             usr/lib/udev/rules.d/60-backlight.rules \
             usr/lib/udev/rules.d/60-dma-heap.rules \
             usr/lib/tmpfiles.d/cardputerzero-leds.conf; do
        vcheck "[[ -f '$MNT_ROOT/$r' ]]" "Missing udev/tmpfiles rule: $r"
    done

    for grp in sudo gpio spi i2c input video audio dialout plugdev netdev render bluetooth wireshark kismet; do
        vcheck "grep '^$grp:' '$MNT_ROOT/etc/group' | grep -qw kali" "kali user missing from group: $grp"
    done

    local g
    for g in $(grep -hoE 'GROUP="[a-z0-9_-]+"' "$MNT_ROOT"/usr/lib/udev/rules.d/*.rules \
                   "$MNT_ROOT"/etc/udev/rules.d/*.rules 2>/dev/null | cut -d'"' -f2 | sort -u); do
        vcheck "grep -q '^$g:' '$MNT_ROOT/etc/group'" "udev rule references non-existent group: $g"
    done

    # Audio, Display, Consoles, Power/RAM & Launcher Integration
    vcheck "[[ -f '$MNT_ROOT/etc/wireplumber/wireplumber.conf.d/50-cardputerzero-default-volume.conf' ]]" "Missing WirePlumber default volume config"
    vcheck "[[ -f '$MNT_ROOT/etc/wireplumber/wireplumber.conf.d/51-cardputerzero-es8389-priority.conf' ]]" "Missing WirePlumber ES8389 priority config"
    vcheck "[[ -f '$MNT_ROOT/usr/share/wireplumber/wireplumber.conf.d/52-cardputerzero-soft-mixer.conf' ]]" "Missing WirePlumber soft mixer config"
    vcheck "[[ \"\$(readlink '$MNT_ROOT/etc/systemd/user/filter-chain.service')\" == '/dev/null' && \"\$(readlink '$MNT_ROOT/etc/systemd/user/mpris-proxy.service')\" == '/dev/null' ]]" "filter-chain / mpris-proxy user units not masked"
    vcheck "[[ ! -e '$MNT_ROOT/etc/modules-load.d/rtw88xxau.conf' && -f '$MNT_ROOT/etc/udev/rules.d/99-rtw88xxau.rules' ]]" "88XXau must be hotplug-only (no boot modules-load)"
    vcheck "grep -qx 'AutoEnable=false' '$MNT_ROOT/etc/bluetooth/main.conf'" "Bluetooth AutoEnable=false not set in /etc/bluetooth/main.conf"
    vcheck "grep -q 'KERNEL==\"rfkill\"' '$MNT_ROOT/etc/udev/rules.d/70-cardputerzero-peripherals.rules'" "Missing rfkill netdev permission rule"
    vcheck "grep -q '0fe6' '$MNT_ROOT/etc/udev/rules.d/70-cardputerzero-peripherals.rules' && [[ -f '$MNT_ROOT/usr/lib/NetworkManager/conf.d/20-wifi-powersave.conf' && -f '$MNT_ROOT/usr/lib/systemd/journald.conf.d/50-cz-volatile.conf' ]]" "Missing USB LAN autosuspend, Wi-Fi powersave, or volatile journald config"
    vcheck "[[ -f '$MNT_ROOT/usr/share/czctl/desktop/sway-config' && -f '$MNT_ROOT/usr/share/czctl/desktop/foot.ini' && -f '$MNT_ROOT/usr/share/czctl/desktop/fuzzel.ini' && -f '$MNT_ROOT/home/kali/.config/sway/config' && -f '$MNT_ROOT/home/kali/.config/foot/foot.ini' && -f '$MNT_ROOT/home/kali/.config/fuzzel/fuzzel.ini' ]]" "Missing Sway/foot/fuzzel desktop base or XDG user configs"
    vcheck "[[ -f '$MNT_ROOT/usr/share/applications/cz-tiling-tutorial.desktop' && -f '$MNT_ROOT/usr/share/czctl/assets/kali-sway-wallpaper.png' ]]" "Missing Tiling Guide .desktop or Sway wallpaper"
    vcheck "[[ -f '$MNT_ROOT/etc/systemd/system/cz-desktop.service' && -f '$MNT_ROOT/etc/systemd/system/cz-hdmi-hotplug.service' && -f '$MNT_ROOT/etc/default/cz-hdmi-desktop' ]]" "Missing on-demand Sway desktop units/config"
    vcheck "[[ -f '$MNT_ROOT/var/lib/systemd/linger/kali' ]]" "Missing systemd linger for kali"
    vcheck "grep -qx 'M5APPSTORE_INSTALL_REPORT_URL=off' '$MNT_ROOT/etc/environment.d/50-cz-m5-store.conf' && grep -qx 'Environment=M5APPSTORE_INSTALL_REPORT_URL=off' '$MNT_ROOT/etc/systemd/system/czctl.service'" "M5 AppStore install reports must be off by default"
    vcheck "[[ -x '$MNT_ROOT/usr/share/APPLaunch/bin/M5CardputerZero-APPLaunch' && ! -e '$MNT_ROOT/usr/lib/cz-kali/M5CardputerZero-APPLaunch.m5' ]]" "APPLaunch missing or still diverted/patched"
    vcheck "[[ -L '$MNT_ROOT/etc/systemd/system/multi-user.target.wants/czctl.service' && ! -e '$MNT_ROOT/home/kali/.config/systemd/user/default.target.wants/APPLaunch.service' && ! -e '$MNT_ROOT/etc/systemd/user/default.target.wants/APPLaunch.service' ]]" "czctl.service must be boot UI and APPLaunch.service must stay on-demand"
    vcheck "[[ -f '$MNT_ROOT/usr/lib/cz-kali/libcz_fb_lcd.so' ]]" "Missing libcz_fb_lcd.so"
    vcheck "[[ -f '$MNT_ROOT/usr/lib/cz-kali/libcz_mtp_gate.so' ]]" "Missing libcz_mtp_gate.so"
    vcheck "grep -q 'LV_LINUX_FBDEV_DEVICE=/dev/fb_lcd' '$MNT_ROOT/etc/systemd/user/APPLaunch.service.d/wait-for-udev.conf' && grep -q 'stop fb_load.service' '$MNT_ROOT/etc/systemd/user/APPLaunch.service.d/wait-for-udev.conf'" "APPLaunch drop-in missing LV_LINUX_FBDEV_DEVICE or fb_load stop"
    vcheck "dpkg_installed wget && [[ -f '$MNT_ROOT/usr/libexec/applaunch-updater' ]] && grep -q 'cz-ui-mode launcher-updated' '$MNT_ROOT/usr/lib/systemd/system/applaunch-updater.service.d/90-cz-one-launcher.conf' && grep -q 'kill -STOP' '$MNT_ROOT/usr/lib/systemd/user/APPLaunch.service.d/90-cz-one-launcher.conf'" "M5 Launcher updater not ready (wget, applaunch-updater or its drop-ins missing)"
    vcheck "[[ -x '$MNT_ROOT/usr/bin/camera_app' ]] && grep -q '$RPI_LIBCAMERA_DIR' '$MNT_ROOT/usr/bin/camera_app' && grep -q 'CAMERA_APP_FB_DEVICE' '$MNT_ROOT/usr/bin/camera_app' && grep -q 'CAMERA_APP_KEYBOARD_GRAB' '$MNT_ROOT/usr/bin/camera_app'" "Camera wrapper missing libcamera path or fb_lcd/grab vars"
    local cam_needed ipa_needed
    cam_needed="$(readelf -d "$MNT_ROOT/usr/lib/cz-kali/camera_app.real" 2>/dev/null | grep -oE 'libcamera\.so\.[0-9]+\.[0-9]+' | head -n1 || true)"
    ipa_needed="$(readelf -d "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/lib/aarch64-linux-gnu/libcamera/ipa/ipa_rpi_vc4.so" 2>/dev/null | grep -oE 'libcamera\.so\.[0-9]+\.[0-9]+' | head -n1 || true)"
    vcheck "[[ -n '$cam_needed' && '$cam_needed' == '$ipa_needed' ]]" "Camera IPA SONAME mismatch (camera_app.real=$cam_needed vs ipa_rpi_vc4.so=$ipa_needed)"
    if [[ -x "$MNT_ROOT$RPI_LIBCAMERA_DIR/usr/bin/rpicam-hello" ]]; then
        vcheck "[[ -x '$MNT_ROOT/usr/bin/rpicam-hello' && -L '$MNT_ROOT/usr/bin/rpicam-still' && -L '$MNT_ROOT/usr/bin/rpicam-vid' && -L '$MNT_ROOT/usr/bin/libcamera-still' ]]" "Missing rpicam-*/libcamera-* CLI wrappers"
        vcheck "[[ -L '$MNT_ROOT/usr/lib/aarch64-linux-gnu/rpicam-apps-preview' && -L '$MNT_ROOT/usr/lib/aarch64-linux-gnu/rpicam-apps-postproc' && -L '$MNT_ROOT/usr/share/rpi-camera-assets' ]]" "Missing rpicam-apps plugin/asset symlinks"
    fi

    # Cortex-A53 czctl shell, ARMv8.0 binaries (unguarded LSE gate), 21 app launchers & :8899 Web KVM
    local objdump_bin="objdump"
    [[ "$HOST_ARCH" != "aarch64" ]] && objdump_bin="aarch64-linux-gnu-objdump"
    local verify_bins=(/usr/bin/czctl /usr/bin/cz-deck /usr/bin/cz-cap /usr/bin/cz-sys /usr/bin/cz-wardrive-mon /usr/bin/cz-timesync /usr/bin/cz-mesh-pipe /usr/bin/cz-term /usr/bin/zmx.real /usr/lib/cz-unleashed/panel /usr/lib/cz-unleashed/qemu-system-arm)
    for sb in "${verify_bins[@]}"; do
        vcheck "[[ -x '$MNT_ROOT$sb' ]]" "Missing Cortex-A53 binary: $sb"
        local bad_lse=""
        if [[ -x "$MNT_ROOT$sb" ]]; then
            bad_lse="$("$objdump_bin" -d "$MNT_ROOT$sb" | awk '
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
        fi
        vcheck "[[ -z '$bad_lse' ]]" "Unguarded ARMv8.1+ LSE atomic instruction in $sb"
    done
    # Only the files that this project ships. Debian's own libraries can have the fault.
    local erratum_bins=("${verify_bins[@]}" /usr/bin/cz-camera-engine /usr/bin/cz-qr-scan /usr/bin/cz-splash /usr/bin/ov
                        /usr/bin/hev-socks5-tunnel /usr/lib/cz-kali/libcz_fb_lcd.so /usr/lib/cz-kali/libcz_mtp_gate.so)
    if python3 "$SCRIPT_DIR/scripts/ci/check_erratum_843419.py" "${erratum_bins[@]/#/$MNT_ROOT}"; then
        vpass
    else
        vfail "Cortex-A53 erratum 843419: a program is missing or has an unsafe sequence"
    fi
    vcheck "[[ -x '$MNT_ROOT/usr/bin/ov' ]] && { '$objdump_bin' -d '$MNT_ROOT/usr/bin/ov' 2>/dev/null || true; } | grep -qE '[[:space:]]ldaxr[[:space:]]'" "Missing /usr/bin/ov or ARMv8.0 ldaxr fallback in ov"
    vcheck "[[ -x '$MNT_ROOT/usr/bin/zmx' && -x '$MNT_ROOT/usr/bin/zmx.real' && -f '$MNT_ROOT/usr/share/doc/zmx/copyright' ]]" "Missing zmx session keeper, its wrapper, or its license"
    vcheck "[[ -f '$MNT_ROOT/usr/share/czctl/ov/config.yaml' && -f '$MNT_ROOT/usr/share/czctl/tealdeer/config.toml' && -f '$MNT_ROOT/etc/czctl/shell-integration.sh' && -f '$MNT_ROOT/etc/czctl/completion.zsh' && -f '$MNT_ROOT/etc/apt/apt.conf.d/91cz-zcompdump' && -f '$MNT_ROOT/etc/systemd/system/cz-zcompdump.service' && -f '$MNT_ROOT/etc/profile.d/cz-cli-qol.sh' && -f '$MNT_ROOT/etc/profile.d/cz-editor.sh' ]]" "Missing Cardputer ov/tealdeer config, OSC 133 shell integration, zsh completion setup, or the editor choice"
    vcheck "[[ -f '$MNT_ROOT/usr/share/czctl/chawan/base.toml' && -f '$MNT_ROOT/home/kali/.config/chawan/config.toml' && -f '$MNT_ROOT/usr/share/czctl/browser/start.html' && -x '$MNT_ROOT/usr/lib/czctl/chawan/cgi-bin/cz-search' && -x '$MNT_ROOT/usr/lib/czctl/chawan/cgi-bin/cz-help' && -x '$MNT_ROOT/usr/bin/cz-pkg' ]]" "Missing the Chawan base/user config, start page, search/help CGI helpers, or cz-pkg (Settings > Apps & Updates > Extra Packages)"
    vcheck "[[ -L '$MNT_ROOT/usr/bin/flipctl' && -L '$MNT_ROOT/usr/bin/cz-flipper-term' && -L '$MNT_ROOT/usr/bin/cz-probe' && -L '$MNT_ROOT/usr/bin/cz-radio' && -L '$MNT_ROOT/usr/share/flipctl' ]]" "Missing compatibility symlinks for czctl/cz-term/cz-probe/cz-radio"
    vcheck "[[ \"\$(readlink '$MNT_ROOT/usr/bin/kali-usb-deck')\" == cz-deck && -x '$MNT_ROOT/usr/bin/kali-usb-deck' ]]" "/usr/bin/kali-usb-deck does not start cz-deck"
    for fap in Network/lookglass.fap.sh Network/jack.fap.sh Network/netmap.fap.sh Network/pktlens.fap.sh \
               Tools/spiflash.fap.sh Tools/cz-probe.fap.sh Tools/field-camera.fap.sh \
               System/sysmon.fap.sh System/flipper-unleashed.fap.sh System/terminal.fap.sh USB/bt-hid-remote.fap.sh USB/usb-arsenal.fap.sh \
               Wireless/bt-arsenal.fap.sh Wireless/ir-arsenal.fap.sh Wireless/cz-wardrive.fap.sh Wireless/cz-nfc.fap.sh Wireless/cz-subghz.fap.sh Wireless/cz-timesync.fap.sh Wireless/cz-mesh.fap.sh Wireless/cz-loramon.fap.sh SDR/cz-radio.fap.sh; do
        vcheck "[[ -x '$MNT_ROOT/usr/share/czctl/apps/$fap' ]]" "Missing Wayland app bundle: /usr/share/czctl/apps/$fap"
    done
    for retired_fap in Network/lan-scan.fap.sh Network/net-matrix.fap.sh Network/pkt-sniff.fap.sh Wireless/wifi-recon.fap.sh Wireless/cz-radio.fap.sh; do
        vcheck "[[ ! -e '$MNT_ROOT/usr/share/czctl/apps/$retired_fap' ]]" "Retired Wayland app launcher still present: /usr/share/czctl/apps/$retired_fap"
    done
    vcheck "[[ -f '$MNT_ROOT/etc/default/gpsd' && -f '$MNT_ROOT/etc/systemd/system/gpsd.service.d/cz-gnss.conf' ]] && grep -qxF 'GPSD_OPTIONS=\"-b -s 115200\"' '$MNT_ROOT/etc/default/gpsd' && grep -qxF 'DEVICES=\"/dev/ttyS0\"' '$MNT_ROOT/etc/default/gpsd' && grep -qxF 'USBAUTO=\"false\"' '$MNT_ROOT/etc/default/gpsd' && [[ \"\$(readlink '$MNT_ROOT/etc/systemd/system/serial-getty@ttyS0.service' 2>/dev/null)\" == '/dev/null' && -L '$MNT_ROOT/etc/systemd/system/sockets.target.wants/gpsd.socket' && ! -e '$MNT_ROOT/etc/systemd/system/multi-user.target.wants/gpsd.service' ]]" "Missing read-only gpsd config/drop-in or gpsd.socket/serial-getty unit state wrong"
    for asset in page.html apps.html desktop.html login.html terminal.html remote.js \
                 xterm/xterm.js xterm/addon-fit.js xterm/xterm.css \
                 xterm/LICENSE-xterm xterm/LICENSE-addon-fit \
                 novnc-1.6.0/core/rfb.js novnc-1.6.0/LICENSE.txt novnc-1.6.0/vendor/pako/LICENSE; do
        vcheck "[[ -f '$MNT_ROOT/usr/share/czctl/assets/remote/$asset' ]]" "Missing :8899 Web KVM asset or license: $asset"
    done
    vcheck "[[ -f '$MNT_ROOT/etc/systemd/network/10-cz-lan0.link' ]]" "Missing 10-cz-lan0.link: the built-in Ethernet port would take whatever ethN is free"
    vcheck "[[ -f '$MNT_ROOT/home/kali/ir/tv-universal.ir' && -f '$MNT_ROOT/etc/umtprd/umtprd.conf' ]]" "Missing tv-universal.ir or /etc/umtprd/umtprd.conf"
    vcheck "[[ -f '$MNT_ROOT/etc/systemd/system/czctl.service' && -f '$MNT_ROOT/etc/udev/rules.d/72-seat-cardputer-czctl.rules' ]] && ! grep -q -- '--remote' '$MNT_ROOT/etc/systemd/system/czctl.service'" "Missing czctl.service / seat rule, or czctl.service exposes unauthenticated --remote at boot"
    vcheck "[[ -f '$MNT_ROOT/etc/systemd/system/cz-stealth.service' && -f '$MNT_ROOT/etc/default/cz-stealth' && -f '$MNT_ROOT/usr/lib/NetworkManager/conf.d/25-cz-privacy.conf' ]]" "Missing cz-stealth.service, /etc/default/cz-stealth, or 25-cz-privacy.conf"
    vcheck "[[ -s '$MNT_ROOT/usr/share/doc/czctl/copyright' && -s '$MNT_ROOT/usr/share/doc/czctl/LICENSE-flipctl-MIT.txt' && -s '$MNT_ROOT/usr/share/doc/czctl/THIRD-PARTY-LICENSES.md' && -s '$MNT_ROOT/usr/share/doc/czctl/THIRD-PARTY-LICENSES-deck.md' && -s '$MNT_ROOT/usr/share/doc/czctl/LICENSE-Busy9px-MIT.txt' ]]" "Missing license notices in /usr/share/doc/czctl"
    vcheck "[[ -f '$MNT_ROOT/etc/cz-release' && -f '$MNT_ROOT/usr/share/czctl/ota-pub.pem' ]]" "Missing /etc/cz-release or /usr/share/czctl/ota-pub.pem"
    vcheck "[[ -f '$MNT_ROOT/usr/lib/sysctl.d/50-cz-network.conf' ]] && getcap '$MNT_ROOT/usr/bin/ping' | grep -q 'cap_net_raw' && getcap '$MNT_ROOT/usr/bin/dumpcap' | grep -q 'cap_net_raw'" "Missing 50-cz-network.conf ping_group_range or cap_net_raw on ping/dumpcap"
    vcheck "grep -qx 'uinput' '$MNT_ROOT/usr/lib/modules-load.d/cardputerzero.conf' && grep -q 'KERNEL==\"uinput\"' '$MNT_ROOT/etc/udev/rules.d/70-cardputerzero-peripherals.rules'" "Missing uinput autoload or udev rule"
    vcheck "dpkg_installed i2c-tools && dpkg_installed tio && grep -qx 'i2c-dev' '$MNT_ROOT/usr/lib/modules-load.d/cardputerzero.conf' && grep -q 'SUBSYSTEM==\"i2c-dev\"' '$MNT_ROOT/etc/udev/rules.d/70-cardputerzero-peripherals.rules'" "Missing i2c-tools, tio, or i2c-dev autoload/udev rule"
    vcheck "dpkg_installed sway && dpkg_installed foot && dpkg_installed fuzzel && dpkg_installed xwayland && dpkg_installed wayvnc && dpkg_installed seatd && dpkg_installed earlyoom && dpkg_installed umtp-responder && dpkg_installed usbip && dpkg_installed fuse3 && dpkg_installed iperf3 && dpkg_installed zstd" "Missing sway/foot/fuzzel/xwayland/wayvnc/seatd/earlyoom/umtp-responder/usbip/fuse3/iperf3/zstd"
    vcheck "dpkg_installed cryptsetup-bin && dpkg_installed e2fsprogs && dpkg_installed mount && dpkg_installed psmisc && [[ -f '$MNT_ROOT/etc/systemd/system/cz-vault-shutdown.service' && -L '$MNT_ROOT/etc/systemd/system/shutdown.target.wants/cz-vault-shutdown.service' ]]" "Missing cryptsetup-bin, e2fsprogs, mount, psmisc or cz-vault-shutdown.service"
    vcheck "dpkg_installed python3-requests && dpkg_installed kali-tweaks" "Missing python3-requests or kali-tweaks"
    vcheck "dpkg_installed ca-certificates && dpkg_installed apt-transport-https && [[ -x '$MNT_ROOT/usr/lib/apt/methods/https' && -s '$MNT_ROOT/etc/ssl/certs/ca-certificates.crt' ]]" "Missing APT HTTPS transport or CA certificates bundle"
    vcheck "grep -qxF 'deb https://http.kali.org/kali kali-rolling main contrib non-free non-free-firmware' '$MNT_ROOT/etc/apt/sources.list' && ! grep -qE '^[[:space:]]*deb(-src)?[[:space:]]+http://' '$MNT_ROOT/etc/apt/sources.list' '$MNT_ROOT/etc/apt/sources.list.d/'* 2>/dev/null" "Unencrypted http:// APT mirror entry found"
    vcheck "[[ -f '$MNT_ROOT/etc/sudoers.d/czctl-helpers' ]]" "Missing /etc/sudoers.d/czctl-helpers allowlist"
    vcheck "[[ \"\$(stat -c '%u:%g:%a' '$MNT_ROOT' '$MNT_ROOT/etc' '$MNT_ROOT/usr/share/czctl' | tr '\n' ' ')\" == '0:0:755 0:0:755 0:0:755 ' ]]" "Root, /etc, or /usr/share/czctl ownership/permissions corrupted"
    vcheck "[[ -x '$MNT_ROOT/usr/bin/hev-socks5-tunnel' && -f '$MNT_ROOT/usr/lib/czctl/boot-layout.sh' && -f '$MNT_ROOT/etc/profile.d/cz-tunnel.sh' && -f '$MNT_ROOT/etc/apt/apt.conf.d/90cz-tunnel' && -x '$MNT_ROOT/usr/lib/czctl/apt-proxy-detect' && -x '$MNT_ROOT/usr/lib/czctl/zcompdump-refresh' && -f '$MNT_ROOT/etc/tmpfiles.d/cz-tunnel.conf' && -f '$MNT_ROOT/etc/udev/rules.d/90-cz-tunnel-usb.rules' && -x '$MNT_ROOT/etc/NetworkManager/dispatcher.d/90-cz-tunnel' ]]" "Missing cz-tunnel base overlay, boot-layout.sh, hev-socks5-tunnel, tmpfiles, APT hook, zcompdump-refresh, or USB/NM dispatcher"
    vcheck "[[ \"\$(stat -c '%u:%g:%a' '$MNT_ROOT/etc/cz-hooks/tunnel-event.d')\" == '0:0:755' && -z \"\$(ls -A '$MNT_ROOT/etc/cz-hooks/tunnel-event.d')\" ]]" "/etc/cz-hooks/tunnel-event.d must be an empty root:root 0755 folder"
    vcheck "[[ -f '$MNT_ROOT/etc/modprobe.d/blacklist-rtlsdr.conf' ]] && grep -qx 'blacklist dvb_usb_rtl28xxu' '$MNT_ROOT/etc/modprobe.d/blacklist-rtlsdr.conf' && grep -qx 'blacklist rtl2832' '$MNT_ROOT/etc/modprobe.d/blacklist-rtlsdr.conf' && grep -qx 'blacklist rtl2830' '$MNT_ROOT/etc/modprobe.d/blacklist-rtlsdr.conf'" "Missing RTL-SDR DVB module blacklist"
    vcheck "dpkg_installed rtl-sdr && dpkg_installed rtl-433 && dpkg_installed microsocks && ! compgen -G '$MNT_ROOT/etc/systemd/system/*.target.wants/rtl*' >/dev/null" "Missing rtl-sdr, rtl-433, or microsocks package, or unexpected boot-enabled rtl* daemon"
    vcheck "dpkg_installed wireguard-tools && dpkg_installed openssh-client && dpkg_installed proxychains4 && dpkg_installed nftables && dpkg_installed redsocks && ! compgen -G '$MNT_ROOT/etc/systemd/system/*.target.wants/cz-tunnel*' >/dev/null && [[ ! -e '$MNT_ROOT/etc/systemd/system/multi-user.target.wants/redsocks.service' ]]" "Missing cz-tunnel base APT packages or unexpected boot-enabled tunnel/redsocks daemon"
    vcheck "[[ -f '$MNT_ROOT/etc/tmpfiles.d/cz-nfc.conf' && -f '$MNT_ROOT/etc/nfc/devices.d/cardputerzero-cap.conf' ]]" "Missing cz-nfc tmpfiles or libnfc devices.d config"
    for kbin in cz-deck cz-probe cz-radio cz-cap cz-nfc-cli cz-wardrive-mon cz-timesync cz-mesh-pipe cz-term cz-ov cz-unleashed cz-jack-guard cz-kali-menu cz-kali-pkgs cz-usb-gadget cz-flipper-gadget cz-badusb cz-ui-mode cz-hw-status cz-hdmi-hotplug cz-desktop-session cz-desktop-ctl cz-desktop-bar cz-desktop-deps cz-tiling-tutorial gen-kali-wallpaper.py cz-stealth cz-share cz-tunnel px cz-ota cz-cap-uart cz-boot-config cz-boot-status cz-board cz-keyboard-layout cz-browser cz-pkg cz-harden cz-vault cz-session cz-camera cz-camera-engine monstart monstop; do
        vcheck "[[ -x '$MNT_ROOT/usr/bin/$kbin' && -x '$MNT_ROOT/usr/local/bin/$kbin' ]]" "Missing helper binary/script: /usr/bin/$kbin"
    done
    for tool in cz-boot-config cz-flipper-gadget cz-ota cz-share cz-stealth cz-tunnel cz-usb-gadget cz-vault; do
        vcheck "[[ \"\$(readlink '$MNT_ROOT/usr/bin/$tool')\" == cz-sys ]]" "$tool must be a link to cz-sys"
    done
    vcheck "[[ -s '$MNT_ROOT/usr/share/czctl/board/cz-v3-keys.dtbo' && -s '$MNT_ROOT/usr/share/czctl/board/cz-v3-board.dtbo' && -s '$MNT_ROOT/usr/share/czctl/board/cz-v3-headphones.dtbo' && -L '$MNT_ROOT/etc/systemd/system/multi-user.target.wants/cz-board.service' && -f '$MNT_ROOT/etc/systemd/system/cz-board.service' ]]" "Missing cz-board.service or the V0.3 overlays in /usr/share/czctl/board"
    vcheck "[[ -f '$MNT_ROOT/etc/systemd/system/cz-boot-status.service' && -L '$MNT_ROOT/etc/systemd/system/sysinit.target.wants/cz-boot-status.service' && ! -e '$MNT_ROOT/var/lib/cz-boot' ]]" "Missing cz-boot-status.service, or saved boot records in the image"
    vcheck "[[ -f '$MNT_ROOT/etc/systemd/system/cz-mesh-listen.service' && -L '$MNT_ROOT/etc/systemd/system/meshtasticd.service.wants/cz-mesh-listen.service' ]]" "Missing cz-mesh-listen.service"
    vcheck "compgen -G '$MNT_ROOT/usr/lib/modules/*/kernel/sound/soc/codecs/snd-soc-tpa6130a2.ko*' >/dev/null" "Missing the V0.3 headphone amplifier driver (snd-soc-tpa6130a2)"
    vcheck "[[ -x '$MNT_ROOT/usr/local/bin/bench-cma-stress.sh' ]]" "Missing CMA stress diagnostic helper: /usr/local/bin/bench-cma-stress.sh"
    vcheck "[[ -x '$MNT_ROOT/usr/bin/cz-session' && \"\$(stat -c '%a' '$MNT_ROOT/usr/bin/cz-session')\" == '755' ]]" "/usr/bin/cz-session missing or not mode 0755"
    for leg_dt in kali-wifi.desktop kali-term80.desktop kali-zsh.desktop kali-menu.desktop kali-btop.desktop kali-lanscan.desktop kali-pktsniff.desktop kali-usbgadget.desktop kali-pkgs.desktop; do
        vcheck "[[ ! -e '$MNT_ROOT/usr/share/APPLaunch/applications/$leg_dt' ]]" "Legacy Kali launcher card still present in APPLaunch: $leg_dt"
    done
    vcheck "[[ -f '$MNT_ROOT/usr/share/APPLaunch/applications/kali-czctl.desktop' && -f '$MNT_ROOT/usr/share/APPLaunch/share/images/kali_czctl_100.png' ]]" "Missing Kali Cyberdeck return card/icon in APPLaunch"
    vcheck "grep -qE '\"app_desktop_kali_czctl_desktop_[0-9a-f]{8}\": 1' '$MNT_ROOT/home/kali/.config/cardputerzero/config.json'" "kali-czctl.desktop toggle missing in config.json"
    vcheck "[[ \"\$(stat -c '%u:%g' '$MNT_ROOT/home/kali/.config/cardputerzero/config.json')\" == '1000:1000' ]]" "config.json not owned by 1000:1000 (kali:kali)"
    vcheck "! dpkg_installed m5cardputerzero-piano && ! dpkg_installed m5cardputerzero-music && ! dpkg_installed m5cardputerzero-keyboard-guide" "Excluded demo packages still installed"
    for removed_dt in piano.desktop music.desktop keyboard-guide.desktop; do
        vcheck "[[ ! -e '$MNT_ROOT/usr/share/APPLaunch/applications/$removed_dt' ]]" "Excluded desktop entry still present: $removed_dt"
    done
    vcheck "[[ -f '$MNT_ROOT/usr/share/APPLaunch/applications/zclaw.desktop' && -x '$MNT_ROOT/usr/share/APPLaunch/bin/ZClaw' ]] && grep -q '^zclaw.desktop	' '$MNT_ROOT/usr/share/APPLaunch/preinstalled-desktop-apps.tsv'" "Stock ZClaw missing from APPLaunch"
    local m5_splash_sha=""
    [[ -f "$CACHE_DIR/pigen/splash.bmp" ]] && m5_splash_sha="$(sha256sum "$CACHE_DIR/pigen/splash.bmp" | awk '{print $1}')"
    vcheck "[[ \"\$(stat -c '%s' '$MNT_BOOT/splash.bmp')\" == '108866' ]] && [[ \"\$(sha256sum '$MNT_BOOT/splash.bmp' | awk '{print \$1}')\" != '$m5_splash_sha' ]]" "Kali splash.bmp invalid"
    vcheck "grep -q '/usr/share/czctl/assets/splash.bmp /dev/dri/cardputer-zero-internal' '$MNT_ROOT/etc/systemd/system/fb_load.service.d/kali-splash.conf' && [[ -f '$MNT_ROOT/usr/share/czctl/assets/splash.bmp' ]]" "fb_load.service missing Kali splash override"
    vcheck "[[ \"\$(stat -c '%s' '$MNT_ROOT/usr/share/czctl/assets/splash.rgb565')\" == '108800' && -x '$MNT_ROOT/usr/bin/cz-splash' && -L '$MNT_ROOT/etc/systemd/system/sysinit.target.wants/cz-splash.service' ]]" "Early cz-splash binary/unit or splash.rgb565 missing"
    vcheck "[[ -f '$MNT_ROOT/usr/share/APPLaunch/share/images/logo_lcd.png' && ! -e '$MNT_ROOT/usr/lib/cz-kali/logo_lcd.png.m5' ]]" "Stock APPLaunch logo_lcd.png missing or still diverted"
    vcheck "[[ ! -e '$MNT_ROOT/usr/sbin/policy-rc.d' ]]" "policy-rc.d left behind in rootfs"

    for d in / /usr /usr/bin /usr/sbin /usr/lib /lib /etc /var /var/lib /run /home; do
        local mode
        mode="$(stat -L -c '%a' "$MNT_ROOT$d")"
        vcheck "[[ '$mode' == '755' || '$mode' == '555' ]]" "Bad mode $mode on $d"
    done
    vcheck "[[ '$(stat -L -c '%a' "$MNT_ROOT/tmp")' == '1777' ]]" "/tmp mode is not 1777"
    vcheck "tmp_in_ram '$MNT_ROOT'" "/tmp would be on the SD card: tmp.mount is missing, off, masked or replaced"

    if (( VERIFY_ERRS == 0 )); then
        ok "ALL $VERIFY_PASS verification checks PASSED with 0 errors!"
        if [[ "$M5_UPDATE_MODE" == "auto" && "${NO_LOCK_WRITE:-0}" != "1" && -f "$WORK_DIR/resolved-lock.json" ]]; then
            local lock_owner
            lock_owner="$(stat -c '%u:%g' "$LOCK_FILE" 2>/dev/null || echo '0:0')"
            cp -f "$WORK_DIR/resolved-lock.json" "$LOCK_FILE"
            chown "$lock_owner" "$LOCK_FILE" 2>/dev/null || true
        fi
    else
        err "$VERIFY_ERRS verification check(s) failed ($VERIFY_PASS passed)"
    fi
}

# ─── Finalize Image & Compress (.img.xz + .sha256) ───────────────────────────
stage_finalize() {
    log "Finalizing rootfs for clean first-boot distribution"
    # Refresh ld.so.cache & pre-warm Kali user's SquashFS bundle cache before unmounting chroot
    run_chroot <<'CHROOT'
ldconfig -X
if [ -x /usr/bin/czctl ] && id -u kali >/dev/null 2>&1; then
    su -s /bin/sh kali -c 'HOME=/home/kali /usr/bin/czctl --warm-bundles' >/dev/null 2>&1 || true
fi
su -s /bin/sh kali -c "cd; mkdir -p .cache; zsh -fc 'autoload -Uz compinit; compinit -d ~/.cache/zcompdump'"
[ -s /home/kali/.cache/zcompdump ]
CHROOT
    chroot_down

    # Point APT back to canonical HTTPS GeoIP load-balanced http.kali.org mirror
    cat > "$MNT_ROOT/etc/apt/sources.list" <<'EOF'
deb https://http.kali.org/kali kali-rolling main contrib non-free non-free-firmware
EOF

    # Remove build-time caches, apt lists, host-specific resolv.conf backup & SSH host keys
    rm -rf "$MNT_ROOT/var/lib/apt/lists/"* \
           "$MNT_ROOT/var/cache/apt/archives/"*.deb \
           "$MNT_ROOT/var/cache/cz-build" \
           "$MNT_ROOT/etc/ssh/"ssh_host_*_key* \
           "$MNT_ROOT/root/.bash_history" \
           "$MNT_ROOT/var/lib/dbus/machine-id"
    rm -f "$MNT_ROOT/etc/resolv.conf"
    echo "nameserver 1.1.1.1" > "$MNT_ROOT/etc/resolv.conf"
    echo "uninitialized" > "$MNT_ROOT/etc/machine-id"

    # Pre-stamp /etc/.updated & /var/.updated to /usr's exact TIMESTAMP_NSEC so
    # first boot skips 24s of redundant ConditionNeedsUpdate rebuilds (ldconfig/sysusers/catalog)
    python3 - "$MNT_ROOT" <<'PY'
import os, sys
kr = sys.argv[1]
usr = os.path.join(kr, "usr")
if os.path.isdir(usr):
    st = os.stat(usr)
    body = (
        "# Pre-stamped by build.sh stage_finalize after ldconfig sync.\n"
        f"TIMESTAMP_NSEC={st.st_mtime_ns}\n"
    ).encode()
    for sub in ("etc", "var"):
        d = os.path.join(kr, sub)
        if os.path.isdir(d):
            p = os.path.join(d, ".updated")
            with open(p, "wb") as f:
                f.write(body)
            os.chmod(p, 0o644)
            os.utime(p, ns=(st.st_atime_ns, st.st_mtime_ns))
PY

    # Zero free blocks inside FAT32 boot filesystem for optimal xz compression
    dd if=/dev/zero of="$MNT_BOOT/.zero" bs=1M 2>/dev/null || true
    rm -f "$MNT_BOOT/.zero"

    sync
    local boot_part="${LOOP_DEV}p1"
    local root_part="${LOOP_DEV}p2"
    local orig_boot_puuid orig_root_puuid
    orig_boot_puuid="$(blkid -s PARTUUID -o value "$boot_part")"
    orig_root_puuid="$(blkid -s PARTUUID -o value "$root_part")"
    umount "$MNT_BOOT"
    umount "$MNT_ROOT"

    local e2_rc=0
    e2fsck -f -y "$root_part" >/dev/null 2>&1 || e2_rc=$?
    (( e2_rc <= 2 )) || err "Pre-finalize e2fsck failed on $root_part (rc=$e2_rc)"

    local shrink_target_sectors=0 p2_start_sectors=0 cur_p2_sectors=0
    if [[ "${AUTO_SHRINK}" == "1" ]]; then
        local fs_blk_sz min_blks headroom_bytes target_p2_bytes target_p2_mib target_fs_k
        fs_blk_sz="$(dumpe2fs -h "$root_part" 2>/dev/null | awk -F: '/^Block size:/{gsub(/[[:space:]]/,"",$2); print $2}')"
        fs_blk_sz="${fs_blk_sz:-4096}"
        min_blks="$(resize2fs -P "$root_part" 2>/dev/null | awk -F: '/minimum size/{gsub(/[^0-9]/,"",$2); print $2}')"
        if [[ -n "$min_blks" && "$min_blks" -gt 0 ]]; then
            headroom_bytes=$(( SHRINK_HEADROOM_MB * 1024 * 1024 ))
            target_p2_bytes=$(( min_blks * fs_blk_sz + headroom_bytes ))
            # Align partition 2 length to a 4 MiB boundary
            target_p2_mib=$(( ((target_p2_bytes + 1048575) / 1048576 + 3) / 4 * 4 ))
            shrink_target_sectors=$(( target_p2_mib * 2048 ))

            read -r p2_start_sectors cur_p2_sectors < <(
                sfdisk -d "$LOOP_DEV" | awk -v p="$root_part" '
                    $1 == p {
                        s = $0; sub(/.*start=[[:space:]]*/, "", s); s += 0;
                        z = $0; sub(/.*size=[[:space:]]*/, "", z);  z += 0;
                        printf "%d %d\n", s, z;
                    }
                '
            )
            if (( p2_start_sectors > 0 && shrink_target_sectors > 0 && shrink_target_sectors + 65536 < cur_p2_sectors )); then
                target_fs_k=$(( shrink_target_sectors / 2 ))
                log "Auto-shrinking ext4 rootfs ($((cur_p2_sectors / 2048)) MiB -> ${target_p2_mib} MiB, +${SHRINK_HEADROOM_MB} MiB free headroom)"
                if ! resize2fs "$root_part" "${target_fs_k}K"; then
                    warn "Estimated shrink target rejected by resize2fs; falling back to resize2fs -M"
                    resize2fs -M "$root_part"
                fi
                local actual_blks actual_bytes
                actual_blks="$(dumpe2fs -h "$root_part" 2>/dev/null | awk -F: '/^Block count:/{gsub(/[[:space:]]/,"",$2); print $2}')"
                actual_bytes=$(( actual_blks * fs_blk_sz ))
                if (( actual_bytes > shrink_target_sectors * 512 )); then
                    target_p2_mib=$(( ((actual_bytes + 1048575) / 1048576 + 3) / 4 * 4 ))
                    shrink_target_sectors=$(( target_p2_mib * 2048 ))
                fi
                e2_rc=0
                e2fsck -f -y "$root_part" >/dev/null 2>&1 || e2_rc=$?
                (( e2_rc <= 2 )) || err "Post-shrink e2fsck failed on $root_part (rc=$e2_rc)"
            else
                shrink_target_sectors=0
            fi
        fi
    fi

    if command -v zerofree >/dev/null 2>&1; then
        zerofree "$root_part" || true
    fi
    unmount_image

    if (( shrink_target_sectors > 0 && p2_start_sectors > 0 )); then
        local final_end_sectors final_img_bytes verify_loop new_boot_puuid new_root_puuid
        echo ", ${shrink_target_sectors}" | sfdisk --no-reread -N 2 "$OUT_IMG" >/dev/null
        final_end_sectors=$(( p2_start_sectors + shrink_target_sectors ))
        final_img_bytes=$(( ((final_end_sectors * 512 + 4194303) / 4194304) * 4194304 ))
        truncate -s "$final_img_bytes" "$OUT_IMG"

        verify_loop="$(losetup -fP --show -r "$OUT_IMG")"
        partprobe "$verify_loop" 2>/dev/null || true
        udevadm settle 2>/dev/null || sleep 1
        new_boot_puuid="$(blkid -s PARTUUID -o value "${verify_loop}p1")"
        new_root_puuid="$(blkid -s PARTUUID -o value "${verify_loop}p2")"
        if [[ "$new_boot_puuid" != "$orig_boot_puuid" || "$new_root_puuid" != "$orig_root_puuid" ]]; then
            losetup -d "$verify_loop" 2>/dev/null || true
            err "PARTUUID changed during auto-shrink ($orig_boot_puuid/$orig_root_puuid -> $new_boot_puuid/$new_root_puuid)"
        fi
        if ! e2fsck -n -f "${verify_loop}p2" >/dev/null 2>&1; then
            losetup -d "$verify_loop" 2>/dev/null || true
            err "Truncated image failed read-only e2fsck verification"
        fi
        losetup -d "$verify_loop" 2>/dev/null || true
        ok "Auto-shrunk raw image to $(du -h --apparent-size "$OUT_IMG" | awk '{print $1}') (PARTUUID=$new_root_puuid verified)"
    fi
    ok "Image finalized (ext4) & cleanly unmounted: $OUT_IMG"
}

stage_compress() {
    unmount_image
    [[ -f "$OUT_IMG" ]] || err "Missing $OUT_IMG"
    log "Compressing $OUT_IMG -> ${OUT_IMG}.xz using multi-threaded xz"
    xz -f -k -T 0 -6 "$OUT_IMG"
    (
        cd "$OUT_DIR"
        sha256sum "$IMG_NAME" "${IMG_NAME}.xz" > "${IMG_NAME}.sha256"
        awk '/\.xz$/{print}' "${IMG_NAME}.sha256" > "${IMG_NAME}.xz.sha256"
    )
    if [[ -n "${SUDO_UID:-}" && -n "${SUDO_GID:-}" ]]; then
        chown -R "${SUDO_UID}:${SUDO_GID}" "$OUT_DIR" 2>/dev/null || true
    fi
    ok "Compressed image & SHA256 sums ready in $OUT_DIR:"
    ls -lh "$OUT_IMG" "${OUT_IMG}.xz" "${IMG_NAME}.sha256" "${IMG_NAME}.xz.sha256" 2>/dev/null >&2 || ls -lh "$OUT_DIR" >&2
}

# ─── Stage Flash & SSH Key Deploy ────────────────────────────────────────────
stage_flash() {
    local dev="${FLASH_DEV:-}"
    [[ -n "$dev" && -b "$dev" ]] || err "Usage: sudo FLASH_DEV=/dev/sdX $0 flash"
    [[ -f "$OUT_IMG" ]] || err "Image not built yet: $OUT_IMG"
    [[ "$(lsblk -dno TYPE "$dev")" == "disk" ]] || err "$dev is not a whole disk"
    local rootdisk
    rootdisk="$(lsblk -no PKNAME "$(findmnt -no SOURCE /)" 2>/dev/null | head -1)"
    [[ "/dev/$rootdisk" != "$dev" ]] || err "Refusing to overwrite host root disk $dev"
    if lsblk -nro MOUNTPOINTS "$dev" | grep -q .; then
        err "$dev has mounted partitions — unmount them first"
    fi
    unmount_image
    log "Flashing $OUT_IMG -> $dev"
    dd if="$OUT_IMG" of="$dev" bs=4M status=progress conv=fsync
    sync
    partprobe "$dev" 2>/dev/null || true
    ok "Successfully flashed $dev"
}

stage_deploy_ssh() {
    local dev="${DEPLOY_SSH_DEV:-}"
    local pub="${DEPLOY_SSH_PUBKEY:-$HOME/.ssh/id_ed25519.pub}"
    [[ -n "$dev" && -b "$dev" ]] || err "Usage: sudo DEPLOY_SSH_DEV=/dev/sdX [DEPLOY_SSH_PUBKEY=...] $0 deploy-ssh"
    [[ -f "$pub" ]] || err "SSH public key not found: $pub"
    local p2="${dev}2"
    [[ -b "$p2" ]] || p2="${dev}p2"
    local mnt
    mnt="$(mktemp -d)"
    mount "$p2" "$mnt"
    install -d -m 700 -o 1000 -g 1000 "$mnt/home/kali/.ssh"
    install -m 600 -o 1000 -g 1000 "$pub" "$mnt/home/kali/.ssh/authorized_keys"
    sync
    umount "$mnt"
    rmdir "$mnt"
    ok "Deployed SSH public key ($pub) to kali user on $dev"
}

# ─── CLI Dispatch ────────────────────────────────────────────────────────────
case "${1:-}" in
    -h|--help|help)
        sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'
        exit 0
        ;;
esac

require_root "$@"

STAGES=("$@")
[[ ${#STAGES[@]} -gt 0 ]] || STAGES=(all)

for s in "${STAGES[@]}"; do
    case "$s" in
        check)       stage_check ;;
        fetch)       stage_check; FORCE_FETCH=1 stage_fetch ;;
        rootfs)      stage_check; stage_fetch; stage_rootfs ;;
        image)       stage_check; stage_fetch; stage_rootfs; stage_image ;;
        mount)       stage_check; stage_mount ;;
        kernel)      stage_check; stage_fetch; stage_mount; stage_kernel ;;
        drivers)     stage_check; stage_fetch; stage_mount; stage_drivers ;;
        packages)    stage_check; stage_fetch; stage_mount; stage_packages ;;
        apps)        stage_check; stage_fetch; stage_mount; stage_apps ;;
        launcher)    stage_check; stage_mount; stage_launcher ;;
        boot)        stage_check; stage_fetch; stage_mount; stage_boot ;;
        configs)     stage_check; stage_fetch; stage_mount; stage_configs ;;
        tweaks)      stage_check; stage_mount; stage_tweaks ;;
        verify)      stage_check; stage_mount; stage_verify ;;
        finalize)    stage_check; stage_mount; stage_finalize ;;
        compress)    stage_compress ;;
        flash)       stage_flash ;;
        deploy-ssh)  stage_deploy_ssh ;;
        all)
            stage_check
            stage_fetch
            stage_rootfs
            stage_image
            stage_mount
            stage_kernel
            stage_drivers
            stage_packages
            stage_apps
            stage_launcher
            stage_boot
            stage_configs
            stage_tweaks
            stage_verify
            stage_finalize
            stage_compress
            ;;
        *)
            err "Unknown stage '$s' (run $0 --help)"
            ;;
    esac
done
