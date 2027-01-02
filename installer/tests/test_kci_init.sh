#!/usr/bin/env bash
# Run kci-init as PID 1 of a mount and PID namespace, with loop devices for the
# card's p1 and p2. A probe replaces the runner (initramfs-local-premount). p1
# is ext4 because the test kernel may have no vfat.

set -euo pipefail

if [[ $EUID -ne 0 ]]; then
    exec sudo -E "$0" "$@"
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LIBDIR=/usr/lib/kali-cyberdeck-installer
WORK="$(mktemp -d /var/tmp/kci-init-test.XXXXXX)"
LOOP=""
LOOP2=""

cleanup() {
    set +e
    umount "$WORK/p1" "$WORK/p2" 2>/dev/null
    [[ -n "$LOOP" ]] && losetup -d "$LOOP" 2>/dev/null
    [[ -n "$LOOP2" ]] && losetup -d "$LOOP2" 2>/dev/null
    rm -rf "$WORK"
}
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

# Two loop devices, not partitions of one: the kernel may not scan partitions on
# loop devices.
truncate -s 64M "$WORK/p1.img"
truncate -s 384M "$WORK/p2.img"
LOOP="$(losetup -f --show "$WORK/p1.img")"
LOOP2="$(losetup -f --show "$WORK/p2.img")"
mkfs.ext4 -q -F -L TESTBOOT "$LOOP"
mkfs.ext4 -q -F -L TESTROOT "$LOOP2"
P1_ID="$(cat "/sys/class/block/${LOOP##*/}/dev")"
P2_ID="$(cat "/sys/class/block/${LOOP2##*/}/dev")"

mkdir -p "$WORK/p2"
mount "$LOOP2" "$WORK/p2"
R="$WORK/p2"
mkdir -p "$R/usr/bin" "$R/usr/sbin" "$R/usr/lib" "$R$LIBDIR" "$R/mnt" \
         "$R/proc" "$R/sys" "$R/dev" "$R/run" "$R/tmp" "$R/boot/firmware" "$R/old_host" "$R/etc"
for d in bin sbin lib lib64; do
    if [[ -L "/$d" ]]; then
        t="$(readlink "/$d")"
        mkdir -p "$R/$t"
        ln -s "$t" "$R/$d"
    fi
done

copy_with_libs() {
    local src="$1" dst="${2:-$1}" lib
    mkdir -p "$R$(dirname "$dst")"
    cp -Lf "$src" "$R$dst"
    while read -r lib; do
        [[ -f "$lib" && ! -e "$R$lib" ]] || continue
        mkdir -p "$R$(dirname "$lib")"
        cp -Lf "$lib" "$R$lib"
    done < <(ldd "$src" 2>/dev/null | awk '{ for (i = 1; i <= NF; i++) if ($i ~ /^\//) print $i }')
}

HOST_TOOLS="sh dash awk grep cat mount umount mkdir cp mv rm ln readlink chmod sleep sync
pivot_root date blockdev blkid wipefs partx e2fsck resize2fs dumpe2fs tune2fs xz sha256sum od
sed head tail cut tr wc dd df du chroot rmdir mktemp chown basename dirname ls mknod reboot stat"
for tool in $HOST_TOOLS; do
    # Take the system's own binary, not a wrapper earlier in PATH.
    p=""
    for c in "/usr/bin/$tool" "/usr/sbin/$tool" "/bin/$tool" "/sbin/$tool"; do
        [[ -x "$c" ]] && { p="$c"; break; }
    done
    if [[ -n "$p" ]]; then
        copy_with_libs "$p"
    else
        # Not on this test host (sfdisk is in fdisk): a stub is enough,
        # because the probe below only checks that it was copied.
        printf '#!/bin/sh\nexit 0\n' > "$R/usr/sbin/$tool"
        chmod 0755 "$R/usr/sbin/$tool"
    fi
done
[[ -e "$R/usr/sbin/sfdisk" ]] || { printf '#!/bin/sh\nexit 0\n' > "$R/usr/sbin/sfdisk"; chmod 0755 "$R/usr/sbin/sfdisk"; }

install -m 0755 "$ROOT/libexec/kci-init" "$R$LIBDIR/kci-init"
install -m 0755 "$ROOT/libexec/kali-cz-engine.sh" "$R$LIBDIR/kali-cz-engine.sh"
copy_with_libs /usr/bin/true "$LIBDIR/kali-cz-initrd-ui"
# Like the kernel, refuse the second of two keypad drivers with one name.
cat > "$R/usr/sbin/modprobe" <<'EOF'
#!/bin/sh
[ "$1" = -q ] && shift
case "$1" in
    tca8418_keypad_m5stack) [ ! -e /etc/kci-no-m5stack ] || exit 1 ;;
    tca8418_keypad) ;;
    *) exit 0 ;;
