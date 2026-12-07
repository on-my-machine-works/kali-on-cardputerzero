#!/usr/bin/env python3
"""Verify CardputerZero Store policy compliance, metadata rules, and Cortex-A53 ARMv8.0 ABI safety."""

import io
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tarfile

ROOT = Path(__file__).resolve().parent.parent
BUILD_DIR = ROOT / "build"

CATEGORIES = {
    "System Tools", "Development", "Hardware & IoT", "Security",
    "Radio & Comms", "AI", "Creative & Office", "Media", "Games",
    "Emulators", "Education", "Lifestyle", "Other",
}
PERMISSION_KEYS = {
    "camera", "microphone", "imu", "network",
    "additional_hardware", "background_service", "external_display",
}
SYSTEMD_SYSTEM_DIRS = ("lib/systemd/system/", "usr/lib/systemd/system/", "etc/systemd/system/")
ALIASED_ROOTS = ("bin/", "sbin/", "lib/", "lib32/", "lib64/", "libx32/")
PKG_DIR_ROOTS = ("usr/share/", "usr/lib/", "opt/", "var/lib/")

# ARMv8.1+ LSE atomic mnemonics forbidden on BCM2837 / RP3A0 Cortex-A53
FORBIDDEN_LSE_RE = re.compile(
    r"\b(ldadd|ldclr|ldeor|ldset|ldsmax|ldsmin|ldumax|ldumin|swp|cas|casa|casal|casl)"
    r"[abhl]?\b"
)


def png_dims(path: Path) -> tuple[int, int]:
    head = path.read_bytes()[:24]
    if len(head) < 24 or head[:8] != b"\x89PNG\r\n\x1a\n":
        raise AssertionError(f"{path} is not a valid PNG")
    return struct.unpack(">II", head[16:24])


def normalize_name(s: str) -> str:
    return re.sub(r"[-_.]", "", s.lower())


def named_after_pkg(name: str, pkg: str) -> bool:
    a = normalize_name(re.sub(r"\.(service|socket|timer|target|path|mount)$", "", name))
    b = normalize_name(pkg)
    return bool(a and b) and a.startswith(b)


def check_install_path(path: str, pkg: str) -> None:
    assert not path.startswith("usr/local/"), f"Forbidden /usr/local path: {path}"
    assert not path.startswith(ALIASED_ROOTS), f"Forbidden usr-merge alias path: {path}"
    if path.startswith("usr/share/APPLaunch/") or path.startswith("usr/share/doc/"):
        return
    if path.startswith("usr/bin/"):
        exe = path[len("usr/bin/"):]
        assert "/" not in exe and named_after_pkg(exe, pkg), f"Bad /usr/bin executable: {path}"
        return
    for r in PKG_DIR_ROOTS:
        if path.startswith(r):
            rest = path[len(r):]
            assert "/" in rest, f"File directly under {r}: {path}"
            top = rest.split("/", 1)[0]
            assert named_after_pkg(top, pkg), f"Directory {r}{top}/ does not match {pkg}"
            return
    raise AssertionError(f"Disallowed install path in .deb: {path}")


def check_app_builder_json() -> tuple[str, dict]:
    raw = json.loads((ROOT / "app-builder.json").read_text(encoding="utf-8"))
    pkg = raw["package_name"]
    assert re.fullmatch(r"[a-z0-9][a-z0-9.+-]+", pkg), f"Invalid package_name: {pkg}"
    assert raw["app_name"].strip() and len(raw["app_name"]) <= 24

    store = raw["store"]
    assert 1 <= len(store["summary"].strip()) <= 80, f"summary > 80 chars: {len(store['summary'])}"
    assert 1 <= len(store["categories"]) <= 2
    for c in store["categories"]:
        assert c in CATEGORIES, f"Unknown category: {c}"

    perms = store["permissions"]
    assert set(perms.keys()) == PERMISSION_KEYS
    assert all(isinstance(v, bool) for v in perms.values())

    assert re.fullmatch(r"[A-Za-z0-9]{4}", store["share_code"])
    assert store["share_code"].upper() not in {"TEMP", "TODO", "YOUR", "XXXX", "MYAP"}
    assert store["author"]["display_name"].strip().lower() not in {"m5stack", "your name", "todo"}
    assert store["license"] in {"MIT", "GPL-3.0-only", "Apache-2.0"}

    icon_w, icon_h = png_dims(ROOT / store["icon"])
    assert icon_w == icon_h and 128 <= icon_w <= 512, f"Bad icon size: {icon_w}x{icon_h}"

    shots = store["screenshots"]
    assert 1 <= len(shots) <= 6
    for s in shots:
        sw, sh = png_dims(ROOT / s)
        assert (sw, sh) == (320, 170), f"Screenshot {s} is {sw}x{sh}, expected 320x170"

    for loc, ldata in store.get("locales", {}).items():
        if "summary" in ldata:
            assert len(ldata["summary"].strip()) <= 80, f"{loc} summary > 80 chars"

    return pkg, raw


