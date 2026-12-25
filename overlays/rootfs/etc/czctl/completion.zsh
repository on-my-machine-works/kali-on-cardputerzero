# Runs before ~/.zshrc, so the setup waits for the first prompt. It replaces only Kali's
# stock values: a user's own settings and zsh frameworks stay untouched.

if [[ "${CZ_SHELL_INTEGRATION:-1}" == "0" || "${CZ_SHELL_TUNING:-1}" == "0" ]]; then
    return 0
fi
if [[ -n "${XDG_CONFIG_HOME:-}${HOME:-}" ]]; then
    if [[ -e "${XDG_CONFIG_HOME:-${HOME}/.config}/czctl/no-shell-integration" \
       || -e "${XDG_CONFIG_HOME:-${HOME}/.config}/czctl/no-shell-tuning" ]]; then
        return 0
    fi
fi

_cz_ignore_key() { : }

_cz_bind_ignore_keys() {
    zle -N _cz_ignore_key 2>/dev/null || return 0
    local km
    for km in emacs viins vicmd; do
        bindkey -M "$km" '^[[990~' _cz_ignore_key '^[[991~' _cz_ignore_key 2>/dev/null || true
    done
}
_cz_bind_ignore_keys

# Replace systemd's slow unit-file loaders (2-9 s) with direct unit directory scans,
# installed after _systemctl autoloads so upstream _systemctl never clobbers them.
_cz_install_systemctl_fast_units() {
    _systemctl_really_all_units() {
        local scope=${_sys_service_mgr##*--}
        local -a dirs=( ${(s.:.)"$(systemd-path systemd-search-${scope:-system}-unit)"} )
        _systemctl_all_units
        _sys_really_all_units=( $_sys_all_units
            ${^dirs}/*.(service|socket|target|timer|path|mount|automount|swap|slice|scope)(N:t) )
        _sys_really_all_units=( ${(u)_sys_really_all_units} )
    }
    _systemctl_restartable_units() {
        _systemctl_really_all_units
        _sys_restartable_units=( ${${_sys_really_all_units:#*@.*}:#*.(device|scope|slice)} )
    }
    _systemctl_startable_units() {
        local -a _sys_restartable_units
        local -a active=( ${${(f)"$(__systemctl list-units --state=active)"}%% *} )
        _systemctl_restartable_units
        _sys_startable_units=( ${_sys_restartable_units:|active} )
    }
}

_cz_wrap_systemctl() {
    if (( ! $+functions[_systemctl] )) || [[ ${functions[_systemctl]-} == 'builtin autoload -X'* ]]; then
        _systemctl() {
            unfunction _systemctl
            autoload -Uz +X _systemctl || return
            functions -c _systemctl _cz_orig_systemctl
            _cz_install_systemctl_fast_units
            _systemctl() {
                autoload -Uz +X _arguments
                functions -c _arguments _cz_orig_arguments
                _arguments() {
                    functions -c _cz_orig_arguments _arguments
                    unfunction _cz_orig_arguments
                    _cz_install_systemctl_fast_units
                    _arguments "$@"
                }
                {
                    _cz_orig_systemctl "$@"
                } always {
                    if (( $+functions[_cz_orig_arguments] )); then
                        functions -c _cz_orig_arguments _arguments
                        unfunction _cz_orig_arguments
                    fi
                }
            }
            _systemctl "$@"
        }
    fi
}
_cz_wrap_systemctl

_cz_completion_should_yield() {
    [[ -n "${ZSH:-}" || -n "${ZIM_HOME:-}" ]] && return 0
    (( $+functions[enable-fzf-tab] || $+functions[_fzf_tab_complete] || $+functions[fzf-tab-complete] )) && return 0
    (( $+functions[.autocomplete:async:start] || $+functions[_autocomplete] || $+functions[.autocomplete.__init__] )) && return 0
    case "$(bindkey '^I' 2>/dev/null)" in
        '"^I" expand-or-complete' | '"^I" complete-word' | '"^I" expand-or-complete-prefix' | '"^I" _cz_tab_complete')
            return 1
            ;;
        *)
            return 0
            ;;
    esac
}

_cz_completion_setup() {
    add-zsh-hook -d precmd _cz_completion_setup
    _cz_bind_ignore_keys
    _cz_wrap_systemctl

    if _cz_completion_should_yield; then
        return 0
    fi

    local -a val

    # The completion of ip cannot parse the alias.
    if [[ ${aliases[ip]-} == 'ip --color=auto' ]]; then
        unalias ip
        function ip { command ip --color=auto "$@" }
    fi

    zstyle -g val ':completion:*:*:*:*:*' menu
    if [[ "$val" == select ]]; then
        zstyle ':completion:*:*:*:*:*' menu yes=long-list select=long-list select interactive
        setopt no_list_ambiguous
        zmodload zsh/complist
        bindkey -M menuselect '^[[Z' reverse-menu-complete '^[' send-break
        # Tab cannot move while the filter is on: turn it off (vi-insert), move, turn it on.
        # If the menu closes halfway, the prompt gets the rest of the codes.
        bindkey -M menuselect '^[[990~' vi-insert '^[[991~' complete-word
        bindkey -M menuselect -s '^I' '^[[990~^[[991~^[[990~'
        _cz_bind_ignore_keys
        zstyle -g val ':completion:*' select-prompt
        [[ "$val" == '%SScrolling active: current selection at %p%s' ]] &&
            zstyle ':completion:*' select-prompt '%S%p  Enter: pick  Esc: close%s'
    fi

    zstyle -g val ':completion:*' format
    [[ "$val" == 'Completing %d' ]] && zstyle ':completion:*:warnings' format 'No matches'

    # /usr/bin/X11 links to its own folder: each Tab would add one more /X11.
    zstyle -g val ':completion:*' ignored-patterns ||
        zstyle -e ':completion:*' ignored-patterns '
            [[ ${PREFIX%${PREFIX##*/}}X11 -ef ${${PREFIX%${PREFIX##*/}}:-.} ]] && reply=(X11 "*/X11") || reply=()'

    zstyle -g val ':completion:*' completer
    [[ "$val" == '_expand _complete' ]] &&
        zstyle ':completion:*' completer _cz_completing _expand _complete
}
autoload -Uz add-zsh-hook
add-zsh-hook precmd _cz_completion_setup

_cz_completing() {
    zle -R 'Completing...'
    comppostfuncs+=(_cz_insert_shared_letters)
    return 1
}

# KEYS is not Tab when typing filters an open menu.
_cz_insert_shared_letters() {
    local common=$compstate[unambiguous]
    if [[ $KEYS == $'\t' && $compstate[insert] == *menu* ]] &&
        (( $#common > $#PREFIX )) && [[ ${(L)common} == ${(L)PREFIX}* ]]; then
        compstate[insert]=unambiguous
        compstate[list]=
    fi
}

# Listing all 73,000 packages takes 7-9 s.
_deb_packages() {
    unfunction _deb_packages
    autoload -Uz +X _deb_packages
    eval "${functions[_deb_packages]%_deb_packages \"\$@\"*}"
    functions -c _deb_packages_update_avail _cz_deb_packages_all
    _deb_packages_update_avail() {
        if [[ ${funcstack[2]} != _deb_packages ]]; then
            _cz_deb_packages_all
            return
        fi
        cachevar=_cz_deb_packages
        _cz_deb_packages=()
        if [[ -z $PREFIX ]]; then
            _message 'packages: type the first letters'
            return
        fi
        _cz_deb_packages=( ${(f)"$(apt-cache --generate pkgnames "${(L)PREFIX}" 2>/dev/null)"} )
        if (( $#_cz_deb_packages > 3000 )); then
            _message "packages: $#_cz_deb_packages match, type more letters"
            _cz_deb_packages=()
        fi
    }
    _deb_packages "$@"
}
