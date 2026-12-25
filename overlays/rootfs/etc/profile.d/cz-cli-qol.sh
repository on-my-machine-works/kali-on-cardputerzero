# Load CardputerZero CLI QoL (cz-ov pager defaults & OSC 133 hooks)
if [ "${CZ_SHELL_INTEGRATION:-1}" != "0" ] \
    && { [ -z "${XDG_CONFIG_HOME:-}${HOME:-}" ] || [ ! -e "${XDG_CONFIG_HOME:-${HOME:-}/.config}/czctl/no-shell-integration" ]; } \
    && [ -r "${CZ_ROOTFS:-}/etc/czctl/shell-integration.sh" ]; then
    # shellcheck source=/dev/null
    . "${CZ_ROOTFS:-}/etc/czctl/shell-integration.sh"
fi
