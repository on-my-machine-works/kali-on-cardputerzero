#!/usr/bin/env python3
"""Parse every tracked Python, JSON, TOML and YAML file, and look for leftovers.

Most of the image's helpers are Python scripts with no .py suffix that only run
on the device, so a syntax error in one is otherwise found at the next weekly
build or by a user. Parsing is cheap, so this checks them all on every push.

Also fails on merge-conflict markers and on committed Python bytecode.

Run from the repository root: python3 -I scripts/ci/check_syntax.py
"""

from __future__ import annotations

import ast
import json
import os
import re
import subprocess
import sys
import tomllib

try:
    import yaml  # python3-yaml; optional locally, installed in CI
except ImportError:  # pragma: no cover
    yaml = None

PY_SHEBANG = re.compile(rb"^#!.*\bpython[0-9.]*\b")
CONFLICT = re.compile(rb"^(<{7}|>{7})( |$)|^={7}$", re.M)
ON_ACTIONS = "GITHUB_ACTIONS" in os.environ


def tracked_files() -> list[str]:
    out = subprocess.run(
        ["git", "ls-files", "-z"], check=True, capture_output=True
    ).stdout
    return [p for p in out.decode().split("\0") if p and os.path.isfile(p)]


def main() -> int:
    errors: list[tuple[str, str]] = []
    counts = {"python": 0, "json": 0, "toml": 0, "yaml": 0}

    for path in tracked_files():
        name = path.lower()
        if "__pycache__/" in path or name.endswith((".pyc", ".pyo")):
            errors.append((path, "is committed Python bytecode"))
            continue

        with open(path, "rb") as fh:
            data = fh.read()
        if b"\0" in data[:8192]:
            continue  # binary asset

        try:
            if name.endswith(".py") or PY_SHEBANG.match(data.split(b"\n", 1)[0]):
                counts["python"] += 1
                ast.parse(data, filename=path)
            elif name.endswith(".json"):
                counts["json"] += 1
                json.loads(data)
            elif name.endswith(".toml"):
                counts["toml"] += 1
                tomllib.loads(data.decode("utf-8"))
            elif name.endswith((".yml", ".yaml")) and yaml is not None:
                counts["yaml"] += 1
                list(yaml.safe_load_all(data))
        except (SyntaxError, ValueError, tomllib.TOMLDecodeError, UnicodeDecodeError) as exc:
            errors.append((path, f"does not parse: {exc}"))
        except Exception as exc:  # yaml.YAMLError and friends
            errors.append((path, f"does not parse: {exc}"))

        if not name.endswith((".md", ".patch", ".diff")) and CONFLICT.search(data):
            errors.append((path, "contains a merge-conflict marker"))

    for path, msg in errors:
        print(f"::error file={path}::{msg}" if ON_ACTIONS else f"[FAIL] {path} {msg}")
    summary = ", ".join(f"{n} {k}" for k, n in counts.items())
    if yaml is None:
        summary += " (YAML skipped: python3-yaml not installed)"
    if errors:
        print(f"[FAIL] {len(errors)} problem(s); parsed {summary}")
        return 1
    print(f"[OK] parsed {summary}; no conflict markers or bytecode")
    return 0


if __name__ == "__main__":
    sys.exit(main())
