# shellcheck shell=sh
# /etc/profile.d/cz-tunnel.sh — Dynamic Scene 1 (sidekick) proxy env & Scene 4 (surgical) prompt marker.
# Pure POSIX sh (passes dash + bash + zsh) with zero subprocess forks.

_cz_tunnel_sync_env() {
    _cz_pe="${CZ_TUNNEL_RUN_DIR:-/run/cz-tunnel}/proxy.env"
    if [ -r "$_cz_pe" ]; then
        # shellcheck source=/dev/null
        . "$_cz_pe"
        _CZ_TUNNEL_ENV_ACTIVE=1
    elif [ "${_CZ_TUNNEL_ENV_ACTIVE:-0}" = "1" ]; then
        unset ALL_PROXY HTTPS_PROXY HTTP_PROXY all_proxy https_proxy http_proxy NO_PROXY no_proxy _CZ_TUNNEL_ENV_ACTIVE
    fi
    unset _cz_pe
}

_cz_tunnel_sync_env

case "$-" in
    *i*) ;;
    *) return 0 ;;
esac

if [ -n "${ZSH_VERSION:-}" ] && [ -z "${_CZ_TUNNEL_HOOK_LOADED:-}" ]; then
    _CZ_TUNNEL_HOOK_LOADED=1
    _CZ_PREV_PX_PREFIX=""

    _cz_tunnel_precmd() {
        _cz_tunnel_sync_env
        _cz_tag=""
        _cz_tag_file="${CZ_TUNNEL_RUN_DIR:-/run/cz-tunnel}/prompt.tag"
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
                _CZ_PREV_PX_PREFIX="%F{cyan}${_cz_tag}%f "
                PROMPT="${_CZ_PREV_PX_PREFIX}${PROMPT:-}"
                ;;
            *)
                _CZ_PREV_PX_PREFIX=""
                ;;
        esac
        unset _cz_tag _cz_tag_file
    }

    autoload -Uz add-zsh-hook 2>/dev/null || true
    if command -v add-zsh-hook >/dev/null 2>&1; then
        add-zsh-hook precmd _cz_tunnel_precmd
    fi
elif [ -n "${BASH_VERSION:-}" ] && [ -z "${_CZ_TUNNEL_HOOK_LOADED:-}" ]; then
    _CZ_TUNNEL_HOOK_LOADED=1
    _CZ_PREV_PX_PREFIX=""

    _cz_tunnel_precmd() {
        _cz_tunnel_sync_env
        _cz_tag=""
        _cz_tag_file="${CZ_TUNNEL_RUN_DIR:-/run/cz-tunnel}/prompt.tag"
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
                _CZ_PREV_PX_PREFIX="\[\e[36m\]${_cz_tag}\[\e[0m\] "
                PS1="${_CZ_PREV_PX_PREFIX}${PS1:-}"
                ;;
            *)
                _CZ_PREV_PX_PREFIX=""
                ;;
        esac
        unset _cz_tag _cz_tag_file
    }

    case "${PROMPT_COMMAND:-}" in
        *_cz_tunnel_precmd*) ;;
        "") PROMPT_COMMAND="_cz_tunnel_precmd" ;;
        *)  PROMPT_COMMAND="_cz_tunnel_precmd; ${PROMPT_COMMAND}" ;;
    esac
fi
