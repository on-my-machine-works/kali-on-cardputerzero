#!/usr/bin/env python3
"""
configure-kali-launcher.py - Keep M5 CardputerZero APPLaunch stock as a secondary
on-demand launcher on Kali Cyberdeck Edition while providing a crisp 1-click
"Kali Cyberdeck" card to exit APPLaunch and return to czctl:

  1. Remove legacy Kali launcher .desktop entries and icons from older builds
     (leaving M5 built-in apps, ZClaw, AppStore apps, and branding untouched).
  2. Render a crisp 72x72 8-bit RGBA (6x6-SSAA) "Kali Cyberdeck" return icon
     matched 1:1 to APPLaunch's carousel slot buffer geometry.
  3. Install /usr/share/APPLaunch/applications/kali-czctl.desktop ->
     `/usr/bin/cz-ui-mode czctl` and enable it in config.json when absent
     (preserving explicit user `0` overrides unless `--reset` is passed).
"""

import argparse
import json
import math
import os
import pwd
import struct
import sys
import tempfile
import zlib
from pathlib import Path

LEGACY_KALI_DESKTOPS = (
    "kali-wifi.desktop",
    "kali-term80.desktop",
    "kali-zsh.desktop",
    "kali-menu.desktop",
    "kali-btop.desktop",
    "kali-lanscan.desktop",
    "kali-pktsniff.desktop",
    "kali-usbgadget.desktop",
    "kali-pkgs.desktop",
)

LEGACY_KALI_ICONS = (
    "kali_wifi_100.png",
    "kali_term80_100.png",
    "kali_zsh_100.png",
    "kali_menu_100.png",
    "kali_btop_100.png",
    "kali_lanscan_100.png",
    "kali_pktsniff_100.png",
    "kali_usbgadget_100.png",
    "kali_pkgs_100.png",
)

RETURN_DESKTOP = "kali-czctl.desktop"
RETURN_ICON = "kali_czctl_100.png"


def desktop_config_key(filename: str) -> str:
    """Exact match to APPLaunch's desktop_config_key() in desktop_app_loader.cpp."""
    raw = filename.encode("utf-8")
    sanitized = [
        chr(b) if (48 <= b <= 57) or (65 <= b <= 90) or (97 <= b <= 122) else "_"
        for b in raw
    ]
    h = 2166136261
    for b in raw:
        h ^= b
        h = (h * 16777619) & 0xFFFFFFFF
    return f"app_desktop_{''.join(sanitized)}_{h:08x}"


def resolve_user_ugid(root: Path, username: str = "kali") -> tuple[int, int]:
    passwd_file = root / "etc/passwd"
    if passwd_file.is_file():
        for line in passwd_file.read_text(encoding="utf-8", errors="replace").splitlines():
            parts = line.split(":")
            if len(parts) >= 4 and parts[0] == username:
                try:
                    return (int(parts[2]), int(parts[3]))
                except ValueError:
                    break

    if root == Path("/"):
        try:
            pw = pwd.getpwnam(username)
            return (pw.pw_uid, pw.pw_gid)
        except KeyError:
            pass

    home_dir = root / "home" / username
    if home_dir.exists():
        st = home_dir.stat()
        if st.st_uid != 0:
            return (st.st_uid, st.st_gid)

    return (1000, 1000)


def ensure_dir_owned(
    path: Path,
    uid_gid: tuple[int, int] | None,
    *,
    stop_above: Path | None = None,
    chown_fn=os.chown,
    is_root: bool | None = None,
) -> None:
    effective_root = (os.geteuid() == 0) if is_root is None else is_root
    if stop_above is not None and not stop_above.parent.exists():
        stop_above.parent.mkdir(parents=True, exist_ok=True)

    missing: list[Path] = []
    cur = path
    while not cur.exists():
        missing.append(cur)
        if (stop_above is not None and cur == stop_above) or cur.parent == cur:
            break
        cur = cur.parent

    for d in reversed(missing):
        d.mkdir(mode=0o755, exist_ok=True)
        if uid_gid is not None and effective_root:
            chown_fn(d, uid_gid[0], uid_gid[1])


def write_text_atomic(
    path: Path,
    content: str,
    uid_gid: tuple[int, int] | None = None,
    *,
    chown_fn=os.chown,
    is_root: bool | None = None,
) -> None:
    effective_root = (os.geteuid() == 0) if is_root is None else is_root
    fd, tmp_name = tempfile.mkstemp(
        prefix=f".{path.name}.tmp.",
        dir=str(path.parent),
    )
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(content)
            fh.flush()
            os.fsync(fh.fileno())
        os.chmod(tmp_path, 0o644)
        if uid_gid is not None and effective_root:
            chown_fn(tmp_path, uid_gid[0], uid_gid[1])
        os.replace(tmp_path, path)
    except Exception:
        tmp_path.unlink(missing_ok=True)
        raise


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


