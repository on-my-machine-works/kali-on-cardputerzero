#!/usr/bin/env bash
# test_engine_loop.sh — End-to-End Loop-Device Integration Test Suite
#
# Exercises the REAL partitioning, ext4 shrinking/growing, os_prefix=kali/ Dual-Boot,
# 1-key OS switching, online Dual-Boot removal, and SD tail-staged Full In-Place Replace
# flows against real loop block devices (/dev/loopX).

set -euo pipefail

if [[ $EUID -ne 0 ]]; then
    exec sudo -E "$0" "$@"
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ENGINE="$ROOT/libexec/kali-cz-engine.sh"
HELPER="$ROOT/libexec/kali-cz-helper"
INITRD_UI="$ROOT/src/kali-cz-initrd-ui"

[[ -x "$INITRD_UI" ]] || make -C "$ROOT" all

WORK="$(mktemp -d /var/tmp/kci-loop-test.XXXXXX)"
LOOP_STOCK=""
LOOP_KALI_SRC=""

cleanup() {
    set +e
    for mp in "$WORK/mnt_p1" "$WORK/mnt_p2" "$WORK/mnt_p3" "$WORK/kali_p1" "$WORK/kali_p2"; do
        umount "$mp" 2>/dev/null || true
    done
    [[ -n "$LOOP_STOCK" ]] && losetup -d "$LOOP_STOCK" 2>/dev/null || true
    [[ -n "$LOOP_KALI_SRC" ]] && losetup -d "$LOOP_KALI_SRC" 2>/dev/null || true
    rm -rf "$WORK"
}
trap cleanup EXIT

echo "[*] 1. Building synthetic Kali Cyberdeck .img.xz (MBR: 64M FAT32 boot + 256M ext4 root)..."
KALI_RAW="$WORK/kali-synth.img"
truncate -s 340M "$KALI_RAW"
cat <<'EOF' | sfdisk "$KALI_RAW" >/dev/null
label: dos
label-id: 0xdeadbeef
unit: sectors

1 : start= 2048, size= 131072, type=c, bootable
2 : start= 133120, size= 524288, type=83
EOF

LOOP_KALI_SRC="$(losetup -Pf --show "$KALI_RAW")"
udevadm settle
mkfs.vfat -F 32 -n KALIBOOT "${LOOP_KALI_SRC}p1" >/dev/null
mkfs.ext4 -F -L KALIROOT "${LOOP_KALI_SRC}p2" >/dev/null 2>&1

mkdir -p "$WORK/kali_p1" "$WORK/kali_p2"
mount "${LOOP_KALI_SRC}p1" "$WORK/kali_p1"
mount "${LOOP_KALI_SRC}p2" "$WORK/kali_p2"

cat > "$WORK/kali_p1/config.txt" <<'EOF'
arm_64bit=1
auto_initramfs=1
dtoverlay=vc4-kms-v3d,cma-64
[all]
dtoverlay=dwc2
dtoverlay=cardputerzero-v5-overlay
EOF
echo "console=tty1 root=PARTUUID=deadbeef-02 rootfstype=ext4 rw rootwait quiet fbcon=map:99" > "$WORK/kali_p1/cmdline.txt"
echo "KALI_KERNEL_MOCK" > "$WORK/kali_p1/kernel8.img"
echo "KALI_INITRD_MOCK" > "$WORK/kali_p1/initramfs8"
mkdir -p "$WORK/kali_p1/overlays"
echo "DTBO_MOCK" > "$WORK/kali_p1/overlays/cardputerzero-v5-overlay.dtbo"
echo "SPLASH_MOCK" > "$WORK/kali_p1/splash.bmp"

mkdir -p "$WORK/kali_p2/etc" "$WORK/kali_p2/var" "$WORK/kali_p2/etc/systemd/system" "$WORK/kali_p2/home/kali" \
         "$WORK/kali_p2/usr/share/APPLaunch/applications" \
         "$WORK/kali_p2/etc/kernel/postinst.d" "$WORK/kali_p2/etc/initramfs/post-update.d"
