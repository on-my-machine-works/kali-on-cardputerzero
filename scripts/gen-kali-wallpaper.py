#!/usr/bin/env python3
"""Generate Kali Cyberdeck Sway wallpaper & lightweight browser start page."""
import os
import struct
import sys
import zlib

WALLPAPER_OUT = "/usr/share/czctl/assets/kali-sway-wallpaper.png"
STARTPAGE_OUT = "/usr/share/czctl/assets/startpage.html"

STARTPAGE_HTML = """<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Kali Cyberdeck — Local Hub</title>
<style>
  body { background: #0b0f17; color: #e3eaf4; font-family: sans-serif; margin: 32px; }
  h1 { color: #4ea1ff; margin-bottom: 4px; font-size: 22px; }
  p.sub { color: #8b9bb4; margin-top: 0; font-size: 13px; }
  .grid { margin-top: 20px; }
  .card { background: #131b29; border: 1px solid #263650; padding: 12px 16px; margin-bottom: 12px; }
  .card a { color: #63a4ff; font-weight: bold; text-decoration: none; font-size: 15px; }
  .card div { color: #9aa5b8; font-size: 12px; margin-top: 4px; }
  table { border-collapse: collapse; width: 100%; margin-top: 12px; font-size: 13px; }
  td, th { border: 1px solid #24324a; padding: 6px 10px; text-align: left; }
  th { background: #162236; color: #7cf0dc; }
  code { color: #5ad786; }
</style>
</head>
<body>
  <h1>Kali Linux Cyberdeck Edition</h1>
  <p class="sub">M5Stack CardputerZero &bull; Sway Wayland Desktop (512 MB Tuned)</p>

  <div class="grid">
    <div class="card">
      <a href="http://127.0.0.1:8899/">Cardputer Web KVM (:8899)</a>
      <div>Live 320x170 LCD stream &amp; remote control portal (enable in Network &rarr; Web KVM)</div>
    </div>
    <div class="card">
      <a href="http://127.0.0.1:2501/">Kismet Wireless UI (:2501)</a>
      <div>Local wireless recon dashboard when <code>kismet</code> service/capture is running</div>
    </div>
    <div class="card">
      <a href="https://www.kali.org/docs/">Kali Linux Documentation</a>
      <div>Official Kali tools &amp; documentation reference (requires internet)</div>
    </div>
  </div>

  <h2 style="color:#dce3ee;font-size:16px;margin-top:24px;">Keyboard Shortcuts (Cardputer <code>Opt</code> = <code>Alt</code> / USB <code>Super</code>)</h2>
  <table>
    <tr><th>Shortcut</th><th>Action</th></tr>
    <tr><td><code>Opt + Enter</code></td><td>Open Terminal (<code>foot</code>)</td></tr>
    <tr><td><code>Opt + Space</code></td><td>Open Application Launcher (<code>fuzzel</code>)</td></tr>
    <tr><td><code>Fn + H</code> (<code>[HELP]</code>) / <code>Opt + /</code></td><td>Open Interactive Kali Tiling Guide</td></tr>
    <tr><td><code>Opt + Arrows</code> / <code>Opt + Tab</code></td><td>Switch focus between tiled windows</td></tr>
    <tr><td><code>Opt + Shift + Arrows</code></td><td>Swap / move focused window</td></tr>
    <tr><td><code>Opt + T</code> / <code>Opt + E</code></td><td>Tabbed mode / Split side-by-side mode</td></tr>
    <tr><td><code>Opt + Shift + F</code></td><td>Toggle Fullscreen</td></tr>
    <tr><td><code>Opt + 1..5</code></td><td>Switch Workspace 1..5 (<code>Opt + Shift + 1..5</code> moves window)</td></tr>
    <tr><td><code>Opt + Shift + Q</code></td><td>Close focused window</td></tr>
    <tr><td><code>Ctrl + Opt</code> (in 1.9" Input Mode)</td><td>Toggle Cardputer D-pad between Keyboard &amp; Mouse Trackpad</td></tr>
  </table>
</body>
</html>
"""