_RETURN_ARROW_HEAD_72 = [(22.0, 56.5), (30.5, 50.5), (30.5, 62.5)]


def _sample_return_icon_72(ux: float, uy: float) -> tuple[int, int, int, int]:
    """Rectilinear Kali Cyberdeck console + return arrow in [0..72]^2."""
    # Chamfered Kali Electric-Blue Cyberdeck monitor [9..63] x [8..47]
    if _sd_chamfer_rect(ux, uy, 9.0, 8.0, 63.0, 47.0, 7.0, 9.5) <= 0.0:
        if _sd_chamfer_rect(ux, uy, 14.0, 13.0, 58.0, 42.0, 3.0, 7.5) <= 0.0:
            # Crisp `>_` cyberdeck prompt
            dc1 = _sd_segment(ux, uy, 21.0, 21.0, 29.0, 29.0) - 2.4
            dc2 = _sd_segment(ux, uy, 29.0, 29.0, 21.0, 37.0) - 2.4
            if min(dc1, dc2) <= 0.0:
                return (80, 226, 255, 255)
            if _sd_round_box(ux, uy, 33.0, 33.0, 45.0, 38.0, 1.2) <= 0.0:
                return (46, 234, 144, 255)
            return (10, 18, 34, 255)
        return (36, 134, 255, 255)

    # Bottom cyber-emerald "Return to Kali" arrow badge
    d_bar = _sd_round_box(ux, uy, 29.0, 54.0, 52.0, 59.0, 1.5)
    d_riser = _sd_round_box(ux, uy, 47.0, 50.0, 52.0, 59.0, 1.5)
    d_head = _sd_polygon(ux, uy, _RETURN_ARROW_HEAD_72)
    if min(d_bar, d_riser, d_head) <= 0.0:
        return (46, 234, 144, 255)

    return (0, 0, 0, 0)


def write_return_icon_png(out_path: Path, size: int = 72, ss: int = 6) -> None:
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
                    r, g, b, a = _sample_return_icon_72(ux, uy)
                    if a:
                        af = a / 255.0
                        pr += r * af
                        pg += g * af
                        pb += b * af
                        pa += af
            pa *= inv_n
            o = (y * size + x) * 4
            if pa > 1e-6:
                inv_pa = inv_n / pa
                buf[o] = int(round(_clamp(pr * inv_pa, 0.0, 255.0)))
                buf[o + 1] = int(round(_clamp(pg * inv_pa, 0.0, 255.0)))
                buf[o + 2] = int(round(_clamp(pb * inv_pa, 0.0, 255.0)))
                buf[o + 3] = int(round(_clamp(pa * 255.0, 0.0, 255.0)))

    raw_rows = bytearray()
    stride = size * 4
    for y in range(size):
        raw_rows.append(0)
        raw_rows.extend(buf[y * stride : (y + 1) * stride])

    def chunk(tag: bytes, payload: bytes) -> bytes:
        return (
            struct.pack(">I", len(payload))
            + tag
            + payload
            + struct.pack(">I", zlib.crc32(tag + payload) & 0xFFFFFFFF)
        )

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    png = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw_rows), 9))
        + chunk(b"IEND", b"")
    )
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(png)


def clean_tsv(tsv_path: Path, apps_dir: Path) -> None:
    """Keep preinstalled-desktop-apps.tsv free of legacy Kali rows while preserving stock ZClaw."""
    legacy_set = set(LEGACY_KALI_DESKTOPS) | {RETURN_DESKTOP}
    kept_lines = ["# filename\tName\tIcon\tExec\tTerminal\tSysplause"]
    has_zclaw_row = False

    if tsv_path.exists():
        for line in tsv_path.read_text(encoding="utf-8", errors="replace").splitlines():
            s = line.strip()
            if not s or s.startswith("#"):
                continue
            fname = s.split("\t", 1)[0]
            if fname in legacy_set:
                continue
            if fname == "zclaw.desktop":
                has_zclaw_row = True
            kept_lines.append(line)

    if not has_zclaw_row and (apps_dir / "zclaw.desktop").exists():
        kept_lines.append(
            "zclaw.desktop\tZClaw\tshare/images/claw_100.png\t/usr/share/APPLaunch/bin/ZClaw\tfalse\ttrue"
        )

    if tsv_path.exists() or len(kept_lines) > 1:
        tsv_path.write_text("\n".join(kept_lines) + "\n", encoding="utf-8")


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Configure stock M5 APPLaunch with the Kali Cyberdeck return card."
    )
    parser.add_argument("root_pos", nargs="?", default=None, help="Target root directory (default: /)")
    parser.add_argument("--root", dest="root_opt", default=None, help="Target root directory")
    parser.add_argument(
        "--reset",
        action="store_true",
        help="Reset Kali Cyberdeck return card visibility to enabled",
    )
    return parser.parse_args(argv)