echo "KALI_CYBERDECK_ROOTFS_OK" > "$WORK/kali_p2/etc/kali-cyberdeck-marker"
echo 'CZ_VERSION="v0.8.0-test"' > "$WORK/kali_p2/etc/cz-release"
echo "cp -f /boot/vmlinuz /boot/firmware/kernel8.img" > "$WORK/kali_p2/etc/kernel/postinst.d/zz-cz-firmware-sync"
echo "cp -f /boot/initrd /boot/firmware/initramfs8" > "$WORK/kali_p2/etc/initramfs/post-update.d/zz-cz-firmware-sync"
cat > "$WORK/kali_p2/etc/fstab" <<'EOF'
PARTUUID=deadbeef-01 /boot/firmware vfat defaults 0 2
PARTUUID=deadbeef-02 / ext4 defaults,noatime 0 1
EOF

sync
umount "$WORK/kali_p1" "$WORK/kali_p2"
losetup -d "$LOOP_KALI_SRC"
LOOP_KALI_SRC=""

KALI_XZ="$WORK/kali-cardputerzero-arm64.img.xz"
xz -1 -T0 -c "$KALI_RAW" > "$KALI_XZ"
KALI_SHA="$(sha256sum "$KALI_XZ" | awk '{print $1}')"
rm -f "$KALI_RAW"
echo "    -> Compressed synthetic Kali image: $(du -h "$KALI_XZ" | awk '{print $1}') (sha256=${KALI_SHA:0:16}...)"

build_mock_stock_sd() {
    local img="$1"
    local size_mb="$2"
    rm -f "$img"
    truncate -s "${size_mb}M" "$img"
    cat <<EOF | sfdisk "$img" >/dev/null
label: dos
label-id: 0x1234abcd
unit: sectors

1 : start= 2048, size= 131072, type=c, bootable
2 : start= 133120, type=83
EOF
    LOOP_STOCK="$(losetup -Pf --show "$img")"
    udevadm settle
    mkfs.vfat -F 32 -n BOOTFS "${LOOP_STOCK}p1" >/dev/null
    mkfs.ext4 -F -L ROOTFS "${LOOP_STOCK}p2" >/dev/null 2>&1

    mkdir -p "$WORK/mnt_p1" "$WORK/mnt_p2"
    mount "${LOOP_STOCK}p1" "$WORK/mnt_p1"
    mount "${LOOP_STOCK}p2" "$WORK/mnt_p2"

    cat > "$WORK/mnt_p1/config.txt" <<'EOF'
arm_64bit=1
auto_initramfs=1
dtoverlay=cardputerzero-overlay
EOF
    echo "console=tty1 root=PARTUUID=1234abcd-02 rootfstype=ext4 quiet fbcon=map:off" > "$WORK/mnt_p1/cmdline.txt"
    echo "STOCK_KERNEL_MOCK" > "$WORK/mnt_p1/kernel8.img"

    mkdir -p "$WORK/mnt_p2/home/pi" "$WORK/mnt_p2/var/tmp/kali-cyberdeck-installer"
    echo "PRECIOUS_STOCK_USER_DATA_42" > "$WORK/mnt_p2/home/pi/notes.txt"
    cp -f "$KALI_XZ" "$WORK/mnt_p2/var/tmp/kali-cyberdeck-installer/kali-cardputerzero-arm64.img.xz"

    # Simulate staged next-boot state
    cp -f "$WORK/mnt_p1/config.txt" "$WORK/mnt_p1/config.stock.txt"
    cp -f "$WORK/mnt_p1/cmdline.txt" "$WORK/mnt_p1/cmdline.stock.txt"
    echo "initramfs initramfs-kali-installer followkernel" >> "$WORK/mnt_p1/config.txt"
    touch "$WORK/mnt_p1/initramfs-kali-installer" "$WORK/mnt_p1/kali-install.plan"

    sync
    umount "$WORK/mnt_p1" "$WORK/mnt_p2"
}