def write_cairo_wallpaper(path: str, w: int = 1280, h: int = 720) -> bool:
    try:
        import cairo
    except ImportError:
        return False

    surf = cairo.ImageSurface(cairo.FORMAT_ARGB32, w, h)
    ctx = cairo.Context(surf)

    # Deep cyberdeck dark gradient background
    grad = cairo.LinearGradient(0, 0, w, h)
    grad.add_color_stop_rgb(0.0, 0.039, 0.055, 0.090)
    grad.add_color_stop_rgb(0.55, 0.055, 0.082, 0.137)
    grad.add_color_stop_rgb(1.0, 0.035, 0.051, 0.082)
    ctx.set_source(grad)
    ctx.paint()

    # Subtle Kali blue glow
    glow = cairo.RadialGradient(w * 0.28, h * 0.42, 20, w * 0.28, h * 0.42, w * 0.48)
    glow.add_color_stop_rgba(0.0, 0.21, 0.48, 0.94, 0.16)
    glow.add_color_stop_rgba(1.0, 0.05, 0.08, 0.14, 0.0)
    ctx.set_source(glow)
    ctx.paint()

    # Blueprint grid
    ctx.set_source_rgba(0.22, 0.36, 0.58, 0.09)
    ctx.set_line_width(1.0)
    for x in range(0, w, 40):
        ctx.move_to(x + 0.5, 0)
        ctx.line_to(x + 0.5, h)
    for y in range(0, h, 40):
        ctx.move_to(0, y + 0.5)
        ctx.line_to(w, y + 0.5)
    ctx.stroke()

    # Left-side Cyberdeck title watermark
    ctx.select_font_face("DejaVu Sans Mono", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_BOLD)
    ctx.set_font_size(28)
    ctx.set_source_rgba(0.31, 0.63, 1.0, 0.85)
    ctx.move_to(56, h - 110)
    ctx.show_text("KALI LINUX // CYBERDECK EDITION")

    ctx.select_font_face("DejaVu Sans Mono", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_NORMAL)
    ctx.set_font_size(14)
    ctx.set_source_rgba(0.62, 0.71, 0.84, 0.72)
    ctx.move_to(56, h - 82)
    ctx.show_text("M5Stack CardputerZero  •  Sway Wayland Desktop  •  Use 1.9\" Quick Panel or Keyboard")

    # Bottom-right beginner cheat-sheet card
    cw, ch = 430, 214
    cx, cy = w - cw - 36, h - ch - 36
    ctx.set_source_rgba(0.055, 0.082, 0.133, 0.88)
    ctx.rectangle(cx, cy, cw, ch)
    ctx.fill()
    ctx.set_source_rgba(0.21, 0.48, 0.94, 0.65)
    ctx.set_line_width(1.5)
    ctx.rectangle(cx, cy, cw, ch)
    ctx.stroke()

    ctx.select_font_face("DejaVu Sans Mono", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_BOLD)
    ctx.set_font_size(13)
    ctx.set_source_rgba(0.49, 0.94, 0.86, 0.95)
    ctx.move_to(cx + 16, cy + 26)
    ctx.show_text("QUICK SHORTCUTS  (Cardputer Opt = Alt)")

    rows = [
        ("Opt + Enter", "Open Terminal (foot)"),
        ("Opt + Space", "App Launcher (fuzzel)"),
        ("Fn + H / Opt + /", "Interactive Tiling Guide"),
        ("Opt + Arrows", "Switch Window Focus"),
        ("Opt + T / E", "Tabbed / Split Layout"),
        ("Opt + 1..5", "Switch Workspace 1..5"),
        ("Opt + Shift + Q", "Close Focused Window"),
    ]
    ctx.select_font_face("DejaVu Sans Mono", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_NORMAL)
    ctx.set_font_size(12)
    y = cy + 50
    for key, desc in rows:
        ctx.set_source_rgba(0.39, 0.65, 1.0, 0.95)
        ctx.move_to(cx + 16, y)
        ctx.show_text(key)
        ctx.set_source_rgba(0.84, 0.88, 0.94, 0.88)
        ctx.move_to(cx + 166, y)
        ctx.show_text(desc)
        y += 22

    surf.write_to_png(path)
    return True


