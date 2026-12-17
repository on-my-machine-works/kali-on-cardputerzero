#!/bin/bash
# Issue #13: a successful fsck at the Unix epoch can leave lastcheck < mtime.
set -euo pipefail
export TZ=UTC LC_ALL=C
root="$(cd "$(dirname "$0")/.." && pwd)"
[[ -x "$root/src/kali-cz-initrd-ui" ]] || make -C "$root" all
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
export STREAM_BIN="$root/src/kali-cz-initrd-ui"

# These are the "Last checked" and "Last mount time" values from tune2fs -l
# on the 128 GB Stock card in issue #13. The 1970 clock leaves the November
# check older than the December mount, triggering resize2fs's timestamp guard.
# Reuse the mount time as a reproducible staging epoch for the +300 s check.
factory_check='2026-11-19 04:31:06'
stock_mount='2026-12-16 21:58:33'
factory_epoch=$(date -d "$factory_check" +%s)
plan_epoch=$(date -d "$stock_mount" +%s)

# Exercise the real staging function without ever writing the host RTC.
(
    # shellcheck disable=SC1090
    source <(sed '/^SUB=/,$d' "$root/libexec/kali-cz-helper")
    date() { echo "$test_epoch"; }
    hwclock() { echo "$*" >> rtc-writes; return 1; }
    for test_epoch in 30 1700000000 "$plan_epoch"; do
        record_install_epoch plan
        [[ $(tail -1 plan) == "INSTALL_EPOCH=$test_epoch" ]]
        if (( test_epoch <= 1700000000 )); then
            [[ ! -e rtc-writes ]]
        elif [[ -e /dev/rtc0 ]]; then
            [[ $(cat rtc-writes) == -w ]]
        fi
    done
)

mkdir mnt
truncate -s 2G stock.img
mkfs.ext4 -q stock.img
if [[ $EUID == 0 ]] && mount -o loop stock.img mnt; then
    umount mnt
else
    debugfs -w -R "set_super_value mtime @$plan_epoch" stock.img
fi
# Hosts predating the factory check also need the recorded mount time.
if (( $(date +%s) <= factory_epoch )); then
    debugfs -w -R "set_super_value mtime @$plan_epoch" stock.img
fi
tune2fs -T "$(date -d "$factory_check" +%Y%m%d%H%M%S)" stock.img
header=$(tune2fs -l stock.img)
last_mount=$(sed -n 's/^Last mount time: *//p' <<<"$header")
last_check=$(sed -n 's/^Last checked: *//p' <<<"$header")
[[ $(date -d "$last_check" +%s) == "$factory_epoch" ]]
(( $(date -d "$last_mount" +%s) > factory_epoch ))
epoch='1970-01-01 00:00:30'
faketime "$epoch" e2fsck -fy stock.img
if faketime "$epoch" resize2fs stock.img 1G 2>baseline.log; then
    echo "Unexpected unforced resize success" >&2
    exit 1
fi
grep -F "Please run 'e2fsck -f stock.img' first." baseline.log

# Use the real POSIX engine helpers and LCD subprocesses. Stub only the setter
# so the test cannot change the host clock, even under sudo.
sed '/^SUBCMD=/,$d' "$root/libexec/kali-cz-engine.sh" > engine.sh
cat > shrink.sh <<'SH'
. ./engine.sh
STATUS_FILE=status
run_e2fsck_checked "$STREAM_BIN" stock.img 19 21 Check Stock
minimum=$(minimum_stock_sectors stock.img)
run_stock_shrink stock.img "$minimum" "${TARGET_SECTORS:-2097152}" 21 30 Shrink Stock
SH
export KCI_DATE="$work/test-date" INSTALL_EPOCH="$plan_epoch"
cat > test-date <<'SH'
#!/bin/sh
if [ "$1" = -s ]; then
    echo "$2" >> set-clock
    echo "simulated clock restriction" >&2
    exit 1
fi
exec date "$@"
SH
chmod +x test-date
faketime "$epoch" sh shrink.sh 2>patched.log
grep -qx "@$((plan_epoch + 300))" set-clock
grep -q 'WARN.*Could not advance clock' patched.log
grep -q 'simulated clock restriction' patched.log
grep -q "INSTALL_EPOCH=$plan_epoch UTC=.*1970" patched.log
grep -q 'fsck_rc=0' patched.log
grep -q 'resize_rc=0' patched.log
[[ $(stat -c %s stock.img) == 1073741824 ]]
e2fsck -fn stock.img

# Drive the same C wrappers through corrected, fatal and mixed bitmasks.
export PATH="$work:$PATH"
cat > e2fsck <<'SH'
#!/bin/sh
echo check >> calls
if [ "$(wc -l < calls)" = 1 ]; then exit "$FIRST"; fi
exit "$SECOND"
SH
cat > resize2fs <<'SH'
#!/bin/sh
if [ "$1" = -P ]; then
    echo estimate >> calls
    echo 'Estimated minimum size of the filesystem: 65536'
    exit 0
fi
echo "$*" >> calls
exit "$RESIZE"
SH
chmod +x e2fsck resize2fs
rm set-clock
export INSTALL_EPOCH=1700000001
check_rc() {
    : > calls
    local rc=0
    FIRST=$1 SECOND=$2 RESIZE=$3 sh shrink.sh 2>run.log || rc=$?
    [[ $rc == "$4" && $(grep -c '^check$' calls) == "$5" ]]
    if (( $1 >= 4 || $2 != 0 )); then
        # A failed check must block even the read-only size probe.
        [[ $(wc -l < calls) == "$5" ]]
    elif (( $4 != 0 && $3 == 0 )); then
        [[ $(tail -1 calls) == estimate ]]
    else
        grep -qx -- '-f -p stock.img 1048576K' calls
        grep -q "resize_rc=$3" run.log
    fi
}
for rc in 1 2 3; do
    check_rc "$rc" 0 0 0 2
    for retry in 1 2 3; do check_rc "$rc" "$retry" 0 "$retry" 2; done
done
for rc in 4 5 8 12 16 32 128; do check_rc "$rc" 0 0 "$rc" 1; done
check_rc 1 4 0 4 2
check_rc 0 0 7 7 1
# The image is now 1 GiB. Reject nonpositive, undersized and oversized targets.
for target in -2 0 2048 2097154; do
    TARGET_SECTORS=$target check_rc 0 0 0 1 1
    grep -q 'Unsafe resize' run.log
done
[[ ! -e set-clock ]]
echo "[PASS] Offline clock, 2 GiB to 1 GiB shrink, fsck bitmasks and resize failures"