# ==============================================================================
# TEST A: Dual-Boot Install -> Verify Both OSes -> Switch OS -> Online Remove
# ==============================================================================
echo "[*] 2. Testing Dual-Boot installation on synthetic Stock CardputerZero SD..."
build_mock_stock_sd "$WORK/sd-dualboot.img" 1400
ORIG_P1_PUUID="$(blkid -s PARTUUID -o value "${LOOP_STOCK}p1")"
ORIG_P2_PUUID="$(blkid -s PARTUUID -o value "${LOOP_STOCK}p2")"

STATUS_OUT="$WORK/dualboot.status"
# Simulate fatal checks before and after tail evacuation. Both rollbacks must
# boot Stock and leave a recoverable archive for the next staging attempt.
cat > "$WORK/fail-check" <<'SH'
#!/bin/sh
if [ "$1" = --run-e2fsck ] && [ "$3" = "$FAIL_PCT" ]; then exit 4; fi
exec "$REAL_UI" "$@"
SH
chmod +x "$WORK/fail-check"
cache_rel=/var/tmp/kali-cyberdeck-installer/kali-cardputerzero-arm64.img.xz
for pct in 6 19; do
    rc=0
    REAL_UI="$INITRD_UI" FAIL_PCT="$pct" "$ENGINE" dualboot --disk "$LOOP_STOCK" \
        --xz-rel "$cache_rel" --sha256 "$KALI_SHA" --stock-mb 650 --status "$STATUS_OUT" \
        --stream-bin "$WORK/fail-check" 2>"$WORK/rollback.log" || rc=$?
    [[ $rc == 4 ]]
    grep -qx 'PCT=0' "$STATUS_OUT"
    grep -q 'fsck_rc=4' "$WORK/rollback.log"
    mount -o ro "${LOOP_STOCK}p1" "$WORK/mnt_p1"
    cmp "$WORK/mnt_p1/config.txt" "$WORK/mnt_p1/config.stock.txt"
    umount "$WORK/mnt_p1"
    mount "${LOOP_STOCK}p2" "$WORK/mnt_p2"
    cache="$WORK/mnt_p2$cache_rel"
    if [[ $pct == 19 ]]; then
        [[ ! -e "$cache" ]]
        (
            # shellcheck disable=SC1090
            source <(sed '/^SUB=/,$d' "$HELPER")
            WORK_CACHE_DIR="${cache%/*}"
            touch "$WORK_CACHE_DIR/release.meta"
            recover_tail_cache "$LOOP_STOCK" 1400 "$cache" "$(stat -c %s "$KALI_XZ")" "$KALI_SHA"
        )
    fi
    cmp "$cache" "$KALI_XZ"
    umount "$WORK/mnt_p2"
done
"$ENGINE" dualboot \
    --disk "$LOOP_STOCK" \
    --xz-rel "/var/tmp/kali-cyberdeck-installer/kali-cardputerzero-arm64.img.xz" \
    --sha256 "$KALI_SHA" \
    --stock-mb 650 \
    --status "$STATUS_OUT" \
    --stream-bin "$INITRD_UI"

# Verifyinitrd UI renders status cleanly to 320x170 PPM (163,215 bytes)
"$INITRD_UI" --dump-ppm "$WORK/initrd.ppm" "$STATUS_OUT"
[[ "$(wc -c < "$WORK/initrd.ppm")" -eq 163215 ]] || { echo "FAIL: bad initrd PPM size"; exit 1; }

# Assert Stock PARTUUIDs did NOT change!
NEW_P1_PUUID="$(blkid -s PARTUUID -o value "${LOOP_STOCK}p1")"
NEW_P2_PUUID="$(blkid -s PARTUUID -o value "${LOOP_STOCK}p2")"
P3_PUUID="$(blkid -s PARTUUID -o value "${LOOP_STOCK}p3")"
[[ "$ORIG_P1_PUUID" == "$NEW_P1_PUUID" ]] || { echo "FAIL: p1 PARTUUID changed"; exit 1; }
[[ "$ORIG_P2_PUUID" == "$NEW_P2_PUUID" ]] || { echo "FAIL: p2 PARTUUID changed"; exit 1; }
[[ "$P3_PUUID" == "1234abcd-03" ]] || { echo "FAIL: unexpected p3 PARTUUID $P3_PUUID"; exit 1; }

