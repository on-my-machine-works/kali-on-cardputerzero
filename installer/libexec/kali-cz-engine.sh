#!/bin/sh
# kali-cz-engine.sh — Unmounted Block/Partition Engine for Kali Cyberdeck Installer
#
# Modes:
#   kali-cz-engine.sh dualboot --disk <dev> --xz-rel <relpath-on-p2>|--xz-file <path> \
#                              --sha256 <hex> --stock-mb <mb> [--status <file>] [--stream-bin <path>]
#   kali-cz-engine.sh replace  --disk <dev> --xz-rel <relpath-on-p2>|--xz-file <path> \
#                              --sha256 <hex> [--status <file>] [--stream-bin <path>]
#   kali-cz-engine.sh switch-os <kali|stock> [--boot-dir /boot/firmware]
#   kali-cz-engine.sh snapshot-stock [--boot-dir /boot/firmware]
#   kali-cz-engine.sh preflight --disk <dev> [--boot-dir /boot/firmware] [--xz-file <path>]
#   kali-cz-engine.sh remove-dualboot --disk <dev> [--boot-dir /boot/firmware]
#
# Written in strict POSIX /bin/sh so it runs identically inside minimal Debian/RPi
# initramfs (dash/busybox) and in host/loop-device integration tests.

set -eu

STATUS_FILE=""
MODE_LABEL="INSTALL"

log_info() {
    printf '[INFO] %s\n' "$1" >&2
}

update_status() {
    st_state="$1"
    st_pct="$2"
    st_phase="$3"
    st_detail="${4:-}"
    st_sub="${5:-}"
    if [ -n "$st_detail" ]; then
        echo "[$MODE_LABEL $st_pct%] $st_phase - $st_detail" >&2
    else
        echo "[$MODE_LABEL $st_pct%] $st_phase" >&2
    fi
    if [ -n "$STATUS_FILE" ]; then
        cat > "${STATUS_FILE}.tmp" <<EOF
STATE=${st_state}
MODE=${MODE_LABEL}
PCT=${st_pct}
PHASE=${st_phase}
DETAIL=${st_detail}
SUBDETAIL=${st_sub}
EOF
        mv -f "${STATUS_FILE}.tmp" "$STATUS_FILE"
    fi
}

part_dev() {
    d="$1"
    n="$2"
    case "$d" in
        *[0-9]) printf '%sp%s\n' "$d" "$n" ;;
        *)      printf '%s%s\n' "$d" "$n" ;;
    esac
}

refresh_parts() {
    disk="$1"
    partprobe "$disk" 2>/dev/null || partx -u "$disk" 2>/dev/null || blockdev --rereadpt "$disk" 2>/dev/null || true
    if command -v udevadm >/dev/null 2>&1; then
        udevadm settle --timeout=5 2>/dev/null || true
    else
        sleep 1
    fi
    # Fallback mknod from sysfs in minimal initramfs if udev has not created nodes yet
    dbase="${disk##*/}"
    for n in 1 2 3; do
        pnode="$(part_dev "$disk" "$n")"
        pbase="${pnode##*/}"
        if [ ! -b "$pnode" ] && [ -r "/sys/class/block/${dbase}/${pbase}/dev" ]; then
            majmin="$(cat "/sys/class/block/${dbase}/${pbase}/dev")"
            maj="${majmin%:*}"
            min="${majmin#*:}"
            mknod "$pnode" b "$maj" "$min" 2>/dev/null || true
        fi
    done
}

unmount_disk_parts() {
    disk="$1"
    for n in 1 2 3 4; do
        p="$(part_dev "$disk" "$n")"
        if [ -b "$p" ]; then
            umount "$p" 2>/dev/null || umount -l "$p" 2>/dev/null || true
        fi
    done
}

# Parse first 512 bytes of uncompressed MBR image via POSIX od + awk
parse_mbr_file() {
    mbr_bin="$1"
    od -An -v -tu1 "$mbr_bin" | awk '
    {
        for (i = 1; i <= NF; i++) b[++n] = $i + 0;
    }
    END {
        if (n < 512 || b[511] != 85 || b[512] != 170) {
            print "MBR_VALID=0";
            exit 0;
        }
        p1_type = b[446 + 4 + 1];
        p1_lba  = b[446 + 8 + 1] + b[446 + 9 + 1]*256 + b[446 + 10 + 1]*65536 + b[446 + 11 + 1]*16777216;
        p1_sec  = b[446 + 12 + 1] + b[446 + 13 + 1]*256 + b[446 + 14 + 1]*65536 + b[446 + 15 + 1]*16777216;

        p2_type = b[462 + 4 + 1];
        p2_lba  = b[462 + 8 + 1] + b[462 + 9 + 1]*256 + b[462 + 10 + 1]*65536 + b[462 + 11 + 1]*16777216;
        p2_sec  = b[462 + 12 + 1] + b[462 + 13 + 1]*256 + b[462 + 14 + 1]*65536 + b[462 + 15 + 1]*16777216;

        printf "MBR_VALID=1\n";
        printf "IMG_P1_TYPE=%.0f\nIMG_P1_START=%.0f\nIMG_P1_SECTORS=%.0f\n", p1_type, p1_lba, p1_sec;
        printf "IMG_P2_TYPE=%.0f\nIMG_P2_START=%.0f\nIMG_P2_SECTORS=%.0f\n", p2_type, p2_lba, p2_sec;
        printf "IMG_END_SECTORS=%.0f\n", (p2_lba + p2_sec);
    }'
}

# Configure M5IOE1 GPIO line 9 (IO9 / PWM3 pad) output-low at boot on flashed Kali rootfs.
# When pwm_bl_m5stack blanks the backlight (brightness=0 -> state.enabled=false), m5ioe1
# clears M5IOE1_PWM_EN_BIT and falls back to IO9's GPIO state; without driving IO9 low,
# IO9 pulls high and drives the LCD backlight to 100% brightness during screen sleep.
install_m5ioe1_backlight_fix() {
    kr="$1"
    [ -d "$kr/etc/systemd/system" ] || return 0

    mkdir -p "$kr/usr/lib/czctl" "$kr/etc/systemd/system/czctl.service.d"
    cat > "$kr/usr/lib/czctl/m5ioe1-bl-init.py" <<'EOF'
#!/usr/bin/env python3
"""Drive M5IOE1 GPIO line 9 (IO9 / PWM3) output-low so PWM disable blanks the LCD."""
import fcntl
import glob
import os
import struct
import time

GPIO_GET_CHIPINFO_IOCTL = 0x8044B401
GPIO_V2_GET_LINE_IOCTL = 0xC250B407
GPIO_V2_LINE_SET_VALUES_IOCTL = 0xC010B40F
GPIO_V2_LINE_FLAG_OUTPUT = 1 << 3
GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES = 2
BACKLIGHT_LINE = 9


def try_init_m5ioe1() -> bool:
    for path in sorted(glob.glob("/dev/gpiochip*")):
        try:
            fd = os.open(path, os.O_RDONLY | os.O_CLOEXEC)
        except OSError:
            continue
        try:
            info = bytearray(68)
            fcntl.ioctl(fd, GPIO_GET_CHIPINFO_IOCTL, info)
            label = bytes(info[32:64]).split(b"\0", 1)[0]
            if label != b"m5ioe1":
                continue
            req = bytearray(592)
            struct.pack_into("<I", req, 0, BACKLIGHT_LINE)
            struct.pack_into("<32s", req, 256, b"czctl-bl-off")
            struct.pack_into("<QI", req, 288, GPIO_V2_LINE_FLAG_OUTPUT, 1)
            struct.pack_into("<IIQQ", req, 320, GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES, 0, 0, 1)
            struct.pack_into("<I", req, 560, 1)
            fcntl.ioctl(fd, GPIO_V2_GET_LINE_IOCTL, req)
            line_fd = struct.unpack_from("<i", req, 588)[0]
            if line_fd >= 0:
                try:
                    vals = bytearray(struct.pack("<QQ", 0, 1))
                    fcntl.ioctl(line_fd, GPIO_V2_LINE_SET_VALUES_IOCTL, vals)
                finally:
                    os.close(line_fd)
            return True
        except OSError:
            continue
        finally:
            os.close(fd)
    return False


for _ in range(30):
    if try_init_m5ioe1():
        break
    time.sleep(0.1)
EOF
    chmod 0755 "$kr/usr/lib/czctl/m5ioe1-bl-init.py"

    cat > "$kr/etc/systemd/system/czctl.service.d/10-m5ioe1-backlight.conf" <<'EOF'
[Service]
ExecStartPre=-+/usr/bin/python3 /usr/lib/czctl/m5ioe1-bl-init.py
EOF
}

install_cyw43439_reboot_fix() {
    kr="$1"
    [ -d "$kr/usr/lib/systemd" ] || [ -d "$kr/etc/systemd" ] || return 0

    mkdir -p "$kr/usr/lib/systemd/system-shutdown"
    cat > "$kr/usr/lib/systemd/system-shutdown/cz-cyw43439-reset" <<'EOF'
#!/bin/sh
# Hardware-reset CYW43439 SDIO WLAN (WL_ON = GPIO41) on warm reboot so the next
# OS (Stock OS or Kali) never hits brcmf_sdio_verifymemory / SDHCI inhibit stalls.
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

case "${1:-}" in
    reboot|kexec) ;;
    *) exit 0 ;;
esac

if [ -d /sys/bus/sdio/drivers/brcmfmac ]; then
    for fn in /sys/bus/sdio/drivers/brcmfmac/mmc*:0001:*; do
        [ -L "$fn" ] || continue
        printf '%s' "${fn##*/}" > /sys/bus/sdio/drivers/brcmfmac/unbind 2>/dev/null || true
    done
