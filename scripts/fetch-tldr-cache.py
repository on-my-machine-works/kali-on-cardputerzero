#!/usr/bin/env python3
"""
fetch-tldr-cache.py — Build a slim offline Linux + common `tldr-pages` cache archive
(`tldr-pages/pages.en/{common,linux,LICENSE.md}`) for pre-seeding `/var/cache/tealdeer`.

Works identically on x86_64 and aarch64 build hosts without executing target binaries.
"""

from __future__ import annotations

import io
import os
import sys
import tarfile
import urllib.request
import zipfile

ARCHIVE_URL = "https://github.com/tldr-pages/tldr/releases/latest/download/tldr-pages.en.zip"
KEEP_TOP = {"common", "linux", "LICENSE.md"}


def main() -> int:
    if len(sys.argv) != 2:
        print(f"Usage: {sys.argv[0]} <output.tar.xz>", file=sys.stderr)
        return 2

    out_path = sys.argv[1]
    if os.path.isfile(out_path) and os.path.getsize(out_path) > 100_000:
        return 0

    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    req = urllib.request.Request(ARCHIVE_URL, headers={"User-Agent": "cz-tldr-cache/1.0"})
    with urllib.request.urlopen(req, timeout=60) as resp:
        raw_zip = resp.read()

    part_path = f"{out_path}.part.{os.getpid()}"
    count = 0
    try:
        with zipfile.ZipFile(io.BytesIO(raw_zip)) as zf, tarfile.open(part_path, "w:xz", preset=6) as tf:
            for info in sorted(zf.infolist(), key=lambda i: i.filename):
                if info.is_dir():
                    continue
                rel = info.filename.lstrip("/")
                for pfx in ("pages.en/", "pages/"):
                    if rel.startswith(pfx):
                        rel = rel[len(pfx):]
                        break
                top = rel.split("/", 1)[0]
                if top not in KEEP_TOP:
                    continue
                data = zf.read(info)
                ti = tarfile.TarInfo(name=f"tldr-pages/pages.en/{rel}")
                ti.size = len(data)
                ti.mode = 0o644
                ti.uid = 1000
                ti.gid = 1000
                ti.uname = "kali"
                ti.gname = "kali"
                ti.mtime = 1735689600
                tf.addfile(ti, io.BytesIO(data))
                count += 1
        if count < 1000:
            raise RuntimeError(f"Unexpectedly few tldr pages extracted ({count})")
        os.replace(part_path, out_path)
    except BaseException:
        if os.path.exists(part_path):
            os.unlink(part_path)
        raise

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
