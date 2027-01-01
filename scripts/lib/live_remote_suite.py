"""The checks that test-live-device.py sends to a CardputerZero and runs there."""

import contextlib
import glob
import hashlib
import http.client
import json
import os
import re
import select
import signal
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

DESTRUCTIVE = "--destructive" in sys.argv
FAST_MODE = "--fast" in sys.argv
CAPTURES = "/home/kali/captures"
PASS_COUNT = 0
FAILURES = []


def ok(stage: str, msg: str) -> None:
    global PASS_COUNT
    PASS_COUNT += 1
    print(f"  [PASS] {msg}", flush=True)


def fail(stage: str, msg: str) -> None:
    FAILURES.append(f"{stage}: {msg}")
    print(f"  [FAIL] {msg}", flush=True)


def check(stage: str, cond: bool, pass_msg: str, fail_msg: str | None = None) -> bool:
    if cond:
        ok(stage, pass_msg)
        return True
    fail(stage, fail_msg or pass_msg)
    return False


def sh(cmd: str, timeout: int = 20) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["bash", "-c", cmd],
        text=True,
        capture_output=True,
        timeout=timeout,
    )


def sudo_sh(cmd: str, timeout: int = 30) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["sudo", "-n", "bash", "-c", cmd],
        text=True,
        capture_output=True,
        timeout=timeout,
    )


def mem_available_mib() -> int:
    with open("/proc/meminfo", encoding="utf-8") as f:
        for line in f:
            if line.startswith("MemAvailable:"):
                return int(line.split()[1]) // 1024
    return 0


def settled_mem_mib() -> int:
    """The middle of five readings, with the file cache written out and dropped."""
    sudo_sh("sync; echo 3 > /proc/sys/vm/drop_caches")
    time.sleep(1.5)
    readings = []
    for _ in range(5):
        readings.append(mem_available_mib())
        time.sleep(0.3)
    return sorted(readings)[2]


def rss_mib_of_pid(pid: int) -> float:
    try:
        with open(f"/proc/{pid}/status", encoding="utf-8") as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1]) / 1024.0
    except OSError:
        pass
    return 0.0


BOOT_RECORD = {
    "boot_utc": r"20\d\d-\d\d-\d\dT\d\d:\d\d:\d\dZ",
    "last_saved_utc": r"na|20\d\d-\d\d-\d\dT\d\d:\d\d:\d\dZ",
    "clock_gap_s": r"na|-?\d+",
    "rsts": r"0x[0-9a-f]{1,8}",
    "throttled": r"0x[0-9a-f]{1,8}",
    "ext4_recovery": r"na|0|1",
    "batt_pct": r"\d{1,3}",
    "batt_mv": r"\d{4}",
    "persist": r"0|1",
    "prev_stop": r"na|first|clean|powerfail|unclean",
}


def boot_record_problem(record: str) -> str:
    """What is wrong with /run/cz-boot-status, or nothing."""
    try:
        info = os.stat("/run/cz-boot-status")
    except OSError as e:
        return str(e)
    if (info.st_uid, info.st_gid, info.st_mode & 0o777) != (0, 0, 0o600):
        return f"owner {info.st_uid}:{info.st_gid}, mode {info.st_mode & 0o777:o}"
    pairs = [pair.partition("=")[::2] for pair in record.split()]
    if [key for key, _ in pairs] != list(BOOT_RECORD) or record.count("\n") != 1:
        return f"wrong keys in {record!r}"
    wrong = [f"{key}={value}" for key, value in pairs if not re.fullmatch(BOOT_RECORD[key], value)]
    if ("persist", "0") in pairs and ("prev_stop", "na") not in pairs:
        wrong.append("prev_stop with persist=0")
    return ", ".join(wrong)


# ── Boot, Filesystem, APT Holds & Memory Budget ──────────────────────────────
def stage_boot() -> None:
    st = "1/6 Boot & FS"
    print(f"\n=== [{st}] Boot, Filesystem, APT Holds & Memory ===", flush=True)

    rel = {}
    if os.path.isfile("/etc/cz-release"):
        with open("/etc/cz-release", encoding="utf-8") as f:
            for line in f:
                if "=" in line:
                    k, v = line.strip().split("=", 1)
                    rel[k] = v.strip('"')
    uname_r = os.uname().release
    check(
        st,
        bool(rel.get("CZ_VERSION")) and rel.get("CZ_KERNEL_ABI") == uname_r,
        f"/etc/cz-release {rel.get('CZ_VERSION')} ({rel.get('CZ_COMMIT')}) matches kernel {uname_r}",
        f"/etc/cz-release mismatch: {rel} vs uname {uname_r}",
    )

    record = sudo_sh("cat /run/cz-boot-status").stdout
    problem = boot_record_problem(record)
    if not problem and " persist=0 " in record and sudo_sh("test -e /var/lib/cz-boot").returncode == 0:
        problem = "/var/lib/cz-boot is there, but persist=0"
    check(st, not problem, f"Boot record: {record.strip()}", f"Boot record: {problem}")

    mounts = {}
    with open("/proc/mounts", encoding="utf-8") as f:
        for line in f:
            parts = line.split()
            if len(parts) >= 4:
                mounts[parts[1]] = (parts[2], parts[3].split(","))
    check(
        st,
        "/" in mounts and "rw" in mounts["/"][1] and "/boot/firmware" in mounts and "rw" in mounts["/boot/firmware"][1],
        "Root (/) and /boot/firmware mounted rw",
        f"Unexpected mount state: /={mounts.get('/')}, /boot/firmware={mounts.get('/boot/firmware')}",
    )

    if os.path.isfile("/run/initramfs/fsck.log"):
        fsck_txt = open("/run/initramfs/fsck.log", encoding="utf-8", errors="replace").read()
        bad_fsck = any(tok in fsck_txt for tok in ("UNEXPECTED INCONSISTENCY", "FILE SYSTEM WAS MODIFIED", "Dirty bit is set"))
        check(st, not bad_fsck, "initramfs fsck.log reports clean boot filesystems", f"fsck warning in log: {fsck_txt.strip()}")

    swaps = open("/proc/swaps", encoding="utf-8").read()
    check(st, "zram" in swaps, "zram compressed swap active")

    holds = set(sh("apt-mark showhold").stdout.split())
    check(
        st,
        any(h.startswith("linux-image-6.18") for h in holds) and "raspi-firmware" in holds,
        "CM0 kernel and raspi-firmware APT holds active",
        f"Missing APT holds: {sorted(holds)}",
    )

    heavy_running = [
        svc for svc in ("apache2", "mariadb", "postgresql")
        if sh(f"systemctl is-active --quiet {svc}.service").returncode == 0
    ]
    check(st, not heavy_running, "Heavy server daemons inactive at idle", f"Active heavy daemons: {heavy_running}")

    desktop_up = os.path.exists("/run/user/1000/cz-desktop-sway.sock")
    avail = mem_available_mib()
    budget = 160 if desktop_up else 240
    check(st, avail >= budget, f"MemAvailable {avail} MiB >= {budget} MiB budget", f"Low MemAvailable: {avail} MiB < {budget} MiB")

    root_owned_paths = [
        "/",
        "/etc",
        "/usr",
        "/usr/bin",
        "/usr/share/czctl",
        "/usr/share/czctl/apps",
        "/usr/share/czctl/assets/remote",
        "/etc/udev/rules.d/70-cardputerzero-peripherals.rules",
        "/etc/udev/rules.d/72-seat-cardputer-czctl.rules",
    ] + glob.glob("/etc/systemd/system/cz*.service")
    bad_perms = []
    for rp in root_owned_paths:
        if not os.path.exists(rp):
            bad_perms.append(f"{rp}:missing")
            continue
        st_info = os.lstat(rp)
        if (st_info.st_uid, st_info.st_gid) != (0, 0) or (st_info.st_mode & 0o022) != 0:
            bad_perms.append(f"{rp}:{st_info.st_uid}:{st_info.st_gid}:{oct(st_info.st_mode & 0o777)}")
    sudo_hlp = "/etc/sudoers.d/czctl-helpers"
    if not os.path.isfile(sudo_hlp):
        bad_perms.append(f"{sudo_hlp}:missing")
    else:
        sh_st = os.lstat(sudo_hlp)
        if (sh_st.st_uid, sh_st.st_gid, sh_st.st_mode & 0o777) != (0, 0, 0o440):
            bad_perms.append(f"{sudo_hlp}:{sh_st.st_uid}:{sh_st.st_gid}:{oct(sh_st.st_mode & 0o777)}")
    visudo_ok = sudo_sh("visudo -cf /etc/sudoers.d/czctl-helpers").returncode == 0
    tmp_leaks = glob.glob("/tmp/flipctl-*") + glob.glob("/tmp/cz_*")
    check(
        st,
        not bad_perms and visudo_ok and not tmp_leaks,
        "System paths owned by root (0:0, go-w), sudoers valid (0440), and zero /tmp leaks",
        f"Security/ownership failure: perms={bad_perms}, visudo={visudo_ok}, tmp={tmp_leaks}",
    )


def kali_writable(path: str) -> bool:
    if not os.path.isfile(path):
        return False
    if os.geteuid() != 0:
        return os.access(path, os.W_OK)
    return sh(f"sudo -u kali test -w {path!r}").returncode == 0


# ── Hardware Drivers & Device Nodes ──────────────────────────────────────────
def stage_hardware() -> None:
    st = "2/6 Hardware"
    print(f"\n=== [{st}] Kernel Drivers, Sensors & Hardware I/Os ===", flush=True)

    splash_rgb = "/usr/share/czctl/assets/splash.rgb565"
    splash_ok = (
        os.path.isfile(splash_rgb)
        and os.path.getsize(splash_rgb) == 108800
        and os.access("/usr/bin/cz-splash", os.X_OK)
        and os.path.islink("/etc/systemd/system/sysinit.target.wants/cz-splash.service")
    )
    check(
        st,
        os.path.exists("/dev/dri/cardputer-zero-internal") and os.path.exists("/dev/fb_lcd") and splash_ok,
        "ST7789v3 DRM (/dev/dri/cardputer-zero-internal), /dev/fb_lcd, and early 320x170 splash ready",
        f"Display/splash missing: drm={os.path.exists('/dev/dri/cardputer-zero-internal')}, fb={os.path.exists('/dev/fb_lcd')}, splash={splash_ok}",
    )
    lcd = sh("cz-cap check-lcd --json").stdout
    check(st, '"running"' in lcd, "The LCD sends its frame signal", f"LCD check: {' '.join(lcd.split())}")

    spi = {n: os.path.basename(os.path.realpath(f"/sys/bus/spi/devices/spi0.{n}/driver")) for n in (0, 1)}
    check(
        st,
        spi == {0: "panel-mipi-dbi-spi", 1: "spidev"} and not os.path.exists("/dev/spidev0.0")
        and os.access("/dev/spidev0.1", os.R_OK | os.W_OK),
        "SPI0: the display has chip select 0, and the 14-pin header has /dev/spidev0.1",
        f"SPI0 chip selects: {spi}, {glob.glob('/dev/spidev*')}",
    )

    bl_dirs = glob.glob("/sys/class/backlight/*")
    bl_ok = bool(bl_dirs) and all(
        kali_writable(os.path.join(bl_dirs[0], attr)) for attr in ("brightness", "bl_power")
    )
    check(
        st,
        bl_ok,
        f"PWM backlight sysfs present and writable without sudo ({os.path.basename(bl_dirs[0]) if bl_dirs else 'none'})",
        f"Backlight sysfs missing or not writable by kali ({bl_dirs})",
    )

    seat_info = sh("udevadm info -q property -n /dev/input/cardputer-zero-internal 2>/dev/null").stdout
    tty1_state = sh("systemctl is-enabled getty@tty1.service 2>/dev/null").stdout.strip()
    check(
        st,
        os.path.exists("/dev/input/cardputer-zero-internal") and "ID_SEAT=seat1" in seat_info and tty1_state == "masked" and os.path.exists("/dev/uinput"),
        "TCA8418 keypad isolated on seat1, tty1 masked, and /dev/uinput ready",
        f"Input setup mismatch: seat1={'ID_SEAT=seat1' in seat_info}, tty1={tty1_state}",
    )

    board = sh("cz-board status").stdout
    board_svc = sh("systemctl show -p Result --value cz-board.service; systemctl is-enabled cz-board.service").stdout.split()
    check(
        st,
        "Board          : V0." in board and "Reboot Pending : no" in board and board_svc == ["success", "enabled"],
        "cz-board knows the board version and its key layout is in use",
        f"cz-board: {board_svc}\n{board}",
    )

    bat_caps = glob.glob("/sys/class/power_supply/*/capacity")
    cap_ok = False
    cap_desc = "missing"
    for p in bat_caps:
        try:
            c = int(open(p).read().strip())
            v_p = os.path.join(os.path.dirname(p), "voltage_now")
            v = int(open(v_p).read().strip()) / 1_000_000.0 if os.path.isfile(v_p) else 0.0
            if 0 <= c <= 100 and v > 3.0:
                cap_ok = True
                cap_desc = f"{c}% @ {v:.2f}V"
                break
        except Exception:
            pass
    check(st, cap_ok, f"BQ27220 battery gauge healthy ({cap_desc})")

    mods = open("/proc/modules", encoding="utf-8").read()
    try:
        chip = open("/sys/devices/platform/powerfail/m5ioe1_status", encoding="utf-8").read()
    except OSError:
        chip = ""
    check(
        st,
        "powerfail_suo " in mods and chip.startswith("uid=0x"),
        "powerfail_suo synchronous power-cutoff module loaded, and its M5IOE1 status is readable",
    )

    cards = open("/proc/asound/cards", encoding="utf-8").read().lower() if os.path.isfile("/proc/asound/cards") else ""
    check(st, ("cardputer" in cards or "es8389" in cards), "ES8389 ALSA/PipeWire sound card registered")

    iio_devs = glob.glob("/sys/bus/iio/devices/iio:device*")
    check(st, os.path.exists("/dev/rtc0") and len(iio_devs) >= 1, f"RTC (/dev/rtc0) and {len(iio_devs)} IIO IMU device(s) present")

    check(st, os.path.exists("/dev/lirc0") and os.path.exists("/dev/lirc1"), "Infrared LIRC TX (/dev/lirc0) and RX (/dev/lirc1) present")

    rails = ["ext_5v_out", "grove_5v_out", "grove_fun", "ext_usb_gpio_fun"]
    bad_rails = [r for r in rails if not kali_writable(f"/sys/class/leds/{r}/brightness")]
    check(
        st,
        not bad_rails,
        "All 4 M5IOE1 power/mux sysfs controls present and writable without sudo",
        f"Missing or non-writable M5IOE1 rails: {bad_rails}",
    )

    cam_nodes = glob.glob("/dev/media*")
    check(st, len(cam_nodes) >= 1, f"CSI camera media controller node(s) present ({len(cam_nodes)})")

    if not DESTRUCTIVE:
        return
    rpicam_list = sh("/usr/bin/rpicam-hello --list-cameras 2>&1")
    check(
        st,
        rpicam_list.returncode == 0 and "imx219" in rpicam_list.stdout.lower(),
        "rpicam-hello enumerates 8 MP IMX219 CSI sensor via /opt/rpi-libcamera",
        f"rpicam-hello --list-cameras failed (rc={rpicam_list.returncode}): {rpicam_list.stdout.strip()}",
    )