fi

for host in /sys/bus/platform/drivers/mmc-bcm2835/*.mmcnr; do
    [ -L "$host" ] || continue
    printf '%s' "${host##*/}" > /sys/bus/platform/drivers/mmc-bcm2835/unbind 2>/dev/null || true
done

if [ -x /usr/bin/pinctrl ] && /usr/bin/pinctrl get 41 2>/dev/null | grep -q 'WL_ON'; then
    /usr/bin/pinctrl set 41 op dl >/dev/null 2>&1 || true
    sleep 0.15 2>/dev/null || sleep 1
    /usr/bin/pinctrl set 41 op dh >/dev/null 2>&1 || true
    sleep 0.05 2>/dev/null || true
fi

exit 0
EOF
    chmod 0755 "$kr/usr/lib/systemd/system-shutdown/cz-cyw43439-reset"
}

enable_ext4_noinit_itable() {
    fstab_p="$1"
    [ -f "$fstab_p" ] || return 0
    awk '
        /^[[:space:]]*#/ || NF < 4 { print; next }
        $2 == "/" && $3 == "ext4" && $4 !~ /(^|,)noinit_itable(,|$)/ && $4 !~ /(^|,)init_itable=/ {
            $4 = $4 ",noinit_itable"
            printf "%s\t%s\t%s\t%s\t%s\t%s\n", $1, $2, $3, $4, (NF>=5?$5:"0"), (NF>=6?$6:"1")
            next
        }
        { print }
    ' "$fstab_p" > "${fstab_p}.tmp" && chmod 0644 "${fstab_p}.tmp" && mv -f "${fstab_p}.tmp" "$fstab_p"
}

stamp_firstboot_caches() {
    kr="$1"
    sbin_ui="$2"
    [ -d "$kr/usr" ] || return 0
    if [ -x "$kr/usr/sbin/ldconfig" ]; then
        "$kr/usr/sbin/ldconfig" -X -r "$kr" 2>/dev/null || true
    elif [ -x "$kr/sbin/ldconfig" ]; then
        "$kr/sbin/ldconfig" -X -r "$kr" 2>/dev/null || true
    fi
    if [ -n "$sbin_ui" ] && [ -x "$sbin_ui" ]; then
        "$sbin_ui" --stamp-systemd-updated "$kr" 2>/dev/null || true
    fi
}

restore_stock_boot_on_p1() {
    p1_dev="$1"
    work_dir="$2"
    mkdir -p "$work_dir/rescue_p1"
    if mount -t vfat "$p1_dev" "$work_dir/rescue_p1" 2>/dev/null; then
        if [ -f "$work_dir/rescue_p1/config.stock.txt" ]; then
            cp -f "$work_dir/rescue_p1/config.stock.txt" "$work_dir/rescue_p1/config.txt.tmp"
            sync
            mv -f "$work_dir/rescue_p1/config.txt.tmp" "$work_dir/rescue_p1/config.txt"
        fi
        if [ -f "$work_dir/rescue_p1/cmdline.stock.txt" ]; then
            cp -f "$work_dir/rescue_p1/cmdline.stock.txt" "$work_dir/rescue_p1/cmdline.txt.tmp"
            sync
            mv -f "$work_dir/rescue_p1/cmdline.txt.tmp" "$work_dir/rescue_p1/cmdline.txt"
        fi
        rm -f "$work_dir/rescue_p1/initramfs-kali-installer" \
              "$work_dir/rescue_p1/kali-install.plan"
        sync
        umount "$work_dir/rescue_p1" 2>/dev/null || true
    fi
}

is_kali_boot_config() {
    grep -q '^[[:space:]]*os_prefix=kali/' "$1" 2>/dev/null
}

is_staging_boot_config() {
    grep -q '^[[:space:]]*initramfs[[:space:]][[:space:]]*initramfs-kali-installer' "$1" 2>/dev/null
}

is_staging_cmdline() {
    grep -q 'kali_cz_install=1' "$1" 2>/dev/null
}

# A snapshot taken only at install time would undo every later host edit on the
# way back from Kali. Skip the Kali and staging configs: they are not the host's.
refresh_stock_snapshot() {
    rs_dir="$1"
    rs_cfg="$rs_dir/config.txt"
    rs_cmd="$rs_dir/cmdline.txt"
    if [ -s "$rs_cfg" ] && ! is_kali_boot_config "$rs_cfg" && ! is_staging_boot_config "$rs_cfg"; then
        cp -f "$rs_cfg" "$rs_dir/config.stock.txt.tmp"
        sync
        mv -f "$rs_dir/config.stock.txt.tmp" "$rs_dir/config.stock.txt"
    fi
    if [ -s "$rs_cmd" ] && ! is_staging_cmdline "$rs_cmd"; then
        cp -f "$rs_cmd" "$rs_dir/cmdline.stock.txt.tmp"
        sync
        mv -f "$rs_dir/cmdline.stock.txt.tmp" "$rs_dir/cmdline.stock.txt"
    fi
    sync
}

# Dual-Boot rewrites the partition table with p1, p2 and its own p3, so any
# other partition would be lost. p3 is ours if a boot file on p1 names its
# PARTUUID: the marker of an unfinished install, the state file, or Kali's
# cmdline.txt.
check_kali_partition() {
    ck_disk="$1"
    ck_boot="$2"
    ck_p3="$(part_dev "$ck_disk" 3)"
    ck_dump="$(sfdisk -d "$ck_disk")" || return 1
    ck_other="$(printf '%s\n' "$ck_dump" | awk -v p1="$(part_dev "$ck_disk" 1)" \
        -v p2="$(part_dev "$ck_disk" 2)" -v p3="$ck_p3" \
        '$2 == ":" && /start=/ && $1 != p1 && $1 != p2 && $1 != p3 { print $1; exit }')"
    if [ -n "$ck_other" ]; then
        echo "Card has an extra partition (${ck_other##*/}). Back it up, then flash from a PC." >&2
        return 1
    fi
    printf '%s\n' "$ck_dump" | awk -v p3="$ck_p3" '$1 == p3 { found=1 } END { exit !found }' || return 0
    ck_id="$(printf '%s\n' "$ck_dump" | awk '/^label-id:/ { sub(/^0x/, "", $2); print $2 }')"
    for ck_file in kali-dualboot.pending kali-dualboot.state kali/cmdline.txt; do
        if grep -qiE "PARTUUID=${ck_id}-03([[:space:]]|\$)" "$ck_boot/$ck_file" 2>/dev/null; then
            return 0
        fi
    done
    echo "Partition ${ck_p3##*/} is not Kali's. Back it up, then flash from a PC." >&2
    return 1
}

make_work_dir() {
    mkdir -p /tmp
    if command -v mktemp >/dev/null 2>&1; then
        mktemp -d "/tmp/$1.XXXXXX"
    else
        d="/tmp/$1.$$"
        rm -rf "$d"
        mkdir -p "$d"
        printf '%s\n' "$d"
    fi
}

file_size_bytes() {
    wc -c < "$1" | awk '{print $1}'
}

file_link_count() {
    ls -ldn "$1" 2>/dev/null | awk '{print $2 + 0}'
}

seed_install_clock() {
    clock_cmd="${KCI_DATE:-date}"
    plan_epoch="${INSTALL_EPOCH:-0}"
    case "$plan_epoch" in
        0*|*[!0-9]*|???????????*) plan_epoch=0 ;;
    esac
    # Cover the gap between plan creation and Stock's last unmount. Never
    # move a working RTC backwards, or derive UTC from local-time FAT metadata.
    if [ "$plan_epoch" -gt 1700000000 ]; then
        target_epoch=$((plan_epoch + 300))
        now_epoch="$("$clock_cmd" +%s || echo 0)"
        if [ "$now_epoch" -lt "$target_epoch" ]; then
            if ! "$clock_cmd" -s "@$target_epoch" >/dev/null; then
                echo "[WARN] Could not advance clock to epoch $target_epoch" >&2
            fi
        fi
    fi
    log_info "INSTALL_EPOCH=$plan_epoch UTC=$("$clock_cmd" -u || echo unknown)"
}

