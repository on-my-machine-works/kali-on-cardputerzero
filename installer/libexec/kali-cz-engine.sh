#!/bin/sh
# kali-cz-engine.sh — Unmounted Block/Partition Engine for Kali Cyberdeck Installer
#
# Modes:
#   kali-cz-engine.sh dualboot --disk <dev> --xz-rel <relpath-on-p2>|--xz-file <path> \
#                              --sha256 <hex> --stock-mb <mb> [--status <file>] [--stream-bin <path>]
#   kali-cz-engine.sh replace  --disk <dev> --xz-rel <relpath-on-p2>|--xz-file <path> \
#                              --sha256 <hex> [--status <file>] [--stream-bin <path>]
#   kali-cz-engine.sh switch-os <kali|stock> [--boot-dir /boot/firmware]
#   kali-cz-engine.sh remove-dualboot --disk <dev> [--boot-dir /boot/firmware]
#
# Written in strict POSIX /bin/sh so it runs identically inside minimal Debian/RPi
# initramfs (dash/busybox) and in host/loop-device integration tests.

set -eu

STATUS_FILE=""
MODE_LABEL="INSTALL"

update_status() {
    st_state="$1"
    st_pct="$2"
    st_phase="$3"
    st_detail="${4:-}"
    st_sub="${5:-}"
    echo "[$MODE_LABEL $st_pct%] $st_phase — $st_detail" >&2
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
    self_dir="$(CDPATH= cd -- "$self_dir" && pwd)"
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
            update_status "ERROR" 0 "Dual-Boot install aborted" "Check logs; restoring Stock boot" ""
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

    # Inspect archive on p2 (or external XZ_FILE)
    mkdir -p "$WORK/src_p2"
    SRC_XZ="$XZ_FILE"
    if [ -n "$XZ_REL" ]; then
        mount -t ext4 -o ro "$P2_DEV" "$WORK/src_p2"
        SRC_XZ="$WORK/src_p2/${XZ_REL#/}"
    fi
    [ -f "$SRC_XZ" ] || { echo "Archive not found: $SRC_XZ" >&2; exit 1; }

    if [ -n "$EXPECTED_SHA" ]; then
        update_status "RUNNING" 8 "Verifying SHA-256 checksum" "Checking compressed Kali image..." ""
        got_sha="$(sha256sum "$SRC_XZ" | awk '{print $1}')"
        if [ "$got_sha" != "$EXPECTED_SHA" ]; then
            echo "SHA-256 mismatch: expected $EXPECTED_SHA, got $got_sha" >&2
            exit 1
        fi
    fi

    # Extract first 512 bytes of uncompressed image to inspect MBR geometry
    (xz -dc "$SRC_XZ" 2>/dev/null || true) | dd of="$WORK/img.mbr" bs=512 count=1 2>/dev/null
    eval "$(parse_mbr_file "$WORK/img.mbr")"
    if [ "${MBR_VALID:-0}" != "1" ] || [ "${IMG_P2_SECTORS:-0}" -le 0 ]; then
        echo "Invalid MBR inside Kali image" >&2
        exit 1
    fi

    if [ -n "$XZ_REL" ]; then
        umount "$WORK/src_p2"
    fi

    # Read current disk geometry & MBR label-id so Stock PARTUUIDs never change!
    TOTAL_SECTORS="$(blockdev --getsz "$DISK")"
    SFDISK_DUMP="$(sfdisk -d "$DISK")"
    LABEL_ID="$(printf '%s\n' "$SFDISK_DUMP" | awk '/^label-id:/{print $2}')"
    CUR_P1_START="$(printf '%s\n' "$SFDISK_DUMP" | awk -v p="$P1_DEV" '$1==p {for(i=1;i<=NF;i++) if($i ~ /^start=/) {gsub(/[^0-9]/,"",$(i+1)); v=$(i); gsub(/[^0-9]/,"",v); print (v!=""?v:$(i+1))}}')"
    # Reliable parser for sfdisk -d start= and size= fields:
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
            printf "DISK_P1_START=%d\nDISK_P1_SIZE=%d\nDISK_P2_START=%d\nDISK_P2_SIZE=%d\n", p1s, p1z, p2s, p2z;
        }
    ')"

    [ "$DISK_P1_SIZE" -gt 0 ] && [ "$DISK_P2_SIZE" -gt 0 ] || { echo "Unexpected Stock partition table" >&2; exit 1; }

    update_status "RUNNING" 14 "Checking Stock OS filesystem (p2)" "Running e2fsck before shrink..." "$P2_DEV"
    e2fsck -fy "$P2_DEV" >/dev/null 2>&1 || {
        rc=$?
        [ "$rc" -le 2 ] || { echo "e2fsck failed on $P2_DEV (rc=$rc)" >&2; exit 1; }
    }

    # Query minimum safe ext4 blocks on p2
    FS_BLK_SZ="$(dumpe2fs -h "$P2_DEV" 2>/dev/null | awk -F: '/^Block size:/{gsub(/[[:space:]]/,"",$2); print $2}')"
    [ -n "$FS_BLK_SZ" ] || FS_BLK_SZ=4096
    MIN_FS_BLKS="$(resize2fs -P "$P2_DEV" 2>/dev/null | awk -F: '/minimum size/{gsub(/[^0-9]/,"",$2); print $2}')"
    [ -n "$MIN_FS_BLKS" ] || MIN_FS_BLKS=0
    MIN_P2_BYTES=$(( MIN_FS_BLKS * FS_BLK_SZ + 536870912 )) # +512 MiB safety headroom
    MIN_P2_SECTORS=$(( ((MIN_P2_BYTES + 1048575) / 1048576) * 2048 ))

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

    TARGET_P2_K=$(( TARGET_P2_SECTORS / 2 ))
    update_status "RUNNING" 22 "Shrinking Stock OS (p2)" "Resizing ext4 to $((TARGET_P2_SECTORS / 2048)) MiB..." "$P2_DEV"
    resize2fs "$P2_DEV" "${TARGET_P2_K}K"

    update_status "RUNNING" 30 "Creating Kali partition (p3)" "Preserving Stock PARTUUIDs..." "$P3_DEV"
    SAFE_TO_ROLLBACK=1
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

    # Mount Stock p2 read-only to stream from SRC_XZ (and capture existing Wi-Fi profiles)
    mkdir -p "$WORK/saved_wifi"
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
    SRC_XZ_BYTES="$(file_size_bytes "$SRC_XZ")"

    # Step A: Use $P3_DEV as zero-RAM block scratch to extract Kali's FAT32 boot partition (p1)
    P1_OFF_B=$(( IMG_P1_START * 512 ))
    P1_LEN_B=$(( IMG_P1_SECTORS * 512 ))
    update_status "RUNNING" 36 "Extracting Kali boot firmware" "Staging boot tree via $P3_DEV..." ""
    ("$STREAM_BIN" --stream-read "$SRC_XZ" 0 "$SRC_XZ_BYTES" | xz -dc 2>/dev/null || true) | \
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

    # Step B: Stream Kali's root partition (p2 in image) directly into $P3_DEV via 32 MiB burst reads
    P2_OFF_B=$(( IMG_P2_START * 512 ))
    P2_LEN_B=$(( IMG_P2_SECTORS * 512 ))
    update_status "RUNNING" 42 "Writing Kali Cyberdeck Rootfs (p3)" "Streaming ext4 rootfs..." "$P3_DEV"
    ("$STREAM_BIN" --stream-read "$SRC_XZ" 0 "$SRC_XZ_BYTES" | xz -dc 2>/dev/null || true) | \
        "$STREAM_BIN" --stream-write "$P3_DEV" "$P2_OFF_B" "$P2_LEN_B" "$STATUS_FILE" "Writing Kali Cyberdeck Rootfs (p3)"

    # Release & remove temporary .img.xz from Stock p2 to reclaim space
    if [ -n "$XZ_REL" ]; then
        umount "$WORK/src_p2"
        if mount -t ext4 "$P2_DEV" "$WORK/src_p2" 2>/dev/null; then
            rm -f "$WORK/src_p2/${XZ_REL#/}"
            sync
            umount "$WORK/src_p2"
        fi
    fi

    update_status "RUNNING" 88 "Expanding Kali filesystem on p3" "Assigning unique UUID & growing ext4..." "$P3_DEV"
    e2fsck -fy "$P3_DEV" >/dev/null 2>&1 || true
    tune2fs -U random "$P3_DEV" >/dev/null 2>&1 || true
    resize2fs "$P3_DEV" >/dev/null 2>&1 || true

    BOOT_PUUID="$(blkid -s PARTUUID -o value "$P1_DEV")"
    KALI_PUUID="$(blkid -s PARTUUID -o value "$P3_DEV")"
    [ -n "$BOOT_PUUID" ] && [ -n "$KALI_PUUID" ] || { echo "Failed to read PARTUUIDs" >&2; exit 1; }

    update_status "RUNNING" 94 "Configuring Dual-Boot OS switcher" "Wiring PARTUUID=${KALI_PUUID} & os_prefix=kali/" ""
    mkdir -p "$WORK/kali_root"
    mount -t ext4 -o noatime "$P3_DEV" "$WORK/kali_root"

    # 1. Update Kali /etc/fstab to mount p1 (/boot/firmware) and p3 (/)
    cat > "$WORK/kali_root/etc/fstab" <<EOF
