# zsh completion for a small screen and a slow CPU. Sourced from shell-integration.sh,
# which runs before ~/.zshrc, so settings that ~/.zshrc also makes wait for the first
# prompt. Only Kali's stock values are replaced: a user's own settings stay.

_cz_completion_setup() {
    add-zsh-hook -d precmd _cz_completion_setup
    local -a val

    # As an alias, --color=auto becomes a word that the completion of ip cannot parse.
    if [[ ${aliases[ip]-} == 'ip --color=auto' ]]; then
        unalias ip
        function ip { command ip --color=auto "$@" }
    fi

    # A list longer than the screen opens as a menu that typing filters.
    zstyle -g val ':completion:*:*:*:*:*' menu
    if [[ "$val" == select ]]; then
        zstyle ':completion:*:*:*:*:*' menu yes=long-list select=long-list select interactive
        # Without this, zsh prints the whole list when the word is already ambiguous.
        setopt no_list_ambiguous
        zmodload zsh/complist
        [[ "$(bindkey -M menuselect '^[')" == *undefined-key ]] && bindkey -M menuselect '^[' send-break
        zstyle -g val ':completion:*' select-prompt
        [[ "$val" == '%SScrolling active: current selection at %p%s' ]] &&
            zstyle ':completion:*' select-prompt '%S%p  Enter: pick  Esc: close%s'
    fi

    zstyle -g val ':completion:*' completer
    [[ "$val" == '_expand _complete' ]] &&
        zstyle ':completion:*' completer _cz_completing _expand _complete
}
autoload -Uz add-zsh-hook
add-zsh-hook precmd _cz_completion_setup

_cz_completing() {
    zle -R 'Completing...'
    return 1
}

# zsh needs 7-9 s to list all 73,000 packages. Ask apt for the typed prefix only, and
# list nothing while too many packages match.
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

# systemd's completion keeps functions that already exist. Its own versions ask systemd
# to load every unit file (2-9 s). The file names are enough here.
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