require_unmounted() {
    # Match major:minor so aliases for the partition cannot bypass this check.
    [ -b "$1" ] || return 0
    dev_id="$(cat "/sys/class/block/${1##*/}/dev")" || return 1
    if ! awk -v id="$dev_id" '$3 == id { mounted=1 } END { exit mounted+0 }' /proc/self/mountinfo; then
        echo "Cannot verify $1 is unmounted" >&2
        return 1
    fi
}

run_e2fsck_checked() {
    e2_bin="$1"
    e2_dev="$2"
    shift 2
    require_unmounted "$e2_dev" || return 1
    seed_install_clock
    for attempt in 1 2; do
        fsck_rc=0
        "$e2_bin" --run-e2fsck "$STATUS_FILE" "$@" "$e2_dev" || fsck_rc=$?
        log_info "$e2_dev attempt=$attempt fsck_rc=$fsck_rc"
        [ "$fsck_rc" -ne 0 ] || return 0
        # Only corrected/reboot bits permit a retry. Require a clean final pass.
        [ "$fsck_rc" -lt 4 ] || break
    done
    echo "e2fsck did not confirm a clean filesystem on $e2_dev (rc=$fsck_rc)" >&2
    return "$fsck_rc"
}

# Do not hide a failed resize2fs -P behind awk or assume a zero minimum
# when using -f. Keep the block counts as decimal strings until shell math.
minimum_stock_sectors() {
    fs_header="$(LC_ALL=C dumpe2fs -h "$1")" || return 1
    block_size="$(printf '%s\n' "$fs_header" | awk '/^Block size:/ {print $NF}')"
    estimate="$(LC_ALL=C resize2fs -P "$1")" || return 1
    min_blocks="$(printf '%s\n' "$estimate" | awk '/minimum size/ {print $NF}')"
    if ! [ "$block_size" -gt 0 ] || ! [ "$min_blocks" -gt 0 ]; then
        echo "Cannot determine minimum ext4 size on $1" >&2
        return 1
    fi
    min_bytes=$((min_blocks * block_size + 536870912)) # 512 MiB headroom
    echo $(( ((min_bytes + 1048575) / 1048576) * 2048 ))
}

# Only called after run_e2fsck_checked, with no intervening mount. The
# timestamp check can still fail with an old clock or a future s_mtime.
run_stock_shrink() {
    shrink_dev="$1"
    min_sectors="$2"
    target_sectors="$3"
    shift 3
    require_unmounted "$shrink_dev" || return 1
    # -f bypasses resize2fs size checks too. Compare in 512-byte sectors
    # against the checked ext4 minimum (with headroom) and actual device.
    if [ -b "$shrink_dev" ]; then
        capacity="$(blockdev --getsz "$shrink_dev")" || return 1
    else
        image_bytes="$(file_size_bytes "$shrink_dev")" || return 1
        capacity=$((image_bytes / 512))
    fi
    if ! [ "$min_sectors" -gt 0 ] || ! [ "$target_sectors" -ge "$min_sectors" ] ||
       ! [ "$target_sectors" -le "$capacity" ]; then
        echo "Unsafe resize on $shrink_dev (sectors: target=$target_sectors min=$min_sectors capacity=$capacity)" >&2
        return 1
    fi
    shrink_target="$((target_sectors / 2))K"
    resize_rc=0
    "$STREAM_BIN" --run-resize2fs "$STATUS_FILE" "$@" "$shrink_dev" "$shrink_target" --force || resize_rc=$?
    log_info "$shrink_dev target=$shrink_target resize_rc=$resize_rc"
    if [ "$resize_rc" -ne 0 ]; then
        echo "resize2fs failed on $shrink_dev (target=$shrink_target, rc=$resize_rc)" >&2
        return "$resize_rc"
    fi
}

find_stream_bin() {
    explicit="$1"
    if [ -n "$explicit" ] && [ -x "$explicit" ]; then
        printf '%s\n' "$explicit"
        return 0
    fi
    case "$0" in
        */*) self_dir="${0%/*}" ;;
        *)   self_dir="." ;;
    esac
    self_dir="$(CDPATH='' cd -- "$self_dir" && pwd)"
    for cand in \
        "$self_dir/kali-cz-initrd-ui" \
        "$self_dir/../src/kali-cz-initrd-ui" \
        "/usr/lib/kali-cyberdeck-installer/kali-cz-initrd-ui" \
        "/usr/bin/kali-cz-initrd-ui"; do
        if [ -x "$cand" ]; then
            printf '%s\n' "$cand"
            return 0
        fi
    done
    return 1
}

run_dualboot() {
    DISK=""
    XZ_REL=""
    XZ_FILE=""
    EXPECTED_SHA=""
    STOCK_MB="0"
    INSTALL_TAG_ARG="${INSTALL_TAG:-}"
    STREAM_BIN_ARG=""

    while [ $# -gt 0 ]; do
        case "$1" in
            --disk)       DISK="$2"; shift 2 ;;
            --xz-rel)     XZ_REL="$2"; shift 2 ;;
            --xz-file)    XZ_FILE="$2"; shift 2 ;;
            --sha256)     EXPECTED_SHA="$2"; shift 2 ;;
            --stock-mb)   STOCK_MB="$2"; shift 2 ;;
            --tag)        INSTALL_TAG_ARG="$2"; shift 2 ;;
            --status)     STATUS_FILE="$2"; shift 2 ;;
            --stream-bin) STREAM_BIN_ARG="$2"; shift 2 ;;
            *) echo "Unknown dualboot arg: $1" >&2; return 2 ;;
        esac
    done

    MODE_LABEL="DUAL-BOOT"
    export KCI_MODE_LABEL="$MODE_LABEL"

    [ -n "$DISK" ] && [ -b "$DISK" ] || { echo "Invalid --disk: $DISK" >&2; return 1; }
    STREAM_BIN="$(find_stream_bin "$STREAM_BIN_ARG")" || { echo "kali-cz-initrd-ui missing" >&2; return 1; }

    P1_DEV="$(part_dev "$DISK" 1)"
    P2_DEV="$(part_dev "$DISK" 2)"
    P3_DEV="$(part_dev "$DISK" 3)"

    WORK=""
    SAFE_TO_ROLLBACK=1
    cleanup_dualboot() {
        rc=$?
        set +e
        if [ -n "$WORK" ]; then
            for mp in "$WORK/kali_root" "$WORK/kali_boot_src" "$WORK/boot_fw" "$WORK/src_p2" "$WORK/rescue_p1"; do
                umount "$mp" 2>/dev/null || true
            done
        fi
        if [ "$rc" -ne 0 ]; then
            update_status "ERROR" 0 "Dual-Boot install aborted" "Check logs; restoring original boot" ""
            if [ "$SAFE_TO_ROLLBACK" -eq 1 ] && [ -n "$WORK" ]; then
                restore_stock_boot_on_p1 "$P1_DEV" "$WORK"
            fi
        fi
        if [ -n "$WORK" ]; then
            rm -rf "$WORK"
        fi
        exit "$rc"
    }
    trap cleanup_dualboot 0
    WORK="$(make_work_dir kali-eng)"

    update_status "RUNNING" 3 "Checking SD layout & archive" "Unmounting target partitions" "$DISK"
    unmount_disk_parts "$DISK"
    refresh_parts "$DISK"

    # First restore Stock boot files on p1 so any pre-partition abort boots Stock cleanly
    restore_stock_boot_on_p1 "$P1_DEV" "$WORK"

    mkdir -p "$WORK/boot_fw"
    mount -t vfat -o ro "$P1_DEV" "$WORK/boot_fw"
    check_kali_partition "$DISK" "$WORK/boot_fw"
    umount "$WORK/boot_fw"

    # Inspect archive on p2 (or external XZ_FILE) and capture existing Wi-Fi profiles early
    mkdir -p "$WORK/src_p2" "$WORK/saved_wifi"
    SRC_XZ="$XZ_FILE"
    SRC_XZ_NLINK=1
    if [ -n "$XZ_REL" ]; then
        mount -t ext4 -o ro "$P2_DEV" "$WORK/src_p2"
        SRC_XZ="$WORK/src_p2/${XZ_REL#/}"
        if [ -d "$WORK/src_p2/etc/NetworkManager/system-connections" ]; then
            for nmf in "$WORK/src_p2/etc/NetworkManager/system-connections/"*.nmconnection; do
                [ -f "$nmf" ] || continue
                nmb="${nmf##*/}"
                case "$nmb" in
                    wifi-router*|router-*|usb0-*) continue ;;
                esac
                if grep -q '\[wifi\]' "$nmf" 2>/dev/null; then
                    (umask 077 && cat "$nmf" > "$WORK/saved_wifi/$nmb") 2>/dev/null || true
                fi
            done
        fi
    fi
    [ -f "$SRC_XZ" ] || { echo "Archive not found: $SRC_XZ" >&2; exit 1; }
    SRC_XZ_BYTES="$(file_size_bytes "$SRC_XZ")"
    if [ -n "$XZ_REL" ]; then
        SRC_XZ_NLINK="$(file_link_count "$SRC_XZ")"
        [ -n "$SRC_XZ_NLINK" ] && [ "$SRC_XZ_NLINK" -ge 1 ] || SRC_XZ_NLINK=1
    fi

    # Extract first 512 bytes of uncompressed image to inspect MBR geometry
    (xz -dc "$SRC_XZ" 2>/dev/null || true) | dd of="$WORK/img.mbr" bs=512 count=1 2>/dev/null
    eval "$(parse_mbr_file "$WORK/img.mbr")"
    if [ "${MBR_VALID:-0}" != "1" ] || [ "${IMG_P2_SECTORS:-0}" -le 0 ]; then
        echo "Invalid MBR inside Kali image" >&2
        exit 1
    fi

    mount -t vfat -o ro "$P1_DEV" "$WORK/boot_fw"
    check_boot_space "$WORK/boot_fw" "$SRC_XZ" "$IMG_P1_START"
    umount "$WORK/boot_fw"

    # Read current disk geometry & MBR label-id so Stock PARTUUIDs never change!
    # Use %.0f in awk so >1 TB SDXC sector counts (>2^31) never truncate in 32-bit mawk %d.
    DISK_BYTES="$(blockdev --getsize64 "$DISK")"
    TOTAL_SECTORS="$(blockdev --getsz "$DISK")"
    SFDISK_DUMP="$(sfdisk -d "$DISK")"
    LABEL_ID="$(printf '%s\n' "$SFDISK_DUMP" | awk '/^label-id:/{print $2}')"
    eval "$(printf '%s\n' "$SFDISK_DUMP" | awk -v p1="$P1_DEV" -v p2="$P2_DEV" '
        $1 == p1 {
            line = $0;
            sub(/.*start=[[:space:]]*/, "", line); p1s = line + 0;
            line = $0;
            sub(/.*size=[[:space:]]*/, "", line);  p1z = line + 0;
        }
        $1 == p2 {
            line = $0;
            sub(/.*start=[[:space:]]*/, "", line); p2s = line + 0;
            line = $0;
            sub(/.*size=[[:space:]]*/, "", line);  p2z = line + 0;
        }
        END {
            printf "DISK_P1_START=%.0f\nDISK_P1_SIZE=%.0f\nDISK_P2_START=%.0f\nDISK_P2_SIZE=%.0f\n", p1s, p1z, p2s, p2z;
        }
    ')"

    [ "$DISK_P1_SIZE" -gt 0 ] && [ "$DISK_P2_SIZE" -gt 0 ] || { echo "Unexpected partition table" >&2; exit 1; }
    log_info "Disk $DISK: $((DISK_BYTES / 1048576)) MiB (id=${LABEL_ID:-dos}), xz=$((SRC_XZ_BYTES / 1048576)) MiB"

    # Decide whether we can evacuate temporary SRC_XZ to the unallocated SD tail BEFORE
    # shrinking p2 so resize2fs does not waste 10-25+ minutes relocating 1.1+ GiB of high-LBA
    # archive blocks on large SD cards only to delete them afterward.
    MIB=1048576
    STAGED_IN_TAIL=0
    SHA_VERIFIED=0
    TAIL_START_MIB=0
    TAIL_OFFSET_BYTES=0
    if [ -n "$XZ_REL" ] && [ "$SRC_XZ_NLINK" -eq 1 ]; then
        XZ_MIB_CEIL=$(( (SRC_XZ_BYTES + MIB - 1) / MIB ))
        TAIL_START_MIB=$(( ((DISK_BYTES / MIB) - XZ_MIB_CEIL - 8) / 4 * 4 ))
        if [ "$TAIL_START_MIB" -gt 0 ]; then
            TAIL_OFFSET_BYTES=$(( TAIL_START_MIB * MIB ))
        fi
    fi

    if [ "$TAIL_OFFSET_BYTES" -gt 0 ]; then
        if [ -z "$EXPECTED_SHA" ]; then
            update_status "RUNNING" 6 "Computing SHA-256 checksum" "Hashing compressed Kali image..." ""
            EXPECTED_SHA="$(sha256sum "$SRC_XZ" | awk '{print $1}')"
            SHA_VERIFIED=1
        fi
        umount "$WORK/src_p2"

        run_e2fsck_checked "$STREAM_BIN" "$P2_DEV" 6 10 "Checking Original OS filesystem (p2)" "$P2_DEV"
        PRE_MIN_SECTORS="$(minimum_stock_sectors "$P2_DEV")"
        if [ "$STOCK_MB" -gt 0 ]; then
            EST_P2_SECTORS=$(( STOCK_MB * 2048 ))
        else
            EST_P2_SECTORS=$(( PRE_MIN_SECTORS + 3145728 ))
        fi
        if [ "$EST_P2_SECTORS" -lt "$PRE_MIN_SECTORS" ]; then
            EST_P2_SECTORS="$PRE_MIN_SECTORS"
        fi
        MAX_RAW_PART_S="$IMG_P2_SECTORS"
        if [ "$IMG_P1_SECTORS" -gt "$MAX_RAW_PART_S" ]; then
            MAX_RAW_PART_S="$IMG_P1_SECTORS"
        fi
        MIN_SAFE_TAIL_B=$(( (DISK_P2_START + EST_P2_SECTORS + MAX_RAW_PART_S) * 512 + 33554432 ))
        SHRINK_DELTA_B=$(( (DISK_P2_SIZE - EST_P2_SECTORS) * 512 ))

        if [ "$TAIL_OFFSET_BYTES" -ge "$MIN_SAFE_TAIL_B" ] && [ "$SHRINK_DELTA_B" -gt $(( SRC_XZ_BYTES * 2 )) ]; then
            P2_END_BYTES=$(( (DISK_P2_START + DISK_P2_SIZE) * 512 ))
            if [ "$P2_END_BYTES" -gt "$TAIL_OFFSET_BYTES" ]; then
                MAX_P2_BYTES=$(( TAIL_OFFSET_BYTES - (DISK_P2_START * 512) - 4194304 ))
                run_stock_shrink "$P2_DEV" "$PRE_MIN_SECTORS" "$((MAX_P2_BYTES / 512))" 10 12 \
                    "Clearing SD tail staging zone" "Reserving ${XZ_MIB_CEIL} MiB at SD tail"
            fi

            mount -t ext4 -o ro "$P2_DEV" "$WORK/src_p2"
            SRC_XZ="$WORK/src_p2/${XZ_REL#/}"
            update_status "RUNNING" 13 "Evacuating archive to SD tail" "Offset: ${TAIL_START_MIB} MiB (${XZ_MIB_CEIL} MiB)" "$DISK"
            "$STREAM_BIN" --stream-copy "$SRC_XZ" "$DISK" "$TAIL_OFFSET_BYTES" "$STATUS_FILE" "Evacuating archive to SD tail"
            umount "$WORK/src_p2"

            update_status "RUNNING" 18 "Verifying staged tail SHA-256" "Confirming integrity before unlink..." ""
            TAIL_SHA="$("$STREAM_BIN" --stream-read "$DISK" "$TAIL_OFFSET_BYTES" "$SRC_XZ_BYTES" | sha256sum | awk '{print $1}')"
            if [ "$TAIL_SHA" != "$EXPECTED_SHA" ]; then
                echo "Staged tail SHA-256 mismatch: expected $EXPECTED_SHA, got $TAIL_SHA" >&2
                exit 1
            fi

            # Safe to remove temporary .img.xz from p2 BEFORE shrinking p2!
            log_info "Tail SHA-256 verified; unlinking p2 cache before shrink"
            mount -t ext4 "$P2_DEV" "$WORK/src_p2"
            rm -f "$WORK/src_p2/${XZ_REL#/}" "$WORK/src_p2/${XZ_REL#/}.part"
            sync
            umount "$WORK/src_p2"
            STAGED_IN_TAIL=1
            SHA_VERIFIED=1
        fi
    else
        if [ -n "$EXPECTED_SHA" ]; then
            update_status "RUNNING" 8 "Verifying SHA-256 checksum" "Checking compressed Kali image..." ""
            got_sha="$(sha256sum "$SRC_XZ" | awk '{print $1}')"
            if [ "$got_sha" != "$EXPECTED_SHA" ]; then
                echo "SHA-256 mismatch: expected $EXPECTED_SHA, got $got_sha" >&2
                exit 1
            fi
            SHA_VERIFIED=1
        fi
        if [ -n "$XZ_REL" ]; then
            umount "$WORK/src_p2"
        fi
    fi

    if [ "$STAGED_IN_TAIL" -eq 0 ] && [ "$SHA_VERIFIED" -eq 0 ] && [ -n "$EXPECTED_SHA" ] && [ -n "$XZ_REL" ]; then
        mount -t ext4 -o ro "$P2_DEV" "$WORK/src_p2"
        SRC_XZ="$WORK/src_p2/${XZ_REL#/}"
        update_status "RUNNING" 10 "Verifying SHA-256 checksum" "Checking compressed Kali image..." ""
        got_sha="$(sha256sum "$SRC_XZ" | awk '{print $1}')"
        umount "$WORK/src_p2"
        if [ "$got_sha" != "$EXPECTED_SHA" ]; then
            echo "SHA-256 mismatch: expected $EXPECTED_SHA, got $got_sha" >&2
            exit 1
        fi
    fi

    run_e2fsck_checked "$STREAM_BIN" "$P2_DEV" 19 21 "Checking Original OS filesystem (p2)" "$P2_DEV"

    # Query minimum safe ext4 blocks on p2 (now 1.1+ GiB smaller when STAGED_IN_TAIL=1!)
    MIN_P2_SECTORS="$(minimum_stock_sectors "$P2_DEV")"

    if [ "$STOCK_MB" -gt 0 ]; then
        TARGET_P2_SECTORS=$(( STOCK_MB * 2048 ))
    else
        # Default balanced split: keep Stock used + 2 GiB, rest to Kali
        TARGET_P2_SECTORS=$(( MIN_P2_SECTORS + 3145728 ))
    fi
    if [ "$TARGET_P2_SECTORS" -lt "$MIN_P2_SECTORS" ]; then
        TARGET_P2_SECTORS="$MIN_P2_SECTORS"
    fi
    # Align to 1 MiB (2048 sectors)
    TARGET_P2_SECTORS=$(( (TARGET_P2_SECTORS / 2048) * 2048 ))

    P3_START=$(( DISK_P2_START + TARGET_P2_SECTORS ))
    P3_SECTORS=$(( ((TOTAL_SECTORS - P3_START) / 2048) * 2048 ))
    MIN_KALI_SECTORS=$(( IMG_P2_SECTORS + 32768 )) # Kali raw rootfs + >=16 MiB slack

    if [ "$P3_SECTORS" -lt "$MIN_KALI_SECTORS" ]; then
        echo "Not enough space for Dual-Boot p3 (have $P3_SECTORS sectors, need >= $MIN_KALI_SECTORS)" >&2
        exit 1
    fi
    if [ "$STAGED_IN_TAIL" -eq 1 ]; then
        P3_RAW_END_B=$(( (P3_START + IMG_P2_SECTORS) * 512 + 16777216 ))
        if [ "$TAIL_OFFSET_BYTES" -lt "$P3_RAW_END_B" ]; then
            echo "Tail staging overlap guard triggered (tail=$TAIL_OFFSET_BYTES < p3_end=$P3_RAW_END_B)" >&2
            exit 1
        fi
    fi

    log_info "Split plan: Original p2=$((TARGET_P2_SECTORS / 2048)) MiB, Kali p3=$((P3_SECTORS / 2048)) MiB"
    run_stock_shrink "$P2_DEV" "$MIN_P2_SECTORS" "$TARGET_P2_SECTORS" 21 30 \
        "Shrinking Original OS (p2)" "Target: $((TARGET_P2_SECTORS / 2048)) MiB ($P2_DEV)"

    update_status "RUNNING" 31 "Creating Kali partition (p3)" "Preserving original PARTUUIDs..." "$P3_DEV"
    SAFE_TO_ROLLBACK=1
    # Claim p3 before it exists, so a retry after a power loss accepts it.
    mount -t vfat "$P1_DEV" "$WORK/boot_fw"
    printf 'KALI_PARTUUID=%s-03\n' "${LABEL_ID#0x}" > "$WORK/boot_fw/kali-dualboot.pending"
    sync
    umount "$WORK/boot_fw"
    {
        echo "label: dos"
        if [ -n "$LABEL_ID" ]; then echo "label-id: $LABEL_ID"; fi
        echo "unit: sectors"
        echo ""
        echo "${P1_DEV} : start= ${DISK_P1_START}, size= ${DISK_P1_SIZE}, type=c, bootable"
        echo "${P2_DEV} : start= ${DISK_P2_START}, size= ${TARGET_P2_SECTORS}, type=83"
        echo "${P3_DEV} : start= ${P3_START}, size= ${P3_SECTORS}, type=83"
    } | sfdisk --no-reread --force "$DISK" >/dev/null

    refresh_parts "$DISK"
    [ -b "$P3_DEV" ] || { echo "Partition node $P3_DEV did not appear" >&2; exit 1; }

    # Mount Stock p2 read-only only if SRC_XZ was not already evacuated to the SD tail
    STREAM_SRC_PATH="$SRC_XZ"
    STREAM_SRC_OFF=0
    if [ "$STAGED_IN_TAIL" -eq 1 ]; then
        STREAM_SRC_PATH="$DISK"
        STREAM_SRC_OFF="$TAIL_OFFSET_BYTES"
    elif [ -n "$XZ_REL" ]; then
        mount -t ext4 -o ro "$P2_DEV" "$WORK/src_p2"
        SRC_XZ="$WORK/src_p2/${XZ_REL#/}"
        STREAM_SRC_PATH="$SRC_XZ"
        STREAM_SRC_OFF=0
    fi

    # Step A: Use $P3_DEV as zero-RAM block scratch to extract Kali's FAT32 boot partition (p1)
    P1_OFF_B=$(( IMG_P1_START * 512 ))
    P1_LEN_B=$(( IMG_P1_SECTORS * 512 ))
    update_status "RUNNING" 36 "Extracting Kali boot firmware" "Staging boot tree via $P3_DEV..." ""
    ("$STREAM_BIN" --stream-read "$STREAM_SRC_PATH" "$STREAM_SRC_OFF" "$SRC_XZ_BYTES" | xz -dc 2>/dev/null || true) | \
        "$STREAM_BIN" --stream-write "$P3_DEV" "$P1_OFF_B" "$P1_LEN_B" "" "Extracting Kali boot"

    mkdir -p "$WORK/kali_boot_src" "$WORK/boot_fw"
    mount -t vfat -o ro "$P3_DEV" "$WORK/kali_boot_src"
    mount -t vfat "$P1_DEV" "$WORK/boot_fw"

    if [ ! -f "$WORK/boot_fw/config.stock.txt" ] && [ -f "$WORK/boot_fw/config.txt" ]; then
        cp -f "$WORK/boot_fw/config.txt" "$WORK/boot_fw/config.stock.txt"
    fi
    if [ ! -f "$WORK/boot_fw/cmdline.stock.txt" ] && [ -f "$WORK/boot_fw/cmdline.txt" ]; then
        cp -f "$WORK/boot_fw/cmdline.txt" "$WORK/boot_fw/cmdline.stock.txt"
    fi

    rm -rf "$WORK/boot_fw/kali"
    mkdir -p "$WORK/boot_fw/kali"
    cp -rf "$WORK/kali_boot_src/"* "$WORK/boot_fw/kali/"
    sync
    umount "$WORK/kali_boot_src"
    umount "$WORK/boot_fw"
    log_info "Installed isolated Kali firmware in /boot/firmware/kali/"

    # Step B: Stream Kali's root partition (p2 in image) directly into $P3_DEV via 32 MiB burst reads
    P2_OFF_B=$(( IMG_P2_START * 512 ))
    P2_LEN_B=$(( IMG_P2_SECTORS * 512 ))
    update_status "RUNNING" 40 "Writing Kali Cyberdeck Rootfs (p3)" "Streaming ext4 rootfs..." "$P3_DEV"
    ("$STREAM_BIN" --stream-read "$STREAM_SRC_PATH" "$STREAM_SRC_OFF" "$SRC_XZ_BYTES" | xz -dc 2>/dev/null || true) | \
        "$STREAM_BIN" --stream-write "$P3_DEV" "$P2_OFF_B" "$P2_LEN_B" "$STATUS_FILE" "Writing Kali Cyberdeck Rootfs (p3)"

    if [ "$STAGED_IN_TAIL" -eq 1 ]; then
        # Wipe tail staging header cleanly before growing p3 across the full partition
        dd if=/dev/zero of="$DISK" bs=1M seek="$TAIL_START_MIB" count=4 conv=fsync 2>/dev/null || true
    elif [ -n "$XZ_REL" ]; then
        umount "$WORK/src_p2"
        if [ "$SRC_XZ_NLINK" -eq 1 ] && mount -t ext4 "$P2_DEV" "$WORK/src_p2" 2>/dev/null; then
            rm -f "$WORK/src_p2/${XZ_REL#/}" "$WORK/src_p2/${XZ_REL#/}.part"
            sync
            umount "$WORK/src_p2"
        fi
    fi

    run_e2fsck_checked "$STREAM_BIN" "$P3_DEV" 92 93 "Checking Kali filesystem (p3)" "$P3_DEV"
    update_status "RUNNING" 93 "Expanding Kali filesystem on p3" "Assigning unique UUID & growing ext4..." "$P3_DEV"
    tune2fs -U random "$P3_DEV" >/dev/null 2>&1 || true
    "$STREAM_BIN" --run-resize2fs "$STATUS_FILE" 93 95 \
        "Expanding Kali filesystem on p3" "Growing ext4 across $P3_DEV" "$P3_DEV" || true

    BOOT_PUUID="$(blkid -s PARTUUID -o value "$P1_DEV")"
    KALI_PUUID="$(blkid -s PARTUUID -o value "$P3_DEV")"
    [ -n "$BOOT_PUUID" ] && [ -n "$KALI_PUUID" ] || { echo "Failed to read PARTUUIDs" >&2; exit 1; }

    update_status "RUNNING" 94 "Configuring Dual-Boot OS switcher" "Wiring PARTUUID=${KALI_PUUID} & os_prefix=kali/" ""
    mkdir -p "$WORK/kali_root"
    mount -t ext4 -o noatime "$P3_DEV" "$WORK/kali_root"

    # 1. Update Kali /etc/fstab to mount p1 (/boot/firmware) and p3 (/)
    #    noinit_itable skips multi-GiB background [ext4lazyinit] zero-writes & SD wear
    cat > "$WORK/kali_root/etc/fstab" <<EOF
