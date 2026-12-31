# Map package aliases to the one deployed executable.
shell_target() {
    case "$1" in
        czctl|cz-term|cz-deck|cz-cap|cz-wardrive-mon|cz-sys|cz-timesync|cz-mesh-pipe|cz-qr-scan|cz-camera-engine)
            echo "$1" ;;
        flipctl) echo czctl ;;
        cz-flipper-term) echo cz-term ;;
        cz-boot-config|cz-flipper-gadget|cz-ota|cz-share|cz-stealth|cz-tunnel|cz-usb-gadget|cz-vault)
            echo cz-sys ;;
        cz-lookglass|cz-jack|cz-netmap|cz-pktlens|cz-spiflash|cz-camera|cz-wardrive|cz-timesync-ui|cz-nfc|cz-subghz|cz-loramon|cz-mesh|cz-probe|cz-radio|kali-usb-deck)
            echo cz-deck ;;
        *) echo "Unknown shell target: $1" >&2; return 1 ;;
    esac
}

shell_stage() {
    if (( FAST )); then
        echo "$REPO_ROOT/work/prebuilt-shell-fast"
    elif [[ -n "$ONLY" ]]; then
        echo "$REPO_ROOT/work/prebuilt-shell-scoped"
    else
        echo "${PREBUILT_SHELL_DIR:-$REPO_ROOT/work/prebuilt-shell}"
    fi
}

# Bind a complete stage to its file contents, names, modes and symlink targets.
shell_payload_hash() (
    cd "$1" || return
    export LC_ALL=C
    {
        sha256sum --zero .profile
        find bin lib share -printf '%m %p %l\0' | sort -z
        find bin lib share -type f -print0 | sort -z | xargs -0 sha256sum --zero
    } | sha256sum | cut -d' ' -f1
)
