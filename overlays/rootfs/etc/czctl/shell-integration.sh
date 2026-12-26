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

# Non-login shells (such as foot) skip /etc/profile.d.
if [ -r "${CZ_ROOTFS:-}/etc/profile.d/cz-editor.sh" ]; then
    # shellcheck source=/dev/null
    . "${CZ_ROOTFS:-}/etc/profile.d/cz-editor.sh"
fi

if [ "$_cz_tuning_enabled" -eq 1 ]; then
    if [ -x "${CZ_ROOTFS:-}/usr/bin/cz-ov" ] && [ -x "${CZ_ROOTFS:-}/usr/bin/ov" ]; then
        : "${PAGER:=cz-ov}"
        : "${MANPAGER:=cz-ov --man}"
        : "${GIT_PAGER:=cz-ov --git}"
        : "${SYSTEMD_PAGER:=cz-ov --cli}"
        export PAGER MANPAGER GIT_PAGER SYSTEMD_PAGER
        if [ -n "${ZSH_VERSION:-}" ] && [ "${PAGER:-}" = "cz-ov" ]; then
            case "${READNULLCMD:-}" in
                "" | /usr/bin/pager | pager | more)
                    READNULLCMD=cz-ov
                    ;;
            esac
        fi
    fi

    if [ -z "${TEALDEER_CONFIG_DIR:-}" ] \
        && [ ! -f "${XDG_CONFIG_HOME:-${HOME:-/root}/.config}/tealdeer/config.toml" ]; then
        # The file in /etc is there only when the user edited it: our default is in /usr/share.
        if [ -f "${CZ_ROOTFS:-}/etc/czctl/tealdeer/config.toml" ]; then
            export TEALDEER_CONFIG_DIR="${CZ_ROOTFS:-}/etc/czctl/tealdeer"
        elif [ -f "${CZ_ROOTFS:-}/usr/share/czctl/tealdeer/config.toml" ]; then
            export TEALDEER_CONFIG_DIR="${CZ_ROOTFS:-}/usr/share/czctl/tealdeer"
        fi
    fi
fi

if [ -r "${CZ_ROOTFS:-}/etc/profile.d/cz-tunnel.sh" ]; then
    # shellcheck source=/dev/null
    . "${CZ_ROOTFS:-}/etc/profile.d/cz-tunnel.sh"
fi

case "$-" in
    *i*) ;;
    *)
        unset _cz_tuning_enabled
        return 0 2>/dev/null || exit 0
        ;;
esac

# A login zsh reads this in sh mode first. Hooks defined then would run the user's
# plugins in sh mode too.
if [ -n "${ZSH_VERSION:-}" ] && [ "$(emulate)" != "zsh" ]; then
    unset _cz_tuning_enabled
    return 0
fi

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

    if [ -n "${ZSH_VERSION:-}" ] && [ "${TERM:-dumb}" != "dumb" ] \
        && [ -r "${CZ_ROOTFS:-}/etc/czctl/completion.zsh" ]; then
        # shellcheck source=/dev/null
        . "${CZ_ROOTFS:-}/etc/czctl/completion.zsh"
    fi
fi
unset _cz_tuning_enabled

# dash cannot parse the arrays below.
[ -n "${ZSH_VERSION:-}${BASH_VERSION:-}" ] || return 0

