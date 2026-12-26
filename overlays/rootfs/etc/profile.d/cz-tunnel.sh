# shellcheck shell=sh
# /etc/profile.d/cz-tunnel.sh - Dynamic Scene 1 (sidekick) proxy env & Scene 4 (surgical) prompt marker.
# Pure POSIX sh (passes dash + bash + zsh) with zero subprocess forks.

_cz_tunnel_sync_env() {
    _cz_pe="${CZ_TUNNEL_RUN_DIR:-/run/cz-tunnel}/proxy.env"
    if [ -r "$_cz_pe" ]; then
        _cz_sig=""
        while IFS= read -r _cz_ln; do
            case "$_cz_ln" in
                export\ ALL_PROXY=*) _cz_sig="$_cz_ln"; break ;;
            esac
        done < "$_cz_pe"
        if [ "${CZ_TUNNEL_ENV_ACTIVE:-0}" != "1" ] || [ "${_CZ_TUNNEL_ENV_SIG:-}" != "$_cz_sig" ]; then
            # shellcheck source=/dev/null
            . "$_cz_pe"
            CZ_TUNNEL_ENV_ACTIVE=1
            export CZ_TUNNEL_ENV_ACTIVE
            _CZ_TUNNEL_ENV_ACTIVE=1
            _CZ_TUNNEL_ENV_SIG="$_cz_sig"
        fi
        unset _cz_sig _cz_ln
    elif [ "${CZ_TUNNEL_ENV_ACTIVE:-0}" = "1" ] || [ "${_CZ_TUNNEL_ENV_ACTIVE:-0}" = "1" ]; then
        unset HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy NO_PROXY no_proxy CZ_TUNNEL_ENV_ACTIVE _CZ_TUNNEL_ENV_ACTIVE _CZ_TUNNEL_ENV_SIG
    fi
    unset _cz_pe
}

_cz_tunnel_sync_env

case "$-" in
    *i*) ;;
    *) return 0 2>/dev/null || exit 0 ;;
esac

if [ "${CZ_SHELL_INTEGRATION:-1}" = "0" ] \
    || { [ -n "${XDG_CONFIG_HOME:-}${HOME:-}" ] && [ -e "${XDG_CONFIG_HOME:-${HOME:-}/.config}/czctl/no-shell-integration" ]; }; then
    return 0 2>/dev/null || exit 0
fi

# posix_identifiers: a login zsh reads this in sh mode first.
if [ -n "${ZSH_VERSION:-}" ] && [ -z "${_CZ_TUNNEL_HOOK_LOADED:-}" ] && [[ ! -o posix_identifiers ]]; then
    _CZ_TUNNEL_HOOK_LOADED=1
    _CZ_PREV_PX_PREFIX=""

    _cz_tunnel_precmd() {
        local _cz_ec=$?
        if command -v _cz_precmd_ensure_tail >/dev/null 2>&1; then
            _cz_precmd_ensure_tail "$_cz_ec"
        fi
        _cz_tunnel_sync_env
        local _cz_tag="" _cz_new_px=""
        local _cz_tag_file="${CZ_TUNNEL_RUN_DIR:-/run/cz-tunnel}/prompt.tag"
        if [ -r "$_cz_tag_file" ]; then
            IFS= read -r _cz_tag < "$_cz_tag_file" || _cz_tag=""
        fi
        if [ -n "$_cz_tag" ]; then
            CZ_PROMPT_TAG="$_cz_tag"
            export CZ_PROMPT_TAG
        else
            unset CZ_PROMPT_TAG
        fi
        if [ -n "${_CZ_PREV_PX_PREFIX:-}" ]; then
            case "${PROMPT:-}" in
                "${_CZ_PREV_PX_PREFIX}"*)
                    PROMPT="${PROMPT#"$_CZ_PREV_PX_PREFIX"}"
                    ;;
            esac
        fi
        case "$_cz_tag" in
            \[px:\] | *[!A-Za-z0-9_.\[\]:-]*)
                _CZ_PREV_PX_PREFIX=""
                ;;
            \[px:*\])
                _cz_new_px="%F{cyan}${_cz_tag}%f "
                case "${PROMPT:-}" in
                    "${_cz_new_px}"*) ;;
                    *) PROMPT="${_cz_new_px}${PROMPT:-}" ;;
                esac
                _CZ_PREV_PX_PREFIX="$_cz_new_px"
                ;;
            *)
                _CZ_PREV_PX_PREFIX=""
                ;;
        esac
        return "$_cz_ec"
    }

    autoload -Uz add-zsh-hook 2>/dev/null || true
    if command -v add-zsh-hook >/dev/null 2>&1; then
        add-zsh-hook precmd _cz_tunnel_precmd
    fi
elif [ -n "${BASH_VERSION:-}" ] && [ -z "${_CZ_TUNNEL_HOOK_LOADED:-}" ]; then
    _CZ_TUNNEL_HOOK_LOADED=1
    _CZ_PREV_PX_PREFIX=""

    _cz_tunnel_precmd() {
        local _cz_ec=$?
        if command -v _cz_precmd_ensure_tail >/dev/null 2>&1; then
            _cz_precmd_ensure_tail "$_cz_ec"
        fi
        _cz_tunnel_sync_env
        local _cz_tag="" _cz_new_px=""
        local _cz_tag_file="${CZ_TUNNEL_RUN_DIR:-/run/cz-tunnel}/prompt.tag"
        if [ -r "$_cz_tag_file" ]; then
            IFS= read -r _cz_tag < "$_cz_tag_file" || _cz_tag=""
        fi
        if [ -n "$_cz_tag" ]; then
            CZ_PROMPT_TAG="$_cz_tag"
            export CZ_PROMPT_TAG
        else
            unset CZ_PROMPT_TAG
        fi
        if [ -n "${_CZ_PREV_PX_PREFIX:-}" ]; then
            case "${PS1:-}" in
                "${_CZ_PREV_PX_PREFIX}"*)
                    PS1="${PS1#"$_CZ_PREV_PX_PREFIX"}"
                    ;;
            esac
        fi
        case "$_cz_tag" in
            \[px:\] | *[!A-Za-z0-9_.\[\]:-]*)
                _CZ_PREV_PX_PREFIX=""
                ;;
            \[px:*\])
                _cz_new_px="\[\e[36m\]${_cz_tag}\[\e[0m\] "
                case "${PS1:-}" in
                    "${_cz_new_px}"*) ;;
                    *) PS1="${_cz_new_px}${PS1:-}" ;;
                esac
                _CZ_PREV_PX_PREFIX="$_cz_new_px"
                ;;
            *)
                _CZ_PREV_PX_PREFIX=""
                ;;
        esac
        return "$_cz_ec"
    }

    case "$(declare -p PROMPT_COMMAND 2>/dev/null)" in
        "declare -a "*)
            eval 'case " ${PROMPT_COMMAND[*]} " in
                *" _cz_tunnel_precmd "* | *"_cz_tunnel_precmd;"*) ;;
                *) PROMPT_COMMAND+=(_cz_tunnel_precmd) ;;
            esac'
            ;;
        *)
            case "${PROMPT_COMMAND:-}" in
                *_cz_tunnel_precmd*) ;;
                "") PROMPT_COMMAND="_cz_tunnel_precmd" ;;
                # On its own line: the user's text may end in ";", "&" or a comment.
                *)  PROMPT_COMMAND="${PROMPT_COMMAND}
_cz_tunnel_precmd" ;;
            esac
            ;;
    esac
fi
