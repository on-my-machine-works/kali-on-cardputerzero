#!/usr/bin/env bash
# Checks all of cz-term, the same way here and in CI: format, clippy, the Rust tests, the
# release build, and two public terminal test suites that run without a screen:
#
#   wraptest  https://github.com/mattiase/wraptest       wrapping at the last column
#   esctest2  https://github.com/ThomasDickey/esctest2   xterm's control sequences
#
#   scripts/run-conformance.sh                          everything
#   scripts/run-conformance.sh --suites-only            wraptest and esctest2
#   scripts/run-conformance.sh --require-zero-ignored   also fail on an #[ignore] test
#   scripts/run-conformance.sh --summary                the known bugs, as Markdown, no run
#
# The known failures are in tests/wraptest-expected.txt and tests/esctest2-xfail.txt. A new
# failure exits with 1, and so does a listed test that passes: take it off the list then.
#
# Needs bash, git, python3, a C compiler and cargo, on Linux; --suites-only also works on
# macOS. The suites are not part of this repository (esctest2 is GPL): they go to
# CZ_TERM_SUITE_CACHE_DIR, by default /tmp/cz-term-suites, at the commits below.
set -euo pipefail

WRAPTEST_SHA=5409c25131a24c2cf150d42f3b4de5cb9c771d6b
ESCTEST2_SHA=82893b9fcf97cedc5c856d70dc2fbfde8a3bc6bb

# The classes to run. DECSC is tested by DECRCTests and SCORCTests, and DECOM by
# DECSET_DECOM_Tests.
ESCTEST2_CLASSES='CUP|CUU|CUD|CUF|CUB|CNL|CPL|CHA|VPA|EL|ED|ECH|ICH|DCH|IL|DL|SU|SD|DECSTBM'
ESCTEST2_CLASSES+='|DECSET_DECOM|DECSET_DECAWM|DECRC|SCORC|BS|HTS|CHT|CBT|TBC|SM|RM'

crate="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
shell_dir="$(cd "$crate/../.." && pwd)"
cache="${CZ_TERM_SUITE_CACHE_DIR:-/tmp/cz-term-suites}"
target="${CARGO_TARGET_DIR:-$shell_dir/target}"
export headless="$target/debug/examples/headless"
export PYTHONDONTWRITEBYTECODE=1

# fetch NAME URL SHA: the suite at that commit in $cache/NAME.
fetch() {
    local dir="$cache/$1"
    [[ "$(git -C "$dir" rev-parse HEAD 2>/dev/null)" == "$3" ]] && return
    echo "Fetching $1 at $3"
    git init -q "$dir"
    git -C "$dir" fetch -q --depth 1 "$2" "$3"
    git -C "$dir" checkout -q --force "$3"
}

# The names in a list, without its comments.
names() { sed -e 's/#.*//' -e 's/[[:space:]]*$//' -e '/^$/d' "$1" | sort; }

# enforce SUITE LIST FAILED ALL: compares the failed tests with the list of known failures.
enforce() {
    local suite="$1" list="$2" failed="$3" all="$4" new fixed
    names "$list" > "$work/known"
    new="$(sort "$failed" | comm -13 "$work/known" -)"
    fixed="$(sort "$failed" | comm -23 "$work/known" -)"
    echo "$suite: $(wc -l < "$all" | tr -d ' ') tests," \
        "$(wc -l < "$failed" | tr -d ' ') failed, $(wc -l < "$work/known" | tr -d ' ') known"
    if [[ -n "$new" ]]; then
        printf '%s: new failures:\n%s\n' "$suite" "$new"
        bad=1
    fi
    if [[ -n "$fixed" ]]; then
        printf '%s: these pass now or are gone, so take them off the list:\n%s\n' "$suite" "$fixed"
        bad=1
    fi
}

wrap_known() {
    names "$crate/tests/wraptest-expected.txt" | sed -nE 's/^(yes|no) +xfail +(.*)$/\2/p'
}