def configure_launcher(
    root: Path,
    *,
    reset: bool = False,
    chown_fn=os.chown,
    is_root: bool | None = None,
) -> int:
    root = root.resolve()
    applaunch_dir = root / "usr/share/APPLaunch"
    apps_dir = applaunch_dir / "applications"
    imgs_dir = applaunch_dir / "share/images"
    tsv_path = applaunch_dir / "preinstalled-desktop-apps.tsv"

    apps_dir.mkdir(parents=True, exist_ok=True)
    imgs_dir.mkdir(parents=True, exist_ok=True)

    # 1. Remove legacy Kali launcher .desktop files and icons
    for old_dt in LEGACY_KALI_DESKTOPS:
        (apps_dir / old_dt).unlink(missing_ok=True)
    for old_ic in LEGACY_KALI_ICONS:
        (imgs_dir / old_ic).unlink(missing_ok=True)

    clean_tsv(tsv_path, apps_dir)

    # 2. Write crisp 72x72 RGBA icon + single "Kali Cyberdeck" return .desktop card
    write_return_icon_png(imgs_dir / RETURN_ICON)
    dpath = apps_dir / RETURN_DESKTOP
    dpath.write_text(
        "[Desktop Entry]\n"
        "Name=Kali Cyberdeck\n"
        "Comment=Exit M5 Launcher and return to Kali Cyberdeck Shell\n"
        "Exec=/usr/bin/cz-ui-mode czctl\n"
        "Terminal=false\n"
        "Sysplause=true\n"
        f"Icon=share/images/{RETURN_ICON}\n"
        "Type=Application\n",
        encoding="utf-8",
    )
    os.chmod(dpath, 0o644)

    # 2b. Migrate Dual-Boot's Original OS card: its old name and the removed kali_menu_100.png
    boot_stock_dt = apps_dir / "kali-boot-stock.desktop"
    if boot_stock_dt.exists():
        btxt = boot_stock_dt.read_text(encoding="utf-8", errors="replace")
        new_txt = btxt.replace("kali_menu_100.png", RETURN_ICON)
        new_txt = new_txt.replace("Name=Stock CP0 OS\n", "Name=Original OS\n").replace(
            "Comment=Reboot into Stock CardputerZero OS\n",
            "Comment=Reboot into the OS installed before Kali\n",
        )
        if new_txt != btxt:
            boot_stock_dt.write_text(new_txt, encoding="utf-8")

    legacy_keys = {desktop_config_key(fn) for fn in LEGACY_KALI_DESKTOPS}
    return_key = desktop_config_key(RETURN_DESKTOP)
    zclaw_key = desktop_config_key("zclaw.desktop")
    kali_ugid = resolve_user_ugid(root, "kali")

    targets: tuple[tuple[Path, tuple[int, int] | None, Path | None], ...] = (
        (root / "home/kali/.config/cardputerzero", kali_ugid, root / "home/kali"),
        (root / "etc/skel/.config/cardputerzero", None, None),
    )

    for cfg_dir, uid_gid, stop_above in targets:
        ensure_dir_owned(
            cfg_dir,
            uid_gid,
            stop_above=stop_above,
            chown_fn=chown_fn,
            is_root=is_root,
        )
        cfg_file = cfg_dir / "config.json"
        existing = {}
        if cfg_file.exists():
            try:
                loaded = json.loads(cfg_file.read_text(encoding="utf-8"))
                if isinstance(loaded, dict):
                    existing = loaded
            except Exception:
                existing = {}

        had_legacy = any(k in existing for k in legacy_keys)
        cleaned = {k: v for k, v in existing.items() if k not in legacy_keys}

        # If migrating from an earlier modded Kali config that force-hid M5 built-ins, re-enable them
        if had_legacy:
            for builtin_key in ("app_Game", "app_Math", "app_Python", "app_Tank"):
                if cleaned.get(builtin_key) == 0:
                    cleaned[builtin_key] = 1

        if reset or return_key not in cleaned:
            cleaned[return_key] = 1
        if (apps_dir / "zclaw.desktop").exists() and zclaw_key not in cleaned:
            cleaned[zclaw_key] = 1

        write_text_atomic(
            cfg_file,
            json.dumps(cleaned, indent=2, sort_keys=True) + "\n",
            uid_gid=uid_gid,
            chown_fn=chown_fn,
            is_root=is_root,
        )

    print("[OK] Configured stock M5 APPLaunch + Kali Cyberdeck return card (kali-czctl.desktop)")
    return 0


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    raw_root = args.root_opt if args.root_opt is not None else (args.root_pos if args.root_pos is not None else "/")
    return configure_launcher(Path(raw_root), reset=args.reset)


if __name__ == "__main__":
    raise SystemExit(main())