proc            /proc           proc    defaults          0       0
PARTUUID=${BOOT_PUUID}  /boot/firmware  vfat    defaults          0       2
PARTUUID=${KALI_PUUID}  /               ext4    defaults,noatime,noinit_itable  0       1
EOF

    # 2. Mark first-boot resize sentinel (already expanded above)
    mkdir -p "$WORK/kali_root/var/lib/cz-kali"
    : > "$WORK/kali_root/var/lib/cz-kali/.resized"

    # 3. Point Kali splash service & kernel/initramfs sync hooks at /boot/firmware/kali/
    #    so Stock OS splash, kernel8.img, and initramfs8 stay 100% untouched
    if [ -d "$WORK/kali_root/etc/systemd/system" ]; then
        mkdir -p "$WORK/kali_root/etc/systemd/system/fb_load.service.d"
        if [ -f "$WORK/kali_root/usr/share/czctl/assets/splash.bmp" ]; then
            splash_target="/usr/share/czctl/assets/splash.bmp"
        else
            splash_target="/boot/firmware/kali/splash.bmp"
        fi
        cat > "$WORK/kali_root/etc/systemd/system/fb_load.service.d/kali-splash.conf" <<EOF
[Service]
ExecStart=
ExecStart=/usr/sbin/fb_load --keep-open ${splash_target} /dev/dri/cardputer-zero-internal
EOF
    fi
    for sync_hook in \
        "$WORK/kali_root/etc/kernel/postinst.d/zz-cz-firmware-sync" \
        "$WORK/kali_root/etc/initramfs/post-update.d/zz-cz-firmware-sync"
    do
        if [ -f "$sync_hook" ]; then
            sed 's|/boot/firmware/kernel8.img|/boot/firmware/kali/kernel8.img|g; s|/boot/firmware/initramfs8|/boot/firmware/kali/initramfs8|g' \
                "$sync_hook" > "${sync_hook}.new"
            chmod 0755 "${sync_hook}.new"
            mv -f "${sync_hook}.new" "$sync_hook"
        fi
    done
    mkdir -p "$WORK/kali_root/etc/default"
    printf '# Dual-boot os_prefix=kali/ isolation (zz-cz-firmware-sync manages /boot/firmware/kali)\nKERNEL=no\nINITRAMFS=no\n' \
        > "$WORK/kali_root/etc/default/raspi-firmware"

    # 3b. Ensure M5IOE1 line 9 (PWM3 pad) is driven output-low so screen sleep blanks cleanly,
    #     and CYW43439 WL_ON (GPIO41) is hardware-reset on warm reboot back to Stock OS
    install_m5ioe1_backlight_fix "$WORK/kali_root"
    install_cyw43439_reboot_fix "$WORK/kali_root"

    # 4. Install 1-key "Boot Original OS" switcher inside Kali (CLI + czctl Apps + APPLaunch card)
    mkdir -p "$WORK/kali_root/usr/bin" "$WORK/kali_root/usr/local/bin"
    cat > "$WORK/kali_root/usr/bin/cz-boot-stock" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ $EUID -ne 0 ]]; then
    exec sudo -n "$0" "$@" 2>/dev/null || exec sudo "$0" "$@"
