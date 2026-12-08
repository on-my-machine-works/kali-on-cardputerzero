# /etc/czctl/shell-integration.sh — OSC 133 semantic prompt marks & CardputerZero `cz-ov` pager setup
# Safe to source from interactive Zsh, Bash, and POSIX login profiles (idempotent).

if [ -x /usr/bin/cz-ov ] && [ -x /usr/bin/ov ]; then
    : "${PAGER:=cz-ov}"
    : "${MANPAGER:=cz-ov --man}"
    : "${GIT_PAGER:=cz-ov --git}"
    : "${SYSTEMD_PAGER:=cz-ov --cli}"
    export PAGER MANPAGER GIT_PAGER SYSTEMD_PAGER
fi

if [ -z "${TEALDEER_CONFIG_DIR:-}" ] \
    && [ ! -f "${XDG_CONFIG_HOME:-${HOME:-/root}/.config}/tealdeer/config.toml" ] \
    && [ -f /etc/czctl/tealdeer/config.toml ]; then
    export TEALDEER_CONFIG_DIR=/etc/czctl/tealdeer
fi

# Only install interactive aliases & OSC 133 hooks in interactive TTY shells
case "$-" in
    *i*) ;;
    *) return 0 2>/dev/null || exit 0 ;;
esac

if [ -x /usr/bin/cz-ov ]; then
    alias ovs='cz-ov --cli'
    alias ovt='cz-ov --table'
    alias ovn='cz-ov --nmap'
    alias ovl='cz-ov --log'
fi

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
