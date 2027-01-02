#!/usr/bin/env bash
# Dual-Boot must refuse a card it would damage, before it changes anything:
# a partition that is not Kali's, or a boot partition without room for Kali.
set -euo pipefail

if [[ $EUID -ne 0 ]]; then
    exec sudo "$0" "$@"
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ENGINE="$ROOT/libexec/kali-cz-engine.sh"
UI="$ROOT/src/kali-cz-initrd-ui"
[[ -x "$UI" ]] || make -C "$ROOT" all

WORK="$(mktemp -d /var/tmp/kci-guard-test.XXXXXX)"
LOOP=""
cleanup() {
    set +e
    umount "$WORK/mnt" "$WORK/host" "$WORK/k1" "$WORK/k2" 2>/dev/null
    [[ -n "$LOOP" ]] && losetup -d "$LOOP"
    rm -rf "$WORK"
}
trap cleanup EXIT
mkdir "$WORK/mnt"

fail() { echo "FAIL: $*" >&2; exit 1; }

attach() {
    LOOP="$(losetup -Pf --show "$1")"
    udevadm settle
}

detach() {
    losetup -d "$LOOP"
    LOOP=""
}

truncate -s 130M "$WORK/kali.img"
printf 'label: dos\n2048,131072,c\n133120,131072,83\n' | sfdisk -q "$WORK/kali.img"
attach "$WORK/kali.img"
mkfs.vfat -F 32 "${LOOP}p1" >/dev/null
mkfs.ext4 -q "${LOOP}p2"
mount "${LOOP}p1" "$WORK/mnt"
head -c 20M /dev/urandom > "$WORK/mnt/kernel8.img"
echo 'arm_64bit=1' > "$WORK/mnt/config.txt"
umount "$WORK/mnt"
mount "${LOOP}p2" "$WORK/mnt"
mkdir "$WORK/mnt/etc"
echo 'PARTUUID=0-02 / ext4 defaults 0 1' > "$WORK/mnt/etc/fstab"
umount "$WORK/mnt"
detach
xz -0 -T0 "$WORK/kali.img"
SHA="$(sha256sum "$WORK/kali.img.xz" | cut -d' ' -f1)"

# make_card [sfdisk line for p3] [sfdisk line for p4]
make_card() {
    rm -f "$WORK/card.img"
    truncate -s 1800M "$WORK/card.img"
    { printf 'label: dos\nlabel-id: 0x1234abcd\n2048,131072,c\n133120,2457600,83\n'; printf '%s\n' "$@"; } |
        sfdisk -q "$WORK/card.img"
    attach "$WORK/card.img"
    mkfs.vfat -F 32 "${LOOP}p1" >/dev/null
    mkfs.ext4 -q "${LOOP}p2"
    mount "${LOOP}p1" "$WORK/mnt"
    echo 'gpu_mem=64' > "$WORK/mnt/config.txt"
    echo 'root=PARTUUID=1234abcd-02' > "$WORK/mnt/cmdline.txt"
    umount "$WORK/mnt"
}

put_boot_file() {
    mount "${LOOP}p1" "$WORK/mnt"
    mkdir -p "$(dirname "$WORK/mnt/$1")"
    cat > "$WORK/mnt/$1"
    umount "$WORK/mnt"
}

install_kali() {
    "$ENGINE" dualboot --disk "$LOOP" --xz-file "$WORK/kali.img.xz" --sha256 "$SHA" \
        --stock-mb 800 --stream-bin "$UI" > "$WORK/log" 2>&1
}

preflight() {
    local rc=0
    mount "${LOOP}p1" "$WORK/mnt"
    "$ENGINE" preflight --disk "$LOOP" --boot-dir "$WORK/mnt" --xz-file "$WORK/kali.img.xz" > "$WORK/log" 2>&1 || rc=$?
    umount "$WORK/mnt"
    return "$rc"
}

# expect_refusal MESSAGE COMMAND...: the command fails and the card stays as it was.
expect_refusal() {
    local message="$1" before after
    shift
    before="$(sfdisk -d "$LOOP"; dumpe2fs -h "${LOOP}p2" 2>/dev/null | grep '^Block count')"
    if "$@"; then fail "$1 accepted the card"; fi
    grep -q "$message" "$WORK/log" || { cat "$WORK/log" >&2; fail "$1 failed for another reason"; }
    after="$(sfdisk -d "$LOOP"; dumpe2fs -h "${LOOP}p2" 2>/dev/null | grep '^Block count')"
    [[ "$before" == "$after" ]] || fail "$1 changed the card before it refused"
}

remove_kali() {
    local rc=0
    mount "${LOOP}p1" "$WORK/mnt"
    "$ENGINE" remove-dualboot --disk "$LOOP" --boot-dir "$WORK/mnt" > "$WORK/log" 2>&1 || rc=$?
    umount "$WORK/mnt"
    return "$rc"
}

make_card '2590720,+,83'
mkfs.ext4 -q "${LOOP}p3"
mount "${LOOP}p3" "$WORK/mnt"
echo 'my files' > "$WORK/mnt/notes.txt"
umount "$WORK/mnt"
for action in preflight install_kali remove_kali; do
    expect_refusal "is not Kali's" "$action"
