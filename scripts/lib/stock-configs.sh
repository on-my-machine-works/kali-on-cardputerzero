#!/usr/bin/env bash
# The SHA-256 of every config file that a release has installed: a file with one of them has no
# edits. The table is in cz-ota, which has to work alone on the device. The other scripts take
# it from there.

STOCK_CONFIGS_FROM="$(dirname "${BASH_SOURCE[0]}")/../cz-ota"

# Copies its input, with the table in place of the line @KNOWN_STOCK_SHA256@.
fill_stock_configs() {
    local table text mark=$'\n@KNOWN_STOCK_SHA256@\n'
    table="$(sed -n '/^KNOWN_STOCK_SHA256 = dict((/,/^))$/p' "$STOCK_CONFIGS_FROM")"
    text="$(cat)"
    if [[ "$table" != *'("etc/'*'))' || "$text" != *"$mark"* || "${text/"$mark"/}" == *"$mark"* ]]; then
        echo "ERROR: cannot fill in KNOWN_STOCK_SHA256 from $STOCK_CONFIGS_FROM" >&2
        return 1
    fi
    printf '%s\n' "${text/"$mark"/$'\n'"$table"$'\n'}"
}
