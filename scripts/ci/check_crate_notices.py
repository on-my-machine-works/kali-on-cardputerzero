#!/usr/bin/env python3
"""Fail when THIRD-PARTY-LICENSES.md does not match the crates resolved for the binaries."""

import pathlib
import re
import subprocess
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[2]
TARGET = "aarch64-unknown-linux-gnu"
# Keep in step with scripts/build-cz-shell.sh and shell/scripts/gen-third-party-licenses.sh.
WORKSPACES = {
    "shell": (
        ROOT / "shell",
        "flipctl/device,flipctl/slint,flipctl/remote,flipctl/wayland",
        r"^  \* (\S+) (\d\S*) \(",
        True,
    ),
    "deck": (
        ROOT / "deck",
        "",
        r"^  \* (\S+) (\d\S*) \(",
        True,
    ),
    "unleashed": (
        ROOT / "emulation/cz-unleashed",
        "",
        r"^- `(\S+) (\d\S*)`:",
        False,
    ),
}


def rustc_host():
    out = subprocess.run(
        ["rustc", "-vV"], check=True, text=True, stdout=subprocess.PIPE
    ).stdout
    for line in out.splitlines():
        if line.startswith("host: "):
            return line.split(": ", 1)[1].strip()
    return ""


def cargo_tree(ws_dir, features, edges, include_local):
    cmd = [
        "cargo",
        "tree",
        "--locked",
        "--workspace",
        "--target",
        TARGET,
        "-e",
        edges,
        "--prefix",
        "none",
        "--format",
        "{p}",
    ]
    if features:
        cmd += ["--features", features]
    out = subprocess.run(
        cmd, cwd=ws_dir, check=True, text=True, stdout=subprocess.PIPE
    ).stdout
    crates = set()
    for line in out.splitlines():
        if not line:
            continue
        if not include_local and " (/" in line:
            continue
        crates.add(tuple(line.replace(" v", " ", 1).split()[:2]))
    return crates


def lockfile_crates(ws_dir):
    data = tomllib.loads((ws_dir / "Cargo.lock").read_text(encoding="utf-8"))
    return {(p["name"], p["version"]) for p in data.get("package", ())}


def listed(ws_dir, pattern):
    text = (ws_dir / "THIRD-PARTY-LICENSES.md").read_text(encoding="utf-8")
    return set(re.findall(pattern, text, re.M))


def main():
    names = ["unleashed" if a == "emulation/cz-unleashed" else a for a in sys.argv[1:]]
    names = names or list(WORKSPACES)
    if set(names) - set(WORKSPACES):
        sys.exit(f"choose from: {' '.join(WORKSPACES)}")
    host = rustc_host()
    exact_host = host == TARGET
    bad = False
    for name in names:
        ws_dir, features, pattern, include_local = WORKSPACES[name]
        rel = ws_dir.relative_to(ROOT) / "THIRD-PARTY-LICENSES.md"
        have = listed(ws_dir, pattern)
        if exact_host:
            # Cargo resolves build scripts and proc-macros for the host target.
            # On aarch64-unknown-linux-gnu that matches cargo-about's target filter 1:1.
            want = cargo_tree(ws_dir, features, "normal,build", include_local)
            missing = want - have
            unused = have - want
        else:
            # On x86_64, macOS, or Windows hosts, `-e normal,no-proc-macro` checks every
            # runtime crate linked into the ARM64 binary without pulling in host-only
            # proc-macro or build crates (such as raw-cpuid or objc2-*).
            want = cargo_tree(ws_dir, features, "normal,no-proc-macro", include_local)
            missing = want - have
            unused = have - lockfile_crates(ws_dir)
        for label, crates in (("not listed", missing), ("listed, but not used", unused)):
            for crate in sorted(crates):
                print(f"{rel}: {label}: {' '.join(crate)}")
                bad = True
        mode = "normal+build" if exact_host else f"runtime ({host} host; CI checks build crates)"
        print(f"{name}: {len(want)} {mode} crates checked, {len(have)} in {rel}")
    if bad:
        sys.exit("Run shell/scripts/gen-third-party-licenses.sh, and commit the result.")


if __name__ == "__main__":
    main()
