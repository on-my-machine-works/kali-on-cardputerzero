#!/usr/bin/env python3
"""Check that every UI theme in tokens.toml is complete and well formed.

build.rs fills a colour that a `[palette.*]` table leaves out with the Kali Dark
default, and it never looks at a key the default does not have. So a token added
to `[color]` but forgotten in a theme quietly shows the wrong colour on that
theme, and a misspelt key in a theme is silently ignored. Both have the shape of
the "apps draw nothing on some themes" class of bug, so this is a hard gate.

Usage: python3 -I scripts/ci/check_themes.py [path/to/tokens.toml]
"""

from __future__ import annotations

import os
import re
import sys
import tomllib
from pathlib import Path

HEX = re.compile(r"^#[0-9a-fA-F]{6}$")
DEFAULT = Path("shell/crates/flipper-ui/tokens.toml")


def luminance(hex_colour: str) -> float:
    """WCAG relative luminance of a #rrggbb colour."""

    def channel(c: int) -> float:
        v = c / 255
        return v / 12.92 if v <= 0.03928 else ((v + 0.055) / 1.055) ** 2.4

    r, g, b = (int(hex_colour[i : i + 2], 16) for i in (1, 3, 5))
    return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)


def contrast(a: str, b: str) -> float:
    la, lb = sorted((luminance(a), luminance(b)), reverse=True)
    return (la + 0.05) / (lb + 0.05)


def main() -> int:
    path = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT
    doc = tomllib.loads(path.read_text(encoding="utf-8"))
    errors: list[str] = []

    base = doc.get("color", {})
    if not base:
        errors.append(f"{path}: no [color] table")
    for name, value in base.items():
        if not isinstance(value, str) or not HEX.match(value):
            errors.append(f"[color].{name} = {value!r} is not a #rrggbb string")

    themes = {"color (Kali Dark)": base}
    for pname, table in doc.get("palette", {}).items():
        label = f"palette.{pname}"
        if not isinstance(table, dict):
            errors.append(f"[{label}] must be a table")
            continue
        themes[label] = table
        missing = sorted(set(base) - set(table))
        unknown = sorted(set(table) - set(base))
        if missing:
            errors.append(
                f"[{label}] is missing {len(missing)} colour(s) that [color] defines, "
                f"so they fall back to Kali Dark: {', '.join(missing)}"
            )
        if unknown:
            errors.append(
                f"[{label}] has key(s) that [color] does not define, so build.rs "
                f"ignores them (typo?): {', '.join(unknown)}"
            )
        for name, value in table.items():
            if not isinstance(value, str) or not HEX.match(value):
                errors.append(f"[{label}].{name} = {value!r} is not a #rrggbb string")

    # The two inks every screen is drawn with: canvas ("white") and text ("black").
    # If a theme makes them (nearly) the same, every label on it disappears.
    for label, table in themes.items():
        bg, fg = table.get("white"), table.get("black")
        if isinstance(bg, str) and isinstance(fg, str) and HEX.match(bg) and HEX.match(fg):
            ratio = contrast(bg, fg)
            if ratio < 3.0:
                errors.append(
                    f"[{label}] text 'black' {fg} on canvas 'white' {bg} has contrast "
                    f"{ratio:.2f}:1, below 3:1, so text would be hard or impossible to read"
                )

    if errors:
        on_actions = "GITHUB_ACTIONS" in os.environ
        for e in errors:
            print(f"::error file={path}::{e}" if on_actions else f"[FAIL] {e}")
        return 1
    print(f"[OK] {len(themes)} themes in {path} define all {len(base)} colours")
    return 0


if __name__ == "__main__":
    sys.exit(main())
