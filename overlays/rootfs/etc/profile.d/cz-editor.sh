# shellcheck shell=sh
# The text editor for programs that read EDITOR and VISUAL (sudoedit,
# systemctl edit, and more): the choice from Settings > Input & Editor > Text Editor in the
# CardputerZero UI, which is kept in ~/.selected_editor as Debian's select-editor
# writes it. With no choice, the system editor (vim). An EDITOR or VISUAL that
# the user sets stays.
if [ -z "${EDITOR:-}" ] && [ -z "${VISUAL:-}" ]; then
    EDITOR=$(
        SELECTED_EDITOR=
        if [ -n "${HOME:-}" ] && [ -r "$HOME/.selected_editor" ]; then
            # shellcheck source=/dev/null
            . "$HOME/.selected_editor" >/dev/null 2>&1
        fi
        printf '%s' "${SELECTED_EDITOR:-editor}"
    )
    VISUAL=$EDITOR
    export EDITOR VISUAL
fi
