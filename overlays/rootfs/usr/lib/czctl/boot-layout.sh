# Shared Kali /boot/firmware layout resolver for standalone and dual-boot cards.

_cz_boot_effective_os_prefix() {
    [[ -f "$1" && ! -L "$1" ]] || return 0
    awk '
        BEGIN { active = 1; found = "" }
        {
            sub(/\r$/, "")
            sub(/^[[:space:]]+/, "")
            sub(/[[:space:]]+$/, "")
            if ($0 == "" || substr($0, 1, 1) == "#") next
            if (substr($0, 1, 1) == "[" && index($0, "]") > 1) {
                sec = tolower(substr($0, 2, index($0, "]") - 2))
                gsub(/^[[:space:]]+|[[:space:]]+$/, "", sec)
                active = (sec == "all" || sec == "cm0")
                next
            }
            if (!active) next
            if ($0 ~ /^os_prefix[[:space:]]*=/) {
                val = $0
                sub(/^os_prefix[[:space:]]*=[[:space:]]*/, "", val)
                sub(/[[:space:]]*#.*$/, "", val)
                sub(/[[:space:]]+$/, "", val)
                found = val
            }
        }
        END { if (found != "") print found }
    ' "$1"
}

_cz_boot_has_kali_prefix() {
    local pfx
    pfx="$(_cz_boot_effective_os_prefix "$1")"
    [[ "$pfx" == "kali/" || "$pfx" == "kali" ]]
}

_cz_boot_check_regular_opt() {
    [[ ! -L "$1" ]] || { echo "Refusing symlink in boot tree: $1" >&2; return 1; }
    [[ ! -e "$1" || -f "$1" ]] || { echo "Ambiguous boot layout: $1 is not a regular file" >&2; return 1; }
}

_cz_boot_check_dir_opt() {
    [[ ! -L "$1" ]] || { echo "Refusing symlink in boot tree: $1" >&2; return 1; }
    [[ ! -e "$1" || -d "$1" ]] || { echo "Ambiguous boot layout: $1 is not a directory" >&2; return 1; }
}

cz_resolve_boot_layout() {
    local root="${1:-}"
    root="${root%/}"
    local helper="${CZ_BOOT_CONFIG:-/usr/bin/cz-boot-config}"

    CZ_BOOT_MODE=""
    CZ_BOOT_ACTIVE_OS=""
    CZ_BOOT_DIR=""
    CZ_BOOT_PRIMARY_CONFIG=""
    CZ_BOOT_CMDLINE=""
    CZ_BOOT_OVERLAYS_DIR=""
    CZ_BOOT_SYNC_CONFIGS=()

    if [[ "${CZ_BOOT_PURE_SHELL:-0}" != "1" && -x "$helper" ]]; then
        local out rc=0 key val
        out="$("$helper" --resolve "${root:-/}" 2>&1)" || rc=$?
        if (( rc == 0 )) && [[ "$out" == mode$'\t'* ]]; then
            while IFS=$'\t' read -r key val; do
                case "$key" in
                    mode) CZ_BOOT_MODE="$val" ;;
                    active_os) CZ_BOOT_ACTIVE_OS="$val" ;;
                    boot_dir) CZ_BOOT_DIR="$val" ;;
                    primary_config) CZ_BOOT_PRIMARY_CONFIG="$val" ;;
                    cmdline) CZ_BOOT_CMDLINE="$val" ;;
                    overlays_dir) CZ_BOOT_OVERLAYS_DIR="$val" ;;
                    sync_config) CZ_BOOT_SYNC_CONFIGS+=("$val") ;;
                esac
            done <<< "$out"
            return 0
        elif (( rc == 1 )) && [[ "$out" != *"Usage:"* ]]; then
            printf '%s\n' "$out" >&2
            return 1
        fi
    fi

    local boot_root="$root/boot"
    local fw="$boot_root/firmware"
    local kali_dir="$fw/kali"
    local cfg_active="$fw/config.txt"
    local cfg_kali="$fw/config.kali.txt"
    local cfg_stock="$fw/config.stock.txt"
    local state_file="$fw/kali-dualboot.state"

    _cz_boot_check_dir_opt "$boot_root" || return 1
    _cz_boot_check_dir_opt "$fw" || return 1
    _cz_boot_check_dir_opt "$kali_dir" || return 1
    _cz_boot_check_dir_opt "$fw/overlays" || return 1
    _cz_boot_check_dir_opt "$kali_dir/overlays" || return 1

    local p
    for p in "$cfg_active" "$cfg_kali" "$cfg_stock" "$state_file" \
             "$fw/cmdline.txt" "$fw/cmdline.stock.txt" "$fw/splash.bmp" \
             "$kali_dir/config.txt" "$kali_dir/cmdline.txt" "$kali_dir/splash.bmp"; do
        _cz_boot_check_regular_opt "$p" || return 1
    done

    local active_pfx="" active_is_kali=0 active_other_pfx=0 any_dual=0
    if [[ -f "$cfg_active" ]]; then
        active_pfx="$(_cz_boot_effective_os_prefix "$cfg_active")"
        if [[ "$active_pfx" == "kali/" || "$active_pfx" == "kali" ]]; then
            active_is_kali=1
        elif [[ -n "$active_pfx" ]]; then
            active_other_pfx=1
        fi
    fi

    if [[ -d "$kali_dir" || -f "$cfg_kali" || -f "$cfg_stock" || -f "$state_file" ]] || \
       (( active_is_kali || active_other_pfx )); then
        any_dual=1
    fi

    if (( ! any_dual )); then
        local legacy_cfg="$boot_root/config.txt"
        if [[ ! -f "$cfg_active" && ! -d "$fw" && -f "$legacy_cfg" ]]; then
            _cz_boot_check_regular_opt "$legacy_cfg" || return 1
            _cz_boot_check_regular_opt "$boot_root/cmdline.txt" || return 1
            _cz_boot_check_dir_opt "$boot_root/overlays" || return 1
            if _cz_boot_has_kali_prefix "$legacy_cfg"; then
                echo "Ambiguous dual-boot layout: $legacy_cfg sets os_prefix=kali/ outside /boot/firmware" >&2
                return 1
            fi
            CZ_BOOT_MODE="standalone"
            CZ_BOOT_ACTIVE_OS="kali"
            CZ_BOOT_DIR="$boot_root"
            CZ_BOOT_PRIMARY_CONFIG="$legacy_cfg"
            CZ_BOOT_CMDLINE="$boot_root/cmdline.txt"
            CZ_BOOT_OVERLAYS_DIR="$boot_root/overlays"
            CZ_BOOT_SYNC_CONFIGS=("$legacy_cfg")
            return 0
        fi
        CZ_BOOT_MODE="standalone"
        CZ_BOOT_ACTIVE_OS="kali"
        CZ_BOOT_DIR="$fw"
        CZ_BOOT_PRIMARY_CONFIG="$cfg_active"
        CZ_BOOT_CMDLINE="$fw/cmdline.txt"
        CZ_BOOT_OVERLAYS_DIR="$fw/overlays"
        [[ -f "$cfg_active" ]] && CZ_BOOT_SYNC_CONFIGS=("$cfg_active")
        return 0
    fi

    if (( active_other_pfx )); then
        echo "Ambiguous boot layout: $cfg_active sets unexpected os_prefix=$active_pfx" >&2
        return 1
    fi
    [[ -d "$kali_dir" ]] || { echo "Ambiguous dual-boot layout: missing directory $kali_dir" >&2; return 1; }
    [[ -f "$cfg_kali" ]] || { echo "Ambiguous dual-boot layout: missing $cfg_kali" >&2; return 1; }
    _cz_boot_has_kali_prefix "$cfg_kali" || { echo "Ambiguous dual-boot layout: $cfg_kali lacks active os_prefix=kali/" >&2; return 1; }
    [[ -f "$cfg_active" ]] || { echo "Ambiguous dual-boot layout: missing active selector $cfg_active" >&2; return 1; }
    if [[ -f "$cfg_stock" ]] && _cz_boot_has_kali_prefix "$cfg_stock"; then
        echo "Corrupt dual-boot layout: $cfg_stock unexpectedly sets os_prefix=kali/" >&2
        return 1
    fi
    if [[ -f "$state_file" ]] && ! grep -qsE $'^[[:space:]]*DUALBOOT=["\047]?1["\047]?[[:space:]]*(#.*)?\r?$' "$state_file"; then
        echo "Corrupt dual-boot layout: $state_file missing DUALBOOT=1" >&2
        return 1
    fi

    CZ_BOOT_MODE="dualboot"
    if (( active_is_kali )); then
        CZ_BOOT_ACTIVE_OS="kali"
    else
        CZ_BOOT_ACTIVE_OS="stock"
    fi
    CZ_BOOT_DIR="$kali_dir"
    CZ_BOOT_PRIMARY_CONFIG="$cfg_kali"
    CZ_BOOT_CMDLINE="$kali_dir/cmdline.txt"
    CZ_BOOT_OVERLAYS_DIR="$kali_dir/overlays"
    CZ_BOOT_SYNC_CONFIGS=("$cfg_kali")
    (( active_is_kali )) && CZ_BOOT_SYNC_CONFIGS+=("$cfg_active")
    [[ -f "$kali_dir/config.txt" ]] && CZ_BOOT_SYNC_CONFIGS+=("$kali_dir/config.txt")
    return 0
}

# Preserve Raspberry Pi firmware overlay metadata (README and overlay_map.dtb) inside
# Kali's overlays/ directory so os_prefix=kali/ never falls back to Stock overlays.
cz_ensure_kali_overlay_metadata() {
    local root="${1:-}" kver="${2:-}" meta src
    root="${root%/}"
    [[ -n "${CZ_BOOT_OVERLAYS_DIR:-}" && -d "$CZ_BOOT_OVERLAYS_DIR" ]] || return 0
    [[ -n "$kver" ]] || kver="$(uname -r 2>/dev/null || true)"
    for meta in README overlay_map.dtb; do
        [[ -f "$CZ_BOOT_OVERLAYS_DIR/$meta" ]] && continue
        for src in "$root/usr/lib/modules/$kver/dtb/overlays/$meta" \
                   "$root/usr/lib/raspi-firmware/overlays/$meta" \
                   "$root/boot/firmware/overlays/$meta"; do
            if [[ -f "$src" && ! -L "$src" ]]; then
                cp -f "$src" "$CZ_BOOT_OVERLAYS_DIR/$meta" 2>/dev/null || true
                break
            fi
        done
    done
}