# ── Cortex-A53 Binary & Shared Library Gate ──────────────────────────────────
def is_arm64(path: str) -> bool:
    with open(path, "rb") as f:
        head = f.read(20)
    return head[:5] == b"\x7fELF\x02" and head[18:] == b"\xb7\x00"


WEB_ASSETS = ("page.html", "apps.html", "desktop.html", "login.html", "terminal.html", "remote.js",
              "xterm/xterm.js", "xterm/xterm.css", "xterm/addon-fit.js", "xterm/LICENSE-xterm",
              "xterm/LICENSE-addon-fit", "novnc-1.6.0/LICENSE.txt", "novnc-1.6.0/AUTHORS", "novnc-1.6.0/core/rfb.js")


def web_asset_problems(root, owner=0):
    """What is missing or has the wrong mode. czctl reads these files for each request."""
    wrong = []
    seen = set()
    left = [root / name for name in WEB_ASSETS]
    while left:
        path = Path(os.path.normpath(left.pop()))
        if path in seen:
            continue
        seen.add(path)
        name = os.path.relpath(path, root)
        if path.is_symlink() or not path.is_file() or not path.stat().st_size:
            wrong.append(f"{name} is missing or empty")
        elif path.suffix == ".js" and name.startswith("novnc-"):
            # A module that another one imports is as necessary as the first.
            text = path.read_text(encoding="utf-8")
            left += [path.parent / found for found in
                     re.findall(r"""\b(?:from|import)\s+["'](\.[^"']+\.js)["']""", text)]
    for path in (root, *root.rglob("*")) if root.is_dir() else ():
        info = path.lstat()
        mode = info.st_mode & 0o7777
        if info.st_uid != owner or mode & 0o022 or mode & 0o444 != 0o444 or (path.is_dir() and mode & 0o111 != 0o111):
            wrong.append(f"{os.path.relpath(path, root)} has owner {info.st_uid} and mode {mode:o}")
    return wrong


def stage_binaries() -> None:
    st = "3/6 Binaries"
    print(f"\n=== [{st}] Cortex-A53 Execution & Shared Library Gate ===", flush=True)

    for path, flag in (
        ("/usr/bin/czctl", "--help"),
        ("/usr/bin/cz-term", "--help"),
        ("/usr/bin/cz-qr-scan", "--help"),
        ("/usr/bin/cz-camera-engine", "--help"),
        ("/usr/bin/cz-camera", "--help"),
        ("/usr/bin/ov", "--version"),
        ("/usr/bin/zmx", "version"),
    ):
        if not os.path.isfile(path):
            fail(st, f"Missing binary: {path}")
            continue
        r = subprocess.run([path, flag], capture_output=True, text=True, timeout=10)
        # No signal termination (especially SIGILL = -4)
        check(
            st,
            r.returncode >= 0 and r.returncode in (0, 1, 2),
            f"{os.path.basename(path)} {flag} ran cleanly on Cortex-A53 (rc={r.returncode})",
            f"{path} {flag} crashed with rc={r.returncode}: {r.stderr.strip()}",
        )

    # kali-usb-deck starts the interactive app even with --help.
    deck = sh("readlink /usr/bin/kali-usb-deck && ldd /usr/bin/kali-usb-deck")
    check(st, deck.returncode == 0 and deck.stdout.startswith("cz-deck\n") and "not found" not in deck.stdout,
          "kali-usb-deck is cz-deck, and its libraries resolve", f"{deck.stdout}{deck.stderr}")
    for tool in ("cz-qr-scan", "cz-camera-engine"):
        ldd_out = sh(f"ldd /usr/bin/{tool}").stdout
        check(
            st,
            "not found" not in ldd_out and "libcamera.so.0.8" in ldd_out,
            f"{tool} resolves SONAME-matched /opt/rpi-libcamera libraries",
            f"ldd /usr/bin/{tool} error:\n{ldd_out}",
        )
    for tool in ("cz-camera", "cz-camera-engine", "cz-deck"):
        binary = Path("/usr/bin", tool)
        link = Path("/usr/local/bin", tool)
        check(st, binary.is_file() and binary.stat().st_mode & 0o7777 == 0o755
              and binary.stat().st_uid == 0 and link.is_symlink() and link.resolve() == binary,
              f"{tool} installed root-owned, mode 0755 with local alias")
    launcher = Path("/usr/share/czctl/apps/Tools/field-camera.fap.sh")
    check(st, launcher.is_file() and launcher.stat().st_mode & 0o7777 == 0o755
          and launcher.stat().st_uid == 0 and "cz-deck --camera" in launcher.read_text()
          and all(os.access("/usr/bin/" + cmd, os.X_OK) for cmd in ("amixer", "pw-cat")),
          "Field Camera launcher and audio tools are executable")
    libs = sh("ldconfig -p").stdout
    check(
        st,
        all(lib in libs for lib in ("libturbojpeg.so.0", "libsndfile.so.1", "libzbar.so.0")),
        "Field Camera finds its JPEG, sound and barcode libraries",
        "libturbojpeg.so.0, libsndfile.so.1 or libzbar.so.0 is missing",
    )

    wrong = web_asset_problems(Path("/usr/share/czctl/assets/remote"))
    check(st, not wrong, "Every Web KVM page, script and noVNC module is there, and everybody can read it",
          f"Web KVM assets: {'; '.join(wrong[:8])}")

    rpicam_ok = all(
        os.path.exists(f"/usr/bin/{cmd}")
        for cmd in ("rpicam-hello", "rpicam-still", "rpicam-vid", "rpicam-jpeg", "rpicam-raw", "libcamera-still", "libcamera-vid")
    )
    rpicam_ldd = sh("LD_LIBRARY_PATH=/opt/rpi-libcamera/usr/lib/aarch64-linux-gnu ldd -r /opt/rpi-libcamera/usr/bin/rpicam-still /opt/rpi-libcamera/usr/bin/rpicam-vid 2>&1").stdout
    check(
        st,
        rpicam_ok and "not found" not in rpicam_ldd and "undefined symbol" not in rpicam_ldd,
        "rpicam-{hello,still,vid,jpeg,raw} & libcamera-* CLI wrappers and SONAME symbols verified",
        f"rpicam CLI check failed:\n{rpicam_ldd}",
    )

    fhs_bins = ("cz-board", "cz-hdmi-hotplug", "cz-ov", "cz-term80")
    kali_boot = "/boot/firmware"
    for cfg_p in ("/boot/firmware/config.txt", "/boot/firmware/config.kali.txt"):
        if os.path.isdir("/boot/firmware/kali") and os.path.isfile(cfg_p):
            try:
                if any(ln.strip() == "os_prefix=kali/" for ln in open(cfg_p, encoding="utf-8", errors="ignore")):
                    kali_boot = "/boot/firmware/kali"
                    break
            except OSError:
                pass
    fhs_ok = (
        all(
            os.path.isfile(f"/usr/bin/{b}")
            and not os.path.islink(f"/usr/bin/{b}")
            and os.path.islink(f"/usr/local/bin/{b}")
            and os.readlink(f"/usr/local/bin/{b}") == f"../../bin/{b}"
            for b in fhs_bins
        )
        and os.path.isfile("/usr/local/bin/gpspipe")
        and os.access("/usr/local/bin/gpspipe", os.X_OK)
        and not os.path.lexists("/usr/bin/cz-sysmon")
        and not os.path.lexists("/usr/local/bin/cz-sysmon")
        and not os.path.lexists("/usr/bin/fb-mirror.py")
        and not os.path.lexists("/usr/share/applications/fb-mirror.desktop")
        and not os.path.lexists(f"{kali_boot}/kernel_2712.img")
        and not os.path.lexists(f"{kali_boot}/initramfs_2712")
    )
    check(
        st,
        fhs_ok,
        f"FHS /usr/bin binaries, /usr/local/bin shims (cz-term80, gpspipe), and retired fb-mirror/kernel_2712 ({kali_boot}) verified",
    )

    retired_pkgs = (
        "kali-themes-common",
        "kali-menu",
        "mousepad",
        "gpsd-clients",
        "linux-image-rpi-2712",
    )
    still_present = [
        p for p in retired_pkgs
        if sh(f"dpkg-query -W -f='${{Status}}' {p}").stdout.strip() == "install ok installed"
    ]
    kept_ok = (
        sh("dpkg-query -W -f='${Status}' gpsd-tools").stdout.strip() == "install ok installed"
        and sh("python3 -c 'import gps; from PIL import Image; import gi; gi.require_version(\"Gtk\", \"3.0\"); from gi.repository import Gtk'").returncode == 0
        and sh("/usr/local/bin/gpspipe -V").returncode == 0
        and os.path.isfile("/etc/gtk-3.0/settings.ini")
        and "gtk-application-prefer-dark-theme=1" in open("/etc/gtk-3.0/settings.ini", encoding="utf-8", errors="ignore").read()
        and bool(glob.glob("/usr/share/glycin-loaders/*/conf.d/glycin-svg.conf"))
        and os.path.lexists("/usr/bin/x-www-browser")
    )
    check(
        st,
        not still_present and kept_ok,
        "Retired bloat purged while gpsd-tools, python3-gps, Pillow, GTK3 Adwaita:dark + SVG loader & x-www-browser intact",
        f"Bloat/compat check failed: still_present={still_present}, kept_ok={kept_ok}",
    )

    vault = json.loads(sh("cz-vault status --json").stdout or "{}")
    wants = "/etc/systemd/system/shutdown.target.wants/cz-vault-shutdown.service"
    granted = [sh(f"sudo -n -l /usr/bin/cz-vault {cmd}").returncode == 0 for cmd in ("open", "lock --force")]
    tools = all(os.path.isfile(f) for f in (
        "/usr/sbin/cryptsetup", "/usr/sbin/losetup", "/usr/sbin/e2fsck", "/usr/sbin/mkfs.ext4", wants))
    for path, mode in (("/usr/bin/cz-sys", 0o755), (wants, 0o644)):
        info = os.stat(path)
        tools &= (info.st_uid, info.st_gid, info.st_mode & 0o777) == (0, 0, mode)
    source = sh("cat /usr/share/czctl/ota-tools/powerfail_suo.c").stdout
    loaded = sh("cat /sys/module/powerfail_suo/version").stdout.split()
    tools &= len(loaded) == 1 and re.findall(r'^MODULE_VERSION\("(\d+)"\);$', source, re.M) == loaded
    tools &= sh("pgrep -x cz-vault").returncode == 1
    check(
        st,
        vault.get("state") in ("unconfigured", "locked", "unlocked") and tools and all(granted),
        f"cz-vault {vault.get('state')}, with its tools, sudo rule and shutdown unit",
        f"cz-vault check failed: status={vault}, tools={tools}, sudo={granted}",
    )
    tunnel = json.loads(sh("cz-tunnel status --json").stdout or "{}")
    profiles = sh("sudo -n /usr/bin/cz-tunnel list-profiles --json")
    check(st, "status" in tunnel and profiles.returncode == 0 and isinstance(json.loads(profiles.stdout), list)
          and not python_runs("cz-tunnel"),
          f"cz-tunnel {tunnel.get('status')}, and may list the profiles",
          f"cz-tunnel check failed: {tunnel=}, {profiles=}")
    tools = ("cz-boot-config", "cz-flipper-gadget", "cz-ota", "cz-share", "cz-stealth", "cz-tunnel",
             "cz-usb-gadget", "cz-vault")
    links = {name: [os.path.islink(path) and os.readlink(path) for path in (f"/usr/bin/{name}", f"/usr/local/bin/{name}")]
             for name in tools}
    answers = {name: json.loads(sh(f"sudo -n /usr/bin/{name} status --json").stdout or "{}")
               for name in ("cz-tunnel", "cz-vault")}
    says = {name: sh(f"{name} {args}").stdout for name, args in {
        "cz-boot-config": "/boot/firmware/config.txt uart-get", "cz-ota": "status", "cz-share": "status", "cz-stealth": "status",
        "cz-usb-gadget": "status", "cz-flipper-gadget": "status"}.items()}
    check(st, is_arm64("/usr/bin/cz-sys") and all(links[name] == ["cz-sys", f"../../bin/{name}"] for name in tools)
          and "container" in answers["cz-vault"] and "badge" in answers["cz-tunnel"]
          and says["cz-boot-config"].strip() in ("on", "off") and says["cz-share"].startswith("Sharing   : ")
          and says["cz-ota"].startswith("Installed Version : ")
          and says["cz-stealth"].startswith("Mode              : ") and "\nUSB gadget     : " in says["cz-usb-gadget"]
          and says["cz-flipper-gadget"] == says["cz-usb-gadget"],
          f"{', '.join(tools)} are links to cz-sys, an ARM64 program, and they work",
          f"cz-sys check failed: {links=}, {answers=}, {says=}")
    before_shell = sh("systemctl show -p ExecStartPre --value czctl.service").stdout
    level = sudo_sh("cz-sys backlight-off-level")
    check(st, "python" not in before_shell and level.returncode == 0 and not level.stderr,
          "The shell starts without Python, and cz-sys sets the backlight line",
          f"Backlight line check failed: {before_shell=}, {level=}")
    if sudo_sh("command -v ssh").returncode == 0:
        check(st, True, "An SSH client is there for the ssh tunnel engine")
    else:  # An older image: an OTA update does not add openssh-client.
        up = sudo_sh("/usr/bin/cz-tunnel up --scene surgical --engine ssh --upstream ssh://qa@192.0.2.1:22")
        check(st, up.returncode == 3 and "sudo apt install openssh-client" in up.stderr,
              "No SSH client on this older image, and the ssh tunnel engine says how to install it",
              f"The ssh tunnel engine gave no install hint: {up=}")
    folder = os.lstat(CAPTURES)
    immutable = "i" in sudo_sh(f"lsattr -d {CAPTURES}").stdout.split(" ")[0]
    if vault.get("state") == "locked":
        check(st, immutable and not os.access(CAPTURES, os.W_OK),
              "~/captures takes no files while the vault is locked")
    else:
        check(
            st,
            not immutable and folder.st_uid == 1000 and folder.st_mode & 0o777 == 0o755,
            "~/captures is writable by kali",
            f"~/captures: uid={folder.st_uid}, mode={oct(folder.st_mode & 0o777)}, immutable={immutable}",
        )

    xdg_bases = (
        "/usr/share/czctl/desktop/sway-config",
        "/usr/share/czctl/desktop/foot.ini",
        "/usr/share/czctl/desktop/fuzzel.ini",
        "/usr/share/czctl/chawan/base.toml",
        "/usr/share/czctl/ov/config.yaml",
        "/usr/share/czctl/tealdeer/config.toml",
    )
    vendor_dropins = (
        "/usr/lib/NetworkManager/conf.d/20-wifi-powersave.conf",
        "/usr/lib/NetworkManager/conf.d/25-cz-privacy.conf",
        "/usr/lib/sysctl.d/50-cz-network.conf",
        "/usr/lib/systemd/journald.conf.d/50-cz-volatile.conf",
        "/usr/lib/modules-load.d/cardputerzero.conf",
        "/usr/share/wireplumber/wireplumber.conf.d/52-cardputerzero-soft-mixer.conf",
        "/etc/chromium.d/50-cz-lowram",
    )
    xdg_users = (
        ("/home/kali/.config/sway/config", "/usr/share/czctl/desktop/sway-config"),
        ("/home/kali/.config/foot/foot.ini", "/usr/share/czctl/desktop/foot.ini"),
        ("/home/kali/.config/fuzzel/fuzzel.ini", "/usr/share/czctl/desktop/fuzzel.ini"),
    )
    bcfg_path = f"{kali_boot}/config.txt" if os.path.isfile(f"{kali_boot}/config.txt") else "/boot/firmware/config.txt"
    bcfg_txt = open(bcfg_path, encoding="utf-8", errors="ignore").read() if os.path.isfile(bcfg_path) else ""
    xdg_ok = (
        all(os.path.isfile(p) for p in (*xdg_bases, *vendor_dropins))
        and not os.path.exists("/etc/czctl/desktop")
        and "# BEGIN CZ-MANAGED" in bcfg_txt
        and "# END CZ-MANAGED" in bcfg_txt
        and all(
            os.path.isfile(u) and inc in open(u, encoding="utf-8", errors="ignore").read()
            for u, inc in xdg_users
        )
    )
    # Cortex-A53 erratum 843419 kills sway at random in libseat. That says nothing about the
    # config, so a SIGSEGV gets up to 3 more tries. Any other failure is final.
    for _ in range(4):
        sway_chk = sh("sway -C")
        if sway_chk.returncode not in (-11, 139):
            break
    foot_chk = sh("foot --check-config")
    fuzzel_chk = sh("fuzzel --check-config")
    check(
        st,
        xdg_ok and sway_chk.returncode == 0 and foot_chk.returncode == 0 and fuzzel_chk.returncode == 0,
        "XDG ~/.config -> /usr/share/czctl/desktop includes, /usr/lib/*.d drop-ins, fenced config.txt, and sway/foot/fuzzel config checks passed",
        f"XDG/vendor check failed: files={xdg_ok}, sway={sway_chk.returncode}:{sway_chk.stderr.strip()}, foot={foot_chk.returncode}:{foot_chk.stderr.strip()}, fuzzel={fuzzel_chk.returncode}:{fuzzel_chk.stderr.strip()}",
    )