proc            /proc           proc    defaults          0       0
PARTUUID=${BOOT_PUUID}  /boot/firmware  vfat    defaults          0       2
PARTUUID=${KALI_PUUID}  /               ext4    defaults,noatime  0       1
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

    # 4. Install 1-key "Boot Stock OS" switcher inside Kali (CLI + czctl Apps + APPLaunch card)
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
echo "Default boot switched to Stock CardputerZero OS."
if [[ "${1:-}" != "--no-reboot" ]]; then
    systemctl reboot 2>/dev/null || reboot
fi
EOF
    chmod 0755 "$WORK/kali_root/usr/bin/cz-boot-stock"
    ln -sf ../../bin/cz-boot-stock "$WORK/kali_root/usr/local/bin/cz-boot-stock"

    mkdir -p "$WORK/kali_root/etc/sudoers.d"
    cat > "$WORK/kali_root/etc/sudoers.d/cz-boot-stock" <<'EOF'
%sudo ALL=(root) NOPASSWD: /usr/bin/cz-boot-stock, /usr/local/bin/cz-boot-stock
EOF
    chmod 0440 "$WORK/kali_root/etc/sudoers.d/cz-boot-stock"

    mkdir -p "$WORK/kali_root/home/kali/Apps/System"
    rm -f "$WORK/kali_root/home/kali/Apps/boot-stock-os.fap.sh"
    cat > "$WORK/kali_root/home/kali/Apps/System/boot-stock-os.fap.sh" <<'EOF'