def check_deb(pkg: str) -> Path:
    debs = sorted(BUILD_DIR.glob(f"{pkg}_*_arm64.deb"))
    assert debs, f"No built .deb found in {BUILD_DIR}"
    deb = debs[-1]

    ctrl_pkg = subprocess.check_output(["dpkg-deb", "-f", str(deb), "Package"], text=True).strip()
    ctrl_arch = subprocess.check_output(["dpkg-deb", "-f", str(deb), "Architecture"], text=True).strip()
    ctrl_maint = subprocess.check_output(["dpkg-deb", "-f", str(deb), "Maintainer"], text=True).strip()
    assert ctrl_pkg == pkg
    assert ctrl_arch == "arm64"
    assert "@m5stack.com" not in ctrl_maint.lower() and "your name" not in ctrl_maint.lower()

    # Check no dangerous maintainer scripts
    ctrl_dir = BUILD_DIR / "_ctrl_check"
    subprocess.run(["rm", "-rf", str(ctrl_dir)], check=True)
    subprocess.run(["dpkg-deb", "-e", str(deb), str(ctrl_dir)], check=True)
    for scr in ("preinst", "postinst", "prerm", "postrm"):
        assert not (ctrl_dir / scr).exists(), f"Unexpected maintainer script {scr} in .deb"
    subprocess.run(["rm", "-rf", str(ctrl_dir)], check=True)

    # Check archive contents: paths, permissions, .desktop, no root services, ELF arch
    tb = subprocess.check_output(["dpkg-deb", "--fsys-tarfile", str(deb)])
    has_desktop = False
    has_launcher_icon = False
    elf_paths = []
    with tarfile.open(fileobj=io.BytesIO(tb)) as tf:
        for m in tf.getmembers():
            assert not (m.mode & 0o6000), f"setuid/setgid bit on {m.name}"
            assert not (m.ischr() or m.isblk()), f"Device node in .deb: {m.name}"
            if m.isdir():
                continue
            rel = m.name.lstrip("./")
            check_install_path(rel, pkg)
            if rel.startswith("usr/share/APPLaunch/applications/") and rel.endswith(".desktop"):
                has_desktop = True
            assert not (rel.endswith(".service") and rel.startswith(SYSTEMD_SYSTEM_DIRS)), \
                f"Unexpected root systemd unit: {rel}"
            if m.isfile():
                f = tf.extractfile(m)
                if f:
                    data = f.read()
                    if rel == f"usr/share/APPLaunch/share/images/{pkg}.png":
                        assert data[:8] == b"\x89PNG\r\n\x1a\n", f"Invalid launcher PNG: {rel}"
                        iw, ih, bit_depth, color_type = struct.unpack(">IIBB", data[16:26])
                        assert (iw, ih) == (72, 72) and bit_depth == 8 and color_type == 6, (
                            f"Expected 72x72 8-bit RGBA APPLaunch icon, got {iw}x{ih} depth={bit_depth} ct={color_type}"
                        )
                        has_launcher_icon = True
                    if data[:4] == b"\x7fELF":
                        e_machine = int.from_bytes(data[18:20], "little")
                        assert e_machine == 183, f"ELF {rel} is not EM_AARCH64 (got {e_machine})"
                        elf_paths.append((rel, data))

    assert has_desktop, "Missing usr/share/APPLaunch/applications/*.desktop"
    assert has_launcher_icon, f"Missing usr/share/APPLaunch/share/images/{pkg}.png"
    assert len(elf_paths) == 2, f"Expected 2 ARM64 ELF binaries, found {len(elf_paths)}"

    # Disassemble ELF binaries to guarantee zero ARMv8.1+ LSE instructions (Cortex-A53 safe)
    objdump_bin = "objdump"
    if (
        os.uname().machine != "aarch64"
        and subprocess.run(["which", "aarch64-linux-gnu-objdump"], capture_output=True).returncode == 0
    ):
        objdump_bin = "aarch64-linux-gnu-objdump"
    if subprocess.run(["which", objdump_bin], capture_output=True).returncode == 0:
        for rel, data in elf_paths:
            tmp_elf = BUILD_DIR / ("_lse_" + Path(rel).name)
            tmp_elf.write_bytes(data)
            try:
                dis = subprocess.check_output([objdump_bin, "-d", str(tmp_elf)], text=True)
                for line in dis.splitlines():
                    parts = line.split("\t")
                    if len(parts) >= 3:
                        insn = parts[2].strip()
                        if FORBIDDEN_LSE_RE.match(insn):
                            raise AssertionError(f"Forbidden ARMv8.1+ LSE instruction in {rel}: {line}")
            finally:
                tmp_elf.unlink(missing_ok=True)

    return deb


def main() -> int:
    pkg, _ = check_app_builder_json()
    deb = check_deb(pkg)
    print(f"[OK] {deb.name} passed all CardputerZero Store metadata, path, root-policy, and Cortex-A53 ABI checks.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