done
mount -o ro "${LOOP}p3" "$WORK/mnt"
[[ "$(cat "$WORK/mnt/notes.txt")" == 'my files' ]] || fail "files on p3 lost"
umount "$WORK/mnt"
echo "[PASS] a p3 with other data is refused and kept"

echo 'KALI_PARTUUID=1234abcd-03' | put_boot_file kali-dualboot.pending
preflight || { cat "$WORK/log" >&2; fail "preflight refused an unfinished install"; }
install_kali || { cat "$WORK/log" >&2; fail "could not repeat an unfinished install"; }
mount -o ro "${LOOP}p1" "$WORK/mnt"
[[ ! -e "$WORK/mnt/kali-dualboot.pending" ]] || fail "marker left after the install"
cmp -s "$WORK/mnt/config.txt" "$WORK/mnt/config.kali.txt" || fail "Kali is not the next boot"
umount "$WORK/mnt"
preflight || { cat "$WORK/log" >&2; fail "preflight refused a finished install"; }
remove_kali || { cat "$WORK/log" >&2; fail "could not remove Kali"; }
echo "[PASS] Kali's own p3 can be installed again and removed"
detach

# The host runs from p2 during a removal. Not every host has partprobe.
mkdir "$WORK/bin" "$WORK/host"
fake() { printf '#!/bin/sh\nexit 1\n' > "$WORK/bin/$1"; chmod 0755 "$WORK/bin/$1"; }
p2_mib() { df -Pm "$WORK/host" | awk 'NR == 2 { print $2 }'; }
start_host() {
    rm -f "$WORK/bin"/*
    make_card '2590720,+,83'
    mkfs.ext4 -q "${LOOP}p3"
    echo 'KALI_PARTUUID=1234abcd-03' | put_boot_file kali-dualboot.state
    mount "${LOOP}p2" "$WORK/host"
    before="$(p2_mib)"
}
stop_host() { umount "$WORK/host"; detach; }
for tool in none partprobe; do
    start_host
    [[ "$tool" == none ]] || fake "$tool"
    PATH="$WORK/bin:$PATH" remove_kali || { cat "$WORK/log" >&2; fail "could not remove Kali (without: $tool)"; }
    [[ ! -e "/sys/class/block/${LOOP##*/}p3" ]] || fail "p3 left (without: $tool)"
    (( $(p2_mib) > before + 400 )) || fail "p2 did not grow: $before to $(p2_mib) MiB (without: $tool)"
    stop_host
done
start_host
fake resize2fs
if PATH="$WORK/bin:$PATH" remove_kali; then fail "a failed grow was reported as done"; fi
grep -q 'its space is not free yet' "$WORK/log" || { cat "$WORK/log" >&2; fail "no advice after a failed grow"; }
stop_host
start_host
mkdir "$WORK/k1" "$WORK/k2"
mount "${LOOP}p3" "$WORK/k1"; mount "${LOOP}p3" "$WORK/k2"
expect_refusal 'partition is in use' remove_kali
umount -A "${LOOP}p3"
stop_host
echo "[PASS] removing Kali grows the running host, or says what to do"

make_card '2590720,409600,83' '3000320,+,83'
echo 'KALI_PARTUUID=1234abcd-03' | put_boot_file kali-dualboot.state
for action in preflight install_kali remove_kali; do
    expect_refusal 'extra partition' "$action"
done
echo "[PASS] a fourth partition is refused"
detach

make_card
mkdir "$WORK/lib"
for f in kali-cz-initrd-ui kali-cz-engine.sh; do install -m 0755 /dev/null "$WORK/lib/$f"; done
printf '#!/bin/sh\necho "Tools missing on this OS: xz"\nexit 1\n' > "$WORK/lib/kci-init"
chmod 0755 "$WORK/lib/kci-init"
stage() {
    local rc=0
    mount "${LOOP}p1" "$WORK/mnt"
    KCI_DISK_OVERRIDE="$LOOP" KCI_BOOT_DIR="$WORK/mnt" KCI_CACHE_DIR="$WORK/cache" KCI_USER_HOME="$WORK" \
        KCI_ALLOW_LOW_BATTERY=1 KCI_STAGE_METHOD=init KCI_INIT_PATH="$WORK/lib/kci-init" \
        "$ROOT/libexec/kali-cz-helper" download-and-stage --mode dualboot --no-reboot \
        --source local --local-xz "$WORK/kali.img.xz" > "$WORK/log" 2>&1 || rc=$?
    [[ ! -e "$WORK/mnt/kali-install.plan" ]] || fail "a refused host was staged"
    umount "$WORK/mnt"
    return "$rc"
}
expect_refusal 'Tools missing on this OS: xz' stage
[[ ! -e "$WORK/cache" ]] || fail "the image was copied before the check"
echo "[PASS] a host without the staging tools is refused before the download"
detach

make_card
head -c 45M /dev/zero | put_boot_file filler
for action in preflight install_kali; do
    expect_refusal 'Boot partition too full' "$action"
done
head -c 20M /dev/zero | put_boot_file filler
preflight || { cat "$WORK/log" >&2; fail "preflight refused a boot partition with room"; }
echo "[PASS] a full boot partition is refused"
detach