fi
if [[ ! -f /boot/firmware/config.stock.txt ]]; then
    echo "ERROR: /boot/firmware/config.stock.txt not found" >&2
    exit 1
fi
cp -f /boot/firmware/config.stock.txt /boot/firmware/config.txt.tmp
if [[ -f /boot/firmware/cmdline.stock.txt ]]; then
    cp -f /boot/firmware/cmdline.stock.txt /boot/firmware/cmdline.txt.tmp
    sync
    mv -f /boot/firmware/cmdline.txt.tmp /boot/firmware/cmdline.txt
fi
sync
mv -f /boot/firmware/config.txt.tmp /boot/firmware/config.txt
sync
echo "Default boot switched to Original OS."
if [[ "${1:-}" != "--no-reboot" ]]; then
    systemctl reboot 2>/dev/null || reboot
fi
EOF
    chmod 0755 "$WORK/kali_root/usr/bin/cz-boot-stock"
    ln -sf ../../bin/cz-boot-stock "$WORK/kali_root/usr/local/bin/cz-boot-stock"

    mkdir -p "$WORK/kali_root/etc/sudoers.d"
    cat > "$WORK/kali_root/etc/sudoers.d/cz-boot-stock" <<'EOF'
%sudo ALL=(root) CWD=/ NOPASSWD: NOSETENV: /usr/bin/cz-boot-stock "", /usr/local/bin/cz-boot-stock ""
EOF
    chmod 0440 "$WORK/kali_root/etc/sudoers.d/cz-boot-stock"

    mkdir -p "$WORK/kali_root/home/kali/Apps/System"
    rm -f "$WORK/kali_root/home/kali/Apps/boot-stock-os.fap.sh"
    cat > "$WORK/kali_root/home/kali/Apps/System/boot-stock-os.fap.sh" <<'EOF'