esac
[ ! -e /dev/kci-keypad ] || exit 1
echo "$1" > /dev/kci-keypad
EOF
chmod 0755 "$R/usr/sbin/modprobe"

# The probe runs where the real runner would: in the tmpfs, with p2 gone.
cat > "$R$LIBDIR/initramfs-local-premount" <<'EOF'
#!/bin/sh
out=/run/probe.txt
: > "$out"
if awk -v id="$KCI_P2_ID" '$3 == id { found=1 } END { exit !found }' /proc/self/mountinfo; then
    echo "P2_MOUNTED" >> "$out"
fi
root_fs="$(awk '$5 == "/" { for (i = 7; i <= NF; i++) if ($i == "-") { print $(i + 1); break } }' /proc/self/mountinfo | tail -n 1)"
echo "ROOT_FS=$root_fs" >> "$out"
echo "KEYPAD=$(cat /dev/kci-keypad)" >> "$out"
echo "STAGE=$KCI_STAGE" >> "$out"
[ -d /oldroot ] && echo "OLDROOT_LEFT" >> "$out"
for t in sh sfdisk blockdev blkid e2fsck resize2fs xz sha256sum awk dd mount umount reboot; do
    command -v "$t" >/dev/null 2>&1 || echo "MISSING $t" >> "$out"
done
for f in kali-cz-engine.sh kali-cz-initrd-ui date kci-init; do
    [ -x "/usr/lib/kali-cyberdeck-installer/$f" ] || echo "MISSING $f" >> "$out"
done
/usr/lib/kali-cyberdeck-installer/kali-cz-initrd-ui || echo "UI_FAILED" >> "$out"
/usr/lib/kali-cyberdeck-installer/date +%s >/dev/null || echo "DATE_FAILED" >> "$out"
mkdir -p /run/p1
mount -t ext4 "${KCI_TARGET_DISK}p1" /run/p1
cp "$out" /run/p1/probe.txt
umount /run/p1
EOF
chmod 0755 "$R$LIBDIR/initramfs-local-premount"
printf 'console=tty1 root=PARTUUID=1234abcd-02 rootwait quiet kali_cz_install=1\n' > "$R/etc/kci-test-cmdline"
sync
umount "$R"