run_wraptest() {
    fetch wraptest https://github.com/mattiase/wraptest "$WRAPTEST_SHA"
    "${CC:-cc}" -o "$work/wraptest" "$cache/wraptest/wraptest.c"
    # It talks to the terminal on stdin and stderr, and reports on stdout.
    # shellcheck disable=SC2016 # sh expands them
    "$headless" 80x24 20 sh -c '"$1" > "$2"' sh "$work/wraptest" "$work/wraptest.out"
    # "12. SGR cancels wrap   no" becomes "SGR cancels wrap=no".
    sed -E 's/^[0-9]+\. +//; s/ +(yes|no|-)$/=\1/' "$work/wraptest.out" | sort > "$work/wrap.got"
    # "yes  xfail  NAME  # why" becomes "NAME=yes", and the xfail rows make the known list.
    names "$crate/tests/wraptest-expected.txt" \
        | sed -E 's/^(yes|no) +(ok|xfail) +(.*)$/\3=\1/' | sort > "$work/wrap.want"
    wrap_known > "$work/wrap.known"
    comm -13 "$work/wrap.got" "$work/wrap.want" | sed 's/=.*//' > "$work/wrap.failed"
    # A row that this list does not have would go unseen.
    if [[ "$(sed 's/=.*//' "$work/wrap.got")" != "$(sed 's/=.*//' "$work/wrap.want")" ]]; then
        echo "wraptest: its report and tests/wraptest-expected.txt have different rows:"
        cat "$work/wraptest.out"
        bad=1
    fi
    enforce wraptest "$work/wrap.known" "$work/wrap.failed" "$work/wrap.got"
    return "$bad"
}

# One esctest2 test in a terminal of its own. DECSTR does not work yet (it is one of the known
# bugs), so in a shared terminal the margins and modes of a test would reach the next one.
esctest2_one() {
    local log="$work/esctest2/$1.log"
    # Without --xterm-reverse-wrap it wants what xterm did before version 383.
    #
    # Its log says "1 test passed", "1 known bug" (xterm fails too, or it needs a VT525), or
    # neither.
    "$headless" 80x24 60 python3 "$esctest2/esctest.py" --expected-terminal=xterm \
        --max-vt-level=4 --xterm-reverse-wrap=383 --timeout=3 --no-print-logs \
        --logfile="$log" --include="^$1\$" || true
    if grep -q '^\*\*\* 1 test passed, 0 known bugs, 0 tests failed' "$log"; then
        echo "pass $1"
    elif grep -q '^\*\*\* 0 tests passed, 1 known bug, 0 tests failed' "$log"; then
        echo "skip $1"
    else
        echo "fail $1"
    fi
}

run_esctest2() {
    fetch esctest2 https://github.com/ThomasDickey/esctest2 "$ESCTEST2_SHA"
    export work esctest2="$cache/esctest2/esctest"
    export -f esctest2_one
    mkdir -p "$work/esctest2"
    python3 - "$esctest2" "($ESCTEST2_CLASSES)_?Tests" > "$work/esc.all" <<'PY'
import re, sys
sys.path.insert(0, sys.argv[1])
sys.argv, wanted = sys.argv[:1], sys.argv[2]
import escargs
escargs.args = escargs.parser.parse_args([])
import esccmd, tests  # in this order, or their imports of each other fail
for cls in tests.tests:
    if re.fullmatch(wanted, cls.__name__):
        for name in dir(cls):
            if name.startswith("test_"):
                print(f"{cls.__name__}.{name}")
PY
    xargs -P "$(getconf _NPROCESSORS_ONLN)" -I '{}' bash -c 'esctest2_one "$1"' _ '{}' \
        < "$work/esc.all" > "$work/esc.results"
    sed -n 's/^fail //p' "$work/esc.results" > "$work/esc.failed"
    sed -n 's/^skip /esctest2: skipped, as xterm is not expected to pass: /p' "$work/esc.results"
    enforce esctest2 "$crate/tests/esctest2-xfail.txt" "$work/esc.failed" "$work/esc.all"
    return "$bad"
}

