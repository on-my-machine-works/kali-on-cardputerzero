#!/usr/bin/env bash
# The prebuilt drivers that build.sh leaves in work/prebuilt-kmod. Sourced by the scripts that
# send them to a device. Only build machines use scripts/lib, so nothing there is installed.

# M5's drivers for the board. They load at the next start.
BOARD_DRIVERS=(tca8418_keypad_m5stack panel-mipi-dbi-m m5ioe1 m5_bq27xxx_battery m5_bq27xxx_battery_i2c)

# powerfail_version SOURCE
powerfail_version() {
    local version
    version="$(sed -nE 's/^MODULE_VERSION\("([0-9]+)"\);$/\1/p' "$1")"
    [[ "$version" =~ ^[0-9]+$ ]] || { echo "ERROR: no MODULE_VERSION in $1" >&2; return 1; }
    echo "$version"
}

# check_driver FILE KERNEL [VERSION]: false, with the reason, when the file is not for this kernel
# or has another version.
check_driver() {
    local found
    if [[ "$(modinfo -F vermagic "$1" 2>/dev/null)" != "$2 "* ]]; then
        echo "ERROR: no ${1##*/} for $2 in ${1%/*} (run build.sh's drivers stage first)" >&2
        return 1
    fi
    [[ -n "${3:-}" ]] || return 0
    found="$(modinfo -F version "$1")"
    if [[ "$found" != "$3" ]]; then
        echo "ERROR: $1 has version ${found:-(none)}, its source has $3 (run build.sh's drivers stage again)" >&2
        return 1
    fi
}
