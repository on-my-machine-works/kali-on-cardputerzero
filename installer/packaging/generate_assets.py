#!/usr/bin/env python3
"""Generate Store icon (256x256 RGBA), APPLaunch 1:1 icon (72x72 RGBA), and 5 authentic 320x170 PNG screenshots."""

import math
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import zlib

ROOT = Path(__file__).resolve().parent.parent


def _write_png(path: Path, width: int, height: int, channels: int, color_type: int, pixel_bytes: bytes) -> None:
    assert len(pixel_bytes) == width * height * channels
    raw_rows = bytearray()
    stride = width * channels
    for y in range(height):
        raw_rows.append(0)  # Filter type 0 (None)
        raw_rows.extend(pixel_bytes[y * stride:(y + 1) * stride])

    def chunk(tag: bytes, payload: bytes) -> bytes:
        return (
            struct.pack(">I", len(payload))
            + tag
            + payload
            + struct.pack(">I", zlib.crc32(tag + payload) & 0xFFFFFFFF)
        )

    ihdr = struct.pack(">IIBBBBB", width, height, 8, color_type, 0, 0, 0)
    idat = zlib.compress(bytes(raw_rows), 9)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b"")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(png)


def write_png_rgb(path: Path, width: int, height: int, rgb_bytes: bytes) -> None:
    _write_png(path, width, height, 3, 2, rgb_bytes)


def write_png_rgba(path: Path, width: int, height: int, rgba_bytes: bytes) -> None:
    _write_png(path, width, height, 4, 6, rgba_bytes)


def ppm_to_png(ppm_path: Path, png_path: Path) -> tuple[int, int]:
    data = ppm_path.read_bytes()
    idx = 0
    tokens = []
    while len(tokens) < 4:
        while idx < len(data) and data[idx] in b" \t\r\n":
            idx += 1
        if idx < len(data) and data[idx] == ord("#"):
            while idx < len(data) and data[idx] != ord("\n"):
                idx += 1
            continue
        start = idx
        while idx < len(data) and data[idx] not in b" \t\r\n":
            idx += 1
        tokens.append(data[start:idx].decode("ascii"))
    magic, w_s, h_s, maxval_s = tokens
    if magic != "P6" or int(maxval_s) != 255:
        raise ValueError(f"Unsupported PPM header in {ppm_path}")
    idx += 1  # single whitespace after maxval
    w, h = int(w_s), int(h_s)
    rgb = data[idx:idx + w * h * 3]
    write_png_rgb(png_path, w, h, rgb)
    return w, h


def _clamp(v: float, lo: float = 0.0, hi: float = 1.0) -> float:
    return lo if v < lo else (hi if v > hi else v)


def _sd_round_box(px: float, py: float, x0: float, y0: float, x1: float, y1: float, r: float) -> float:
    cx = 0.5 * (x0 + x1)
    cy = 0.5 * (y0 + y1)
    hx = 0.5 * (x1 - x0) - r
    hy = 0.5 * (y1 - y0) - r
    qx = abs(px - cx) - hx
    qy = abs(py - cy) - hy
    return math.hypot(max(qx, 0.0), max(qy, 0.0)) + min(max(qx, qy), 0.0) - r


def _sd_chamfer_rect(
    px: float, py: float, x0: float, y0: float, x1: float, y1: float, r: float, cut_tr: float
) -> float:
    d_box = _sd_round_box(px, py, x0, y0, x1, y1, r)
    d_tr = ((px - (x1 - cut_tr)) - (py - y0)) * 0.7071067811865475
    return max(d_box, d_tr)


def _sd_segment(px: float, py: float, ax: float, ay: float, bx: float, by: float) -> float:
    pax, pay = px - ax, py - ay
    bax, bay = bx - ax, by - ay
    h = _clamp((pax * bax + pay * bay) / (bax * bax + bay * bay), 0.0, 1.0)
    return math.hypot(pax - bax * h, pay - bay * h)


def _sd_polygon(px: float, py: float, pts: list[tuple[float, float]]) -> float:
    n = len(pts)
    d = float("inf")
    s = 1.0
    for i in range(n):
        x0, y0 = pts[i]
        x1, y1 = pts[(i + 1) % n]
        ex, ey = x1 - x0, y1 - y0
        wx, wy = px - x0, py - y0
        h = _clamp((wx * ex + wy * ey) / (ex * ex + ey * ey), 0.0, 1.0)
        bx, by = wx - ex * h, wy - ey * h
        d = min(d, bx * bx + by * by)
        c1, c2, c3 = py >= y0, py < y1, ex * wy > ey * wx
        if (c1 and c2 and c3) or (not c1 and not c2 and not c3):
            s = -s
    return s * math.sqrt(d)


_ARROW_HEAD_72 = [(41.0, 30.0), (55.0, 30.0), (48.0, 38.5)]


