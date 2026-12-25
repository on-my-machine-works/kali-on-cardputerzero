# Sourced from /etc/czctl/shell-integration.sh - OSC 133 semantic prompt marks & CardputerZero `cz-ov` pager setup
# Safe to source from interactive Zsh, Bash, and POSIX login profiles (idempotent).

if [ "${CZ_SHELL_INTEGRATION:-1}" = "0" ] \
    || { [ -n "${XDG_CONFIG_HOME:-}${HOME:-}" ] && [ -e "${XDG_CONFIG_HOME:-${HOME:-}/.config}/czctl/no-shell-integration" ]; }; then
    return 0 2>/dev/null || exit 0
fi

_cz_tuning_enabled=1
if [ "${CZ_SHELL_TUNING:-1}" = "0" ] \
    || { [ -n "${XDG_CONFIG_HOME:-}${HOME:-}" ] && [ -e "${XDG_CONFIG_HOME:-${HOME:-}/.config}/czctl/no-shell-tuning" ]; }; then
    _cz_tuning_enabled=0
fi

if [ "$_cz_tuning_enabled" -eq 1 ]; then
    if [ -x "${CZ_ROOTFS:-}/usr/bin/cz-ov" ] && [ -x "${CZ_ROOTFS:-}/usr/bin/ov" ]; then
        : "${PAGER:=cz-ov}"
        : "${MANPAGER:=cz-ov --man}"
        : "${GIT_PAGER:=cz-ov --git}"
        : "${SYSTEMD_PAGER:=cz-ov --cli}"
        export PAGER MANPAGER GIT_PAGER SYSTEMD_PAGER
    fi

    if [ -z "${TEALDEER_CONFIG_DIR:-}" ] \
        && [ ! -f "${XDG_CONFIG_HOME:-${HOME:-/root}/.config}/tealdeer/config.toml" ]; then
        if [ -f "${CZ_ROOTFS:-}/usr/share/czctl/tealdeer/config.toml" ]; then
            export TEALDEER_CONFIG_DIR="${CZ_ROOTFS:-}/usr/share/czctl/tealdeer"
        elif [ -f "${CZ_ROOTFS:-}/etc/czctl/tealdeer/config.toml" ]; then
            export TEALDEER_CONFIG_DIR="${CZ_ROOTFS:-}/etc/czctl/tealdeer"
        fi
    fi
fi

# Sync cz-tunnel sidekick proxy environment & surgical [px:*] prompt hook in login and non-login shells
if [ -r "${CZ_ROOTFS:-}/etc/profile.d/cz-tunnel.sh" ]; then
    # shellcheck source=/dev/null
    . "${CZ_ROOTFS:-}/etc/profile.d/cz-tunnel.sh"
fi

# Only install interactive aliases & OSC 133 hooks in interactive TTY shells
case "$-" in
    *i*) ;;
    *)
        unset _cz_tuning_enabled
        return 0 2>/dev/null || exit 0
        ;;
esac

if [ "$_cz_tuning_enabled" -eq 1 ] && [ -x "${CZ_ROOTFS:-}/usr/bin/cz-ov" ]; then
    alias ovs='cz-ov --cli'
    alias ovt='cz-ov --table'
    alias ovn='cz-ov --nmap'
    alias ovl='cz-ov --log'
fi

# A command from Settings > Apps & Updates > Extra Packages that is not installed:
# say where to get it. Debian's command-not-found, when installed, takes over.
_cz_extra_pkg() {
    case $1 in
        cha) echo "Web Browser|chawan" ;;
        man | apropos | whatis | mandb) echo "Man Pages|man-db" ;;
        tldr) echo "tldr Pages|tealdeer" ;;
        git) echo "Git|git" ;;
        make | gcc | g++ | cc | c++) echo "Build Tools|build-essential" ;;
        rg) echo "Search Tools|ripgrep" ;;
        fd | fdfind) echo "Search Tools|fd-find" ;;
        bat | batcat) echo "Search Tools|bat" ;;
        pip | pip3) echo "Python Dev|python3-pip" ;;
        sing-box) echo "sing-box|sing-box" ;;
        ligolo-agent | ligolo-proxy | ligolo-ng) echo "Ligolo-ng|ligolo-ng" ;;
        tailscale | tailscaled) echo "Tailscale|tailscale" ;;
        tor) echo "Tor|tor" ;;
        mifare-ultralight-info | mifare-desfire-* | mifare-classic-*) echo "NFC Freefare Tools|libfreefare-bin" ;;
        *) return 1 ;;
    esac
}

