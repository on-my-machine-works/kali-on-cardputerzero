#!/usr/bin/env python3
"""Generate THIRD-PARTY-LICENSES.md for cz-unleashed-panel (aarch64-unknown-linux-gnu).

Resolves the exact Linux arm64 dependency graph via `cargo metadata`, checks that
every linked crate uses an approved permissive license, collects each crate's
copyright notices and full license text, and includes the CC-BY-SA-3.0 notice for
the embedded HaxrCorp 4090 (FlipCTL) glyph table in `src/assets.rs`.
"""

import json
import pathlib
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parents[1]
REPO_ROOT = HERE.parents[1]
OUT_PATH = HERE / "THIRD-PARTY-LICENSES.md"

APPROVED = {
    "MIT",
    "MIT OR Apache-2.0",
    "MIT/Apache-2.0",
    "Apache-2.0 OR MIT",
    "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
    "0BSD OR MIT OR Apache-2.0",
    "Unlicense OR MIT",
    "MIT OR Zlib OR Apache-2.0",
    "Zlib",
    "(MIT OR Apache-2.0) AND Unicode-3.0",
}


def find_license_files(crate_dir: pathlib.Path) -> list[tuple[str, str]]:
    found = []
    for p in sorted(crate_dir.iterdir()):
        if p.is_file() and any(
            p.name.upper().startswith(prefix)
            for prefix in ("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "UNLICENSE")
        ):
            txt = p.read_text(encoding="utf-8", errors="replace").strip()
            if txt:
                found.append((p.name, txt))
    return found


def active_crates() -> set[tuple[str, str]]:
    out = subprocess.check_output(
        [
            "cargo",
            "tree",
            "--locked",
            "--offline",
            "--target",
            "aarch64-unknown-linux-gnu",
            "-e",
            "normal,build",
            "--prefix",
            "none",
            "--format",
            "{p}",
        ],
        cwd=HERE,
        text=True,
    )
    return {
        tuple(line.replace(" v", " ", 1).split()[:2])
        for line in out.splitlines()
        if line
    }


def main() -> int:
    raw = subprocess.check_output(
        [
            "cargo",
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--offline",
            "--filter-platform",
            "aarch64-unknown-linux-gnu",
        ],
        cwd=HERE,
        text=True,
    )
    meta = json.loads(raw)
    active = active_crates()

    third_party = []
    for p in meta["packages"]:
        if p["name"] == "cz-unleashed-panel":
            continue
        if (p["name"], p["version"]) not in active:
            continue
        lic = p.get("license") or "UNKNOWN"
        if lic not in APPROVED:
            print(
                f"ERROR: Unapproved license {lic!r} on {p['name']} {p['version']}",
                file=sys.stderr,
            )
            return 1
        manifest_dir = pathlib.Path(p["manifest_path"]).parent
        lic_files = find_license_files(manifest_dir)
        third_party.append((p["name"], p["version"], lic, p.get("repository") or "", lic_files))

    third_party.sort(key=lambda x: (x[0], x[1]))

    # Deduplicate identical license texts while mapping which crates use each text
    texts_to_crates: dict[str, list[str]] = {}
    crates_without_file: list[tuple[str, str, str, str]] = []
    for name, ver, lic, repo, lic_files in third_party:
        label = f"{name} {ver}" + (f" ({repo})" if repo else "") + f" [{lic}]"
        if not lic_files:
            crates_without_file.append((name, ver, lic, repo))
        else:
            for fname, txt in lic_files:
                texts_to_crates.setdefault(txt, []).append(f"{label} — `{fname}`")

    font_lic_path = (
        REPO_ROOT / "shell/third_party/flipctl-fonts/HaxrCorp4090-FlipCTL/LICENSE"
    )
    font_lic_txt = (
        font_lic_path.read_text(encoding="utf-8").strip()
        if font_lic_path.is_file()
        else "Creative Commons Attribution-ShareAlike 3.0 Unported (CC-BY-SA-3.0)\n"
        "https://creativecommons.org/licenses/by-sa/3.0/"
    )

    out = []
    out.append("# Third-Party Licenses (`cz-unleashed-panel`)\n")
    out.append(
        "`/usr/lib/cz-unleashed/panel` is compiled from MIT-licensed Rust source in "
        "`emulation/cz-unleashed/` and statically links the permissive Rust crates "
        f"listed below ({len(third_party)} crates resolved for `aarch64-unknown-linux-gnu`). "
        "It runs as a separate process from `/usr/lib/cz-unleashed/qemu-system-arm` "
        "(whose `GPL-2.0`, `LGPL-2.1`, `BSD-3-Clause`, and `BSD-2-Clause` notices ship "
        "in the sibling files in `/usr/share/doc/cz-unleashed/`).\n"
    )

    out.append("## Embedded Pixel Font (`HaxrCorp 4090 FlipCTL` — `CC-BY-SA-3.0`)\n")
    out.append(
        "`src/assets.rs` embeds the `HaxrCorp 4090 (FlipCTL)` bitmap glyph table, "
        "adapted by Flipper Devices from `HaxrCorp 4089` by `sahwar` "
        "(https://fontstruct.com/fontstructions/show/192981/haxrcorp_4089) under "
        "`CC-BY-SA-3.0`:\n"
    )
    out.append("```text\n" + font_lic_txt + "\n```\n")

    out.append("## Linked Rust Crates Summary\n")
    for name, ver, lic, repo, _ in third_party:
        repo_part = f" — {repo}" if repo else ""
        out.append(f"- `{name} {ver}`: `{lic}`{repo_part}")
    out.append("")

    if crates_without_file:
        out.append(
            "Crates declaring standard SPDX identifiers without a separate license file in package root "
            "(covered by the full MIT / Apache-2.0 texts below):"
        )
        for name, ver, lic, repo in crates_without_file:
            out.append(f"- `{name} {ver}` (`{lic}`)")
        out.append("")

    out.append("## Full Crate Copyright and License Notices\n")
    for idx, (txt, users) in enumerate(texts_to_crates.items(), 1):
        out.append(f"### Notice Group {idx}\n")
        out.append("Applies to:")
        for u in users:
            out.append(f"- {u}")
        out.append("\n```text\n" + txt + "\n```\n")

    OUT_PATH.write_text("\n".join(out), encoding="utf-8")
    print(
        f"Wrote {OUT_PATH} ({len(third_party)} crates, {len(texts_to_crates)} unique license texts, {OUT_PATH.stat().st_size // 1024} KiB)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