#!/bin/sh
# /// flipctl
# name = "Boot Original OS"
# icon = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAA4AAAAOCAYAAAAfSC3RAAAAT0lEQVR42pWSSQoAIBDD+v9Px4sXD10UBMGJZqqSxJ1u4GoIMGZdYRKUYMzNUZsAWG0NgVnlZNI30nOtSqSeGFO2QDtQa6qs2iohff3bBz7J30y0EhsXMgAAAABJRU5ErkJggg=="
# runtime = ""
# ///
exec sudo -n /usr/bin/cz-boot-stock
EOF
    chmod 0755 "$WORK/kali_root/home/kali/Apps/System/boot-stock-os.fap.sh"
    chown -R 1000:1000 "$WORK/kali_root/home/kali/Apps" 2>/dev/null || true

    if [ -d "$WORK/kali_root/usr/share/APPLaunch/applications" ]; then
        cat > "$WORK/kali_root/usr/share/APPLaunch/applications/kali-boot-stock.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Original OS
Comment=Reboot into the OS installed before Kali
Exec=/usr/bin/cz-boot-stock
Icon=share/images/kali_czctl_100.png
Terminal=false
StartupNotify=false
EOF
    fi

    # Detect installed Kali version from rootfs /etc/cz-release when tag is unset or "local"
    DETECTED_KALI_TAG="$INSTALL_TAG_ARG"
    if [ -z "$DETECTED_KALI_TAG" ] || [ "$DETECTED_KALI_TAG" = "local" ]; then
        if [ -f "$WORK/kali_root/etc/cz-release" ]; then
            rt_ver="$(awk -F= '/^CZ_VERSION=/{gsub(/["'\'']/,"",$2); print $2}' "$WORK/kali_root/etc/cz-release" | head -n1)"
            [ -n "$rt_ver" ] && DETECTED_KALI_TAG="$rt_ver"
        fi
    fi

    # 4b. Carry over existing Wi-Fi NetworkManager profiles from p2 so p3 joins Wi-Fi on first boot
    for wprof in "$WORK/saved_wifi/"*.nmconnection; do
        [ -f "$wprof" ] || continue
        wb="${wprof##*/}"
        mkdir -p "$WORK/kali_root/etc/NetworkManager/system-connections"
        if [ ! -f "$WORK/kali_root/etc/NetworkManager/system-connections/$wb" ]; then
            (umask 077 && cat "$wprof" > "$WORK/kali_root/etc/NetworkManager/system-connections/$wb") 2>/dev/null || true
            chmod 0600 "$WORK/kali_root/etc/NetworkManager/system-connections/$wb" 2>/dev/null || true
        fi
    done

    # 4c. Refresh ld.so.cache & pre-stamp /etc/.updated + /var/.updated so first boot
    #     skips 24s of redundant ConditionNeedsUpdate rebuilds (ldconfig/sysusers/catalog)
    stamp_firstboot_caches "$WORK/kali_root" "$STREAM_BIN"

    sync
    umount "$WORK/kali_root"

    # 5. Finalize /boot/firmware/kali/cmdline.txt and config.kali.txt
    #    IMPORTANT: [all] + arm_64bit=1 + os_prefix=kali/ MUST sit at the very top of
    #    config.kali.txt BEFORE any dtoverlay= lines so start.elf verifies kali/kernel8.img
    #    in 64-bit mode and resolves all overlays, initramfs8, DTB & cmdline.txt under kali/.
    mount -t vfat "$P1_DEV" "$WORK/boot_fw"
    if [ -f "$WORK/boot_fw/kali/cmdline.txt" ]; then
        sed "s|root=PARTUUID=[^ ]*|root=PARTUUID=${KALI_PUUID}|g" \
            "$WORK/boot_fw/kali/cmdline.txt" > "$WORK/boot_fw/kali/cmdline.txt.new"
        mv -f "$WORK/boot_fw/kali/cmdline.txt.new" "$WORK/boot_fw/kali/cmdline.txt"
    else
        printf 'console=tty1 root=PARTUUID=%s rootfstype=ext4 fsck.repair=yes rootwait quiet loglevel=3 logo.nologo vt.global_cursor_default=0 fbcon=map:99 consoleblank=0 modules-load=dwc2 cfg80211.ieee80211_regdom=US\n' \
            "$KALI_PUUID" > "$WORK/boot_fw/kali/cmdline.txt"
    fi

    {
        echo "# Dual-Boot isolated Kali Cyberdeck boot directory"
        echo "[all]"
        echo "arm_64bit=1"
        echo "os_prefix=kali/"
        echo ""
        grep -v -E '^[[:space:]]*(os_prefix=|initramfs )' \
            "$WORK/boot_fw/kali/config.txt" 2>/dev/null || true
    } > "$WORK/boot_fw/config.kali.txt"

    cp -f "$WORK/boot_fw/config.kali.txt" "$WORK/boot_fw/config.txt.tmp"
    rm -f "$WORK/boot_fw/initramfs-kali-installer" "$WORK/boot_fw/kali-install.plan" \
          "$WORK/boot_fw/kali-dualboot.pending"
    cat > "$WORK/boot_fw/kali-dualboot.state" <<EOF
DUALBOOT=1
STOCK_PART=${P2_DEV}
KALI_PART=${P3_DEV}
KALI_PARTUUID=${KALI_PUUID}
KALI_TAG=${DETECTED_KALI_TAG}
EOF
    sync
    mv -f "$WORK/boot_fw/config.txt.tmp" "$WORK/boot_fw/config.txt"
    sync
    SAFE_TO_ROLLBACK=0
    umount "$WORK/boot_fw"
    log_info "Activated os_prefix=kali/ (root=PARTUUID=${KALI_PUUID}, ${DETECTED_KALI_TAG:-kali})"

    update_status "DONE" 100 "Dual-Boot installed!" "Booting Kali Cyberdeck (Original OS preserved)" ""
}