def _sample_icon_72(ux: float, uy: float, opaque_bg: bool) -> tuple[int, int, int, int]:
    """Evaluate rectilinear Kali Cyberdeck Installer & Dual-Boot Switcher icon in [0..72]^2.

    In APPLaunch (ui_launch_page.cpp + ui_launch_page_carousel_view.cpp), desktop apps
    enter the carousel through the 80x80 side/far slots (80 - 2*4px border = 72x72) and
    retain that decoded 72x72 buffer when animated into the center slot. Snapping all
    horizontal and vertical edges to exact integers in [0..72] eliminates HomeIconBufferPool
    downscale blur completely (1:1 copy on side cards, single clean pass on center card).
    """
    # 1. Chamfered Cyberdeck Console Monitor: exact integer outer [9..63] x [9..50], inner [14..58] x [14..45]
    if _sd_chamfer_rect(ux, uy, 9.0, 9.0, 63.0, 50.0, 7.0, 9.5) <= 0.0:
        if _sd_chamfer_rect(ux, uy, 14.0, 14.0, 58.0, 45.0, 3.0, 7.5) <= 0.0:
            # Crisp 45-degree `>` prompt
            dc1 = _sd_segment(ux, uy, 20.0, 23.0, 27.5, 30.5) - 2.3
            dc2 = _sd_segment(ux, uy, 27.5, 30.5, 20.0, 38.0) - 2.3
            if min(dc1, dc2) <= 0.0:
                return (80, 226, 255, 255)
            # Exact integer `_` cursor block [30..39] x [35..40]
            if _sd_round_box(ux, uy, 30.0, 35.0, 39.0, 40.0, 1.2) <= 0.0:
                return (80, 226, 255, 255)
            # Exact integer vertical shaft [45.5..50.5] -> [45..51] x [19..32] + 45-deg head
            d_sh = _sd_round_box(ux, uy, 45.5, 19.0, 50.5, 32.0, 1.0)
            d_hd = _sd_polygon(ux, uy, _ARROW_HEAD_72)
            if min(d_sh, d_hd) <= 0.0:
                return (46, 234, 144, 255)
            return (10, 18, 34, 255)
        return (36, 134, 255, 255)

    # 2. Exact integer Dual-Boot OS Switcher split bar underneath: y in [55..62] (7px tall!)
    # Stock Royal Blue [12..34] | 4px gap | Kali Cyber-Emerald [38..60]
    if _sd_round_box(ux, uy, 12.0, 55.0, 34.0, 62.0, 3.0) <= 0.0:
        return (36, 134, 255, 255)
    if _sd_round_box(ux, uy, 38.0, 55.0, 60.0, 62.0, 3.0) <= 0.0:
        return (46, 234, 144, 255)

    return (8, 12, 22, 255) if opaque_bg else (0, 0, 0, 0)


def render_icon_rgba(size: int, opaque_bg: bool, ss: int = 6) -> bytes:
    """Render 6x6 (36-sample/px) premultiplied-alpha supersampled RGBA icon."""
    buf = bytearray(size * size * 4)
    inv_ss = 1.0 / ss
    inv_n = 1.0 / (ss * ss)
    scale = 72.0 / size

    for y in range(size):
        for x in range(size):
            pr = pg = pb = pa = 0.0
            for sy in range(ss):
                uy = (y + (sy + 0.5) * inv_ss) * scale
                for sx in range(ss):
                    ux = (x + (sx + 0.5) * inv_ss) * scale
                    r, g, b, a = _sample_icon_72(ux, uy, opaque_bg)
                    if a:
                        af = a / 255.0
                        pr += r * af
                        pg += g * af
                        pb += b * af
                        pa += af
            pa *= inv_n
            o = (y * size + x) * 4
            if pa <= 1e-6:
                buf[o:o + 4] = b"\x00\x00\x00\x00"
            else:
                inv_pa = inv_n / pa
                buf[o] = int(round(_clamp(pr * inv_pa, 0.0, 255.0)))
                buf[o + 1] = int(round(_clamp(pg * inv_pa, 0.0, 255.0)))
                buf[o + 2] = int(round(_clamp(pb * inv_pa, 0.0, 255.0)))
                buf[o + 3] = int(round(_clamp(pa * 255.0, 0.0, 255.0)))

    return bytes(buf)


def main() -> None:
    installer_bin = ROOT / "src" / "kali-cyberdeck-installer"
    if not installer_bin.is_file():
        raise SystemExit(f"Build {installer_bin} first (`make all`)")

    # 1. Generate 256x256 Store icon and 72x72 1:1 APPLaunch entering-slot icon
    write_png_rgba(ROOT / "packaging" / "kali-cyberdeck-installer_icon.png", 256, 256, render_icon_rgba(256, opaque_bg=True, ss=4))
    write_png_rgba(ROOT / "packaging" / "kali-cyberdeck-installer_100.png", 72, 72, render_icon_rgba(72, opaque_bg=False, ss=6))

    # 2. Render 5 authentic 320x170 screenshots directly from C UI binary
    shots_dir = ROOT / "screenshots"
    shots_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as td:
        cmd = [str(installer_bin), "--dump-screenshots", td]
        if os.uname().machine != "aarch64":
            qemu = shutil.which("qemu-aarch64-static") or shutil.which("qemu-aarch64")
            if qemu and Path("/usr/aarch64-linux-gnu").is_dir():
                cmd = [qemu, "-L", "/usr/aarch64-linux-gnu", *cmd]
        subprocess.run(cmd, check=True)
        for ppm in sorted(Path(td).glob("*.ppm")):
            png_out = shots_dir / (ppm.stem + ".png")
            w, h = ppm_to_png(ppm, png_out)
            if (w, h) != (320, 170):
                raise RuntimeError(f"Unexpected screenshot dimensions {w}x{h} for {png_out}")

    print("Generated 256x256 RGBA Store icon, 72x72 1:1 RGBA APPLaunch icon, and 5x 320x170 PNG screenshots.")


if __name__ == "__main__":
    main()
