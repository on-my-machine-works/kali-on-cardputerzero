#!/usr/bin/env bash
# Appended to both live deploy and OTA postinstall hooks: idempotently adds
# noinit_itable to the ext4 / mount in /etc/fstab (stopping multi-GiB
# [ext4lazyinit] microSD wear) and pre-warms czctl's SquashFS bundle cache.
(
    set -eu
    fstab="${CZ_FSTAB_PATH:-/etc/fstab}"
    if [[ -f "$fstab" && ! -L "$fstab" ]]; then
        tmp="$(mktemp "${fstab}.XXXXXX")"
        trap 'rm -f "$tmp"' EXIT
        awk '
            /^[[:space:]]*#/ || NF < 4 { print; next }
            $2 == "/" && $3 == "ext4" && $4 !~ /(^|,)noinit_itable(,|$)/ && $4 !~ /(^|,)init_itable=/ {
                $4 = $4 ",noinit_itable"
                printf "%s\t%s\t%s\t%s\t%s\t%s\n", $1, $2, $3, $4, (NF>=5?$5:"0"), (NF>=6?$6:"1")
                next
            }
            { print }
        ' "$fstab" > "$tmp"
        if ! cmp -s "$tmp" "$fstab"; then
            chmod 0644 "$tmp"
            mv -f "$tmp" "$fstab"
            if [[ -z "${CZ_FSTAB_PATH:-}" ]]; then
                mount -o remount / 2>/dev/null || true
            fi
        fi
    fi
    if [[ -z "${CZ_FSTAB_PATH:-}" && -x /usr/bin/czctl ]] && id -u kali >/dev/null 2>&1; then
        runuser -u kali -- /usr/bin/czctl --warm-bundles >/dev/null 2>&1 || true
    fi
)
