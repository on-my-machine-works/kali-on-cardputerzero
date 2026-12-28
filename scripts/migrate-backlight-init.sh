#!/usr/bin/env bash
# Appended to both live deploy and OTA postinstall hooks: on a card from the installer, Python
# sets the level of the backlight line at each start of the shell. cz-sys does the same much
# faster. The two old files stay in the state folder, and cz-ota puts them back when a rollback
# removes cz-sys.
(
    set -eu
    root="${CZ_OTA_ROOT:-}"
    conf="$root/etc/systemd/system/czctl.service.d/10-m5ioe1-backlight.conf"
    script="$root/usr/lib/czctl/m5ioe1-bl-init.py"
    saved="$root/var/lib/cz-ota/migrations/backlight-init"
    if grep -qx 'ExecStartPre=-+/usr/bin/python3 /usr/lib/czctl/m5ioe1-bl-init\.py' "$conf" 2>/dev/null; then
        install -d -m 755 "$saved"
        cp -p "$conf" "$saved/"
        if [[ -f "$script" ]]; then cp -p "$script" "$saved/"; fi
        sed -i 's|^\(ExecStartPre=-+\)/usr/bin/python3 /usr/lib/czctl/m5ioe1-bl-init\.py$|\1/usr/bin/cz-sys backlight-off-level|' "$conf"
        rm -f "$script"
        [[ -n "$root" ]] || systemctl daemon-reload
    fi
)
