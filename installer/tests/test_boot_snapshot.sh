#!/usr/bin/env bash
# Check that the Stock boot snapshot follows the host's live boot files.
# No block devices or privileges: switch-os only touches files in --boot-dir.
set -euo pipefail
engine="$(cd "$(dirname "$0")/.." && pwd)/libexec/kali-cz-engine.sh"
fw="$(mktemp -d)"
trap 'rm -rf "$fw"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

printf 'dtoverlay=cardputerzero-v5-overlay\ngpu_mem=64\n' > "$fw/config.txt"
printf 'console=tty1 root=PARTUUID=1234abcd-02 rootwait quiet\n' > "$fw/cmdline.txt"
cp "$fw/config.txt" "$fw/config.stock.txt"
cp "$fw/cmdline.txt" "$fw/cmdline.stock.txt"
printf '[all]\narm_64bit=1\nos_prefix=kali/\n\ndtoverlay=dwc2\n' > "$fw/config.kali.txt"

printf 'dtoverlay=cardputerzero-v5-overlay\ngpu_mem=128\ndtoverlay=example-panel\n' > "$fw/config.txt"
printf 'console=tty1 root=PARTUUID=1234abcd-02 rootwait quiet psi=1\n' > "$fw/cmdline.txt"
host_cfg="$(cat "$fw/config.txt")"
host_cmd="$(cat "$fw/cmdline.txt")"

"$engine" switch-os kali --boot-dir "$fw"
cmp -s "$fw/config.txt" "$fw/config.kali.txt" || fail "switch-os kali did not activate config.kali.txt"
[[ "$(cat "$fw/config.stock.txt")" == "$host_cfg" ]] || fail "switch-os kali kept an old config.stock.txt"
[[ "$(cat "$fw/cmdline.stock.txt")" == "$host_cmd" ]] || fail "switch-os kali kept an old cmdline.stock.txt"

"$engine" switch-os stock --boot-dir "$fw"
[[ "$(cat "$fw/config.txt")" == "$host_cfg" ]] || fail "return to Stock lost the host's config.txt edits"
[[ "$(cat "$fw/cmdline.txt")" == "$host_cmd" ]] || fail "return to Stock lost the host's cmdline.txt edits"

echo '[PASS] Stock boot snapshot follows host edits'