#!/bin/sh
# /// flipctl
# name = "Boot Stock OS"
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
Name=Stock CP0 OS
Comment=Reboot into Stock CardputerZero OS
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
    rm -f "$WORK/boot_fw/initramfs-kali-installer" "$WORK/boot_fw/kali-install.plan"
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

    update_status "DONE" 100 "Dual-Boot installed!" "Booting Kali Cyberdeck (Stock OS preserved)" ""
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
            umount "$WORK/src_p2" 2>/dev/null || true
            umount "$WORK/rescue_p1" 2>/dev/null || true
        fi
        if [ "$rc" -ne 0 ]; then
            update_status "ERROR" 0 "Full Replace aborted safely" "Restoring Stock OS boot config..." ""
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

    if [ -n "$XZ_REL" ]; then
        umount "$WORK/src_p2"
        # Ensure Stock p2 ext4 filesystem does not extend into TAIL_OFFSET_BYTES
        SFDISK_DUMP="$(sfdisk -d "$DISK")"
        eval "$(printf '%s\n' "$SFDISK_DUMP" | awk -v p2="$P2_DEV" '
            $1 == p2 {
                line = $0; sub(/.*start=[[:space:]]*/, "", line); p2s = line + 0;
                line = $0; sub(/.*size=[[:space:]]*/, "", line);  p2z = line + 0;
            }
            END { printf "P2_START_S=%d\nP2_SIZE_S=%d\n", p2s, p2z; }
        ')"
        P2_END_BYTES=$(( (P2_START_S + P2_SIZE_S) * 512 ))
        if [ "$P2_END_BYTES" -gt "$TAIL_OFFSET_BYTES" ]; then
            MAX_P2_BYTES=$(( TAIL_OFFSET_BYTES - (P2_START_S * 512) - 4194304 ))
            MAX_P2_K=$(( MAX_P2_BYTES / 1024 ))
            update_status "RUNNING" 15 "Clearing SD tail staging zone" "Shrinking p2 below ${TAIL_START_MIB} MiB..." ""
            e2fsck -fy "$P2_DEV" >/dev/null 2>&1 || true
            resize2fs "$P2_DEV" "${MAX_P2_K}K"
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

    # Point of no return: staged compressed image is 100% verified in non-overlapping tail sectors!
    SAFE_TO_ROLLBACK=0
    update_status "RUNNING" 40 "Flashing Kali Cyberdeck Image" "Streaming 0 .. $((RAW_IMG_BYTES / MIB)) MiB..." "$DISK"
    ("$STREAM_BIN" --stream-read "$DISK" "$TAIL_OFFSET_BYTES" "$XZ_BYTES" | xz -dc 2>/dev/null || true) | \
        "$STREAM_BIN" --stream-write "$DISK" 0 "$RAW_IMG_BYTES" "$STATUS_FILE" "Flashing Kali Cyberdeck Image"

    # Wipe tail staging header cleanly
    dd if=/dev/zero of="$DISK" bs=1M seek="$TAIL_START_MIB" count=4 conv=fsync 2>/dev/null || true
    sync
    refresh_parts "$DISK"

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
            cp -f "$BOOT_DIR/config.kali.txt" "$BOOT_DIR/config.txt.tmp"
            sync
            mv -f "$BOOT_DIR/config.txt.tmp" "$BOOT_DIR/config.txt"
            sync
            ;;
        stock)
            [ -f "$BOOT_DIR/config.stock.txt" ] || { echo "Stock boot config missing in $BOOT_DIR" >&2; return 1; }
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
        echo "Cannot remove Kali Dual-Boot while booted into Kali ($P3_DEV); boot Stock OS first." >&2
        return 1
    fi

    if [ -b "$P3_DEV" ]; then
        umount "$P3_DEV" 2>/dev/null || true
        wipefs -a "$P3_DEV" >/dev/null 2>&1 || true
    fi

    # Restore Stock config first
    if [ -d "$BOOT_DIR" ] && [ -f "$BOOT_DIR/config.stock.txt" ]; then
        run_switch_os stock --boot-dir "$BOOT_DIR"
        rm -rf "$BOOT_DIR/kali" "$BOOT_DIR/config.kali.txt" "$BOOT_DIR/kali-dualboot.state"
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
        END { printf "DISK_P1_START=%d\nDISK_P1_SIZE=%d\nDISK_P2_START=%d\n", p1s, p1z, p2s; }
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

    refresh_parts "$DISK"
    resize2fs "$P2_DEV" >/dev/null 2>&1 || true
    sync
}

SUBCMD="${1:-}"
[ -n "$SUBCMD" ] || { echo "Usage: $0 <dualboot|replace|switch-os|remove-dualboot> ..." >&2; exit 2; }
shift

case "$SUBCMD" in
    dualboot)        run_dualboot "$@" ;;
    replace)         run_replace "$@" ;;
    switch-os)       run_switch_os "$@" ;;
    remove-dualboot) run_remove_dualboot "$@" ;;
    *) echo "Unknown subcommand: $SUBCMD" >&2; exit 2 ;;
esac
