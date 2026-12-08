#!/usr/bin/env bash
# lint-linux-policy.sh - Static Linux/FHS/XDG/udev/sudoers policy gate for CI and local builds.
#
# Catches the four regression classes that functional runtime tests can miss:
#   1. Hardcoded /home/kali or world-writable /tmp/flipctl-*, /tmp/cz_* in shell/ and src/
#   2. Direct /usr/local/bin/cz-* callers bypassing primary /usr/bin/cz-* paths
#   3. Ownership-preserving `cp -a` from host-owned repo/work dirs into $MNT_ROOT
#   4. Missing udevadm trigger for backlight/leds or sudo helpers missing from czctl-helpers

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

fail=0
err() {
    echo "[FAIL] $*" >&2
    fail=1
}

# 1. No hardcoded /home/kali or /tmp/{flipctl-,cz_} in Rust or C/C++ sources (excluding comments/tests)
bad_paths="$(grep -rnE '"/home/kali|"/tmp/flipctl-|"/tmp/cz_' shell/bin shell/crates src/*.c src/*.cpp 2>/dev/null \
    | grep -vE '^[^:]+:[0-9]+:[[:space:]]*(//|/\*|\*)' \
    || true)"
if [[ -n "$bad_paths" ]]; then
    err "Hardcoded /home/kali or /tmp runtime path in shell/ or src/:"
    echo "$bad_paths" >&2
fi

# 2. No direct /usr/local/bin/cz-* invocations outside explicit legacy fallbacks/cleanup
bad_local_bin="$(grep -rn '/usr/local/bin/cz-' shell/bin shell/crates overlays scripts 2>/dev/null \
    | grep -v '^overlays/etc/sudoers\.d/czctl-helpers:' \
    | grep -v '^scripts/lint-linux-policy\.sh:' \
    | grep -v '^scripts/deploy-live\.sh:.*rm -f' \
    | grep -v '^scripts/deploy-live\.sh:.*cz-sysmon' \
    | grep -v '^scripts/deploy-live\.sh:.*cz-term80' \
    | grep -v '^scripts/deploy-live\.sh:.*cz-wifiscan' \
    | grep -v '^scripts/deploy-live\.sh:.*cz-pktsniff' \
    | grep -v '^scripts/build-ota-bundle\.sh:.*cz-sysmon' \
    | grep -v '^scripts/build-ota-bundle\.sh:.*cz-term80' \
    | grep -v '^scripts/build-ota-bundle\.sh:.*cz-wifiscan' \
    | grep -v '^scripts/build-ota-bundle\.sh:.*cz-pktsniff' \
    | grep -v '^scripts/test-live-device\.py:' \
    | grep -v '^scripts/cz-badusb:.*else "/usr/local/bin/cz-flipper-gadget"' \
    | grep -v '^scripts/cz-usb-gadget:' \
    | grep -v '^scripts/cz-ota:351:' \
    || true)"
if [[ -n "$bad_local_bin" ]]; then
    err "Direct /usr/local/bin/cz-* reference found (use /usr/bin/cz-* primary path):"
    echo "$bad_local_bin" >&2
fi

# 3. No ownership-preserving `cp -a` from host-owned repo/work dirs into $MNT_ROOT
bad_cp_a="$(grep -n 'cp -a ' build.sh \
    | grep '\$MNT_ROOT' \
    | grep -v '\-\-no-preserve=ownership' \
    | grep -v '\$tmpfw/' \
    || true)"
if [[ -n "$bad_cp_a" ]]; then
    err "Unsafe cp -a into \$MNT_ROOT without --no-preserve=ownership in build.sh:"
    echo "$bad_cp_a" >&2
fi

# 4. udev rules & OTA/deploy triggers must cover both backlight and leds sysfs subsystems
for f in overlays/systemd/72-seat-cardputer-czctl.rules scripts/build-ota-bundle.sh scripts/deploy-live.sh scripts/cz-ota; do
    if ! grep -q 'backlight' "$f" || ! grep -q 'leds' "$f"; then
        err "$f is missing backlight or leds udev rule/trigger coverage"
    fi
done

# 5. Every /usr/bin/cz-* helper called via sudo must appear in overlays/etc/sudoers.d/czctl-helpers
sudo_helpers="$(grep -rhoE 'sudo[^;|&\n]*/usr/bin/cz-[a-z0-9-]+' shell/bin shell/crates overlays scripts 2>/dev/null \
    | grep -oE '/usr/bin/cz-[a-z0-9-]+' \
    | sort -u || true)"
for h in $sudo_helpers; do
    if ! grep -qF "$h" overlays/etc/sudoers.d/czctl-helpers; then
        err "Helper $h is invoked via sudo but missing from overlays/etc/sudoers.d/czctl-helpers"
    fi
done

if command -v visudo >/dev/null 2>&1; then
    if visudo -cf overlays/etc/sudoers.d/czctl-helpers >/dev/null 2>&1; then
        :
    elif sudo -n visudo -cf overlays/etc/sudoers.d/czctl-helpers >/dev/null 2>&1; then
        :
    else
        err "visudo syntax check failed on overlays/etc/sudoers.d/czctl-helpers"
    fi
fi

if (( fail )); then
    exit 1
fi
echo "[OK] Linux FHS/XDG/ownership/udev/sudoers policy checks passed"