def write_pillow_wallpaper(path: str, w: int = 1280, h: int = 720) -> bool:
    try:
        from PIL import Image, ImageDraw, ImageFont
    except ImportError:
        return False

    img = Image.new("RGB", (w, h), (11, 15, 23))
    draw = ImageDraw.Draw(img, "RGBA")

    # Vertical gradient + blueprint grid
    for y in range(h):
        t = y / max(h - 1, 1)
        r = int(10 + 4 * (1.0 - abs(2.0 * t - 1.0)))
        g = int(14 + 7 * (1.0 - abs(2.0 * t - 1.0)))
        b = int(23 + 12 * (1.0 - abs(2.0 * t - 1.0)))
        draw.line([(0, y), (w - 1, y)], fill=(r, g, b, 255))
    for x in range(0, w, 40):
        draw.line([(x, 0), (x, h - 1)], fill=(56, 92, 148, 24))
    for y in range(0, h, 40):
        draw.line([(0, y), (w - 1, y)], fill=(56, 92, 148, 24))

    bold_p = "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf"
    reg_p = "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"
    f_title = ImageFont.truetype(bold_p, 26) if os.path.isfile(bold_p) else ImageFont.load_default()
    f_sub = ImageFont.truetype(reg_p, 14) if os.path.isfile(reg_p) else ImageFont.load_default()
    f_hdr = ImageFont.truetype(bold_p, 13) if os.path.isfile(bold_p) else ImageFont.load_default()
    f_row = ImageFont.truetype(reg_p, 12) if os.path.isfile(reg_p) else ImageFont.load_default()

    draw.text((56, h - 120), "KALI LINUX // CYBERDECK EDITION", fill=(79, 161, 255, 220), font=f_title)
    draw.text(
        (56, h - 84),
        "M5Stack CardputerZero  •  Sway Wayland Desktop  •  Use 1.9\" Quick Panel or Keyboard",
        fill=(158, 181, 214, 185),
        font=f_sub,
    )

    cw, ch = 430, 214
    cx, cy = w - cw - 36, h - ch - 36
    draw.rectangle([cx, cy, cx + cw, cy + ch], fill=(14, 21, 34, 225), outline=(54, 123, 240, 170), width=2)
    draw.text((cx + 16, cy + 14), "QUICK SHORTCUTS  (Cardputer Opt = Alt)", fill=(125, 240, 220, 242), font=f_hdr)

    rows = [
        ("Opt + Enter", "Open Terminal (foot)"),
        ("Opt + Space", "App Launcher (fuzzel)"),
        ("Fn + H / Opt + /", "Interactive Tiling Guide"),
        ("Opt + Arrows", "Switch Window Focus"),
        ("Opt + T / E", "Tabbed / Split Layout"),
        ("Opt + 1..5", "Switch Workspace 1..5"),
        ("Opt + Shift + Q", "Close Focused Window"),
    ]
    ry = cy + 38
    for key, desc in rows:
        draw.text((cx + 16, ry), key, fill=(99, 166, 255, 242), font=f_row)
        draw.text((cx + 166, ry), desc, fill=(214, 224, 240, 225), font=f_row)
        ry += 22

    img.save(path, format="PNG", optimize=True)
    return True


def write_fallback_png(path: str, w: int = 640, h: int = 360) -> None:
    raw = bytearray()
    for y in range(h):
        raw.append(0)
        for x in range(w):
            grid = (x % 32 == 0) or (y % 32 == 0)
            r = 18 if grid else 11
            g = 28 if grid else 15
            b = 44 if grid else 23
            raw.extend((r, g, b))

    def chunk(tag: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(png)


def main() -> None:
    wp = sys.argv[1] if len(sys.argv) > 1 else WALLPAPER_OUT
    sp = sys.argv[2] if len(sys.argv) > 2 else STARTPAGE_OUT
    os.makedirs(os.path.dirname(wp), exist_ok=True)
    os.makedirs(os.path.dirname(sp), exist_ok=True)
    if not write_cairo_wallpaper(wp) and not write_pillow_wallpaper(wp):
        write_fallback_png(wp)
    with open(sp, "w", encoding="utf-8") as f:
        f.write(STARTPAGE_HTML)


if __name__ == "__main__":
    main()