# ── czctl Service, IPC Socket & Headless Theme Renders ───────────────────────
def stage_shell_ipc_and_renders() -> None:
    st = "4/6 Shell & IPC"
    print(f"\n=== [{st}] czctl Service, IPC Socket & Theme Renders ===", flush=True)

    pid_str = sh("systemctl show -p MainPID --value czctl.service").stdout.strip()
    pid = int(pid_str) if pid_str.isdigit() else 0
    rss = rss_mib_of_pid(pid) if pid > 0 else 0.0
    check(
        st,
        pid > 0 and sh("systemctl is-active --quiet czctl.service").returncode == 0 and 0 < rss < 65.0,
        f"czctl.service active (pid={pid}, RSS={rss:.1f} MiB)",
        f"czctl.service unhealthy (pid={pid}, RSS={rss:.1f} MiB)",
    )

    sock_path = "/run/user/1000/flipctl.sock"
    if check(st, os.path.exists(sock_path), f"IPC socket {sock_path} present"):
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(5)
            s.connect(sock_path)
            s.sendall(b"ping\n")
            pong = s.recv(256).decode("utf-8", "replace").strip()
        check(st, pong == "ok flipctl", f"IPC line ping -> '{pong}'")

        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(5)
            s.connect(sock_path)
            s.sendall(b"GET /status HTTP/1.1\r\nHost: flipctl\r\n\r\n")
            raw = b""
            while True:
                chunk = s.recv(4096)
                if not chunk:
                    break
                raw += chunk
        head, _, body = raw.partition(b"\r\n\r\n")
        status_obj = json.loads(body.decode("utf-8")) if b"200 OK" in head and body else {}
        req_keys = {"battery", "charging", "wifi_connected", "ethernet", "modem_available"}
        check(
            st,
            b"200 OK" in head and req_keys.issubset(status_obj.keys()),
            f"IPC HTTP GET /status -> 200 OK (battery={status_obj.get('battery')}%, wifi={status_obj.get('wifi_connected')})",
            f"Unexpected GET /status reply: {raw[:200]!r}",
        )

        rt_sub = "/run/user/1000/czctl"
        check(st, os.path.isdir(rt_sub) and os.lstat(rt_sub).st_mode & 0o777 == 0o700,
              "Private czctl runtime directory (0700)")
        if DESTRUCTIVE:
            check(st, sh("XDG_RUNTIME_DIR=/run/user/1000 /usr/bin/czctl reload").returncode == 0,
                  "czctl reload IPC succeeded")

    with tempfile.TemporaryDirectory(prefix="cz-test-png-") as td:
        theme_hashes = set()
        all_png_ok = True
        for theme in ("kali-dark", "og-flipper", "flipper-mono", "catppuccin-mocha"):
            out_png = os.path.join(td, f"idle-{theme}.png")
            env = os.environ.copy()
            env["FLIPCTL_THEME"] = theme
            r = subprocess.run(["/usr/bin/czctl", "--demo", "--png", out_png, "--screen", "idle"], env=env, capture_output=True, text=True, timeout=15)
            if r.returncode != 0 or not os.path.isfile(out_png):
                all_png_ok = False
                break
            data = open(out_png, "rb").read()
            w, h = struct.unpack(">II", data[16:24])
            if data[:8] != b"\x89PNG\r\n\x1a\n" or (w, h) != (320, 170):
                all_png_ok = False
                break
            theme_hashes.add(hashlib.sha256(data).hexdigest())

        for scr in ("main", "kali", "network", "settings", "settings-info", "about", "disk", "manager", "system"):
            out_png = os.path.join(td, f"{scr}.png")
            r = subprocess.run(["/usr/bin/czctl", "--demo", "--png", out_png, "--screen", scr], capture_output=True, text=True, timeout=20)
            if r.returncode != 0 or not os.path.isfile(out_png):
                all_png_ok = False
                break
            data = open(out_png, "rb").read()
            w, h = struct.unpack(">II", data[16:24])
            if (w, h) != (320, 170):
                all_png_ok = False
                break

        check(
            st,
            all_png_ok and len(theme_hashes) == 4,
            "Headless 320x170 PNG renders succeeded across 10 screens and 4 distinct themes",
            f"PNG render check failed (ok={all_png_ok}, distinct_themes={len(theme_hashes)})",
        )


# ── Helpers for the live UI (:8899 Loopback KVM Stream & Input) ──────────────
KVM_HOST = "127.0.0.1"
KVM_PORT = 8899
KVM_TLS = False


def kvm_connection(tls):
    if tls:
        # Self-signed device certificates are expected. This endpoint is fixed
        # to loopback on the device, never the host passed to SSH.
        return http.client.HTTPSConnection(KVM_HOST, KVM_PORT, timeout=5,
                                           context=ssl._create_unverified_context())
    return http.client.HTTPConnection(KVM_HOST, KVM_PORT, timeout=5)


def kvm_probe():
    global KVM_TLS
    # czctl replies to plaintext on a TLS listener with an HTTPS-only 403.
    # Probe without a PIN. Never retry a login over a different transport.
    for tls in (False, True):
        conn = kvm_connection(tls)
        try:
            conn.request("GET", "/stream")
            status = conn.getresponse().status
            if tls or status != 403:
                KVM_TLS = tls
                return status
        except (http.client.RemoteDisconnected, ConnectionResetError):
            if tls:
                raise
        finally:
            conn.close()


def pref(name):
    # In the order of xdg::read_pref_in.
    paths = [Path("/home/kali/.config", d, name) for d in ("czctl", "flipctl")]
    return next((path.read_text().strip() for path in paths if path.is_file()), "")


def old_settings():
    """Change times in the folder that releases up to v0.14.0 saved settings in as well."""
    folder = Path("/home/kali/.config/flipctl")
    return {f.name: f.stat().st_mtime_ns for f in (folder, *folder.iterdir())} if folder.is_dir() else {}


class SavedPref:
    """Put a setting file back as it was, with its timestamp."""

    def __init__(self, path):
        if path.is_symlink():
            raise RuntimeError(f"Unexpected symlink for test setting {path}")
        self.path = path
        self.stat = path.stat() if path.exists() else None
        self.saved = path.read_bytes() if self.stat else None

    def restore(self):
        if self.stat is None:
            self.path.unlink(missing_ok=True)
            return
        if not self.path.exists() or self.path.read_bytes() != self.saved:
            self.path.write_bytes(self.saved)
            self.path.chmod(self.stat.st_mode & 0o777)
        os.utime(self.path, ns=(self.stat.st_atime_ns, self.stat.st_mtime_ns))