mkdir -p "$WORK/p1"
reset_p1() {
    mount "$LOOP" "$WORK/p1"
    rm -f "$WORK/p1"/*.txt "$WORK/p1"/kali-install.plan
    printf 'gpu_mem=128\n' > "$WORK/p1/config.stock.txt"
    printf 'console=tty1 root=PARTUUID=1234abcd-02 rootwait quiet\n' > "$WORK/p1/cmdline.stock.txt"
    cp "$WORK/p1/config.stock.txt" "$WORK/p1/config.txt"
    printf 'console=tty1 root=PARTUUID=1234abcd-02 rootwait quiet ro init=%s/kci-init kali_cz_install=1\n' \
        "$LIBDIR" > "$WORK/p1/cmdline.txt"
    if [[ "${1:-plan}" == plan ]]; then
        printf 'INSTALL_MODE="dualboot"\nINSTALL_STAGE="init"\n' > "$WORK/p1/kali-install.plan"
    fi
    umount "$WORK/p1"
}

run_kci_init() {
    timeout 90 unshare --mount --pid --fork --propagation private \
        env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin \
        KCI_TARGET_DISK=/dev/kcidisk KCI_P1_FSTYPE=ext4 KCI_TEST_NO_REBOOT=1 \
        KCI_CMDLINE_FILE=/etc/kci-test-cmdline KCI_P2_ID="$P2_ID" \
        P1_ID="$P1_ID" P2_DEV="$LOOP2" \
        /bin/sh -c '
            set -e
            mkdir -p /tmp/kci-host-root
            mount -o ro "$P2_DEV" /tmp/kci-host-root
            cd /tmp/kci-host-root
            pivot_root . old_host
            cd /
            # The kernel would mount devtmpfs; use a tmpfs with the two nodes.
            mount -t tmpfs -o mode=0755 kci-dev /dev
            mknod /dev/kcidiskp1 b "${P1_ID%:*}" "${P1_ID#*:}"
            mknod /dev/kcidiskp2 b "${KCI_P2_ID%:*}" "${KCI_P2_ID#*:}"
            mknod /dev/null c 1 3
            mount -t proc proc /proc
            umount -l /old_host
            umount /proc
            unset P1_ID P2_DEV
            exec /usr/lib/kali-cyberdeck-installer/kci-init
        ' 2>"$WORK/kci.log" || true
}

p1_file() {
    mount -o ro "$LOOP" "$WORK/p1"
    cat "$WORK/p1/$1" 2>/dev/null || true
    umount "$WORK/p1"
}

echo "[*] 0. The tool check names what the host lacks"
mount "$LOOP2" "$WORK/p2"
chroot "$WORK/p2" "$LIBDIR/kci-init" --check || fail "the check refused a complete host"
mv "$WORK/p2/usr/sbin/sfdisk" "$WORK/sfdisk"
if out="$(chroot "$WORK/p2" "$LIBDIR/kci-init" --check 2>&1)"; then fail "the check missed sfdisk"; fi
[[ "$out" == 'Tools missing on this OS: sfdisk' ]] || fail "unexpected message: $out"
mv "$WORK/sfdisk" "$WORK/p2/usr/sbin/sfdisk"
umount "$WORK/p2"
echo "[PASS] missing tools named"

echo "[*] 1. kci-init pivots into a tmpfs and unmounts the host root"
reset_p1 plan
run_kci_init
probe="$(p1_file probe.txt)"
[[ -n "$probe" ]] || { cat "$WORK/kci.log" >&2; fail "the runner never started"; }
[[ "$probe" == *"ROOT_FS=tmpfs"* ]] || { echo "$probe" >&2; fail "root is not the tmpfs"; }
[[ "$probe" != *P2_MOUNTED* ]] || fail "p2 still mounted when the runner started"
[[ "$probe" != *OLDROOT_LEFT* ]] || fail "/oldroot left behind"
[[ "$probe" != *MISSING* && "$probe" != *FAILED* ]] || { echo "$probe" >&2; fail "tools missing in the tmpfs"; }
echo "[PASS] tmpfs root, p2 unmounted, tools and libraries present"
grep -Fxq 'KEYPAD=tca8418_keypad_m5stack' <<< "$probe" || { echo "$probe" >&2; fail "M5Stack's keypad driver was kept out"; }
mount "$LOOP2" "$WORK/p2"
: > "$WORK/p2/etc/kci-no-m5stack"
umount "$WORK/p2"
reset_p1 plan
run_kci_init
grep -Fxq 'KEYPAD=tca8418_keypad' <<< "$(p1_file probe.txt)" || fail "no fallback to the upstream keypad driver"
echo "[PASS] keypad driver order"
grep -Fxq 'STAGE=kci-init (no initramfs)' <<< "$probe" || fail "the runner cannot log how it was started"
echo "[PASS] staging method passed on for the log"

echo "[*] 2. A failure before the runner restores the host boot files"
mount "$LOOP2" "$WORK/p2"
rm -f "$WORK/p2$LIBDIR/kali-cz-engine.sh"
umount "$WORK/p2"
reset_p1 plan
run_kci_init
[[ -z "$(p1_file probe.txt)" ]] || fail "the runner started without the engine"
[[ "$(p1_file cmdline.txt)" == "$(p1_file cmdline.stock.txt)" ]] || fail "cmdline.txt not restored after a failure"
[[ "$(p1_file config.txt)" == "$(p1_file config.stock.txt)" ]] || fail "config.txt not restored after a failure"
[[ -z "$(p1_file kali-install.plan)" ]] || fail "plan left on p1 after a failure"
grep -q 'could not build the staging root' "$WORK/kci.log" || fail "failure not logged"
echo "[PASS] host boot files restored, plan removed"

echo "[*] 3. A staging shell that does not run restores the host boot files"
mount "$LOOP2" "$WORK/p2"
install -m 0755 "$ROOT/libexec/kali-cz-engine.sh" "$WORK/p2$LIBDIR/kali-cz-engine.sh"
printf '#!/bin/sh\nexit 127\n' > "$WORK/p2/usr/sbin/chroot"
chmod 0755 "$WORK/p2/usr/sbin/chroot"
umount "$WORK/p2"
reset_p1 plan
run_kci_init
[[ -z "$(p1_file probe.txt)" ]] || fail "the runner started with a broken shell"
[[ "$(p1_file cmdline.txt)" == "$(p1_file cmdline.stock.txt)" ]] || fail "cmdline.txt not restored with a broken shell"
grep -q 'the staging shell does not run' "$WORK/kci.log" || fail "broken shell not logged"
echo "[PASS] host boot files restored"

echo "[*] 4. A staging cmdline with no plan restores the host's cmdline"
reset_p1 noplan
run_kci_init
[[ "$(p1_file cmdline.txt)" == "$(p1_file cmdline.stock.txt)" ]] || fail "cmdline.txt not restored without a plan"
grep -q 'no kali-install.plan' "$WORK/kci.log" || fail "missing plan not logged"
echo "[PASS] host cmdline restored"

echo "[PASS] kci-init staging boot"