_cz_not_found() {
    case $1 in
        fd) [ -x /usr/bin/fdfind ] && { echo "fd is named fdfind here." >&2; return; } ;;
        bat) [ -x /usr/bin/batcat ] && { echo "bat is named batcat here." >&2; return; } ;;
    esac
    _cz_set=$(_cz_extra_pkg "$1") || return
    if [ "${_cz_set#*|}" = "sing-box" ]; then
        printf 'To get it, open Settings > Apps & Updates\n> Extra Packages > %s, or run:\n  cz-pkg install "%s" %s\n' \
            "${_cz_set%%|*}" "${_cz_set%%|*}" "${_cz_set#*|}" >&2
    else
        printf 'To get it, open Settings > Apps & Updates\n> Extra Packages > %s, or run:\n  sudo apt install %s\n' \
            "${_cz_set%%|*}" "${_cz_set#*|}" >&2
    fi
    unset _cz_set
}

if [ "$_cz_tuning_enabled" -eq 1 ]; then
    if [ -n "${ZSH_VERSION:-}" ] && ! typeset -f command_not_found_handler >/dev/null 2>&1; then
        command_not_found_handler() {
            echo "zsh: command not found: $1" >&2
            _cz_not_found "$1"
            return 127
        }
    elif [ -n "${BASH_VERSION:-}" ] && ! declare -F command_not_found_handle >/dev/null 2>&1; then
        command_not_found_handle() {
            echo "bash: $1: command not found" >&2
            _cz_not_found "$1"
            return 127
        }
    fi

    # A login shell also reads this file in sh mode, where zsh syntax fails.
    if [ -n "${ZSH_VERSION:-}" ] && [ "$(emulate)" = "zsh" ] && [ "${TERM:-dumb}" != "dumb" ] \
        && [ -r "${CZ_ROOTFS:-}/etc/czctl/completion.zsh" ]; then
        # shellcheck source=/dev/null
        . "${CZ_ROOTFS:-}/etc/czctl/completion.zsh"
    fi
fi
unset _cz_tuning_enabled

if [ "${TERM:-dumb}" = "dumb" ] || [ -n "${CZ_OSC133_LOADED:-}" ]; then
    return 0 2>/dev/null || true
fi

if [ -n "${ZSH_VERSION:-}" ]; then
    CZ_OSC133_LOADED=1
    typeset -g _cz_osc133_running=0

    _cz_osc133_precmd() {
        local _cz_ec=$?
        if (( _cz_osc133_running )); then
            printf '\033]133;D;%d\007' "$_cz_ec"
            _cz_osc133_running=0
        fi
        printf '\033]133;A\007'
        # Append zero-width OSC 133;B command-start mark once after user's .zshrc sets PROMPT
        if [[ "${PROMPT:-}" != *$'\033]133;B\007'* ]]; then
            PROMPT="${PROMPT}%{"$'\033]133;B\007'"%}"
        fi
    }

    _cz_osc133_preexec() {
        _cz_osc133_running=1
        printf '\033]133;C\007'
    }

    autoload -Uz add-zsh-hook 2>/dev/null || true
    if typeset -f add-zsh-hook >/dev/null 2>&1; then
        add-zsh-hook precmd _cz_osc133_precmd
        add-zsh-hook preexec _cz_osc133_preexec
    fi
elif [ -n "${BASH_VERSION:-}" ]; then
    CZ_OSC133_LOADED=1
    _cz_osc133_running=0
    _cz_osc133_mark=""

    _cz_osc133_precmd() {
        local _cz_ec=$?
        if [ "${_cz_osc133_running:-0}" -eq 1 ]; then
            printf '\033]133;D;%d\007' "$_cz_ec"
            _cz_osc133_running=0
        fi
        printf '\033]133;A\007'
        case "${PS1:-}" in
            *'133;B'*) ;;
            *) PS1="${PS1}\[\e]133;B\a\]" ;;
        esac
    }

    # Bash 4.4+ PS0 expands in the parent shell immediately before command execution
    # (never on blank Enter, and works across subshells/pipelines unlike DEBUG traps).
    case "${PS0:-}" in
        *'133;C'*) ;;
        *) PS0='${_cz_osc133_mark:$((_cz_osc133_running=1,0)):0}\e]133;C\a'"${PS0:-}" ;;
    esac

    case "${PROMPT_COMMAND:-}" in
        *_cz_osc133_precmd*) ;;
        "") PROMPT_COMMAND="_cz_osc133_precmd" ;;
        *)  PROMPT_COMMAND="_cz_osc133_precmd; ${PROMPT_COMMAND}" ;;
    esac
fi
