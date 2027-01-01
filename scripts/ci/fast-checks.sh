#!/usr/bin/env bash
# fast-checks.sh - the quick checks every push and pull request runs.
#
# The same gates the release build applies, plus a few cheap ones it lacks, all
# in a couple of minutes. The only Rust build is a debug cz-sys, for the cz-tunnel tests.
# Run it before you push:
#
#   ./scripts/ci/fast-checks.sh          # everything
#   ./scripts/ci/fast-checks.sh shell    # one check by name (see `checks` below)
#
# Every check runs even after one fails, so one push shows every problem.
# Needs: bash, git, python3, cargo, shellcheck, make, gcc; actionlint and visudo when present.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT" || exit 2

# Keep checks from leaving __pycache__ behind (lint-linux-policy.sh fails on it).
export PYTHONDONTWRITEBYTECODE=1

# As on GitHub: with another umask, a test can pass here and fail there.
umask 022

failed=()

group() { [[ -n "${GITHUB_ACTIONS:-}" ]] && echo "::group::$*" || echo "== $*"; }
endgroup() { [[ -n "${GITHUB_ACTIONS:-}" ]] && echo "::endgroup::"; return 0; }

run() {
    local name="$1"; shift
    group "$name"
    local start=$SECONDS
    if "$@"; then
        echo "[OK] $name ($((SECONDS - start))s)"
    else
        echo "[FAIL] $name ($((SECONDS - start))s)"
        failed+=("$name")
    fi
    endgroup
}

# Every tracked shell script: *.sh files plus files whose first line is a
# sh/bash/dash shebang (most helpers and .fap launchers have no suffix).
shell_scripts() {
    local f first
    local re='^#!.*(/|env[[:space:]]+)(ba|da)?sh([[:space:]]|$)'
    git ls-files -z | while IFS= read -r -d '' f; do
        [[ -f "$f" ]] || continue
        first=""
        IFS= read -r first < "$f" || true
        if [[ "$f" == *.sh || "$first" =~ $re ]]; then
            printf '%s\0' "$f"
        fi
    done
}

check_workflows() {
    if ! command -v actionlint >/dev/null; then
        echo "actionlint not installed; skipping (CI installs it)"
        return 0
    fi
    # Match the repo's own shellcheck bar (-S error) inside run: blocks too.
    SHELLCHECK_OPTS="-S error" actionlint -color .github/workflows/*.yml
}

check_shell() {
    local files=() run=() profile=() other=() f first rc=0
    mapfile -d '' files < <(shell_scripts)
    # Scripts with a shebang say their own dialect. Sourced snippets have none:
    # /etc/profile.d is read by any POSIX login shell, the rest by bash.
    for f in "${files[@]}"; do
        first=""
        IFS= read -r first < "$f" || true
        if [[ "$first" == '#!'* ]]; then run+=("$f")
        elif [[ "$f" == */profile.d/* ]]; then profile+=("$f")
        else other+=("$f"); fi
    done
    echo "shellcheck -S error on ${#files[@]} scripts (${#profile[@]} sourced as sh, ${#other[@]} sourced as bash)"
    shellcheck -S error "${run[@]}" || rc=1
    # SC1113: a first-line "# comment" is not a broken shebang in a sourced file.
    (( ${#profile[@]} )) && { shellcheck -S error -s sh -e SC1113 "${profile[@]}" || rc=1; }
    (( ${#other[@]} )) && { shellcheck -S error -s bash -e SC1113 "${other[@]}" || rc=1; }
    return "$rc"
}

check_syntax() { python3 -I scripts/ci/check_syntax.py; }

check_themes() {
    sh shell/ci/no-raw-colours.sh &&
        python3 -I scripts/ci/check_themes.py shell/crates/flipper-ui/tokens.toml
}

# Hardcoded paths, sudoers syntax, udev coverage, and the Python unit tests in
# scripts/tests (OTA plan, sudoers, cz-help, cz-tunnel), exactly as the release runs them.
check_policy() { bash scripts/lint-linux-policy.sh; }

# The C helpers built into the image: -Werror build, and cz-splash must render
# a 320x170 frame. Built in a scratch copy so the tree stays clean. The erratum
# check skips the files of other CPUs.
check_c() {
    local tmp rc
    tmp="$(mktemp -d)"
    cp -a src/. "$tmp/"
    make -s -C "$tmp" all check &&
        python3 -I scripts/ci/check_erratum_843419.py "$tmp"/{cz-splash,libcz_fb_lcd.so,libcz_mtp_gate.so}
    rc=$?
    rm -rf "$tmp"
    return "$rc"
}

checks=(workflows shell syntax themes policy c)

selected=("$@")
[[ ${#selected[@]} -eq 0 ]] && selected=("${checks[@]}")
for c in "${selected[@]}"; do
    if ! declare -F "check_$c" >/dev/null; then
        echo "unknown check '$c'; choose from: ${checks[*]}" >&2
        exit 2
    fi
    run "$c" "check_$c"
done

if (( ${#failed[@]} )); then
    echo
    echo "[FAIL] ${#failed[@]} check(s) failed: ${failed[*]}"
    exit 1
fi
echo
echo "[OK] all fast checks passed: ${selected[*]}"
