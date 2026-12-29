#!/usr/bin/env bash
# The previous updater can remove cz-sys on a failed health check without undoing this hook.
(
    set -eu
    root="${CZ_OTA_ROOT:-}"
    conf="$root/etc/systemd/system/czctl.service.d/10-m5ioe1-backlight.conf"
    script="$root/usr/lib/czctl/m5ioe1-bl-init.py"
    saved="$root/var/lib/cz-ota/migrations/backlight-init"
    if [[ -f "$script" ]] && grep -qx 'ExecStartPre=-+/usr/bin/python3 /usr/lib/czctl/m5ioe1-bl-init\.py' "$conf" 2>/dev/null; then
        install -d -m 755 "$saved"
        cp -p "$conf" "$saved/"
        cp -p "$script" "$saved/"
        sed -i 's|^\(ExecStartPre=-+\)/usr/bin/python3 /usr/lib/czctl/m5ioe1-bl-init\.py$|\1/bin/sh -c "if test -x /usr/bin/cz-sys; then exec /usr/bin/cz-sys backlight-off-level; else exec /usr/bin/python3 /usr/lib/czctl/m5ioe1-bl-init.py; fi"|' "$conf"
        [[ -n "$root" ]] || systemctl daemon-reload
    fi
)