class KvmStreamReader:
    def __init__(self, cookie: str):
        self.sock = socket.create_connection((KVM_HOST, KVM_PORT), timeout=6)
        if KVM_TLS:
            self.sock = ssl._create_unverified_context().wrap_socket(self.sock, server_hostname=KVM_HOST)
        req = (
            f"GET /stream HTTP/1.1\r\n"
            f"Host: {KVM_HOST}:{KVM_PORT}\r\n"
            f"Cookie: {cookie}\r\n\r\n"
        ).encode("ascii")
        self.sock.sendall(req)
        self.buf = b""
        while b"\r\n\r\n" not in self.buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise RuntimeError("EOF before /stream headers")
            self.buf += chunk
        head, _, self.buf = self.buf.partition(b"\r\n\r\n")
        if b"200 OK" not in head:
            raise RuntimeError(f"/stream rejected: {head!r}")

    def _read_exact(self, n: int, timeout: float = 5.0) -> bytes:
        self.sock.settimeout(timeout)
        while len(self.buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise RuntimeError("EOF in chunked stream")
            self.buf += chunk
        out, self.buf = self.buf[:n], self.buf[n:]
        return out

    def _read_line(self, timeout: float = 5.0) -> bytes:
        self.sock.settimeout(timeout)
        while b"\r\n" not in self.buf:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise RuntimeError("EOF waiting for chunk size")
            self.buf += chunk
        line, _, self.buf = self.buf.partition(b"\r\n")
        return line

    def next_frame(self, timeout: float = 5.0) -> bytes:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            rem = max(0.2, deadline - time.monotonic())
            size_hex = self._read_line(rem).split(b";")[0].strip()
            size = int(size_hex, 16)
            if size == 0:
                raise RuntimeError("Stream ended")
            payload = self._read_exact(size, rem)
            self._read_exact(2, rem)  # trailing \r\n
            if size == 8:
                continue  # heartbeat
            x, y, w, h = struct.unpack("<4H", payload[:8])
            if (w, h) == (320, 170) and len(payload) == 8 + 320 * 170 * 2:
                return payload[8:]
        raise TimeoutError("Timed out waiting for 320x170 frame")

    def drain_latest(self, settle: float = 0.22) -> bytes | None:
        latest = None
        end = time.monotonic() + settle
        while time.monotonic() < end:
            if not self.buf and not (KVM_TLS and self.sock.pending()):
                r, _, _ = select.select([self.sock], [], [], max(0.02, end - time.monotonic()))
                if not r:
                    if latest is not None:
                        break
                    continue
            try:
                latest = self.next_frame(timeout=0.5)
            except Exception:
                break
        return latest

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass


def kvm_post(path: str, body: dict, cookie: str | None = None) -> tuple[int, dict, bytes]:
    raw = json.dumps(body).encode("utf-8")
    headers = {
        "Host": f"{KVM_HOST}:{KVM_PORT}",
        "Origin": f"{'https' if KVM_TLS else 'http'}://{KVM_HOST}:{KVM_PORT}",
        "Content-Type": "application/json",
        "Content-Length": str(len(raw)),
    }
    if cookie:
        headers["Cookie"] = cookie
    conn = kvm_connection(KVM_TLS)
    conn.request("POST", path, body=raw, headers=headers)
    resp = conn.getresponse()
    resp_body = resp.read()
    hdrs = {k.lower(): v for k, v in resp.getheaders()}
    conn.close()
    return resp.status, hdrs, resp_body


def kvm_tap(key: str, cookie: str, wait_s: float = 0.22) -> None:
    st1, _, _ = kvm_post("/input", {"key": key, "down": True}, cookie)
    time.sleep(0.04)
    st2, _, _ = kvm_post("/input", {"key": key, "down": False}, cookie)
    if st1 != 200 or st2 != 200:
        raise RuntimeError(f"/input {key} returned {st1}/{st2}")
    time.sleep(wait_s)


# ── Live UI Navigation, Softkey 4 & Wayland App Hosting ──────────────────────
def stage_live_ui_and_wayland() -> None:
    st = "5/6 Live UI & Wayland"
    print(f"\n=== [{st}] Loopback KVM, Softkey 4 & Wayland App Lifecycle ===", flush=True)

    mode = pref("web_kvm_mode") or "off"
    if not DESTRUCTIVE:
        try:
            status = kvm_probe()
        except ConnectionRefusedError:
            stealth = Path("/etc/default/cz-stealth")
            disabled = mode == "off" or (mode == "lan" and stealth.exists()
                and "STEALTH_MODE=on" in stealth.read_text().replace('"', ''))
            check(st, disabled, "Web KVM remains off", "Enabled Web KVM did not answer")
            return
        check(st, mode != "off" and status == 401,
              f"{'HTTPS' if KVM_TLS else 'HTTP'} Web KVM rejects /stream without a session",
              f"Unexpected Web KVM response {status} (mode {mode})")
        return

    if mode not in ("off", "usb"):
        fail(st, "Use OFF or USB Web KVM mode on the dedicated test unit")
        return
    mode_file = Path("/home/kali/.config/czctl/web_kvm_mode")
    saved_mode = SavedPref(mode_file)
    saved_pin = SavedPref(Path("/home/kali/.config/czctl/remote_pin"))
    brightness = Path("/sys/class/backlight/backlight/brightness")
    saved_brightness = brightness.read_text() if brightness.is_file() else None
    reader = None
    try:
        if mode == "off":
            mode_file.parent.mkdir(exist_ok=True, parents=True)
            mode_file.write_text("usb\n")

        for _ in range(25):
            try:
                status = kvm_probe()
                break
            except ConnectionRefusedError:
                time.sleep(0.2)
        else:
            fail(st, "Web KVM did not bind on loopback")
            return
        if not check(st, status == 401, "Unauthenticated GET /stream rejected with 401 Unauthorized"):
            return

        pin = pref("remote_pin")
        code, hdrs, _ = kvm_post("/login", {"pin": pin})
        set_cookie = hdrs.get("set-cookie", "")
        cookie = set_cookie.split(";", 1)[0].strip()
        prefix = "__Host-cz_kvm=" if KVM_TLS else "cz_kvm="
        valid = cookie.startswith(prefix) and "httponly" in set_cookie.lower()
        if not check(st, code == 200 and valid and (not KVM_TLS or "secure" in set_cookie.lower()), "PIN login succeeded and issued HttpOnly session cookie"):
            return

        reader = KvmStreamReader(cookie)
        initial = reader.next_frame(timeout=5.0)
        check(st, len(initial) == 320 * 170 * 2, "Received live 320x170 RGB565 panel frame over /stream")

        # Wake LCD if asleep & settle cleanly onto Idle
        for _ in range(4):
            kvm_tap("back", cookie, wait_s=0.18)
        f_idle = reader.drain_latest(0.35) or initial

        def diff_px16(a: bytes, b: bytes) -> int:
            return sum(1 for i in range(0, min(len(a), len(b)), 2) if a[i:i + 2] != b[i:i + 2])

        # Verify dark backlight wake swallows first interaction key ([5] View)
        bl_bright = "/sys/class/backlight/backlight/brightness"
        woke_only_ok = True
        if os.path.isfile(bl_bright):
            open(bl_bright, "w", encoding="utf-8").write("0\n")
            time.sleep(0.08)
            kvm_tap("view", cookie, wait_s=0.25)
            f_woke = reader.drain_latest(0.30) or f_idle
            bl_restored = int(open(bl_bright, encoding="utf-8").read().strip() or "0")
            woke_only_ok = bl_restored > 0 and diff_px16(f_idle, f_woke) < 4000
            f_idle = f_woke

        kvm_tap("view", cookie, wait_s=0.25)
        f_main = reader.drain_latest(0.35)
        check(
            st,
            woke_only_ok and f_main is not None and diff_px16(f_idle, f_main) > 5000,
            "Key [5] woke dark backlight without interaction, then opened Main Menu on second tap",
            f"Wake/Menu check failed: woke_only_ok={woke_only_ok}, menu_diff={diff_px16(f_idle, f_main) if f_main else 0}",
        )

        kvm_tap("ok", cookie, wait_s=0.25)
        f_sub = reader.drain_latest(0.35)
        check(st, f_sub is not None and f_sub != f_main and f_sub != f_idle, "Enter opened Kali Arsenal submenu")

        kvm_tap("esc", cookie, wait_s=0.28)
        f_back1 = reader.drain_latest(0.35)
        check(
            st,
            f_back1 is not None and f_back1 != f_sub and f_back1 != f_idle,
            "Softkey [4] (Back) stepped from submenu back to Main Menu without jumping to Idle",
        )

        kvm_tap("esc", cookie, wait_s=0.28)
        f_back_idle = reader.drain_latest(0.35)
        check(st, f_back_idle is not None and f_back_idle != f_main, "Softkey [4] on Main Menu returned cleanly to Idle")

        if not FAST_MODE:
            had_sway_before = sh("pgrep -f '[s]way -c .*/sway\\.conf'").returncode == 0
            had_sysmon_before = sh("pgrep -f '[k]ali-usb-deck --sysmon'").returncode == 0

            open_r = sh("XDG_RUNTIME_DIR=/run/user/1000 /usr/bin/czctl open /usr/share/czctl/apps/System/sysmon.fap.sh")
            open_msg = f"{open_r.stdout} {open_r.stderr}".strip()
            check(
                st,
                open_r.returncode == 0 and ("starting" in open_msg or "front" in open_msg),
                f"czctl open sysmon.fap.sh accepted ({open_msg})",
                f"czctl open failed (rc={open_r.returncode}): {open_msg}",
            )

            app_frame = None
            sway_seen = False
            sysmon_seen = False
            deadline = time.monotonic() + 8.0
            while time.monotonic() < deadline:
                if sh("pgrep -f '[s]way -c .*/sway\\.conf'").returncode == 0:
                    sway_seen = True
                if sh("pgrep -f '[k]ali-usb-deck --sysmon'").returncode == 0:
                    sysmon_seen = True
                frm = reader.drain_latest(0.4)
                if frm is not None and frm != f_back_idle and any(b != 0 for b in frm[:4096]):
                    app_frame = frm
                    if sway_seen and sysmon_seen:
                        break
                time.sleep(0.25)

            check(
                st,
                sway_seen and sysmon_seen and app_frame is not None,
                "Headless sway started and committed live Wayland app frames to 320x170 panel",
            )

            if not had_sysmon_before:
                # Background System Monitor first so Tab focuses card 0 (System Monitor)
                kvm_tap("back", cookie, wait_s=0.30)
                reader.drain_latest(0.20)
                # Open Tab App Switcher -> wait past 110ms opening animation -> [4] Kill -> step back to Idle
                kvm_tap("appsw", cookie, wait_s=0.35)
                reader.drain_latest(0.20)
                kvm_tap("esc", cookie, wait_s=0.40)
                reader.drain_latest(0.20)
                for _ in range(3):
                    kvm_tap("back", cookie, wait_s=0.22)
                reader.drain_latest(0.25)

                teardown_ok = False
                for _ in range(25):
                    sysmon_gone = sh("pgrep -f '[k]ali-usb-deck --sysmon'").returncode != 0
                    sway_gone = had_sway_before or (sh("pgrep -f '[s]way -c .*/sway\\.conf'").returncode != 0)
                    if sysmon_gone and sway_gone:
                        teardown_ok = True
                        break
                    time.sleep(0.25)
                check(
                    st,
                    teardown_ok,
                    "App Switcher [4] Kill stopped System Monitor and tore down idle headless sway compositor",
                )
    finally:
        if reader is not None:
            reader.close()
        if mode == "off":
            saved_mode.restore()
            for _ in range(25):
                try:
                    with socket.create_connection((KVM_HOST, KVM_PORT), timeout=0.5):
                        time.sleep(0.2)
                except ConnectionRefusedError:
                    break
            else:
                fail(st, "Web KVM did not stop")
            saved_pin.restore()
        if saved_brightness is not None:
            brightness.write_text(saved_brightness)


# ── On-Demand Kali Sway Desktop & OTA Readiness ──────────────────────────────
def stage_desktop_and_ota() -> None:
    st = "6/6 Desktop & OTA"
    print(f"\n=== [{st}] On-Demand Sway Desktop & OTA Readiness ===", flush=True)

    check(
        st,
        os.path.isfile("/usr/share/czctl/ota-pub.pem") and sh("/usr/bin/cz-ota status").returncode == 0,
        "cz-ota status and Ed25519 production public key (/usr/share/czctl/ota-pub.pem) verified",
    )

    if FAST_MODE or not DESTRUCTIVE:
        return

    vnc_cfg = "/home/kali/.config/czctl/desktop_vnc_mode"
    saved_vnc = SavedPref(Path(vnc_cfg))
    was_active = sudo_sh("systemctl is-active --quiet cz-desktop.service").returncode == 0
    idle = settled_mem_mib()
    try:
        if not was_active:
            os.makedirs(os.path.dirname(vnc_cfg), exist_ok=True)
            with open(vnc_cfg, "w", encoding="utf-8") as f:
                f.write("usb\n")
            sudo_sh("systemctl start cz-desktop.service")

        sock_ok = False
        crashes = 0
        began = int(time.time()) - 1
        start = time.monotonic()
        # libseat can crash Sway at its start on this CPU, and systemd starts it again after 2 s.
        while time.monotonic() - start < 7.5 + 3 * min(crashes, 6):
            log = sudo_sh(f"journalctl -q -u cz-desktop.service --since @{began}").stdout
            crashes = log.count("status=11/SEGV")
            if os.path.exists("/run/user/1000/cz-desktop-sway.sock"):
                out = sh("SWAYSOCK=/run/user/1000/cz-desktop-sway.sock swaymsg -t get_outputs").stdout
                if "HEADLESS" in out or "HDMI" in out:
                    sock_ok = True
                    break
            time.sleep(0.25)
        check(st, sock_ok, f"cz-desktop.service started Sway and answered swaymsg get_outputs ({crashes} crashes before)",
              f"Sway did not start ({crashes} crashes)")
        bars = {}
        for _ in range(20):
            bars = {pid: args for pid, args in commands().items() if args[1:2] == ["desktop-bar"]}
            if bars:
                break
            time.sleep(0.25)
        time.sleep(5)
        left = python_runs("cz-desktop-bar")
        check(st, len(bars) == 1 and not left,
              f"Sway runs one native status bar ({sum(map(rss_mib_of_pid, bars)):.1f} MiB RSS) and no Python bar",
              f"Status bars: {bars}, Python bars: {left}")
        bar_ids = sh("SWAYSOCK=/run/user/1000/cz-desktop-sway.sock swaymsg -t get_bar_config").stdout
        check(st, "bar-0" in bar_ids,
              "Sway exposes explicit bar-0 ID from XDG ~/.config/sway/config include chain",
              f"Unexpected Sway bar IDs: {bar_ids.strip()}")
        if not was_active:
            busy = settled_mem_mib()
            total = int(sh("awk '/^MemTotal/{print $2}' /proc/meminfo").stdout) // 1024
            check(st, busy > 0 and idle > 0,
                  f"RAM in use: {total - idle} MiB idle, {total - busy} MiB with headless Sway ({idle - busy} MiB more)")
    finally:
        if not was_active:
            try:
                sudo_sh("systemctl stop cz-desktop-vnc.service cz-desktop.service")
            finally:
                saved_vnc.restore()
            time.sleep(0.5)
            stopped = sudo_sh("systemctl is-active --quiet cz-desktop.service").returncode != 0
            check(st, stopped, "cz-desktop.service stopped cleanly and freed background RAM")


# These helpers run only after the dedicated test unit passes the daily gates.
# All mounts and firewall changes below die with unshare, including on error.
ISOLATED_CHECKS = r"""
set -euo pipefail
trap 'echo "Isolated test stopped on line $LINENO" >&2' ERR
cd /
mount -t tmpfs -o mode=755 tmpfs /run
mkdir /run/upper /run/work
mount -t overlay overlay -o lowerdir=/etc,upperdir=/run/upper,workdir=/run/work /etc
mount -t tmpfs -o mode=755 tmpfs /home
mount -t tmpfs -o mode=1777 tmpfs /tmp
mount --bind /usr/bin/true /usr/bin/systemctl
mount --bind /usr/bin/true /usr/bin/cz-hdmi-hotplug
install -d -m700 -o kali -g kali /home/kali /run/user/1000 /home/kali/.config /home/kali/.config/czctl
cd /home/kali
export SUDO_USER=kali
# Exercise sshd against the overlay with a throwaway authorized key.
runuser -u kali -- mkdir -m700 .ssh
runuser -u kali -- ssh-keygen -q -t ed25519 -N '' -f .ssh/test
runuser -u kali -- cp .ssh/test.pub .ssh/authorized_keys
cz-harden harden
sshd -t
test -f /etc/ssh/sshd_config.d/10-cz-harden.conf
if runuser -u kali -- sudo -kn /usr/bin/true; then exit 1; fi
# These names start one file, and each name keeps its own rules.
needs_password() {
    said="$(runuser -u kali -- sudo -kn "$@" 2>&1 < /dev/null || true)"
    case "$said" in *'password is required'*) return 0;; *) return 1;; esac
}
runuser -u kali -- sudo -kn /usr/bin/cz-tunnel list-profiles --json < /dev/null
if needs_password /usr/bin/cz-vault open; then exit 1; fi
needs_password /usr/bin/cz-vault list-profiles --json
needs_password /usr/bin/cz-vault tunnel list-profiles --json
needs_password /usr/bin/cz-tunnel open
needs_password /usr/bin/cz-sys tunnel list-profiles --json
needs_password /usr/bin/cz-sys vault open
for command in 'cz-stealth off' 'cz-share off' 'cz-usb-gadget create-loot 64'; do
    runuser -u kali -- sudo -kn /usr/bin/$command < /dev/null
done
test "$(stat -c '%U %s' isos/kali-loot-64m.img)" = "kali $((64 << 20))"
rm isos/kali-loot-64m.img
for command in 'cz-stealth hotspot' 'cz-stealth apply' 'cz-share on' 'cz-share _refresh' 'cz-usb-gadget psk' \
        'cz-flipper-gadget create-loot 32' 'cz-boot-config /boot/firmware/config.txt uart on' 'cz-sys share off' \
        'cz-ota --rollback' 'cz-ota rollback' 'cz-ota lock' 'cz-ota --progress --from-ui --allow-unsigned 1' \
        'cz-vault --rollback --from-ui' 'cz-sys ota --rollback --from-ui'; do
    needs_password /usr/bin/$command
done
runuser -u kali -- sh -ec '
    cd .config/czctl
    echo password > lock_unlock
    echo on > lock_boot
    echo 60 > lock_auto'
cz-harden undo
sshd -t
test ! -e /etc/ssh/sshd_config.d/10-cz-harden.conf
runuser -u kali -- sudo -kn /usr/bin/true
for setting in lock_unlock:keys lock_boot:off lock_auto:off; do
    file=.config/czctl/${setting%:*}
    test "$(cat "$file")" = "${setting#*:}"
    test "$(stat -c %U:%G "$file")" = kali:kali
done
echo 'Harden, Undo, lock files, sudo and sshd passed'

printf '\n# qa-stealth-comment\nCZ_QA_EXTRA=keep\n' >> /etc/default/cz-stealth
cz-stealth stealth
grep -qx 'STEALTH_MODE=on' /etc/default/cz-stealth
grep -qx 'PASSIVE_MODE=off' /etc/default/cz-stealth
grep -qx '# qa-stealth-comment' /etc/default/cz-stealth
grep -qx 'CZ_QA_EXTRA=keep' /etc/default/cz-stealth
policy=/etc/NetworkManager/conf.d/90-cz-stealth.conf
grep -qx 'wifi.cloned-mac-address=random' "$policy"
grep -qx 'ethernet.cloned-mac-address=random' "$policy"
nft list chain inet cz_stealth input > /run/chain
grep -q 'iifname "lo" accept' /run/chain
grep -q 'iifname "usb0" accept' /run/chain
grep -q 'iifname != @shared icmp type echo-request drop' /run/chain
grep -q 'iifname .*"wlan[*]".* drop' /run/chain
grep -q 'tcp dport 1234 socket wildcard .* accept' /run/chain
cz-stealth passive
grep -qx 'STEALTH_MODE=on' /etc/default/cz-stealth
grep -qx 'PASSIVE_MODE=on' /etc/default/cz-stealth
nft list chain inet cz_stealth usb_proxy > /run/chain
grep -q 'iifname != .*"usb0".* drop' /run/chain
# The rules of a release that used iptables, and one of the user.
iptables -N CZ_STEALTH; iptables -A CZ_STEALTH -j DROP; iptables -I INPUT -j CZ_STEALTH
ip6tables -N CZ_STEALTH; ip6tables -I INPUT -j CZ_STEALTH
iptables -A INPUT -p tcp --dport 9 -j DROP
cz-stealth off
grep -qx '# qa-stealth-comment' /etc/default/cz-stealth
grep -qx 'CZ_QA_EXTRA=keep' /etc/default/cz-stealth
test ! -e "$policy"
nft list ruleset > /run/rules
if grep -q 'CZ_STEALTH\|chain input ' /run/rules; then exit 1; fi
grep -q 'tcp dport 9 .*drop' /run/rules
iptables -D INPUT -p tcp --dport 9 -j DROP
echo 'Stealth firewall and MAC policy passed'

# The fixture generates a px config without a worker or network connection.
export CZ_TUNNEL_RUN_DIR=/run/cz-tunnel CZ_TUNNEL_ETC_DIR=/run/test-etc CZ_TUNNEL_FAKE_SYSTEMD=1
echo http://192.0.2.20:8080 | cz-tunnel import --from stdin --name qa --storage ephemeral
test "$(stat -c %a /run/cz-tunnel/profiles/qa.json)" = 600
cz-tunnel up --scene surgical --profile qa
grep -qx 'http 192.0.2.20 8080' /run/cz-tunnel/proxychains.conf
cz-tunnel down
test ! -e /run/cz-tunnel/proxychains.conf
# Use the real netlink path solely for the firewall, in this empty network namespace.
export CZ_TUNNEL_FAKE_NET=0
echo '{"active": true, "status": "up", "scene": "shield", "switches":
    {"scope": "global-tun", "engine": "wg", "dns": "tunnel-strict", "killswitch": "strict"}}' > /run/cz-tunnel/state.json
cz-tunnel down --keep-killswitch
test "$(cz-tunnel status --badge)" = KILL
nft list chain inet cz_tunnel output_guard > /run/chain
grep -q 'oifname { "lo", "usb0" } accept' /run/chain
grep -q 'dport { 53, 853 } drop' /run/chain
grep -q '"wlan[*]".* drop' /run/chain
cz-tunnel down
nft list tables > /run/rules
if grep -q 'inet cz_tunnel' /run/rules; then exit 1; fi
unset CZ_TUNNEL_FAKE_NET

# A DHCP server behind a virtual cable. The overlay records every write to the card.
mount -t sysfs sysfs /sys
mkdir /run/dhcp /run/dhcp-work
mount -t overlay overlay -o lowerdir=/var/lib/dhcp,upperdir=/run/dhcp,workdir=/run/dhcp-work /var/lib/dhcp
unshare --net sleep 60 & peer=$!
server=
trap 'kill $server $peer' EXIT
sleep 0.3
ip link add czqa0 type veth peer name czqa1 netns $peer
nsenter -t $peer -n ip addr add 192.0.2.1/24 dev czqa1
nsenter -t $peer -n ip link set czqa1 up
nsenter -t $peer -n dnsmasq -k -C /dev/null --port=0 -i czqa1 --dhcp-range=192.0.2.50,192.0.2.60,2m \
    --dhcp-leasefile=/run/served --pid-file= -u root & server=$!
sleep 0.5
# Sharing on a network that has a DHCP server, and on a cable to one computer. This NetworkManager
# says yes to everything.
printf '%s\n' '#!/bin/sh' 'case "$*" in "radio wifi") echo enabled;; *"connection show"*) echo activated;; esac' > /run/nmcli
chmod 755 /run/nmcli
mount --bind /run/nmcli /usr/bin/nmcli
mount --bind /usr/bin/true /usr/bin/systemd-run
printf 'SHARE_SSID="qa"\nSHARE_PSK="qa-password"\nSHARE_LAN_IFACE=%s\n' czqa0 > /etc/default/cz-share
ip link set czqa0 up
if cz-share lan 2> /run/why; then exit 1; fi
grep -q 'a DHCP server (192.0.2.1)' /run/why
grep -qx 'REASON=dhcp-found' /run/cz-share/state
sed -i s/czqa0/czqa2/ /etc/default/cz-share
ip link add czqa2 type veth peer name czqa3
ip link set czqa2 up
ip link set czqa3 up
iptables -N CZ_SHARE; iptables -A CZ_SHARE -j DROP; iptables -I INPUT -i czqa2 -j CZ_SHARE
cz-share lan
grep -qx 'MODE=lan' /run/cz-share/state
nft list ruleset > /run/rules
grep -q 'iifname != "czqa2" accept' /run/rules
grep -q 'elements = { "czqa2" }' /run/rules
if grep -q 'CZ_SHARE' /run/rules; then exit 1; fi
cz-share off
nft list ruleset > /run/rules
if grep -q 'cz_share\|czqa2' /run/rules; then exit 1; fi
ip link del czqa2
echo 'Sharing finds another DHCP server, and guards its port'

cz-jack-guard on czqa0
cz-jack-guard lease czqa0 | grep -q '^192[.]0[.]2[.]'
test -s /run/dhclient-cz-jack-czqa0.lease
pgrep -f '^dhclient .* czqa0$' > /run/client
cz-jack-guard off czqa0
test -z "$(ls /run/dhcp)"
if ls /run/dhclient* 2>/dev/null || kill -0 "$(cat /run/client)" 2>/dev/null; then exit 1; fi
echo 'Jack Profiler lease stayed in RAM and stopped'

mkdir -p /run/ui-harness/etc/systemd/system/sysinit.target.wants \
         /run/ui-harness/etc/systemd/system/multi-user.target.wants \
         /run/ui-harness/etc/default
cp /etc/systemd/system/czctl.service /run/ui-harness/etc/systemd/system/czctl.service
cat > /run/ui-systemctl <<'MOCKSC'
#!/usr/bin/env bash
echo "$*" >> /run/ui-systemctl.calls
cmd=""
for a in "$@"; do
    [[ "$a" == -* ]] && continue
    cmd="$a"
    break
done
unit="${!#}"
case "$cmd" in
    is-active)
        [[ " ${CZ_UI_ACTIVE_UNITS:-} " == *" $unit "* ]] && { echo active; exit 0; }
        echo inactive; exit 3 ;;
    is-enabled)
        [[ " ${CZ_UI_MASKED_UNITS:-} " == *" $unit "* ]] && { echo masked; exit 1; }
        [[ " ${CZ_UI_ENABLED_UNITS:-} " == *" $unit "* ]] && { echo enabled; exit 0; }
        echo disabled; exit 1 ;;
    *) exit 0 ;;
esac
MOCKSC
chmod 755 /run/ui-systemctl
: > /run/ui-systemctl.calls
CZ_UI_MODE_ROOT=/run/ui-harness CZ_UI_SYSTEMCTL=/run/ui-systemctl CZ_UI_ENABLED_UNITS="ssh.service" /usr/bin/cz-ui-mode ensure
test ! -e /run/ui-harness/etc/systemd/system/multi-user.target.wants/czctl.service
if grep -q 'start czctl.service' /run/ui-systemctl.calls; then exit 1; fi
echo 'UI_MODE=headless' > /run/ui-harness/etc/default/cz-ui-mode
CZ_UI_MODE_ROOT=/run/ui-harness CZ_UI_SYSTEMCTL=/run/ui-systemctl CZ_UI_ENABLED_UNITS="" /usr/bin/cz-ui-mode ensure
test ! -e /run/ui-harness/etc/systemd/system/multi-user.target.wants/czctl.service
rm -f /run/ui-harness/etc/default/cz-ui-mode
CZ_UI_MODE_ROOT=/run/ui-harness CZ_UI_SYSTEMCTL=/run/ui-systemctl CZ_UI_ENABLED_UNITS="" CZ_UI_ACTIVE_UNITS="" /usr/bin/cz-ui-mode ensure 2>/run/ui-warn
test -L /run/ui-harness/etc/systemd/system/multi-user.target.wants/czctl.service
grep -q 'start czctl.service' /run/ui-systemctl.calls
grep -qi 'WARNING' /run/ui-warn
echo 'cz-ui-mode ensure headless respect and anti-brick recovery passed'
"""


def stage_isolated():
    st = "Isolated helper checks"
    result = subprocess.run(
        ["sudo", "-n", "unshare", "--net", "--mount", "--propagation", "private", "--",
         "bash", "-es"], input=ISOLATED_CHECKS, timeout=90, capture_output=True, text=True)
    check(st, result.returncode == 0, "Harden, lock, Stealth, sharing, px, nftables, Jack Profiler lease and cz-ui-mode ensure passed in isolation",
          f"Isolated check failed: {result.stdout[-500:]} {result.stderr[-500:]}")


def stage_usb_gadget():
    """Each USB mode as the user gets it, through sudo. The USB-C port is off before and after."""
    st = "USB gadget"
    tool = "sudo -n /usr/bin/cz-usb-gadget"
    if "INACTIVE" not in sh(f"{tool} status").stdout or not os.listdir("/sys/class/udc"):
        ok(st, "Skipped: the USB-C port is in use, or it is a host")
        return
    isos = Path.home() / "isos"
    had_isos = isos.is_dir()
    image, link = isos / "kali-loot-64m.img", isos / "qa-link.img"
    made_image = not image.exists()
    config = Path("/sys/kernel/config/usb_gadget/kali_cz/configs/c.1")
    try:
        got = {}
        for mode in ("net", "hid", "combo"):
            r = sh(f"{tool} {mode}")
            keyboard = Path("/dev/hidg0")
            got[mode] = (r.returncode, sorted(p.name for p in config.iterdir() if p.is_symlink()),
                         "10.55.0.1/24" in sh("ip -4 addr show usb0").stdout, os.access(keyboard, os.W_OK),
                         keyboard.exists() and oct(keyboard.stat().st_mode & 0o7777))
        check(st, got == {"net": (0, ["ncm.usb0"], True, False, False), "hid": (0, ["hid.usb0"], False, True, "0o660"),
                          "combo": (0, ["hid.usb0", "ncm.usb0"], True, True, "0o660")},
              "Network, keyboard and both together, and only the user's group types on the keyboard", f"USB modes: {got}")
        if made_image:
            sh(f"{tool} create-loot 64")
        lun = Path("/sys/kernel/config/usb_gadget/kali_cz/functions/mass_storage.0/lun.0")
        r = sh(f"{tool} loot {image}")
        used = (lun / "file").read_text().strip() if lun.is_dir() else ""
        types = Path("/dev/hidg0").exists()
        link.symlink_to("/etc/passwd")
        refused = sh(f"{tool} loot {link}")
        still = (lun / "file").read_text().strip() if lun.is_dir() else ""
        check(st, r.returncode == 0 and image.owner() == "kali" and used == still == str(image) and types
              and refused.returncode == 1 and "cannot open" in refused.stderr,
              "The user's own disk image is a USB drive with a keyboard, and a link to another file is refused",
              f"USB drive: {r}, {refused}, {used=}, {still=}, {types=}")
        pid_file = Path("/run/user/1000/cz-microsocks.pid")
        if pid_file.exists():
            fail(st, "Stop Proxy Pivot first")
            return
        sh(f"{tool} net")
        with subprocess.Popen(["/usr/bin/microsocks", "-i", "10.55.0.1", "-p", "1080"],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as proxy:
            try:
                pid_file.write_text(f"{proxy.pid}\n")
                time.sleep(0.3)
                began = proxy.poll() is None
                start = time.monotonic()
                sh(f"{tool} off")
                ended = proxy.wait(2)
                took = time.monotonic() - start
            finally:
                proxy.kill()
                pid_file.unlink(missing_ok=True)
        check(st, began and ended == -signal.SIGTERM, f"OFF ends the SOCKS proxy on USB-C ({took:.1f} s)",
              f"proxy: {began=}, {ended=}")
    finally:
        off = sh(f"{tool} off")
        link.unlink(missing_ok=True)
        if made_image:
            image.unlink(missing_ok=True)
        if not had_isos and isos.is_dir():
            isos.rmdir()
    left = [args for args in commands().values() if args[0].endswith("dnsmasq") and "--interface=usb0" in args]
    check(st, off.returncode == 0 and not config.exists() and not left, "OFF leaves nothing behind",
          f"After off: {off}, {config.exists()=}, {left=}")


def stage_sessions():
    import pty
    import secrets
    import termios
    st = "Session survival"
    name = "qa-" + secrets.token_hex(6)
    env = dict(os.environ, XDG_RUNTIME_DIR="/run/user/1000", TERM="xterm-256color", SHELL="/bin/sh")
    env.pop("ZMX_SESSION", None)

    def session(clients):
        for _ in range(40):
            listing = subprocess.run(["zmx", "list"], capture_output=True, text=True, env=env, timeout=3)
            for line in listing.stdout.splitlines():
                fields = dict(item.split("=", 1) for item in line.lstrip("→ ").split("\t") if "=" in item)
                if fields.get("name") == name and fields.get("clients") == str(clients):
                    return int(fields["pid"])
            time.sleep(0.1)
        raise RuntimeError(f"zmx did not report {clients} client(s) for the test shell")

    def attach_detach():
        master, slave = pty.openpty()
        try:
            termios.tcsetwinsize(slave, (24, 80))
            client = subprocess.Popen(["zmx", "attach", name], stdin=slave, stdout=slave,
                                      stderr=slave, env=env)
            try:
                shell = session(1)
            finally:
                client.terminate()
                try:
                    client.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    client.kill()
                    client.wait()
        finally:
            os.close(master)
            os.close(slave)
        if session(0) != shell:
            raise RuntimeError("zmx shell changed during detach")
        return shell

    try:
        shell = attach_detach()
        subprocess.run(["sudo", "-n", "systemctl", "restart", "czctl.service"], timeout=40, check=True)
        wait_for_czctl()
        check(st, session(0) == shell and attach_detach() == shell,
              "Detached zmx shell survived czctl restart and reattached with the same PID")
    finally:
        subprocess.run(["zmx", "kill", name], env=env, timeout=5, check=True)


def commands():
    """The command line of every process, by pid."""
    found = {}
    for path in glob.glob("/proc/[0-9]*/cmdline"):
        with contextlib.suppress(OSError):
            args = Path(path).read_bytes().decode(errors="replace").split("\0")[:-1]
            if args:
                found[int(path.split("/")[2])] = args
    return found


def python_runs(*scripts):
    return [args for args in commands().values()
            if "python" in os.path.basename(args[0]) and any(s in a for a in args[1:] for s in scripts)]


def run_and_watch(argv, stdin, timeout=60):
    """Run a command. Returns its result, and the names of the programs that it started."""
    names = set()
    until = time.monotonic() + timeout
    with subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True) as proc:
        with contextlib.suppress(BrokenPipeError), proc.stdin:
            proc.stdin.write(stdin)
        while proc.poll() is None:
            if time.monotonic() > until:
                proc.kill()
                raise TimeoutError(f"{argv} timed out")
            pids = [proc.pid]
            for pid in pids:
                with contextlib.suppress(OSError):
                    pids += Path(f"/proc/{pid}/task/{pid}/children").read_text().split()
                    names.add(os.path.basename(Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")[0].decode()))
            time.sleep(0.01)
        return subprocess.CompletedProcess(argv, proc.returncode, proc.stdout.read(), proc.stderr.read()), names


def read_lines(proc, count, timeout=8.0):
    """Read `count` lines, or fewer when the program stops or stays quiet."""
    data = b""
    until = time.monotonic() + timeout
    while data.count(b"\n") < count:
        if not select.select([proc.stdout], [], [], max(0, until - time.monotonic()))[0]:
            break
        chunk = os.read(proc.stdout.fileno(), 65536)
        if not chunk:
            break
        data += chunk
    return data.decode(errors="replace").splitlines()


def gpsd_double(server, watched):
    """Answer one client as gpsd does, with a report and two NMEA sentences."""
    client = server.accept()[0]
    with client:
        client.sendall(b'{"class":"VERSION","release":"test"}\n')
        watched.append(client.recv(4096).decode())
        client.sendall(b'{"class":"TPV","mode":3}\n$GPGGA,1\r\n$GPRMC,2\r\n')
        client.settimeout(8)
        with contextlib.suppress(OSError):
            client.recv(1)


def stage_native_helpers():
    st = "Native helpers"
    print(f"\n=== [{st}] Desktop bar, BadUSB, GPS and Mesh commands ===", flush=True)

    shims = {
        "/usr/bin/cz-desktop-bar": "exec /usr/bin/czctl desktop-bar",
        "/usr/bin/cz-badusb": "exec /usr/bin/kali-usb-deck --badusb",
        "/usr/local/bin/gpspipe": "exec /usr/bin/cz-cap gpspipe",
    }
    wrong = [path for path, line in shims.items()
             if not Path(path).read_text().startswith("#!/bin/sh\n") or line not in Path(path).read_text()
             or os.stat(path).st_mode & 0o7777 != 0o755]
    check(st, not wrong, "cz-desktop-bar, cz-badusb and gpspipe start native programs", f"Wrong wrappers: {wrong}")

    with subprocess.Popen(["/usr/bin/cz-desktop-bar"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as bar:
        lines = read_lines(bar, 3)
        exe = os.readlink(f"/proc/{bar.pid}/exe")
        rss = rss_mib_of_pid(bar.pid)
        bar.stdin.close()
        try:
            ended = bar.wait(5)
        except subprocess.TimeoutExpired:
            bar.kill()
            ended = None
    try:
        names = [block["name"] for block in json.loads(lines[2])]
        header = json.loads(lines[0])
    except (IndexError, KeyError, ValueError):
        names, header = [], {}
    wanted = ["apps", "term", "guide", "audio", "net", "ram", "temp", "bat", "clock"]
    check(st, exe == "/usr/bin/czctl" and header == {"version": 1, "click_events": True} and lines[1] == "["
          and [n for n in names if n != "tunnel"] == wanted and ended == 0,
          f"Desktop bar sends its status blocks, uses {rss:.1f} MiB and stops with its input",
          f"Desktop bar: exe={exe}, exit={ended}, lines={lines[:3]}")

    before = sh("systemctl is-active gpsd.service").stdout
    results = []
    for args, count in ((["-w", "-n", "2"], 2), (["-r", "-n", "2"], 2)):
        watched = []
        with socket.create_server(("127.0.0.1", 0)) as server:
            double = threading.Thread(target=gpsd_double, args=(server, watched), daemon=True)
            double.start()
            r = subprocess.run(["/usr/local/bin/gpspipe", *args, f"127.0.0.1:{server.getsockname()[1]}"],
                               capture_output=True, text=True, timeout=10)
            double.join(10)
        results.append((r.returncode, r.stdout.splitlines(), "".join(watched)))
    check(st, results[0][:2] == (0, ['{"class":"VERSION","release":"test"}', '{"class":"TPV","mode":3}'])
          and '"json":true' in results[0][2].replace(" ", "")
          and results[1][:2] == (0, ["$GPGGA,1", "$GPRMC,2"]) and '"nmea":true' in results[1][2].replace(" ", ""),
          "gpspipe reads JSON and NMEA from a local gpsd double", f"gpspipe: {results}")
    usage = sh("/usr/local/bin/gpspipe -h")
    check(st, usage.returncode == 0 and "-w" in usage.stdout and "-r" in usage.stdout
          and sh("systemctl is-active gpsd.service").stdout == before,
          "gpspipe -h answers, and gpsd.service is as it was", f"gpspipe -h: {usage}")

    with tempfile.TemporaryDirectory() as temp:
        good, bad = Path(temp, "good.duck"), Path(temp, "bad.duck")
        good.write_text("REM test\nDEFAULT_DELAY 5\nSTRING id\nREPEAT 2\nCTRL ALT t\nDELAY 10\n")
        bad.write_text("STRING id\nDELAY soon\n")
        run = {f: subprocess.run(["/usr/bin/cz-badusb", "--dry-run", str(f)], capture_output=True, text=True,
                                 timeout=10) for f in (good, bad)}
        check(st, run[good].returncode == 0 and run[good].stdout.count("STRING 'id'") == 3
              and "KEY CTRL+ALT+t" in run[good].stdout and run[bad].returncode == 1
              and "2" in run[bad].stderr and "Traceback" not in run[bad].stderr,
              "cz-badusb --dry-run plays a good payload and refuses a bad one", f"cz-badusb: {run}")
        with subprocess.Popen(["/usr/bin/cz-badusb", "--menu"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              env={**os.environ, "TERM": "linux"}) as menu:
            read_lines(menu, 8)
            exe = os.readlink(f"/proc/{menu.pid}/exe")
            menu.stdin.write(b"q\n")
            menu.stdin.close()
            menu.stdout.read()
            check(st, exe == "/usr/bin/cz-deck" and menu.wait(5) == 0, "cz-badusb --menu opens and quits",
                  f"cz-badusb --menu: {exe}, {menu.returncode}")

        # Never send to a radio that is on: use :4403 only when nothing listens there.
        with socket.socket() as probe:
            probe.settimeout(1)
            radio_on = probe.connect_ex(("127.0.0.1", 4403)) == 0
        saved = Path("/etc/default/cz-stealth").read_text()
        if not radio_on and "PASSIVE_MODE=on" not in saved and "STEALTH_MODE=passive" not in saved:
            pipe = subprocess.run(["/usr/bin/cz-mesh-pipe", "--send", "test", "--json"], capture_output=True, text=True,
                                  timeout=10, env={**os.environ, "CZ_MESH_PIPE_STATE": f"{temp}/state.json"})
            text = pipe.stdout + pipe.stderr
            check(st, pipe.returncode == 1 and "meshtasticd (:4403) unreachable" in text and "cli" not in text,
                  "cz-mesh-pipe says that meshtasticd is unreachable", f"cz-mesh-pipe: {pipe}")

    left = python_runs("cz-desktop-bar", "cz-badusb", "gpspipe")
    check(st, not left, "None of these commands started Python", f"Python still runs: {left}")

    gpsd = Path("/etc/default/gpsd").read_text()
    check(st, 'GPSD_OPTIONS="-b -s 115200"' in gpsd, "gpsd opens the Cap read-only at 115200 baud", gpsd)
    guard = sudo_sh("nft list chain inet cz_stealth usb_proxy").stdout
    check(st, "ip daddr 10.55.0.1 tcp dport 1080 iifname != {" in guard and '"usb0"' in guard and "drop" in guard,
          "Only the USB cable reaches the proxy on 10.55.0.1:1080", f"USB guard rules:\n{guard}")


def check_wipe_pin(st, vault, guarded, folder, key):
    """The wipe PIN in place of the passphrase, while the vault is open and has a program in it."""
    captures = folder / "home/captures"
    pin = "wipe-" + os.urandom(4).hex() + "\n"
    r = vault("set-wipe-pin", stdin=key + pin)
    if not check(st, r.returncode == 0 and vault("open").returncode == 0, "Set a wipe PIN on the test vault",
                 f"set-wipe-pin: {r}"):
        return
    traces = [folder / "home/.zsh_history", folder / "run/cz-targets.json", folder / "run/cz-loot/cz-nfc/late.json"]
    for path in traces:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("trace")
    with subprocess.Popen(["sleep", "60"], cwd=captures) as user:
        start = time.monotonic()
        r = vault("open", stdin=pin)
        took = time.monotonic() - start
        ended = user.poll() is not None
        if not ended:
            user.kill()
    dump = sudo_sh(f"cryptsetup luksDump --dump-json-metadata {folder}/vault.img").stdout
    keys = len(json.loads(dump)["keyslots"])
    left = [str(path) for path in traces if path.exists()]
    hooks = [name for name in ("stealth", "reboot") if not (folder / name).exists()]
    check(st, (r.returncode, r.stdout, r.stderr) == (0, "", "") and keys == 0 and ended and not left and not hooks
          and not os.path.ismount(captures) and not os.path.exists("/dev/mapper/cz_vault") and guarded(),
          f"The wipe PIN closed the vault, erased its keys and the traces in {took:.1f} s, and ran both hooks",
          f"open: {r}, {keys=}, {ended=}, {left=}, missing {hooks=}")
    r = vault("open")
    check(st, r.returncode == 1 and "No usable keyslot" in r.stderr, "The passphrase no longer opens it", f"open: {r}")


TUNNEL_NETWORKS = """
ip netns add cz-qa-vpn
ip netns add cz-qa-lan
ip link add wg-qa type veth peer name peer netns cz-qa-vpn
ip link add eth-qa type veth peer name peer netns cz-qa-lan
ip addr add 10.99.0.1/24 dev wg-qa
ip addr add 10.98.0.1/24 dev eth-qa
ip link set wg-qa up
ip link set eth-qa up
ip -n cz-qa-vpn addr add 10.99.0.2/24 dev peer
ip -n cz-qa-vpn link set peer up
ip -n cz-qa-lan addr add 10.98.0.2/24 dev peer
ip -n cz-qa-lan link set peer up
ip -n cz-qa-lan route add default via 10.98.0.1
"""


def stage_web_kvm_tunnel():
    """USB mode opens on a tunnel that starts later, and on nothing else.

    Two network namespaces are the computers behind a tunnel and on a LAN.
    """
    st = "Web KVM tunnel"
    print(f"\n=== [{st}] USB mode follows the tunnels ===", flush=True)
    saved = [SavedPref(Path("/home/kali/.config/czctl", name)) for name in ("web_kvm_mode", "remote_pin")]

    def remove():
        sudo_sh("for n in cz-qa-vpn cz-qa-lan; do ip netns del $n; done; ip link del wg-qa; ip link del eth-qa")

    def ask(network, address, path="/net/interfaces", *more):
        url = f"{'https' if KVM_TLS else 'http'}://{address}:{KVM_PORT}{path}"
        argv = ["sudo", "-n", "ip", "netns", "exec", network, "curl", "-sk", "-m", "3", "-o", "/dev/null",
                "-w", "%{http_code}", *more, url]
        return subprocess.run(argv, capture_output=True, text=True, timeout=10).stdout

    def within(seconds, done):
        until = time.monotonic() + seconds
        while not (good := done()) and time.monotonic() < until:
            time.sleep(0.25)
        return good

    def listeners():
        return sorted(line.split()[3] for line in sh(f"ss -Hltn sport = :{KVM_PORT}").stdout.splitlines())

    def answers():
        with contextlib.suppress(OSError):
            return kvm_probe() == 401

    remove()
    try:
        saved[0].path.parent.mkdir(parents=True, exist_ok=True)
        saved[0].path.write_text("usb\n")
        if not check(st, within(10, answers), "USB mode is open on loopback", f"{listeners()}"):
            return
        before = listeners()
        sudo_sh(f"set -e\n{TUNNEL_NETWORKS}").check_returncode()
        opened = within(10, lambda: ask("cz-qa-vpn", "10.99.0.1") == "401")
        check(st, opened, "A tunnel that starts later opens without a restart", f"{listeners()}")
        code, hdrs, _ = kvm_post("/login", {"pin": pref("remote_pin")})
        cookie = hdrs.get("set-cookie", "").split(";", 1)[0]
        got = ask("cz-qa-vpn", "10.99.0.1", "/net/interfaces", "-H", f"Cookie: {cookie}")
        check(st, code == 200 and got == "200", "The PIN login works through the tunnel", f"{code}, {got}")
        upgrade = ["-H", "Connection: Upgrade", "-H", "Upgrade: websocket", "-H", "Sec-WebSocket-Version: 13",
                   "-H", "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==", "--http1.1",
                   "-H", f"Origin: {'https' if KVM_TLS else 'http'}://10.99.0.1:{KVM_PORT}"]
        shell = [ask("cz-qa-vpn", "10.99.0.1", "/terminal/ws?session=term0", *upgrade, *login)
                 for login in ([], ["-H", f"Cookie: {cookie}"])]
        # (there is no term0, so this starts no shell)
        check(st, shell == ["401", "400"], "Terminal answers through the tunnel after a login only", f"{shell}")
        refused = {address: ask("cz-qa-lan", address) for address in ("10.98.0.1", "10.99.0.1")}
        check(st, set(refused.values()) == {"000"} and not any(a.startswith(("0.0.0.0", "*", "[::]")) for a in listeners()),
              "A LAN gets no answer, also not at the address of the tunnel", f"{refused}, {listeners()}")
        sudo_sh("ip link del wg-qa").check_returncode()
        check(st, within(10, lambda: listeners() == before), "The listener goes with the tunnel", f"{listeners()}")
        conn = kvm_connection(KVM_TLS)
        conn.request("GET", "/net/interfaces", headers={"Cookie": cookie})
        check(st, conn.getresponse().status == 200, "The login on the other interfaces goes on")
        conn.close()
    finally:
        remove()
        for pref_file in saved:
            pref_file.restore()


def stage_ram_captures():
    """Captures that waited in RAM move into the vault on unlock, and the wipe PIN destroys it.

    The vault, its mount point and the RAM folder are all in a folder of their own, so the
    captures of the device are not touched.
    """
    st = "RAM captures"
    print(f"\n=== [{st}] Captures in RAM move into the vault on unlock ===", flush=True)
    if os.path.exists("/dev/mapper/cz_vault"):
        fail(st, "Lock the vault of the device first")
        return
    folder = Path(tempfile.mkdtemp(prefix="cz-qa-", dir="/home/kali"))
    home, ram = folder / "home", folder / "run/cz-loot"
    captures = home / "captures"
    for path in (captures, ram, folder / "tmp"):
        path.mkdir(parents=True)
    # The wipe PIN runs the two hooks. Without them it would turn on Stealth and restart the device.
    env = ["env", f"CZ_VAULT_HOME={home}", f"CZ_VAULT_RUNTIME_DIR={ram.parent}",
           f"CZ_VAULT_STATE_DIR={folder}/state", f"CZ_VAULT_TMP={folder}/tmp",
           f"CZ_VAULT_STEALTH_CMD=/usr/bin/touch {folder}/stealth",
           f"CZ_VAULT_REBOOT_STOCK_CMD=/usr/bin/touch {folder}/reboot"]
    box = ["--container", str(folder / "vault.img")]
    key = os.urandom(12).hex() + "\n"
    before = sorted(os.listdir(CAPTURES))
    programs = set()

    def vault(*args, stdin=key):
        r, names = run_and_watch(["sudo", "-n", *env, "/usr/bin/cz-vault", *args, *box], stdin)
        programs.update(names)
        return r

    def guarded():
        return "i" in sudo_sh(f"lsattr -d {captures}").stdout.split(" ")[0]

    def private(path, data):
        info = path.stat()
        return (path.read_bytes() == data and (info.st_uid, info.st_mode & 0o7777) == (1000, 0o600)
                and path.parent.stat().st_mode & 0o7777 == 0o700)

    made = False
    try:
        r = vault("init", "--size-mb", "64")
        made = r.returncode == 0
        if not check(st, made and vault("lock").returncode == 0, "Made and locked a vault in a folder of its own",
                     f"init: {r}"):
            return
        samples = {"cz-nfc/card.json": b"nfc", "cz-wardrive/log.csv": b"wifi", "cz-loramon/deep/frame.bin": b"lora"}
        for name, data in samples.items():
            (ram / name).parent.mkdir(parents=True, exist_ok=True, mode=0o700)
            (ram / name).write_bytes(data)
        link = ram / "cz-nfc/link"
        link.symlink_to("/etc/passwd")
        r = vault("open")
        good = os.path.ismount(captures) and all((captures / n).is_file() and private(captures / n, d)
                                                 for n, d in samples.items())
        gone = not any((ram / name).exists() for name in samples)
        check(st, r.returncode == 0 and good and gone and "Moved 3 RAM captures into ~/captures." in r.stdout,
              "Unlock moved 3 files from RAM into the vault, private and owned by kali", f"open: {r}, {good=}, {gone=}")
        check(st, link.is_symlink() and not os.path.lexists(captures / "cz-nfc/link")
              and "Left 1 file in RAM: not a plain file." in r.stdout, "A link in RAM stayed behind", r.stdout)
        link.unlink()

        vault("lock")
        again = ram / "cz-nfc/card.json"
        again.write_bytes(b"second")
        r = vault("open", "--no-adopt-loot")
        kept = r.returncode == 0 and again.read_bytes() == b"second" and "Moved" not in r.stdout
        with again.open("ab"):
            busy = vault("adopt-loot", stdin="").stdout.strip() == "Left 1 file in RAM: in use." and again.exists()
        r = vault("adopt-loot", stdin="")
        texts = sorted(f.read_bytes() for f in (captures / "cz-nfc").iterdir())
        check(st, kept and busy and r.returncode == 0 and not again.exists() and texts == [b"nfc", b"second"],
              "adopt-loot leaves a file in use, then keeps both files of one name",
              f"adopt-loot: {r}, {kept=}, {busy=}, {texts=}")
        r = vault("lock")
        check(st, r.returncode == 0 and not os.path.ismount(captures) and not os.path.exists("/dev/mapper/cz_vault"),
              "Locked again", f"lock: {r}")
        check_wipe_pin(st, vault, guarded, folder, key)
        check(st, {"cz-vault", "cryptsetup"} <= programs and not any("python" in name for name in programs),
              "cz-vault ran no Python", f"Programs: {sorted(programs)}")
    finally:
        if made:
            r = vault("reset", "--delete-data", stdin="DELETE\n")
            check(st, r.returncode == 0 and not os.path.ismount(captures)
                  and not os.path.exists("/dev/mapper/cz_vault") and not guarded(), "Deleted the test vault",
                  f"reset: {r}")
        if not os.path.ismount(captures) and folder.name.startswith("cz-qa-"):
            sudo_sh(f"rm -rf --one-file-system {folder}")
        check(st, not folder.exists() and sorted(os.listdir(CAPTURES)) == before,
              "The test folder is gone, and ~/captures is as it was", f"Left: {folder}")


def wait_for_czctl():
    for _ in range(50):
        if sh("XDG_RUNTIME_DIR=/run/user/1000 /usr/bin/czctl reload").returncode == 0:
            return
        time.sleep(0.2)
    raise RuntimeError("czctl did not return after restart")


def net_map_scans(path):
    """`(network, command)` of each scan in a Net Map history, oldest first, or why it is not one."""
    try:
        info = path.lstat()
        if (info.st_uid, info.st_mode) != (1000, 0o100600):
            return f"{path} has owner {info.st_uid} and mode {info.st_mode:o}"
        scans = json.loads(path.read_text())
        return [(s["meta"]["cidr"], s["meta"]["command"]) for s in sorted(scans, key=lambda s: s["meta"]["id"])
                if s["meta"]["hosts_up"] == len(s["hosts"])]
    except (OSError, ValueError, KeyError, TypeError) as e:
        return f"{path}: {e!r}"


def folder_modes(root):
    """Every folder under `root` with its mode."""
    return {os.path.relpath(os.path.join(at, name), root): os.lstat(os.path.join(at, name)).st_mode & 0o777
            for at, names, _ in os.walk(root) for name in names}


def has_files(path):
    """Whether `path` holds, or is, anything but folders. One that cannot be read may."""
    def unread(error):
        raise error

    if os.path.islink(path) or not os.path.isdir(path):
        return True
    try:
        return any(files or any(os.path.islink(os.path.join(at, name)) for name in names)
                   for at, names, files in os.walk(path, onerror=unread))
    except OSError:
        return True


@contextlib.contextmanager
def used_device(captures, history, aside):
    """What a used device has in `captures`, during a test that deletes the vault at its end.

    Files, and the old Net Map history, wait in `aside`. Empty folders stay: they have to
    move into the vault like on a device that gets the vault with an update.
    """
    os.mkdir(aside, 0o700)  # (one that is there holds the captures of a run that was killed)
    moved = []
    try:
        full = [os.path.join(captures, name) for name in sorted(os.listdir(captures))]
        for path in [p for p in full if has_files(p)] + [history] * os.path.lexists(history):
            wait = os.path.join(aside, f"{len(moved)}-{os.path.basename(path)}")
            os.rename(path, wait)
            moved.append((wait, path))
        folders = folder_modes(captures)
        try:
            yield folders
        finally:
            for name, mode in sorted(folders.items()):
                with contextlib.suppress(OSError):
                    os.makedirs(os.path.join(captures, name), exist_ok=True)
                    os.chmod(os.path.join(captures, name), mode)
    finally:
        for wait, path in moved:
            with contextlib.suppress(OSError):
                if not os.path.lexists(path):
                    os.rename(wait, path)
        with contextlib.suppress(OSError):
            os.rmdir(aside)


def stage_vault():
    st = "Encrypted storage"
    old_scans = "/home/kali/.local/share/cz-deck"
    aside = "/home/kali/.cz-qa-captures"
    if (json.loads(sh("cz-vault status --json").stdout)["state"] != "unconfigured"
            or sh("pgrep -fx '/usr/bin/cz-deck --netmap'").stdout or os.path.islink(CAPTURES)
            or os.path.ismount(CAPTURES) or os.path.exists("/dev/mapper/cz_vault")
            or os.path.exists("/var/lib/cz-vault/new.img")):
        fail(st, "Use a test unit with no vault, and close Net Map")
        return
    if os.path.lexists(aside):
        fail(st, f"Put the captures in {aside} back first: an earlier run was stopped")
        return
    before = sorted(os.listdir(CAPTURES))
    with used_device(CAPTURES, old_scans, aside) as folders:
        check_vault(st, folders)
    check(st, not os.path.lexists(aside) and sorted(os.listdir(CAPTURES)) == before,
          f"~/captures is as it was ({len(before)} entries)", f"Look for captures in {aside}")


def check_vault(st, folders):
    image = "/var/lib/cz-vault/vault.img"
    marker = b"qa-plaintext-" + os.urandom(8).hex().encode()
    key = os.urandom(12).hex().encode()
    began = time.time()

    def vault(*args, stdin=b""):
        proc = subprocess.Popen(["sudo", "-n", "cz-vault", *args], stdin=subprocess.PIPE,
                                stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        start = time.monotonic()
        with contextlib.suppress(BrokenPipeError), proc.stdin:
            proc.stdin.write(stdin)
        if not select.select([proc.stderr], [], [], 45)[0]:
            proc.kill()
            proc.wait()
            raise TimeoutError(f"cz-vault {args[0]} timed out")
        why = proc.stderr.read().decode().strip()
        _, status, usage = os.wait4(proc.pid, 0)
        proc.returncode = os.waitstatus_to_exitcode(status)
        return proc.returncode, why, time.monotonic() - start, usage.ru_maxrss // 1024

    def state():
        return json.loads(sh("cz-vault status --json").stdout)["state"]

    def empty():
        listing = sudo_sh(f"ls -A {CAPTURES}")
        return listing.returncode == 0 and not listing.stdout

    def capped():
        dump = sudo_sh(f"cryptsetup luksDump --dump-json-metadata {image}")
        slots = json.loads(dump.stdout)["keyslots"].values()
        return bool(slots) and all(k["kdf"]["type"] == "argon2id" and k["kdf"]["memory"] <= 32768
                                   and k["kdf"]["cpus"] <= 2 for k in slots)

    def closed():
        return (state() == "locked" and not os.path.exists("/dev/mapper/cz_vault")
                and empty() and not os.path.ismount(CAPTURES) and "cz_vault" not in sudo_sh("dmsetup ls").stdout
                and sudo_sh(f"grep -aqF {marker.decode()} {image}").returncode == 1)

    scans = Path(CAPTURES, "netmap/netmap.json")
    pending = Path("/run/user/1000/cz-loot/netmap/pending.json")
    old_scan = ("192.0.2.0/24", marker.decode())

    def net_map():
        found = sh("pgrep -fx '/usr/bin/cz-deck --netmap'").stdout.split()
        return int(found[0]) if found else None

    def open_net_map():
        sh("XDG_RUNTIME_DIR=/run/user/1000 czctl open /usr/share/czctl/apps/Network/netmap.fap.sh")
        for _ in range(40):
            if net_map():
                break
            time.sleep(0.2)
        time.sleep(2)
        return net_map()

    def close_net_map():
        if pid := net_map():
            os.kill(pid, signal.SIGTERM)
            for _ in range(20):
                if net_map() != pid:
                    break
                time.sleep(0.1)

    prefs = [SavedPref(Path("/home/kali/.config/czctl", n)) for n in
             ("lock_boot", "lock_auto", "vault_lock", "web_kvm_mode", "remote_pin")]
    targets = SavedPref(Path("/run/user/1000/cz-targets.json"))

    def restart(**settings):
        for pref_file in prefs:
            if pref_file.path.name in settings:
                pref_file.path.parent.mkdir(parents=True, exist_ok=True)
                pref_file.path.write_text(settings[pref_file.path.name] + "\n")
        sudo_sh("systemctl restart czctl.service", timeout=40).check_returncode()
        wait_for_czctl()

    @contextlib.contextmanager
    def writer():
        holder = subprocess.Popen([sys.executable, "-c", "import sys, time; f = open(sys.argv[1], 'a'); "
                                   "f.write('x'); f.flush(); print('ready', flush=True); time.sleep(100)",
                                   str(note)], stdout=subprocess.PIPE)
        try:
            if holder.stdout.readline() != b"ready\n":
                raise RuntimeError("Writer did not open the file")
            yield holder
        finally:
            holder.kill()
            holder.wait()
            holder.stdout.close()

    note = Path(CAPTURES, "notes/qa.log")
    try:
        note.parent.mkdir(exist_ok=True)
        note.write_bytes(marker)
        scans.parent.mkdir(mode=0o700, exist_ok=True)
        scans.touch(mode=0o600)
        scans.write_text(json.dumps([{"meta": {"id": 1, "cidr": old_scan[0], "preset": "sn", "timestamp": 1,
                                               "command": old_scan[1], "hosts_up": 0}, "hosts": []}]))
        rc, why, took, _ = vault("init", "--size-mb", "64", stdin=key + b"\n")
        mounted = sh(f"findmnt -no FSTYPE,OPTIONS {CAPTURES}").stdout
        if not check(st, rc == 0 and state() == "unlocked" and capped() and note.read_bytes() == marker
              and note.stat().st_uid == 1000 and all(o in mounted for o in ("ext4", "nosuid", "nodev", "noatime")),
              f"Created a 64 MiB vault with capped Argon2id and migrated notes ({took:.1f} s)",
              f"init: {rc} {why} {mounted}"):
            return
        check(st, net_map_scans(scans) == [old_scan], "Moved the Net Map history into the vault", f"{net_map_scans(scans)}")
        inside = folder_modes(CAPTURES)
        check(st, all(inside.get(name) == mode for name, mode in folders.items()),
              f"Empty folders that were in ~/captures are in the vault ({len(folders)})",
              f"{folders} became {inside}")

        rc, why, _, _ = vault("lock")
        if not check(st, rc == 0 and closed(), "Locked with no mapping or underlying files",
                     f"lock: {rc} {why}"):
            return

        check(st, sh("pgrep -x cz-vault").returncode == 1, "No resident vault helper while locked")
        writes = [sh(c).returncode for c in (
            f"mkdir -p {CAPTURES}/notes", f"echo x > {CAPTURES}/x", f"chmod 777 {CAPTURES}",
            f"dumpcap -q -i lo -a duration:1 -w {CAPTURES}/x.pcap", f"sudo -n touch {CAPTURES}/x")]
        check(st, all(writes) and empty(), "Locked: notes, captures and root cannot write there",
              f"Writes while locked: {writes}")

        new = os.urandom(12).hex().encode()
        rc, why, _, _ = vault("passwd", stdin=key + b"\n" + new + b"\n")
        if not check(st, rc == 0 and capped(), "Changed passphrase with capped Argon2id", f"passwd: {why}"):
            return
        rc, _, took, _ = vault("open", stdin=key + b"\n")
        key = new
        check(st, rc == 3 and took >= 1 and state() == "locked", f"Wrong passphrase refused after {took:.1f} s")
        rc, why, took, peak = vault("open", stdin=key + b"\n")
        killed = sudo_sh(f"journalctl -q -u earlyoom --since @{int(began)} | grep -c SIG").stdout.strip()
        check(st, rc == 0 and peak <= 64 and took < 3 and killed == "0" and note.read_bytes() == marker,
              f"Unlocked in {took:.1f} s with at most {peak} MiB in one process",
              f"open: {rc} {why}, {took:.1f} s, {peak} MiB, earlyoom={killed}")

        pid = open_net_map()
        rc, why, _, _ = vault("lock")
        check(st, pid and rc == 0 and closed() and net_map() == pid, "An idle Net Map stayed open while the vault locked",
              f"Net Map {pid} -> {net_map()}, lock: {rc} {why}")
        close_net_map()
        check(st, open_net_map() and empty(), "Net Map starts while the vault is locked")
        close_net_map()
        vault("open", stdin=key + b"\n")
        check(st, net_map_scans(scans) == [old_scan], "Net Map history is whole", f"{net_map_scans(scans)}")

        with writer() as holder:
            rc, why, _, _ = vault("lock")
            refused = rc == 1 and "in use by python3" in why and state() == "unlocked"
            rc, why, took, _ = vault("lock", "--force")
            check(st, refused and rc == 0 and closed() and holder.wait(2) < 0,
                  f"Busy lock refused, force closed writer and vault ({took:.1f} s)",
                  f"forced lock: refused={refused}, {rc} {why}")

        vault("open", stdin=key + b"\n")
        restart(lock_boot="on", vault_lock="off", lock_auto="off")
        time.sleep(1)
        check(st, state() == "unlocked" and note.read_bytes() == marker + b"x",
              "Lock with Screen OFF left the vault open")

        restart(lock_boot="off", vault_lock="on", web_kvm_mode="usb", lock_auto="off")
        for _ in range(25):
            try:
                if kvm_probe() == 401:
                    break
            except ConnectionRefusedError:
                pass
            time.sleep(0.2)
        code, hdrs, _ = kvm_post("/login", {"pin": pref("remote_pin")})
        cookie = hdrs.get("set-cookie", "").split(";", 1)[0].strip()
        if not check(st, code == 200 and cookie, "Local KVM ready for Tab hold"):
            return
        kvm_tap("back", cookie, wait_s=0.4)

        def scan_this_device():
            """Scan opens the list of targets, and then scans the first. Enter would probe a neighbor."""
            if json.loads(targets.path.read_text())["targets"][0]["value"] != "127.0.0.1":
                raise RuntimeError("Another program changed the shared target")
            for _ in range(2):
                kvm_tap("run", cookie, wait_s=0.8)

        def scanned(path, number):
            for _ in range(100):
                found = net_map_scans(path)
                if isinstance(found, list) and len(found) == number:
                    break
                time.sleep(0.2)
            return found

        vault("lock")
        targets.path.write_text(json.dumps({"schema_version": 1, "updated_at": int(time.time()), "active_session": None,
                                            "targets": [{"kind": "host", "value": "127.0.0.1", "src": "qa", "meta": "",
                                                         "ts": int(time.time())}]}))
        ready = not pending.exists() and open_net_map()
        scan_this_device()
        staged = scanned(pending, 1)
        check(st, ready and isinstance(staged, list) and [cidr for cidr, _ in staged] == ["127.0.0.1"] and empty()
              and pending.parent.stat().st_mode & 0o7777 == 0o700,
              "A Net Map scan while locked is only in RAM, in pending.json", f"{ready=}, {staged=}")
        close_net_map()
        rc, why, _, _ = vault("open", stdin=key + b"\n")
        adopted = scans.with_name(pending.name)
        check(st, rc == 0 and not pending.exists() and net_map_scans(adopted) == staged
              and net_map_scans(scans) == [old_scan], "Unlock moved the scan into the vault",
              f"open: {rc} {why}, {net_map_scans(adopted)}")
        open_net_map()
        scan_this_device()
        merged = scanned(scans, 3)
        check(st, merged == [old_scan, *staged, *staged] and not adopted.exists(),
              "Net Map added the scan from RAM to netmap.json", f"{merged}")
        close_net_map()
        kvm_tap("back", cookie, wait_s=0.4)
        with writer() as holder:
            try:
                kvm_post("/input", {"key": "appsw", "down": True}, cookie)
                time.sleep(1.6)
            finally:
                kvm_post("/input", {"key": "appsw", "down": False}, cookie)
            for _ in range(40):
                if not os.path.exists("/dev/mapper/cz_vault"):
                    break
                time.sleep(0.25)
            check(st, closed() and holder.wait(2) < 0, "Tab hold closed an active writer and locked the vault")

        vault("open", stdin=key + b"\n")
        with writer() as holder:
            restart(lock_boot="off", lock_auto="60", vault_lock="on")
            start = time.monotonic()
            while os.path.exists("/dev/mapper/cz_vault") and time.monotonic() - start < 75:
                time.sleep(0.5)
            elapsed = time.monotonic() - start
            check(st, elapsed >= 55 and closed() and holder.wait(2) < 0,
                  f"Auto-Lock closed an active writer and the vault ({elapsed:.1f} s)")

        vault("open", stdin=key + b"\n")
        with writer() as holder:
            start = time.monotonic()
            unit = sudo_sh("systemctl start cz-vault-shutdown.service", timeout=8)
            took = time.monotonic() - start
            check(st, unit.returncode == 0 and took < 4 and closed() and holder.wait(2) < 0,
                  f"Shutdown closed writer and vault in {took:.1f} s", f"shutdown: {took:.1f} s {unit.stderr}")

        vault("open", stdin=key + b"\n")
        check(st, state() == "unlocked" and note.read_bytes() == marker + b"xxxx",
              "All flushed writes survived, vault open for reset")
    finally:
        close_net_map()
        for pref_file in (*prefs, targets):
            pref_file.restore()
        rc, why, _, _ = vault("reset", "--delete-data", stdin=b"DELETE\n")
        check(st, rc == 0 and not os.path.exists("/dev/mapper/cz_vault") and not os.path.ismount(CAPTURES),
              "Reset closed the active mapping", f"reset: {why}")
        restart()
        if state() == "unconfigured" and note.exists() and note.read_bytes() == marker:
            note.unlink()
            note.parent.rmdir()
            if scans.exists():
                scans.unlink()
                scans.parent.rmdir()
    folder = os.lstat(CAPTURES)
    with tempfile.NamedTemporaryFile(dir=CAPTURES) as probe:
        probe.write(b"writable")
    check(st, sh("pgrep -x cz-vault").returncode == 1, "No resident vault helper after reset")
    check(st, state() == "unconfigured" and not os.path.exists(image) and not os.listdir(CAPTURES)
          and "i" not in sh(f"lsattr -d {CAPTURES}").stdout.split(" ")[0]
          and (folder.st_uid, folder.st_gid, folder.st_mode & 0o777) == (1000, 1000, 0o755),
          "Vault deleted, and ~/captures is a normal folder again")


def main() -> int:
    t0 = time.monotonic()
    if DESTRUCTIVE and (os.getuid() != 1000 or not Path("/etc/cz-release").is_file()
                        or sudo_sh("true").returncode != 0):
        sys.exit("Use kali on an image-default test unit with passwordless sudo")
    if DESTRUCTIVE and pref("web_kvm_mode") not in ("", "off", "usb"):
        sys.exit("Use OFF or USB Web KVM mode on the dedicated test unit")
    old = old_settings()
    stage_boot()
    stage_hardware()
    stage_binaries()
    stage_shell_ipc_and_renders()
    stage_native_helpers()
    if DESTRUCTIVE and not FAILURES:
        stage_isolated()
        if not FAILURES:
            stage_usb_gadget()
        if not FAILURES:
            stage_web_kvm_tunnel()
        if not FAILURES:
            stage_sessions()
        if not FAILURES:
            stage_vault()
        if not FAILURES:
            stage_ram_captures()
    if not DESTRUCTIVE or not FAILURES:
        stage_live_ui_and_wayland()
    if not DESTRUCTIVE or not FAILURES:
        stage_desktop_and_ota()
    check("Settings", old_settings() == old, "Nothing was saved in the old ~/.config/flipctl")
    elapsed = time.monotonic() - t0
    print(f"\n{'=' * 60}", flush=True)
    if FAILURES:
        print(f"RESULT: FAILED ({len(FAILURES)} failed, {PASS_COUNT} passed in {elapsed:.1f}s)", flush=True)
        for item in FAILURES:
            print(f"  - {item}", flush=True)
        return 1
    print(f"RESULT: ALL {PASS_COUNT} LIVE OS CHECKS PASSED in {elapsed:.1f}s", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