mkdir -p "$WORK/mnt_p1" "$WORK/mnt_p2" "$WORK/mnt_p3"
mount -o ro "${LOOP_STOCK}p1" "$WORK/mnt_p1"
mount -o ro "${LOOP_STOCK}p2" "$WORK/mnt_p2"
mount -o ro "${LOOP_STOCK}p3" "$WORK/mnt_p3"

# Check Stock p2 preserved user data & deleted temporary .img.xz
[[ "$(cat "$WORK/mnt_p2/home/pi/notes.txt")" == "PRECIOUS_STOCK_USER_DATA_42" ]] || { echo "FAIL: Stock user data lost"; exit 1; }
[[ ! -e "$WORK/mnt_p2/var/tmp/kali-cyberdeck-installer/kali-cardputerzero-arm64.img.xz" ]] || { echo "FAIL: temp .img.xz not cleaned"; exit 1; }

# Check p1 isolated /boot/firmware/kali + os_prefix=kali/ at top before dtoverlay= + Stock kernel untouched
[[ "$(cat "$WORK/mnt_p1/kernel8.img")" == "STOCK_KERNEL_MOCK" ]] || { echo "FAIL: Stock kernel overwritten"; exit 1; }
[[ "$(cat "$WORK/mnt_p1/kali/kernel8.img")" == "KALI_KERNEL_MOCK" ]] || { echo "FAIL: Kali kernel missing"; exit 1; }
grep -qxF "os_prefix=kali/" "$WORK/mnt_p1/config.txt" || { echo "FAIL: os_prefix=kali/ not active"; exit 1; }
OS_PFX_LN="$(grep -n '^os_prefix=kali/' "$WORK/mnt_p1/config.txt" | head -n1 | cut -d: -f1)"
DTO_LN="$(grep -n '^dtoverlay=' "$WORK/mnt_p1/config.txt" | head -n1 | cut -d: -f1)"
(( OS_PFX_LN > 0 && OS_PFX_LN < DTO_LN )) || { echo "FAIL: os_prefix=kali/ (line $OS_PFX_LN) must precede dtoverlay= (line $DTO_LN)"; exit 1; }
grep -q "root=PARTUUID=${P3_PUUID}" "$WORK/mnt_p1/kali/cmdline.txt" || { echo "FAIL: Kali cmdline PARTUUID wrong"; exit 1; }
[[ ! -e "$WORK/mnt_p1/initramfs-kali-installer" ]] || { echo "FAIL: staging initramfs left behind"; exit 1; }