# Run after prompt generators added in ~/.zshrc or ~/.bashrc (such as starship).
if [ -z "${_CZ_PRECMD_ORDER_LOADED:-}" ]; then
    _cz_ret() { return "$1"; }

    if [ -n "${ZSH_VERSION:-}" ]; then
        _CZ_PRECMD_ORDER_LOADED=1

        _cz_precmd_ensure_tail() {
            local _cz_ec="${1:-$?}"
            local -a _cz_tail=()
            typeset -f _cz_tunnel_precmd >/dev/null 2>&1 && _cz_tail+=(_cz_tunnel_precmd)
            typeset -f _cz_osc133_precmd >/dev/null 2>&1 && _cz_tail+=(_cz_osc133_precmd)
            if [ "${#_cz_tail[@]}" -eq 0 ]; then
                return "$_cz_ec"
            fi
            local -a _cz_clean=()
            local _cz_fn="" _cz_seen_ours=0 _cz_after_ours=""
            for _cz_fn in "${precmd_functions[@]}"; do
                case "$_cz_fn" in
                    _cz_tunnel_precmd | _cz_osc133_precmd)
                        _cz_seen_ours=1
                        ;;
                    *)
                        _cz_clean+=("$_cz_fn")
                        if [ "$_cz_seen_ours" -eq 1 ] && [ "$_cz_fn" != "_cz_completion_setup" ]; then
                            _cz_after_ours="$_cz_fn"
                        fi
                        ;;
                esac
            done
            local _cz_cur="${precmd_functions[*]}"
            precmd_functions=("${_cz_clean[@]}" "${_cz_tail[@]}")
            if [ -z "$_cz_after_ours" ] && [ "$_cz_cur" = "${precmd_functions[*]}" ]; then
                return "$_cz_ec"
            fi
            if [ -n "$_cz_after_ours" ] && [ -z "${_CZ_ORIG_TAIL_WRAPPED:-}" ]; then
                case "$_cz_after_ours" in
                    *[!A-Za-z0-9_.:-]* | "") ;;
                    *)
                        autoload -Uz +X -- "$_cz_after_ours" 2>/dev/null || true
                        if typeset -f "$_cz_after_ours" >/dev/null 2>&1; then
                            _CZ_ORIG_TAIL_WRAPPED=1
                            functions -c -- "$_cz_after_ours" _cz_orig_tail_precmd
                            eval "${_cz_after_ours}() {
                                local _cz_tec=\$?
                                functions -c -- _cz_orig_tail_precmd ${_cz_after_ours}
                                unfunction _cz_orig_tail_precmd
                                unset _CZ_ORIG_TAIL_WRAPPED
                                _cz_ret \"\$_cz_tec\"
                                ${_cz_after_ours} \"\$@\"
                                local _cz_urc=\$?
                                if typeset -f _cz_tunnel_precmd >/dev/null 2>&1; then
                                    _cz_ret \"\$_cz_tec\"
                                    _cz_tunnel_precmd
                                fi
                                if typeset -f _cz_osc133_apply_b >/dev/null 2>&1; then
                                    _cz_osc133_apply_b
                                fi
                                return \"\$_cz_urc\"
                            }"
                        fi
                        ;;
                esac
            fi
            return "$_cz_ec"
        }
    elif [ -n "${BASH_VERSION:-}" ]; then
        _CZ_PRECMD_ORDER_LOADED=1
        _cz_last_cmd_ec=0
        _cz_last_cmd_ec_valid=0

        _cz_capture_ec() {
            local _cz_ec=$?
            _cz_last_cmd_ec=$_cz_ec
            _cz_last_cmd_ec_valid=1
            return "$_cz_ec"
        }

        _cz_precmd_ensure_tail() {
            local _cz_ec="${1:-$?}"
            local _cz_is_arr=0
            case "$(declare -p PROMPT_COMMAND 2>/dev/null)" in
                "declare -a "*) _cz_is_arr=1 ;;
            esac
            local -a _cz_tail=()
            declare -F _cz_tunnel_precmd >/dev/null 2>&1 && _cz_tail+=(_cz_tunnel_precmd)
            declare -F _cz_osc133_precmd >/dev/null 2>&1 && _cz_tail+=(_cz_osc133_precmd)
            local _cz_n=${#_cz_tail[@]}
            if [ "$_cz_n" -eq 0 ]; then
                return "$_cz_ec"
            fi
            local _cz_want_last="${_cz_tail[$((_cz_n - 1))]}"
            if [ "$_cz_is_arr" -eq 1 ]; then
                local _cz_plen=${#PROMPT_COMMAND[@]}
                if [ "$_cz_plen" -ge $((_cz_n + 1)) ] \
                    && [ "${PROMPT_COMMAND[0]}" = "_cz_capture_ec" ] \
                    && [ "${PROMPT_COMMAND[$((_cz_plen - 1))]}" = "$_cz_want_last" ]; then
                    if [ "$_cz_n" -eq 1 ] || [ "${PROMPT_COMMAND[$((_cz_plen - 2))]}" = "${_cz_tail[0]}" ]; then
                        return "$_cz_ec"
                    fi
                fi
            else
                if [ "$_cz_n" -eq 2 ]; then
                    case "${PROMPT_COMMAND:-}" in
                        "_cz_capture_ec; "*"${_cz_tail[0]}; ${_cz_want_last}")
                            return "$_cz_ec"
                            ;;
                    esac
                elif [ "$_cz_n" -eq 1 ]; then
                    case "${PROMPT_COMMAND:-}" in
                        "_cz_capture_ec; ${_cz_want_last}" | "_cz_capture_ec; "*$'\n'"${_cz_want_last}")
                            return "$_cz_ec"
                            ;;
                    esac
                fi
            fi

            local _cz_nl=$'\n'
            local _cz_re_lead="^[[:space:]]*(_cz_capture_ec|_cz_tunnel_precmd|_cz_osc133_precmd)[[:space:]]*(;|${_cz_nl})[[:space:]]*"
            local _cz_re_trail="[[:space:]]*(;|${_cz_nl})[[:space:]]*(_cz_capture_ec|_cz_tunnel_precmd|_cz_osc133_precmd)[[:space:]]*$"
            local _cz_re_mid="(;|${_cz_nl})[[:space:]]*(_cz_capture_ec|_cz_tunnel_precmd|_cz_osc133_precmd)[[:space:]]*(;|${_cz_nl})"
            local _cz_re_only="^[[:space:]]*(_cz_capture_ec|_cz_tunnel_precmd|_cz_osc133_precmd)[[:space:]]*$"
            local _cz_re_ours_end="(_cz_tunnel_precmd|_cz_osc133_precmd)[[:space:]]*$"
            local _cz_last_tok="" _cz_had_after=0

            if [ "$_cz_is_arr" -eq 1 ]; then
                local _cz_alen=${#PROMPT_COMMAND[@]}
                if [ "$_cz_alen" -gt 0 ]; then
                    local _cz_last_el="${PROMPT_COMMAND[$((_cz_alen - 1))]}"
                    if [[ ! $_cz_last_el =~ $_cz_re_ours_end ]]; then
                        _cz_had_after=1
                    fi
                fi
                local -a _cz_clean=()
                local _cz_el
                for _cz_el in "${PROMPT_COMMAND[@]}"; do
                    while [[ $_cz_el =~ $_cz_re_lead ]]; do _cz_el="${_cz_el#"${BASH_REMATCH[0]}"}"; done
                    while [[ $_cz_el =~ $_cz_re_trail ]]; do _cz_el="${_cz_el%"${BASH_REMATCH[0]}"}"; done
                    while [[ $_cz_el =~ $_cz_re_mid ]]; do _cz_el="${_cz_el/"${BASH_REMATCH[0]}"/$_cz_nl}"; done
                    [[ $_cz_el =~ $_cz_re_only ]] && _cz_el=""
                    if [ -n "$_cz_el" ]; then
                        _cz_clean+=("$_cz_el")
                        _cz_last_tok="$_cz_el"
                    fi
                done
                PROMPT_COMMAND=(_cz_capture_ec "${_cz_clean[@]}" "${_cz_tail[@]}")
            else
                local _cz_s="${PROMPT_COMMAND:-}"
                if [ -n "$_cz_s" ] && [[ ! $_cz_s =~ $_cz_re_ours_end ]]; then
                    _cz_had_after=1
                fi
                while [[ $_cz_s =~ $_cz_re_lead ]]; do _cz_s="${_cz_s#"${BASH_REMATCH[0]}"}"; done
                while [[ $_cz_s =~ $_cz_re_trail ]]; do _cz_s="${_cz_s%"${BASH_REMATCH[0]}"}"; done
                while [[ $_cz_s =~ $_cz_re_mid ]]; do _cz_s="${_cz_s/"${BASH_REMATCH[0]}"/$_cz_nl}"; done
                while [[ $_cz_s == *[\;[:space:]] ]]; do _cz_s="${_cz_s%?}"; done
                [[ $_cz_s =~ $_cz_re_only ]] && _cz_s=""
                if [ "$_cz_had_after" -eq 1 ] && [ -n "$_cz_s" ]; then
                    _cz_last_tok="${_cz_s##*;}"
                    _cz_last_tok="${_cz_last_tok##*"$_cz_nl"}"
                fi
                local _cz_joined="" _cz_h
                for _cz_h in "${_cz_tail[@]}"; do
                    _cz_joined="${_cz_joined:+$_cz_joined; }$_cz_h"
                done
                if [ -n "$_cz_s" ]; then
                    # On its own line: the user's text may end in ";", "&" or a comment.
                    PROMPT_COMMAND="_cz_capture_ec; ${_cz_s}${_cz_nl}${_cz_joined}"
                else
                    PROMPT_COMMAND="_cz_capture_ec; ${_cz_joined}"
                fi
            fi

            _cz_last_tok="${_cz_last_tok#"${_cz_last_tok%%[![:space:]]*}"}"
            _cz_last_tok="${_cz_last_tok%"${_cz_last_tok##*[![:space:]]}"}"
            if [ "$_cz_had_after" -eq 1 ] && [ -z "${BASH_EXECUTION_STRING:-}" ] \
                && [ -z "${_CZ_ORIG_TAIL_WRAPPED:-}" ] && [ -n "$_cz_last_tok" ]; then
                case "$_cz_last_tok" in
                    *[!A-Za-z0-9_:-]* | "") ;;
                    *)
                        if declare -F "$_cz_last_tok" >/dev/null 2>&1; then
                            _CZ_ORIG_TAIL_WRAPPED=1
                            local _cz_fn_def
                            _cz_fn_def="$(declare -f "$_cz_last_tok")"
                            eval "_cz_orig_tail_pc${_cz_fn_def#"$_cz_last_tok"}"
                            eval "${_cz_last_tok}() {
                                local _cz_tec=\$?
                                local _cz_odef
                                _cz_odef=\"\$(declare -f _cz_orig_tail_pc)\"
                                eval \"${_cz_last_tok}\${_cz_odef#_cz_orig_tail_pc}\"
                                unset -f _cz_orig_tail_pc
                                unset _CZ_ORIG_TAIL_WRAPPED
                                _cz_ret \"\$_cz_tec\"
                                ${_cz_last_tok} \"\$@\"
                                local _cz_urc=\$?
                                if declare -F _cz_tunnel_precmd >/dev/null 2>&1; then
                                    _cz_ret \"\$_cz_tec\"
                                    _cz_tunnel_precmd
                                fi
                                if declare -F _cz_osc133_apply_b >/dev/null 2>&1; then
                                    _cz_osc133_apply_b
                                fi
                                return \"\$_cz_urc\"
                            }"
                        fi
                        ;;
                esac
            fi
            return "$_cz_ec"
        }
    fi