run_replace() {
    DISK=""
    XZ_REL=""
    XZ_FILE=""
    EXPECTED_SHA=""
    STREAM_BIN_ARG=""

    while [ $# -gt 0 ]; do
        case "$1" in
            --disk)       DISK="$2"; shift 2 ;;
            --xz-rel)     XZ_REL="$2"; shift 2 ;;
            --xz-file)    XZ_FILE="$2"; shift 2 ;;
            --sha256)     EXPECTED_SHA="$2"; shift 2 ;;
            --status)     STATUS_FILE="$2"; shift 2 ;;
            --stream-bin) STREAM_BIN_ARG="$2"; shift 2 ;;
            *) echo "Unknown replace arg: $1" >&2; return 2 ;;
        esac
    done

    MODE_LABEL="FULL REPLACE"
    export KCI_MODE_LABEL="$MODE_LABEL"

    [ -n "$DISK" ] && [ -b "$DISK" ] || { echo "Invalid --disk: $DISK" >&2; return 1; }
    STREAM_BIN="$(find_stream_bin "$STREAM_BIN_ARG")" || { echo "kali-cz-initrd-ui missing" >&2; return 1; }

    P1_DEV="$(part_dev "$DISK" 1)"
    P2_DEV="$(part_dev "$DISK" 2)"

    WORK=""
    SAFE_TO_ROLLBACK=1
    cleanup_replace() {
        rc=$?
        set +e
        if [ -n "$WORK" ]; then
            umount "$WORK/kali_root" 2>/dev/null || true
            umount "$WORK/src_p2" 2>/dev/null || true
            umount "$WORK/rescue_p1" 2>/dev/null || true
        fi
        if [ "$rc" -ne 0 ]; then
            update_status "ERROR" 0 "Full Replace aborted safely" "Restoring original boot config..." ""
            if [ "$SAFE_TO_ROLLBACK" -eq 1 ] && [ -n "$WORK" ]; then
                restore_stock_boot_on_p1 "$P1_DEV" "$WORK"
            fi
        fi
        if [ -n "$WORK" ]; then
            rm -rf "$WORK"
        fi
        exit "$rc"
    }
    trap cleanup_replace 0
    WORK="$(make_work_dir kali-rep)"

    update_status "RUNNING" 3 "Preparing Full In-Place Flash" "Unmounting partitions on $DISK" ""
    unmount_disk_parts "$DISK"
    refresh_parts "$DISK"
    restore_stock_boot_on_p1 "$P1_DEV" "$WORK"

    mkdir -p "$WORK/src_p2"
    SRC_XZ="$XZ_FILE"
    if [ -n "$XZ_REL" ]; then
        mount -t ext4 -o ro "$P2_DEV" "$WORK/src_p2"
        SRC_XZ="$WORK/src_p2/${XZ_REL#/}"
    fi
    [ -f "$SRC_XZ" ] || { echo "Archive missing: $SRC_XZ" >&2; exit 1; }

    XZ_BYTES="$(file_size_bytes "$SRC_XZ")"
    if [ -z "$EXPECTED_SHA" ]; then
        update_status "RUNNING" 8 "Computing SHA-256 checksum" "Hashing compressed Kali image..." ""
        EXPECTED_SHA="$(sha256sum "$SRC_XZ" | awk '{print $1}')"
    fi

    (xz -dc "$SRC_XZ" 2>/dev/null || true) | dd of="$WORK/img.mbr" bs=512 count=1 2>/dev/null
    eval "$(parse_mbr_file "$WORK/img.mbr")"
    if [ "${MBR_VALID:-0}" != "1" ] || [ "${IMG_END_SECTORS:-0}" -le 0 ]; then
        echo "Invalid MBR inside Kali image" >&2
        exit 1
    fi

    RAW_IMG_BYTES=$(( IMG_END_SECTORS * 512 ))
    DISK_BYTES="$(blockdev --getsize64 "$DISK")"

    # Compute 4 MiB-aligned tail staging region near end of SD card, strictly above RAW_IMG_BYTES
    MIB=1048576
    XZ_MIB_CEIL=$(( (XZ_BYTES + MIB - 1) / MIB ))
    TAIL_START_MIB=$(( ((DISK_BYTES / MIB) - XZ_MIB_CEIL - 8) / 4 * 4 ))
    TAIL_OFFSET_BYTES=$(( TAIL_START_MIB * MIB ))
    MIN_SAFE_TAIL=$(( RAW_IMG_BYTES + 33554432 )) # >= 32 MiB gap above raw image end

    if [ "$TAIL_OFFSET_BYTES" -lt "$MIN_SAFE_TAIL" ]; then
        echo "Disk too small for tail-staged in-place replace (disk=${DISK_BYTES}B, raw=${RAW_IMG_BYTES}B, xz=${XZ_BYTES}B)" >&2
        exit 1
    fi
    log_info "Disk $DISK: $((DISK_BYTES / MIB)) MiB, raw=$((RAW_IMG_BYTES / MIB)) MiB, tail @ ${TAIL_START_MIB} MiB"

    if [ -n "$XZ_REL" ]; then
        umount "$WORK/src_p2"
        # Ensure Stock p2 ext4 filesystem does not extend into TAIL_OFFSET_BYTES
        SFDISK_DUMP="$(sfdisk -d "$DISK")"
        eval "$(printf '%s\n' "$SFDISK_DUMP" | awk -v p2="$P2_DEV" '
            $1 == p2 {
                line = $0; sub(/.*start=[[:space:]]*/, "", line); p2s = line + 0;
                line = $0; sub(/.*size=[[:space:]]*/, "", line);  p2z = line + 0;
            }
            END { printf "P2_START_S=%.0f\nP2_SIZE_S=%.0f\n", p2s, p2z; }
        ')"
        P2_END_BYTES=$(( (P2_START_S + P2_SIZE_S) * 512 ))
        if [ "$P2_END_BYTES" -gt "$TAIL_OFFSET_BYTES" ]; then
            MAX_P2_BYTES=$(( TAIL_OFFSET_BYTES - (P2_START_S * 512) - 4194304 ))
            run_e2fsck_checked "$STREAM_BIN" "$P2_DEV" 11 14 "Checking Original OS filesystem (p2)" "$P2_DEV"
            MIN_P2_SECTORS="$(minimum_stock_sectors "$P2_DEV")"
            run_stock_shrink "$P2_DEV" "$MIN_P2_SECTORS" "$((MAX_P2_BYTES / 512))" 14 17 \
                "Clearing SD tail staging zone" "Shrinking p2 below ${TAIL_START_MIB} MiB"
        fi
        mount -t ext4 -o ro "$P2_DEV" "$WORK/src_p2"
        SRC_XZ="$WORK/src_p2/${XZ_REL#/}"
    fi

    update_status "RUNNING" 18 "Staging compressed image to SD tail" "Offset: ${TAIL_START_MIB} MiB (${XZ_MIB_CEIL} MiB)" ""
    "$STREAM_BIN" --stream-copy "$SRC_XZ" "$DISK" "$TAIL_OFFSET_BYTES" "$STATUS_FILE" "Staging compressed image to SD tail"

    if [ -n "$XZ_REL" ]; then
        umount "$WORK/src_p2"
    fi

    update_status "RUNNING" 36 "Verifying staged tail SHA-256" "Confirming 100% integrity before overwrite..." ""
    TAIL_SHA="$("$STREAM_BIN" --stream-read "$DISK" "$TAIL_OFFSET_BYTES" "$XZ_BYTES" | sha256sum | awk '{print $1}')"
    if [ "$TAIL_SHA" != "$EXPECTED_SHA" ]; then
        echo "Staged tail SHA-256 mismatch ($TAIL_SHA != $EXPECTED_SHA); aborting safely!" >&2
        exit 1
    fi
    log_info "Tail SHA-256 verified (${TAIL_SHA%${TAIL_SHA#????????????}}...); starting flash"

    # Point of no return: staged compressed image is 100% verified in non-overlapping tail sectors!
    SAFE_TO_ROLLBACK=0
    update_status "RUNNING" 40 "Flashing Kali Cyberdeck Image" "Streaming 0 .. $((RAW_IMG_BYTES / MIB)) MiB..." "$DISK"
    ("$STREAM_BIN" --stream-read "$DISK" "$TAIL_OFFSET_BYTES" "$XZ_BYTES" | xz -dc 2>/dev/null || true) | \
        "$STREAM_BIN" --stream-write "$DISK" 0 "$RAW_IMG_BYTES" "$STATUS_FILE" "Flashing Kali Cyberdeck Image"

    # Wipe tail staging header cleanly
    dd if=/dev/zero of="$DISK" bs=1M seek="$TAIL_START_MIB" count=4 conv=fsync 2>/dev/null || true
    sync
    refresh_parts "$DISK"

    # Ensure M5IOE1 line 9 (PWM3 pad), CYW43439 WL_ON warm-reboot reset, noinit_itable,
    # and pre-stamped ConditionNeedsUpdate caches are installed on Kali rootfs
    mkdir -p "$WORK/kali_root"
    if [ -b "$P2_DEV" ] && mount -o noatime "$P2_DEV" "$WORK/kali_root" 2>/dev/null; then
        enable_ext4_noinit_itable "$WORK/kali_root/etc/fstab"
        install_m5ioe1_backlight_fix "$WORK/kali_root"
        install_cyw43439_reboot_fix "$WORK/kali_root"
        stamp_firstboot_caches "$WORK/kali_root" "$STREAM_BIN"
        sync
        umount "$WORK/kali_root" 2>/dev/null || true
    fi

    update_status "DONE" 100 "Kali Cyberdeck flashed!" "Rebooting into Kali Linux Cyberdeck Edition" ""
}

run_switch_os() {
    TARGET_OS="$1"
    shift
    BOOT_DIR="/boot/firmware"
    while [ $# -gt 0 ]; do
        case "$1" in
            --boot-dir) BOOT_DIR="$2"; shift 2 ;;
            *) echo "Unknown switch-os arg: $1" >&2; return 2 ;;
        esac
    done

    case "$TARGET_OS" in
        kali)
            [ -f "$BOOT_DIR/config.kali.txt" ] || { echo "Dual-Boot Kali config missing in $BOOT_DIR" >&2; return 1; }
            refresh_stock_snapshot "$BOOT_DIR"
            cp -f "$BOOT_DIR/config.kali.txt" "$BOOT_DIR/config.txt.tmp"
            sync
            mv -f "$BOOT_DIR/config.txt.tmp" "$BOOT_DIR/config.txt"
            sync
            ;;
        stock)
            [ -f "$BOOT_DIR/config.stock.txt" ] || { echo "Original OS boot config missing in $BOOT_DIR" >&2; return 1; }
            cp -f "$BOOT_DIR/config.stock.txt" "$BOOT_DIR/config.txt.tmp"
            if [ -f "$BOOT_DIR/cmdline.stock.txt" ]; then
                cp -f "$BOOT_DIR/cmdline.stock.txt" "$BOOT_DIR/cmdline.txt.tmp"
                sync
                mv -f "$BOOT_DIR/cmdline.txt.tmp" "$BOOT_DIR/cmdline.txt"
            fi
            sync
            mv -f "$BOOT_DIR/config.txt.tmp" "$BOOT_DIR/config.txt"
            sync
            ;;
        *)
            echo "Usage: kali-cz-engine.sh switch-os <kali|stock> [--boot-dir DIR]" >&2
            return 2
            ;;
    esac
}