# Check Kali p3 rootfs, fstab, isolated sync hooks, and 1-key Boot Original OS switcher
[[ "$(cat "$WORK/mnt_p3/etc/kali-cyberdeck-marker")" == "KALI_CYBERDECK_ROOTFS_OK" ]] || { echo "FAIL: Kali rootfs marker missing"; exit 1; }
grep -q "PARTUUID=${P3_PUUID}" "$WORK/mnt_p3/etc/fstab" || { echo "FAIL: Kali fstab missing p3 PARTUUID"; exit 1; }
grep -q "noinit_itable" "$WORK/mnt_p3/etc/fstab" || { echo "FAIL: Dual-Boot Kali fstab missing noinit_itable"; exit 1; }
grep -q "^TIMESTAMP_NSEC=[0-9]" "$WORK/mnt_p3/etc/.updated" || { echo "FAIL: Dual-Boot /etc/.updated missing TIMESTAMP_NSEC"; exit 1; }
grep -q "^TIMESTAMP_NSEC=[0-9]" "$WORK/mnt_p3/var/.updated" || { echo "FAIL: Dual-Boot /var/.updated missing TIMESTAMP_NSEC"; exit 1; }
grep -q "/boot/firmware/kali/kernel8.img" "$WORK/mnt_p3/etc/kernel/postinst.d/zz-cz-firmware-sync" || { echo "FAIL: kernel sync hook not isolated to kali/"; exit 1; }
grep -q "/boot/firmware/kali/initramfs8" "$WORK/mnt_p3/etc/initramfs/post-update.d/zz-cz-firmware-sync" || { echo "FAIL: initramfs sync hook not isolated to kali/"; exit 1; }
[[ -x "$WORK/mnt_p3/usr/bin/cz-boot-stock" ]] || { echo "FAIL: /usr/bin/cz-boot-stock missing"; exit 1; }
[[ -x "$WORK/mnt_p3/usr/local/bin/cz-boot-stock" ]] || { echo "FAIL: cz-boot-stock symlink missing"; exit 1; }
[[ -f "$WORK/mnt_p3/etc/sudoers.d/cz-boot-stock" ]] || { echo "FAIL: cz-boot-stock sudoers missing"; exit 1; }
grep -qxF "KALI_TAG=v0.8.0-test" "$WORK/mnt_p1/kali-dualboot.state" || { echo "FAIL: kali-dualboot.state missing KALI_TAG"; exit 1; }
[[ -x "$WORK/mnt_p3/home/kali/Apps/System/boot-stock-os.fap.sh" ]] || { echo "FAIL: czctl System/boot-stock-os.fap.sh missing"; exit 1; }
grep -qxF '# name = "Boot Original OS"' "$WORK/mnt_p3/home/kali/Apps/System/boot-stock-os.fap.sh" || { echo "FAIL: switcher name"; exit 1; }
[[ -f "$WORK/mnt_p3/usr/share/APPLaunch/applications/kali-boot-stock.desktop" ]] || { echo "FAIL: APPLaunch desktop switcher missing"; exit 1; }
[[ -x "$WORK/mnt_p3/usr/lib/czctl/m5ioe1-bl-init.py" ]] || { echo "FAIL: Dual-Boot m5ioe1-bl-init.py missing"; exit 1; }
[[ -f "$WORK/mnt_p3/etc/systemd/system/czctl.service.d/10-m5ioe1-backlight.conf" ]] || { echo "FAIL: Dual-Boot m5ioe1 systemd drop-in missing"; exit 1; }
python3 -c 'import sys; compile(open(sys.argv[1]).read(), sys.argv[1], "exec")' "$WORK/mnt_p3/usr/lib/czctl/m5ioe1-bl-init.py"
[[ -x "$WORK/mnt_p3/usr/lib/systemd/system-shutdown/cz-cyw43439-reset" ]] || { echo "FAIL: Dual-Boot cz-cyw43439-reset missing"; exit 1; }
sh -n "$WORK/mnt_p3/usr/lib/systemd/system-shutdown/cz-cyw43439-reset"

umount "$WORK/mnt_p1" "$WORK/mnt_p2" "$WORK/mnt_p3"

echo "[*] 3. Testing Dual-Boot OS switching (Kali <-> Stock) & Online Dual-Boot Removal..."
mount "${LOOP_STOCK}p1" "$WORK/mnt_p1"
"$ENGINE" switch-os stock --boot-dir "$WORK/mnt_p1"
! grep -q "os_prefix=kali/" "$WORK/mnt_p1/config.txt" || { echo "FAIL: switch-os stock kept os_prefix"; exit 1; }
echo "gpu_mem=128" >> "$WORK/mnt_p1/config.txt"
"$ENGINE" switch-os kali --boot-dir "$WORK/mnt_p1"
grep -qxF "os_prefix=kali/" "$WORK/mnt_p1/config.txt" || { echo "FAIL: switch-os kali missing os_prefix"; exit 1; }
"$ENGINE" switch-os stock --boot-dir "$WORK/mnt_p1"
grep -qxF "gpu_mem=128" "$WORK/mnt_p1/config.txt" || { echo "FAIL: return to Stock undid a host config.txt edit"; exit 1; }
"$ENGINE" switch-os kali --boot-dir "$WORK/mnt_p1"