fi

if [ "${TERM:-dumb}" = "dumb" ] || [ -n "${CZ_OSC133_LOADED:-}" ]; then
    return 0 2>/dev/null || true
fi

if [ -n "${ZSH_VERSION:-}" ]; then
    CZ_OSC133_LOADED=1
    typeset -g _cz_osc133_running=0
    typeset -g _cz_osc133_yield=0
    typeset -g _cz_osc133_b_injected=0
    typeset -g _cz_osc133_b_mark="%{"$'\033]133;B\007'"%}"

    _cz_osc133_check_yield() {
        if [ "${_cz_osc133_yield:-0}" = "1" ]; then
            return 0
        fi
        case "${POWERLEVEL9K_TERM_SHELL_INTEGRATION:-}" in
            true | 1)
                _cz_osc133_yield=1
                return 0
                ;;
        esac
        local _cz_p="${PROMPT:-}"
        if [ "${_cz_osc133_b_injected:-0}" = "1" ]; then
            _cz_p="${_cz_p%"$_cz_osc133_b_mark"}"
        fi
        case "$_cz_p" in
            *'133;'*)
                _cz_osc133_yield=1
                if [ "${_cz_osc133_b_injected:-0}" = "1" ]; then
                    PROMPT="$_cz_p"
                    _cz_osc133_b_injected=0
                fi
                return 0
                ;;
        esac
        return 1
    }

    _cz_osc133_apply_b() {
        if _cz_osc133_check_yield; then
            return 0
        fi
        case "${PROMPT:-}" in
            *"$_cz_osc133_b_mark") ;;
            *)
                PROMPT="${PROMPT:-}${_cz_osc133_b_mark}"
                _cz_osc133_b_injected=1
                ;;
        esac
    }

    _cz_osc133_precmd() {
        local _cz_ec=$?
        _cz_precmd_ensure_tail "$_cz_ec"
        if _cz_osc133_check_yield; then
            _cz_osc133_running=0
            return "$_cz_ec"
        fi
        if (( _cz_osc133_running )); then
            printf '\033]133;D;%d\007' "$_cz_ec"
            _cz_osc133_running=0
        fi
        printf '\033]133;A\007'
        _cz_osc133_apply_b
        return "$_cz_ec"
    }

    _cz_osc133_preexec() {
        if [ "${_cz_osc133_yield:-0}" = "1" ] || _cz_osc133_check_yield; then
            return 0
        fi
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
    _cz_osc133_yield=0
    _cz_osc133_b_injected=0
    _cz_osc133_mark=""
    _cz_osc133_b_mark='\[\e]133;B\a\]'
    _cz_osc133_ps0_mark='${_cz_osc133_mark:$((_cz_osc133_running=1,0)):0}\e]133;C\a'

    _cz_osc133_check_yield() {
        if [ "${_cz_osc133_yield:-0}" = "1" ]; then
            return 0
        fi
        case "${POWERLEVEL9K_TERM_SHELL_INTEGRATION:-}" in
            true | 1)
                _cz_osc133_yield=1
                PS0="${PS0#"$_cz_osc133_ps0_mark"}"
                return 0
                ;;
        esac
        local _cz_p="${PS1:-}"
        if [ "${_cz_osc133_b_injected:-0}" = "1" ]; then
            _cz_p="${_cz_p%"$_cz_osc133_b_mark"}"
        fi
        case "$_cz_p" in
            *'133;'*)
                _cz_osc133_yield=1
                if [ "${_cz_osc133_b_injected:-0}" = "1" ]; then
                    PS1="$_cz_p"
                    _cz_osc133_b_injected=0
                fi
                PS0="${PS0#"$_cz_osc133_ps0_mark"}"
                return 0
                ;;
        esac
        return 1
    }

    _cz_osc133_apply_b() {
        if _cz_osc133_check_yield; then
            return 0
        fi
        case "${PS1:-}" in
            *"$_cz_osc133_b_mark") ;;
            *)
                PS1="${PS1:-}${_cz_osc133_b_mark}"
                _cz_osc133_b_injected=1
                ;;
        esac
    }

    _cz_osc133_precmd() {
        local _cz_ec=$?
        local _cz_d_ec=$_cz_ec
        if [ "${_cz_last_cmd_ec_valid:-0}" -eq 1 ]; then
            _cz_d_ec=$_cz_last_cmd_ec
            _cz_last_cmd_ec_valid=0
        fi
        _cz_precmd_ensure_tail "$_cz_ec"
        if _cz_osc133_check_yield; then
            _cz_osc133_running=0
            return "$_cz_ec"
        fi
        if [ "${_cz_osc133_running:-0}" -eq 1 ]; then
            printf '\033]133;D;%d\007' "$_cz_d_ec"
            _cz_osc133_running=0
        fi
        printf '\033]133;A\007'
        _cz_osc133_apply_b
        return "$_cz_ec"
    }

    # Bash 4.4+ PS0 expands in the parent shell immediately before command execution
    # (never on blank Enter, and works across subshells/pipelines unlike DEBUG traps).
    case "${PS0:-}" in
        *'133;'*) ;;
        *)
            case "${POWERLEVEL9K_TERM_SHELL_INTEGRATION:-}" in
                true | 1) ;;
                *) PS0="${_cz_osc133_ps0_mark}${PS0:-}" ;;
            esac
            ;;
    esac

    case "$(declare -p PROMPT_COMMAND 2>/dev/null)" in
        "declare -a "*)
            case " ${PROMPT_COMMAND[*]} " in
                *" _cz_osc133_precmd "* | *"_cz_osc133_precmd;"*) ;;
                *) PROMPT_COMMAND+=(_cz_osc133_precmd) ;;
            esac
            ;;
        *)
            case "${PROMPT_COMMAND:-}" in
                *_cz_osc133_precmd*) ;;
                "") PROMPT_COMMAND="_cz_capture_ec; _cz_osc133_precmd" ;;
                *)  PROMPT_COMMAND="_cz_capture_ec; ${PROMPT_COMMAND}"$'\n'"_cz_osc133_precmd" ;;
            esac
            ;;
    esac
fi