run_snapshot_stock() {
    BOOT_DIR="/boot/firmware"
    while [ $# -gt 0 ]; do
        case "$1" in
            --boot-dir) BOOT_DIR="$2"; shift 2 ;;
            *) echo "Unknown snapshot-stock arg: $1" >&2; return 2 ;;
        esac
    done
    [ -d "$BOOT_DIR" ] || { echo "Boot directory missing: $BOOT_DIR" >&2; return 1; }
    refresh_stock_snapshot "$BOOT_DIR"
}

# Print the KiB that the files on the image's boot partition take, counted from
# its FAT. Only the start of the archive is unpacked.
# $1 = .img.xz, $2 = first sector of the partition
kali_boot_used_kb() {
    ku_off=$(( $2 * 512 ))
    eval "$( (xz -dc "$1" 2>/dev/null || true) | tail -c "+$((ku_off + 1))" | head -c 512 | od -An -v -tu1 | awk '
        { for (i = 1; i <= NF; i++) b[n++] = $i }
        END {
            printf "KU_BPS=%.0f\nKU_SPC=%.0f\nKU_RSVD=%.0f\nKU_FAT=%.0f\n",
                b[11] + b[12]*256, b[13], b[14] + b[15]*256,
                b[36] + b[37]*256 + b[38]*65536 + b[39]*16777216
        }')"
    if [ "$KU_BPS" -ne 512 ] || [ "$KU_SPC" -eq 0 ] || [ "$KU_FAT" -eq 0 ]; then
        echo "Cannot read the boot partition of the Kali image" >&2
        return 1
    fi
    (xz -dc "$1" 2>/dev/null || true) | tail -c "+$((ku_off + KU_RSVD * 512 + 1))" | head -c "$((KU_FAT * 512))" |
        od -An -v -tu4 | awk -v spc="$KU_SPC" '
            { for (i = 1; i <= NF; i++) if (++n > 2 && $i > 0) used++ }
            END { printf "%.0f\n", used * spc / 2 }'
}

# Kali's boot files go next to the host's on p1. Running out of space there
# after p2 has shrunk would leave a half-made Dual-Boot.
# $1 = boot directory, $2 = .img.xz, $3 = first sector of its boot partition
check_boot_space() {
    cs_need="$(kali_boot_used_kb "$2" "$3")" || return 1
    cs_need=$(( cs_need + 8192 )) # larger clusters on p1, and the boot configs
    cs_free="$(df -Pk "$1" | awk 'NR == 2 { print $4 }')"
    if [ -d "$1/kali" ]; then
        cs_free=$(( cs_free + $(du -sk "$1/kali" | awk '{ print $1 }') ))
    fi
    if [ "$cs_free" -lt "$cs_need" ]; then
        echo "Boot partition too full: Kali needs $((cs_need / 1024)) MiB, $((cs_free / 1024)) MiB free." >&2
        return 1
    fi
}

run_preflight() {
    DISK=""
    BOOT_DIR="/boot/firmware"
    XZ_FILE=""
    while [ $# -gt 0 ]; do
        case "$1" in
            --disk)     DISK="$2"; shift 2 ;;
            --boot-dir) BOOT_DIR="$2"; shift 2 ;;
            --xz-file)  XZ_FILE="$2"; shift 2 ;;
            *) echo "Unknown preflight arg: $1" >&2; return 2 ;;
        esac
    done
    [ -n "$DISK" ] && [ -b "$DISK" ] || { echo "Invalid --disk: $DISK" >&2; return 1; }
    check_kali_partition "$DISK" "$BOOT_DIR"
    [ -n "$XZ_FILE" ] || return 0
    pf_mbr="$(mktemp)"
    (xz -dc "$XZ_FILE" 2>/dev/null || true) | dd of="$pf_mbr" bs=512 count=1 2>/dev/null
    eval "$(parse_mbr_file "$pf_mbr")"
    rm -f "$pf_mbr"
    [ "${MBR_VALID:-0}" = 1 ] || { echo "Invalid MBR inside Kali image" >&2; return 1; }
    check_boot_space "$BOOT_DIR" "$XZ_FILE" "$IMG_P1_START"
}

run_remove_dualboot() {
    DISK=""
    BOOT_DIR="/boot/firmware"
    while [ $# -gt 0 ]; do
        case "$1" in
            --disk)     DISK="$2"; shift 2 ;;
            --boot-dir) BOOT_DIR="$2"; shift 2 ;;
            *) echo "Unknown remove-dualboot arg: $1" >&2; return 2 ;;
        esac
    done

    [ -n "$DISK" ] && [ -b "$DISK" ] || { echo "Invalid --disk: $DISK" >&2; return 1; }
    P1_DEV="$(part_dev "$DISK" 1)"
    P2_DEV="$(part_dev "$DISK" 2)"
    P3_DEV="$(part_dev "$DISK" 3)"

    CUR_ROOT="$(findmnt -no SOURCE / 2>/dev/null || true)"
    if [ "$CUR_ROOT" = "$P3_DEV" ]; then
        echo "Cannot remove Kali Dual-Boot while booted into Kali ($P3_DEV); boot Original OS first." >&2
        return 1
    fi

    check_kali_partition "$DISK" "$BOOT_DIR"

    if [ -b "$P3_DEV" ]; then
        umount "$P3_DEV" 2>/dev/null || true
        if grep -q "^$P3_DEV " /proc/mounts; then
            echo "The Kali partition is in use. Restart, then remove Kali again." >&2
            return 1
        fi
        wipefs -a "$P3_DEV" >/dev/null 2>&1 || true
    fi

    # Restore Stock config first. This runs from the host OS, so its live boot
    # files are newer than any snapshot.
    if [ -d "$BOOT_DIR" ]; then
        refresh_stock_snapshot "$BOOT_DIR"
    fi
    if [ -d "$BOOT_DIR" ] && [ -f "$BOOT_DIR/config.stock.txt" ]; then
        run_switch_os stock --boot-dir "$BOOT_DIR"
        rm -rf "$BOOT_DIR/kali" "$BOOT_DIR/config.kali.txt" "$BOOT_DIR/kali-dualboot.state" \
               "$BOOT_DIR/kali-dualboot.pending"
        sync
    fi

    # Delete p3 and expand p2 back to 100% of disk preserving label-id
    TOTAL_SECTORS="$(blockdev --getsz "$DISK")"
    SFDISK_DUMP="$(sfdisk -d "$DISK")"
    LABEL_ID="$(printf '%s\n' "$SFDISK_DUMP" | awk '/^label-id:/{print $2}')"
    eval "$(printf '%s\n' "$SFDISK_DUMP" | awk -v p1="$P1_DEV" -v p2="$P2_DEV" '
        $1 == p1 {
            line = $0; sub(/.*start=[[:space:]]*/, "", line); p1s = line + 0;
            line = $0; sub(/.*size=[[:space:]]*/, "", line);  p1z = line + 0;
        }
        $1 == p2 {
            line = $0; sub(/.*start=[[:space:]]*/, "", line); p2s = line + 0;
        }
        END { printf "DISK_P1_START=%.0f\nDISK_P1_SIZE=%.0f\nDISK_P2_START=%.0f\n", p1s, p1z, p2s; }
    ')"
    NEW_P2_SECTORS=$(( ((TOTAL_SECTORS - DISK_P2_START) / 2048) * 2048 ))
    {
        echo "label: dos"
        if [ -n "$LABEL_ID" ]; then echo "label-id: $LABEL_ID"; fi
        echo "unit: sectors"
        echo ""
        echo "${P1_DEV} : start= ${DISK_P1_START}, size= ${DISK_P1_SIZE}, type=c, bootable"
        echo "${P2_DEV} : start= ${DISK_P2_START}, size= ${NEW_P2_SECTORS}, type=83"
    } | sfdisk --no-reread --force "$DISK" >/dev/null

    # The mounted p2 can only grow once the kernel has let go of p3. partx -u on
    # the whole disk tries p2 first, fails, and still reports success.
    partx -d -n 3 "$DISK" 2>/dev/null || true
    partx -u -n 2 "$DISK" 2>/dev/null || true
    refresh_parts "$DISK"
    if [ "$(blockdev --getsz "$P2_DEV")" -ne "$NEW_P2_SECTORS" ] || ! resize2fs "$P2_DEV" >/dev/null; then
        echo "Kali is removed, but its space is not free yet. Restart, then run: sudo resize2fs $P2_DEV" >&2
        return 1
    fi
    sync
}

SUBCMD="${1:-}"
[ -n "$SUBCMD" ] || { echo "Usage: $0 <dualboot|replace|switch-os|snapshot-stock|preflight|remove-dualboot> ..." >&2; exit 2; }
shift

case "$SUBCMD" in
    dualboot)        run_dualboot "$@" ;;
    replace)         run_replace "$@" ;;
    switch-os)       run_switch_os "$@" ;;
    snapshot-stock)  run_snapshot_stock "$@" ;;
    preflight)       run_preflight "$@" ;;
    remove-dualboot) run_remove_dualboot "$@" ;;
    *) echo "Unknown subcommand: $SUBCMD" >&2; exit 2 ;;
esac