# Mount p2 live (just like running Stock OS!) and run online remove-dualboot!
mount "${LOOP_STOCK}p2" "$WORK/mnt_p2"
BEFORE_KB="$(df -Pk "$WORK/mnt_p2" | awk 'NR==2 {print $2}')"
"$ENGINE" remove-dualboot --disk "$LOOP_STOCK" --boot-dir "$WORK/mnt_p1"
AFTER_KB="$(df -Pk "$WORK/mnt_p2" | awk 'NR==2 {print $2}')"

[[ ! -b "${LOOP_STOCK}p3" ]] || { echo "FAIL: p3 still exists after remove-dualboot"; exit 1; }
[[ ! -d "$WORK/mnt_p1/kali" ]] || { echo "FAIL: /boot/firmware/kali still exists"; exit 1; }
(( AFTER_KB > BEFORE_KB + 400000 )) || { echo "FAIL: p2 did not expand online ($BEFORE_KB -> $AFTER_KB KB)"; exit 1; }
[[ "$(cat "$WORK/mnt_p2/home/pi/notes.txt")" == "PRECIOUS_STOCK_USER_DATA_42" ]] || { echo "FAIL: Stock data lost on expand"; exit 1; }

umount "$WORK/mnt_p1" "$WORK/mnt_p2"
losetup -d "$LOOP_STOCK"
LOOP_STOCK=""
echo "    -> [OK] Dual-Boot install, OS switch, and online removal verified!"

# ==============================================================================
# TEST B: Full In-Place Replace via Tail-of-Disk Staging
# ==============================================================================
echo "[*] 4. Testing Full In-Place Replace (SD tail-staging -> 0..end stream)..."
build_mock_stock_sd "$WORK/sd-replace.img" 900
replace_args=(replace --disk "$LOOP_STOCK" --xz-rel "$cache_rel" --sha256 "$KALI_SHA"
              --status "$WORK/replace.status" --stream-bin "$INITRD_UI")

# With insufficient ext4 headroom, Full Replace must stop before clearing the tail.
mount "${LOOP_STOCK}p2" "$WORK/mnt_p2"
fallocate -l 400M "$WORK/mnt_p2/filler"
umount "$WORK/mnt_p2"
if "$ENGINE" "${replace_args[@]}" 2>"$WORK/unsafe.log"; then
    echo "FAIL: unsafe Full Replace target accepted" >&2
    exit 1
fi
grep -q 'Unsafe resize' "$WORK/unsafe.log"
! grep -q 'resize_rc=' "$WORK/unsafe.log" || exit 1
mount "${LOOP_STOCK}p2" "$WORK/mnt_p2"
cmp "$KALI_XZ" "$WORK/mnt_p2$cache_rel"
rm "$WORK/mnt_p2/filler"
umount "$WORK/mnt_p2"
"$ENGINE" "${replace_args[@]}"

REP_P2_PUUID="$(blkid -s PARTUUID -o value "${LOOP_STOCK}p2")"
[[ "$REP_P2_PUUID" == "deadbeef-02" ]] || { echo "FAIL: Full Replace p2 PARTUUID ($REP_P2_PUUID != deadbeef-02)"; exit 1; }

