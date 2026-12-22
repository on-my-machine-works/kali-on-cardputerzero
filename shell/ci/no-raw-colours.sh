#!/bin/sh
# tokens.toml is the only place a colour or a layout constant may be written
# down. build.rs turns it into the Rust and Slint themes; everything else in
# shell/ and deck/ reads those. Clippy cannot see .slint files, so this is a
# script rather than a lint.
#
# Run from the repo root. Exits non-zero on the first offender.
set -eu

repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"

status=0
scan_dirs="shell/crates shell/bin deck/crates deck/apps"

# Hex colour literals. tokens.toml, the generated output and the doc comments
# that quote a token's value are the only legitimate holders.
#
# A test fixture that measures a known pattern - black bars on white, so the
# frame can be counted - has no theme to read: an inline `slint!` block has no
# library path, so `@theme` is not importable there. Such a line says
# `not-a-raw-colour`, the same way a deliberate board number says
# `not-a-panel-dimension` below.
hits=$(grep -rInE '#[0-9a-fA-F]{3}([0-9a-fA-F]{3})?\b' \
        --include='*.rs' --include='*.slint' \
        $scan_dirs 2>/dev/null \
    | grep -v '^shell/crates/flipper-ui/build.rs:' \
    | grep -vE '^[^:]+:[0-9]+:[[:space:]]*(//|///|//!)' \
    | grep -v 'not-a-raw-colour' \
    || true)
if [ -n "$hits" ]; then
    echo "raw colour literals outside tokens.toml:"
    echo "$hits"
    status=1
fi

# Panel dimensions (320x170 ST7789v3). Anything hardcoding 320 or 170 has
# bypassed theme::PANEL_W / PANEL_H, FlipperTheme.panel_w / panel_h, or
# DeckGeom.width / height. A line that genuinely means something else says so
# with a `not-a-panel-dimension` comment.
#
# The `px` is not optional decoration: `\b320\b` never matches `320px`, because a
# digit followed by a letter is no word boundary at all.
hits=$(grep -rInE '\b(320|170)(px)?\b' \
        --include='*.rs' --include='*.slint' \
        $scan_dirs 2>/dev/null \
    | grep -v '^shell/crates/flipper-ui/build.rs:' \
    | grep -vE '^[^:]+:[0-9]+:[[:space:]]*(//|///|//!)' \
    | grep -vE 'PANEL_[WH]|panel_[wh]' \
    | grep -v 'not-a-panel-dimension' \
    || true)
if [ -n "$hits" ]; then
    echo "hardcoded panel dimensions; use theme::PANEL_W / PANEL_H or DeckGeom:"
    echo "$hits"
    status=1
fi

[ "$status" -eq 0 ] && echo "no raw colours or panel dimensions outside tokens.toml"
exit "$status"
