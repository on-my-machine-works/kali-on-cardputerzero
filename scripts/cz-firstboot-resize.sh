#!/bin/sh
set -e
SENTINEL=/var/lib/cz-kali/.resized
[ -e "$SENTINEL" ] && exit 0
SRC=$(findmnt -no SOURCE /)
DEV=${SRC%%\[*}
DISK=$(lsblk -no PKNAME "$DEV" 2>/dev/null || true)
PART=$(printf '%s' "$DEV" | grep -oE '[0-9]+$' || true)
if [ -n "$DISK" ] && [ -n "$PART" ]; then
    growpart "/dev/$DISK" "$PART" || true
    partprobe "/dev/$DISK" 2>/dev/null || true
    resize2fs "$DEV" || true
fi
mkdir -p "$(dirname "$SENTINEL")"
: > "$SENTINEL"