mount -o ro "${LOOP_STOCK}p1" "$WORK/mnt_p1"
mount -o ro "${LOOP_STOCK}p2" "$WORK/mnt_p2"
[[ "$(cat "$WORK/mnt_p1/kernel8.img")" == "KALI_KERNEL_MOCK" ]] || { echo "FAIL: Full Replace boot kernel mismatch"; exit 1; }
[[ "$(cat "$WORK/mnt_p2/etc/kali-cyberdeck-marker")" == "KALI_CYBERDECK_ROOTFS_OK" ]] || { echo "FAIL: Full Replace rootfs mismatch"; exit 1; }
grep -q "noinit_itable" "$WORK/mnt_p2/etc/fstab" || { echo "FAIL: Full Replace Kali fstab missing noinit_itable"; exit 1; }
grep -q "^TIMESTAMP_NSEC=[0-9]" "$WORK/mnt_p2/etc/.updated" || { echo "FAIL: Full Replace /etc/.updated missing TIMESTAMP_NSEC"; exit 1; }
grep -q "^TIMESTAMP_NSEC=[0-9]" "$WORK/mnt_p2/var/.updated" || { echo "FAIL: Full Replace /var/.updated missing TIMESTAMP_NSEC"; exit 1; }
[[ -x "$WORK/mnt_p2/usr/lib/czctl/m5ioe1-bl-init.py" ]] || { echo "FAIL: Full Replace m5ioe1-bl-init.py missing"; exit 1; }
[[ -f "$WORK/mnt_p2/etc/systemd/system/czctl.service.d/10-m5ioe1-backlight.conf" ]] || { echo "FAIL: Full Replace m5ioe1 systemd drop-in missing"; exit 1; }
[[ -x "$WORK/mnt_p2/usr/lib/systemd/system-shutdown/cz-cyw43439-reset" ]] || { echo "FAIL: Full Replace cz-cyw43439-reset missing"; exit 1; }
sh -n "$WORK/mnt_p2/usr/lib/systemd/system-shutdown/cz-cyw43439-reset"
umount "$WORK/mnt_p1" "$WORK/mnt_p2"
losetup -d "$LOOP_STOCK"
LOOP_STOCK=""
echo "    -> [OK] Full In-Place Replace verified!"

# ==============================================================================
# TEST C: 200 GB Sparse MicroSD Dual-Boot (Tail Evacuation + Live Resize UI)
# ==============================================================================
echo "[*] 5. Testing 200 GB sparse microSD Dual-Boot (online 4G->190G expand -> tail evacuation -> 8G shrink)..."
SD_200G="$WORK/sd-200gb-sparse.img"
rm -f "$SD_200G"
# Start as a 4 GiB factory Stock OS image, then expand online to 190 GiB like first-boot systemd-growfs
truncate -s 4096M "$SD_200G"
cat <<'EOF' | sfdisk "$SD_200G" >/dev/null
label: dos
label-id: 0x200cafe0
unit: sectors

1 : start= 2048, size= 131072, type=c, bootable
2 : start= 133120, type=83
EOF

LOOP_STOCK="$(losetup -Pf --show "$SD_200G")"
udevadm settle
mkfs.vfat -F 32 -n BOOTFS "${LOOP_STOCK}p1" >/dev/null
mkfs.ext4 -F -L ROOTFS "${LOOP_STOCK}p2" >/dev/null 2>&1

mkdir -p "$WORK/mnt_p1" "$WORK/mnt_p2"
mount "${LOOP_STOCK}p1" "$WORK/mnt_p1"
mount "${LOOP_STOCK}p2" "$WORK/mnt_p2"
cat > "$WORK/mnt_p1/config.txt" <<'EOF'
arm_64bit=1
auto_initramfs=1
dtoverlay=cardputerzero-overlay
EOF
echo "console=tty1 root=PARTUUID=200cafe0-02 rootfstype=ext4 quiet fbcon=map:off" > "$WORK/mnt_p1/cmdline.txt"
echo "STOCK_200G_KERNEL" > "$WORK/mnt_p1/kernel8.img"
mkdir -p "$WORK/mnt_p2/home/pi"
echo "STOCK_200G_USER_FILE_OK" > "$WORK/mnt_p2/home/pi/keep.txt"
sync
umount "$WORK/mnt_p1" "$WORK/mnt_p2"
losetup -d "$LOOP_STOCK"
LOOP_STOCK=""

# Expand partition 2 & ext4 online to 190 GiB (sparse)
truncate -s 194560M "$SD_200G"
echo ", +" | sfdisk --no-reread -N 2 "$SD_200G" >/dev/null
LOOP_STOCK="$(losetup -Pf --show "$SD_200G")"
udevadm settle
mount "${LOOP_STOCK}p2" "$WORK/mnt_p2"
resize2fs "${LOOP_STOCK}p2" >/dev/null

# Stage temporary .img.xz on expanded 190 GiB p2
mkdir -p "$WORK/mnt_p2/var/tmp/kali-cyberdeck-installer"
cp -f "$KALI_XZ" "$WORK/mnt_p2/var/tmp/kali-cyberdeck-installer/kali-cardputerzero-arm64.img.xz"
sync
umount "$WORK/mnt_p2"