summary() {
    echo "### cz-term: known bugs"
    echo
    echo "$(ignored | wc -l | tr -d ' ') ignored Rust tests," \
        "$(names "$crate/tests/esctest2-xfail.txt" | wc -l | tr -d ' ') known esctest2 failures," \
        "$(wrap_known | wc -l | tr -d ' ') known wraptest failures."
    echo
    echo "<details><summary>Ignored Rust tests</summary>"
    echo
    awk '/^ *#\[ignore = "BUG/ { sub(/^[^"]*"/, ""); sub(/"\]$/, ""); why = $0 }
         /^ *fn / && why { sub(/^ *fn /, ""); sub(/\(.*/, ""); print "- `" $0 "`: " why; why = "" }' \
        "$crate"/tests/*.rs
    echo
    echo "</details>"
    echo "<details><summary>esctest2 and wraptest</summary>"
    echo
    names "$crate/tests/esctest2-xfail.txt" | sed 's/.*/- `&`/'
    wrap_known | sed 's/^/- wraptest: /'
    echo
    echo "</details>"
}

ignored() { grep -hE '^[[:space:]]*#\[ignore' "$crate"/src/*.rs "$crate"/tests/*.rs || true; }

cargo_cz() {
    local cmd="$1"
    shift
    cargo "$cmd" --manifest-path "$shell_dir/Cargo.toml" --locked -p cz-term "$@"
}

check_format() { (cd "$crate" && cargo fmt --check); }

check_clippy() {
    cargo_cz clippy --all-targets -- -D warnings
    cargo_cz clippy --all-targets --features test-queries -- -D warnings
}

# `rect_checksum` in term.rs has this text. The headless example must have it too, or the
# search would prove nothing.
check_release() {
    local mark='cz-term answers DECRQCRA'
    cargo_cz rustc --release --bin cz-term -- -D warnings
    cargo_cz build --example headless --features test-queries
    grep -qaF "$mark" "$headless" || { echo "The mark is not in the headless example."; exit 1; }
    if grep -qaF "$mark" "$target/release/cz-term"; then
        echo "The release build answers DECRQCRA."
        exit 1
    fi
}

check_ignored() {
    [[ -z "$(ignored)" ]] || { ignored; exit 1; }
}

# step NAME COMMAND: runs the command in a shell of its own and notes the result.
step() {
    local start=$SECONDS result=ok
    printf '\n== %s\n' "$1"
    # Not in an `if`: there, bash ignores `set -e`.
    set +e
    (set -e; "${@:2}")
    [[ $? == 0 ]] || { result=FAILED; failed=1; }
    set -e
    table+="$(printf '%-28s %-7s %4ss' "$1" "$result" "$((SECONDS - start))")"$'\n'
}

full=1 zero=0
for arg in "$@"; do
    case "$arg" in
        --summary) summary; exit ;;
        --suites-only) full=0 ;;
        --require-zero-ignored) zero=1 ;;
        *) sed -n '2,/^set /{/^#/p;}' "${BASH_SOURCE[0]}"; exit 2 ;;
    esac
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
bad=0 failed=0 table=''
mkdir -p "$cache"
if [[ "$full" == 1 ]]; then
    step 'format' check_format
    step 'clippy' check_clippy
    step 'Rust tests' cargo_cz test
    step 'release without DECRQCRA' check_release
fi
step 'headless runner' cargo_cz build --example headless --features test-queries
step 'wraptest' run_wraptest
step 'esctest2' run_esctest2
[[ "$zero" == 0 ]] || step 'no ignored tests' check_ignored

printf '\n%s\n' "$table"
echo "Known bugs: $(ignored | wc -l | tr -d ' ') ignored Rust tests," \
    "$(names "$crate/tests/esctest2-xfail.txt" | wc -l | tr -d ' ') in esctest2," \
    "$(wrap_known | wc -l | tr -d ' ') in wraptest"
[[ "$failed" == 0 ]] && echo 'All checks passed.' || echo 'Some checks FAILED.'
exit "$failed"