# Verify --run-resize2fs forwards non-zero exit codes on impossible shrink target
set +e
"$INITRD_UI" --run-resize2fs "$WORK/fail.status" 20 30 "Fail Test" "sub" "${LOOP_STOCK}p2" "1024K" 2>/dev/null
FAIL_RC=$?
set -e
(( FAIL_RC != 0 )) || { echo "FAIL: --run-resize2fs did not propagate resize2fs error exit code"; exit 1; }

STATUS_200G="$WORK/dualboot-200g.status"
ENG_LOG_200G="$WORK/dualboot-200g.log"
"$ENGINE" dualboot \
    --disk "$LOOP_STOCK" \
    --xz-rel "/var/tmp/kali-cyberdeck-installer/kali-cardputerzero-arm64.img.xz" \
    --sha256 "$KALI_SHA" \
    --stock-mb 8192 \
    --status "$STATUS_200G" \
    --stream-bin "$INITRD_UI" \
    2>"$ENG_LOG_200G"

grep -q "Evacuating archive to SD tail" "$ENG_LOG_200G" || { echo "FAIL: 200GB Dual-Boot did not evacuate .img.xz to SD tail"; exit 1; }
grep -q "Verifying staged tail SHA-256" "$ENG_LOG_200G" || { echo "FAIL: 200GB Dual-Boot did not verify staged tail SHA-256"; exit 1; }
grep -q '^\[INFO\] ' "$ENG_LOG_200G" || { echo "FAIL: 200GB Dual-Boot log missing [INFO] tool milestones"; exit 1; }
"$INITRD_UI" --dump-ppm "$WORK/initrd-200g-log.ppm" "$STATUS_200G" "$ENG_LOG_200G"
[[ "$(wc -c < "$WORK/initrd-200g-log.ppm")" -eq 163215 ]] || { echo "FAIL: bad initrd log UI PPM size"; exit 1; }
[[ "$(blkid -s PARTUUID -o value "${LOOP_STOCK}p2")" == "200cafe0-02" ]] || { echo "FAIL: 200GB p2 PARTUUID changed"; exit 1; }
[[ "$(blkid -s PARTUUID -o value "${LOOP_STOCK}p3")" == "200cafe0-03" ]] || { echo "FAIL: 200GB p3 PARTUUID wrong"; exit 1; }

mount -o ro "${LOOP_STOCK}p2" "$WORK/mnt_p2"
mount -o ro "${LOOP_STOCK}p3" "$WORK/mnt_p3"
[[ "$(cat "$WORK/mnt_p2/home/pi/keep.txt")" == "STOCK_200G_USER_FILE_OK" ]] || { echo "FAIL: 200GB Stock data lost"; exit 1; }
[[ ! -e "$WORK/mnt_p2/var/tmp/kali-cyberdeck-installer/kali-cardputerzero-arm64.img.xz" ]] || { echo "FAIL: 200GB temp .img.xz still on p2"; exit 1; }
[[ "$(cat "$WORK/mnt_p3/etc/kali-cyberdeck-marker")" == "KALI_CYBERDECK_ROOTFS_OK" ]] || { echo "FAIL: 200GB Kali rootfs marker missing"; exit 1; }
P3_200G_KB="$(df -Pk "$WORK/mnt_p3" | awk 'NR==2 {print $2}')"
(( P3_200G_KB > 175000000 )) || { echo "FAIL: 200GB Kali p3 did not expand to ~182 GiB (got ${P3_200G_KB} KB)"; exit 1; }
umount "$WORK/mnt_p2" "$WORK/mnt_p3"
losetup -d "$LOOP_STOCK"
LOOP_STOCK=""
rm -f "$SD_200G"
echo "    -> [OK] 200 GB sparse microSD Dual-Boot tail-evacuation & shrink verified!"

echo "[PASS] All Dual-Boot, OS Switch, Online Removal, Full Replace, and 200 GB Sparse SD tests succeeded."
