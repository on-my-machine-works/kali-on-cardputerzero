"""A device with edited settings goes from v0.13 to the new release, back, and forward again."""

import os
import re
import subprocess
import threading
import unittest
from pathlib import Path

if __package__:
    from .ota_device import Device, sha256
    from .sys_program import tool
else:
    from ota_device import Device, sha256
    from sys_program import tool

REPO = Path(__file__).resolve().parents[2]
ROOTFS = REPO / "overlays/rootfs"
BUILD_OTA = REPO / "scripts/build-ota-bundle.sh"
INSTALLER = REPO / "installer/libexec/kali-cz-engine.sh"
SYSTEMD = "etc/systemd/system"

# The updater of v0.13: every file of the bundle replaces the one on the device, and every
# file that the bundle no longer has is deleted. Its only copy of an edit is the rollback archive.
V013 = r"""
import hashlib, io, os, shutil, sys, tarfile
root, bundle = sys.argv[1:3]
state = f"{root}/var/lib/cz-ota"
there = lambda rel: os.path.lexists(f"{root}/{rel}")
with tarfile.open(bundle) as tar:
    members = {name: tar.getmember(f"./{name}") for name in (m.name[2:] for m in tar.getmembers())}
    data = {name: tar.extractfile(m).read() for name, m in members.items() if m.isreg()}
new = data["FILELIST.txt"].decode().split()
old = open(f"{state}/installed.list").read().split() if os.path.exists(f"{state}/installed.list") else []
present = sorted(rel for rel in {*new, *old} if there(rel))
with tarfile.open(f"{state}/rollback/prev.tar.gz", "w:gz") as tar:
    for name, names in ("FILELIST.present", present), ("NEWLY_ADDED.list", [rel for rel in new if not there(rel)]):
        text = "".join(f"{rel}\n" for rel in names).encode()
        info = tarfile.TarInfo(name)
        info.size = len(text)
        tar.addfile(info, io.BytesIO(text))
    for rel in present:
        tar.add(f"{root}/{rel}", rel)
if old:
    shutil.copy(f"{state}/installed.list", f"{state}/rollback/prev.installed.list")
shutil.copy(f"{root}/etc/cz-release", f"{state}/rollback/prev.cz-release")
for rel in {*old} - {*new}:
    if there(rel):
        os.unlink(f"{root}/{rel}")
for rel in new:
    path = f"{root}/{rel}"
    os.makedirs(os.path.dirname(path), exist_ok=True)
    if there(rel):
        os.unlink(path)
    if members[rel].issym():
        os.symlink(members[rel].linkname, path)
    else:
        with open(path, "wb") as f:
            f.write(data[rel])
        os.chmod(path, members[rel].mode)
with open(f"{state}/installed.list", "wb") as f:
    f.write(data["FILELIST.txt"])
with open(f"{state}/installed.files", "w") as f:
    for line in data["FILEHASH.txt"].decode().splitlines():
        entry, rel = line.rsplit("\t", 1)
        meta = os.lstat(f"{root}/{rel}")
        f.write(f"{entry}\t{meta.st_size}\t{meta.st_mtime_ns}\t{rel}\n")
"""


def functions(path: Path, *names: str) -> str:
    text = path.read_text(encoding="utf-8")
    out = []
    for name in names:
        m = re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", text, re.M | re.S)
        assert m, f"{name} not found in {path}"
        out.append(m.group(0))
    return "".join(out)


def fill_stock_configs(text: str) -> str:
    cmd = ["bash", "-c", f'source "{REPO}/scripts/lib/stock-configs.sh"; fill_stock_configs']
    return subprocess.run(cmd, input=text, capture_output=True, text=True, check=True).stdout


def one_line(path: Path, start: str) -> str:
    lines = [ln for ln in path.read_text(encoding="utf-8").splitlines() if ln.startswith(start)]
    assert len(lines) == 1, (start, lines)
    return lines[0] + "\n"


# The steps of postinstall.sh that touch the user's settings, in its order.
SETUP_HEAD = "set -Eeuo pipefail\n"
POSTINSTALL = (
    fill_stock_configs(functions(BUILD_OTA, "rescue_v013_conffiles"))
    + one_line(BUILD_OTA, "ROLLBACK_TAR=")
    + one_line(BUILD_OTA, "UPDATE_ADDED=")
    + functions(BUILD_OTA, "was_added", "link_unit", "restore_masked_units", "move_chromium_conf")
    + "rescue_v013_conffiles\nrestore_masked_units\nmove_chromium_conf\n"
    + f'"{REPO}/scripts/cz-desktop-ctl" ensure-xdg --root "$CZ_OTA_ROOT" --user kali\n'
    + "".join(
        ln + "\n" for ln in BUILD_OTA.read_text(encoding="utf-8").splitlines() if re.match(r"link_unit \S+\.service ", ln)
    )
    + f'CZ_CAP_UART_ROOT="$CZ_OTA_ROOT" "{REPO}/scripts/cz-cap-uart" sync\n'
    + (REPO / "scripts/migrate-backlight-init.sh").read_text(encoding="utf-8")
)

SETUP = f"#!/bin/bash\n{SETUP_HEAD}{POSTINSTALL}"

WIFI = "etc/NetworkManager/conf.d/20-wifi-powersave.conf"
SAVING_OFF = (ROOTFS / "usr/lib/NetworkManager/conf.d/20-wifi-powersave.conf").read_bytes()
# Also our own default in v0.8 to v0.10.
SAVING_ON = b"[connection]\nwifi.powersave = 3\n"
CHROMIUM = (ROOTFS / "etc/chromium.d/50-cz-lowram").read_bytes()
GPSD = (ROOTFS / "etc/default/gpsd").read_bytes()
FUZZEL = b"[main]\nlines=18\nterminal=/usr/bin/foot -c /etc/czctl/desktop/foot.ini -e\n"
BOOT = "arm_freq=1000\ncore_freq_min=150\ngpu_mem=48\n[all]\nenable_uart=0\ndtoverlay=cardputerzero-v5-overlay\n"


class DirtyConfigCycleTests(unittest.TestCase):
    def setUp(self):
        self.device = Device(self)
        self.device.env["CZ_BOOT_CONFIG"] = tool("cz-boot-config")
        self.root, self.state = self.device.root, self.device.state
        (self.root / "boot/firmware/config.txt").write_text(BOOT)
        self.device.write("etc/cz-release", b'CZ_VERSION="v0.13.0"\nCZ_BUILD_NUM="1798063257"\n')
        # Part of each new release.
        self.device.write("usr/share/czctl/ota-tools/postinstall.sh", SETUP.encode(), 0o755)

        self.v013 = {
            "etc/default/gpsd": GPSD,
            "etc/default/earlyoom": (REPO / "overlays/desktop/earlyoom.default").read_bytes(),
            "etc/chromium.d/zz-cz-lowram": CHROMIUM,
            WIFI: SAVING_OFF,
            "etc/czctl/ov-config.yaml": b"QuitSmall: true\n",
            "etc/czctl/desktop/fuzzel.ini": b"[main]\nlines=9\n",
            f"{SYSTEMD}/czctl.service": b"[Service]\nExecStart=/usr/bin/czctl\n",
            f"{SYSTEMD}/cz-desktop.service": b"[Service]\nExecStart=/usr/bin/cz-desktop-session\n",
            "usr/bin/cz-ota": b"#!/bin/bash\n# v0.13\n",
            "usr/bin/retired": b"old\n",
        }
        self.v013_links = {f"{SYSTEMD}/sysinit.target.wants/czctl.service": f"/{SYSTEMD}/czctl.service"}
        self.new = {
            "etc/default/gpsd": GPSD + b"# new default\n",
            "etc/default/earlyoom": self.v013["etc/default/earlyoom"],
            "etc/chromium.d/50-cz-lowram": CHROMIUM,
            "usr/lib/NetworkManager/conf.d/20-wifi-powersave.conf": SAVING_OFF,
            "usr/share/czctl/ov/config.yaml": b"QuitSmall: true\n",
            f"{SYSTEMD}/czctl.service": b"[Service]\nExecStart=/usr/bin/czctl --new\n",
            f"{SYSTEMD}/cz-desktop.service": b"[Service]\nExecStart=/usr/bin/cz-desktop-session\n",
            f"{SYSTEMD}/cz-new.service": b"[Service]\nExecStart=/bin/true\n",
            "etc/NetworkManager/dispatcher.d/90-cz-hook": b"#!/bin/sh\n",
            "etc/udev/rules.d/90-cz.rules": b"# rule\n",
            "usr/bin/cz-sys": b"#!all\n",
        }
        self.new_links = {**self.v013_links, "usr/bin/cz-ota": "cz-sys"}
        self.commit_v013(self.v013, self.v013_links)
        for target in ("multi-user", "graphical"):
            self.link(f"{SYSTEMD}/{target}.target.wants/czctl.service", f"/{SYSTEMD}/czctl.service")
        self.link(f"{SYSTEMD}/graphical.target.wants/cz-desktop.service", f"/{SYSTEMD}/cz-desktop.service")
        self.link(f"{SYSTEMD}/flipctl.service", f"/{SYSTEMD}/czctl.service")

    def link(self, rel: str, to: str):
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.symlink_to(to)

    def bash(self, body: str) -> str:
        res = subprocess.run(["bash", "-c", SETUP_HEAD + body], env=self.device.env, capture_output=True, text=True)
        self.assertEqual(res.returncode, 0, res.stderr)
        return res.stdout

    def commit_v013(self, files: dict[str, bytes], links: dict[str, str]):
        subprocess.run(["python3", "-c", V013, self.root, self.device.bundle(files, links)], check=True)

    def update_from_v013(self):
        self.commit_v013(self.new, self.new_links)
        self.bash(POSTINSTALL)

    def update_from_new(self, files: dict[str, bytes], links: dict[str, str] | None = None):
        self.device.install(files, {**self.new_links, **(links or {})})

    def roll_back(self):
        self.device.ok("rollback")

    def write(self, rel: str, data: bytes):
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)

    def test_edits_survive_update_rollback_and_update_again(self):
        edits = {
            "etc/default/gpsd": b'DEVICES="/dev/ttyAMA1"\n',
            "etc/chromium.d/zz-cz-lowram": b'export CHROMIUM_FLAGS="--mine"\n',
            WIFI: SAVING_ON,
            "etc/czctl/ov-config.yaml": b"QuitSmall: false\n",
            "etc/czctl/desktop/fuzzel.ini": FUZZEL,
            "boot/firmware/config.txt": BOOT.replace("enable_uart=0", "enable_uart=1").encode(),
        }
        for rel, data in edits.items():
            self.write(rel, data)
        for target in ("sysinit", "multi-user", "graphical"):
            (self.root / f"{SYSTEMD}/{target}.target.wants/czctl.service").unlink()
        dirty = self.device.snapshot()

        def check_updated():
            now = self.device.snapshot()
            self.assertEqual(now["etc/default/gpsd"], edits["etc/default/gpsd"])
            self.assertEqual(now["etc/default/gpsd.cz-new"], self.new["etc/default/gpsd"])
            self.assertEqual(now["etc/chromium.d/50-cz-lowram"], edits["etc/chromium.d/zz-cz-lowram"])
            self.assertNotIn("etc/chromium.d/zz-cz-lowram", now)
            for rel in (WIFI, "etc/czctl/ov-config.yaml"):
                self.assertEqual(now[rel], edits[rel])
            fuzzel = now["home/kali/.config/fuzzel/fuzzel.ini"]
            self.assertIn(b"lines=18", fuzzel)
            self.assertNotIn(b"/etc/czctl/", fuzzel)
            self.assertIn(b"\nenable_uart=1\n", now["boot/firmware/config.txt"])
            self.assertNotIn(b"enable_uart=0", now["boot/firmware/config.txt"])
            self.assertIn(b"CAP_UART_MODE=on", now["etc/default/cz-cap-uart"])
            self.assertEqual([rel for rel in now if rel.endswith("wants/czctl.service")], [], "czctl stays off")
            self.assertIn(f"{SYSTEMD}/graphical.target.wants/cz-desktop.service", now)
            self.assertNotIn("usr/bin/retired", now)
            return now

        self.update_from_v013()
        first = check_updated()

        self.roll_back()
        back = self.device.snapshot()
        for rel, data in dirty.items():
            if rel != "boot/firmware/config.txt":
                self.assertEqual(back.get(rel), data, rel)
        extra = set(back) - set(dirty)
        self.assertEqual({rel for rel in extra if not rel.startswith("home/kali/.config/")}, {"etc/default/cz-cap-uart"})
        self.assertFalse((self.state / "migrations/v014-conffile-rescue.done").exists())
        self.assertFalse((self.state / "last-cz-new.list").exists())
        self.assertFalse((self.state / "installed.files").exists(), "describes the release that is gone")

        self.update_from_v013()
        self.assertEqual(check_updated(), first)

        self.write("etc/udev/rules.d/90-cz.rules", b"# my rule\n")
        self.write("etc/NetworkManager/dispatcher.d/90-cz-hook", b"#!/bin/sh\necho mine\n")
        (self.root / "etc/NetworkManager/dispatcher.d/90-cz-hook").chmod(0o755)
        before = self.device.snapshot()
        gone = ("etc/udev/rules.d/90-cz.rules", "etc/NetworkManager/dispatcher.d/90-cz-hook", f"{SYSTEMD}/cz-new.service")
        record = (self.state / "installed.files").read_bytes()
        self.update_from_new({rel: data for rel, data in self.new.items() if rel not in gone})
        now = check_updated()
        self.assertFalse(set(gone) & set(now))
        for rel in gone[:2]:
            self.assertEqual(now[f"{rel}.cz-save"], before[rel])
        hook = self.root / f"{gone[1]}.cz-save"
        self.assertEqual(hook.stat().st_mode & 0o111, 0, "NetworkManager runs what is executable")
        self.assertEqual(self.device.status()["retired_cz_save"], sorted(f"/{rel}.cz-save" for rel in gone[:2]))

        self.roll_back()
        self.assertEqual(self.device.snapshot(), before)
        self.assertTrue(os.access(self.root / gone[1], os.X_OK))
        self.assertTrue((self.state / "migrations/v014-conffile-rescue.done").exists(), "this updater keeps edits")
        self.assertEqual(self.device.status()["retired_cz_save"], [])
        self.assertEqual((self.state / "installed.files").read_bytes(), record)

    def test_a_clean_device_ends_with_our_defaults_only(self):
        self.update_from_v013()
        now = self.device.snapshot()
        for rel, data in {**self.new, "usr/bin/cz-ota": "-> cz-sys"}.items():
            self.assertEqual(now[rel], data, rel)
        self.assertNotIn(WIFI, now)
        self.assertFalse([rel for rel in now if rel.endswith((".cz-new", ".cz-save"))])
        self.assertNotIn("etc/chromium.d/zz-cz-lowram", now)
        for target in ("sysinit", "multi-user", "graphical"):
            self.assertEqual(now[f"{SYSTEMD}/{target}.target.wants/czctl.service"], f"-> /{SYSTEMD}/czctl.service")
        self.assertIn(b"\nenable_uart=0\ncore_freq_min=150\n", now["boot/firmware/config.txt"])

    def test_an_old_default_is_not_taken_for_an_edit(self):
        for build, kept in ((1797098194, False), (1798063257, True)):
            with self.subTest(build=build):
                self.write(WIFI, SAVING_ON)
                self.write("etc/cz-release", f'CZ_BUILD_NUM="{build}"\n'.encode())
                self.update_from_v013()
                self.assertEqual((self.root / WIFI).exists(), kept)
                self.roll_back()

    def test_a_newer_camera_app_stays(self):
        app = {
            "usr/lib/cz-kali/camera_app.real": b"app 1.0.4",
            "usr/share/CameraApp/assets/audio/click.wav": b"click 1.0.4",
            "usr/share/APPLaunch/applications/camera_app.desktop": b"card 1.0.4",
        }
        ours = {**app, "usr/bin/camera_app": b"#!/bin/sh\n# our wrapper\n"}
        newer = {rel: data.replace(b"1.0.4", b"1.0.5") for rel, data in app.items()}
        self.new.update(ours)
        put_back = functions(BUILD_OTA, "restore_newer_camera") + one_line(BUILD_OTA, "ROLLBACK_TAR=")
        update = {"v0.13": self.update_from_v013, "new": lambda: self.update_from_new({**self.new, "usr/bin/x": b"x"})}
        for updater, run in update.items():
            with self.subTest(updater):
                for rel, data in newer.items():
                    self.write(rel, data)
                run()
                self.assertEqual({rel: (self.root / rel).read_bytes() for rel in app}, app)
                for installed in ("1.0.4-m5stack1", "1.0.3-m5stack1", ""):
                    self.bash(put_back + f"if restore_newer_camera '{installed}' 1.0.4-m5stack1; then exit 9; fi")
                self.assertEqual((self.root / "usr/lib/cz-kali/camera_app.real").read_bytes(), b"app 1.0.4")
                self.bash(put_back + "restore_newer_camera 1.0.5-m5stack1 1.0.4-m5stack1")
                self.assertEqual({rel: (self.root / rel).read_bytes() for rel in ours}, {**ours, **newer})
        (self.state / "rollback/prev.tar.gz").unlink()
        self.bash(put_back + "if restore_newer_camera 1.0.5-m5stack1 1.0.4-m5stack1; then exit 9; fi")

    def test_a_masked_shell_stays_masked(self):
        unit = self.root / f"{SYSTEMD}/czctl.service"
        unit.unlink()
        unit.symlink_to("/dev/null")
        self.update_from_v013()
        self.assertEqual(os.readlink(unit), "/dev/null")
        self.update_from_new(self.new)
        self.assertEqual(os.readlink(unit), "/dev/null")
        self.roll_back()
        self.assertEqual(os.readlink(unit), "/dev/null")

    def test_programs_become_links_to_one_and_programs_again(self):
        # The old tools, in the order of the alphabet, come before and after "cz-sys".
        names = ("cz-boot-config", "cz-ota", "cz-tunnel", "cz-vault")
        apart = {rel: data for rel, data in self.new.items() if rel != "usr/bin/cz-sys"}
        apart |= {f"usr/bin/{name}": f"#!old {name}".encode() for name in names}
        merged = {**self.new, "usr/bin/cz-sys": b"#!all"}
        links = {f"usr/bin/{name}": "cz-sys" for name in names}
        paths = [self.root / "usr/bin" / name for name in names]
        missing, stop = set(), threading.Event()

        def watch():
            # The kernel can start cz-vault at every moment, also in the middle of an update.
            while not stop.is_set():
                missing.update(path.name for path in paths if not path.exists())

        def installed():
            now = self.device.snapshot()
            return [now.get(f"usr/bin/{tool}") for tool in ("cz-sys", *names)]

        def update_to_apart():
            self.device.install(apart, self.v013_links)

        def update_from_v013():
            self.commit_v013(merged, {**self.v013_links, **links})

        def update_from_new():
            thread = threading.Thread(target=watch)
            thread.start()
            try:
                for path in paths:
                    path.stat()
                self.update_from_new(merged, links)
                self.assertEqual(installed(), new)
                self.roll_back()
                self.update_from_new(merged, links)
            finally:
                stop.set()
                thread.join()

        old = [None, *(apart[f"usr/bin/{name}"] for name in names)]
        new = [b"#!all", *["-> cz-sys"] * len(names)]
        for name, update in {"v0.13": update_from_v013, "new": update_from_new}.items():
            with self.subTest(updater=name):
                (self.root / "usr/bin/cz-sys").unlink(missing_ok=True)
                update_to_apart()
                self.assertEqual(installed(), old)
                update()
                self.assertEqual(installed(), new)
                self.roll_back()
                self.assertEqual(installed(), old)
                update()
                self.assertEqual(installed(), new)
                update_to_apart()
                self.assertEqual(installed(), [b"#!all", *old[1:]], "the kernel can start cz-vault at each moment")
                self.roll_back()
                self.assertEqual(installed(), new)
        self.assertEqual(missing, set())

    def test_a_card_from_the_installer_starts_no_python_with_the_shell(self):
        conf, script = f"{SYSTEMD}/czctl.service.d/10-m5ioe1-backlight.conf", "usr/lib/czctl/m5ioe1-bl-init.py"
        self.bash(functions(INSTALLER, "install_m5ioe1_backlight_fix") + 'install_m5ioe1_backlight_fix "$CZ_OTA_ROOT"\n')
        before = self.device.snapshot()
        self.assertIn(b"python3", before[conf])
        native = (b'[Service]\nExecStartPre=-+/bin/sh -c "if test -x /usr/bin/cz-sys; then exec '
                  b'/usr/bin/cz-sys backlight-off-level; else exec /usr/bin/python3 /usr/lib/czctl/m5ioe1-bl-init.py; fi"\n')
        for name, update in {"v0.13": self.update_from_v013, "new": lambda: self.update_from_new(self.new)}.items():
            with self.subTest(updater=name):
                update()
                self.update_from_new({**self.new, "usr/bin/x": name.encode()})
                after = self.device.snapshot()
                self.assertEqual(after[conf], native)
                self.assertEqual(after[script], before[script])
                # To the release before, which has cz-sys too.
                self.roll_back()
                self.assertEqual(self.device.snapshot()[conf], native)

                self.write("etc/default/gpsd", GPSD)
                (self.root / "usr/bin/cz-sys").unlink()
                self.device.install(self.v013, self.v013_links)
                self.write(conf, before[conf])
                self.write(script, before[script])
                update()
                self.roll_back()
                after = self.device.snapshot()
                self.assertEqual((after[conf], after[script]), (before[conf], before[script]))
                self.assertNotIn("usr/bin/cz-sys", after)
                self.assertFalse((self.state / "migrations/backlight-init").exists())

        mine = before[conf] + b"ExecStartPre=/usr/local/bin/mine\n"
        self.write(conf, mine)
        self.update_from_new(self.new)
        self.assertEqual(self.device.snapshot()[conf], mine.replace(before[conf], native))
        for start in (b"ExecStartPre=-+/usr/bin/python3 /home/kali/mine.py\n", None):
            (self.root / conf).unlink()
            if start:
                self.write(conf, start)
            self.device.install(self.new, self.new_links, full=True)
            self.assertEqual(self.device.snapshot().get(conf), start)

    def test_rollback_keeps_new_edits_and_removes_new_listener(self):
        unit = f"{SYSTEMD}/cz-mesh-listen.service"
        link = f"{SYSTEMD}/meshtasticd.service.wants/cz-mesh-listen.service"
        config = "etc/umtprd/umtprd.conf"
        files = {**self.new, unit: b"[Service]\n", config: b"stock\n"}
        self.update_from_new(files, {link: "/" + unit})
        self.assertTrue((self.root / link).is_symlink())
        self.device.program("systemctl", 'echo "systemctl $*" >> "$LOG"\n'
                            'case "$*" in *is-active*cz-mesh-listen.service) exit 0;; *is-active*) exit 3;; esac')
        self.write(config, b"mine\n")
        self.roll_back()
        self.assertEqual((self.root / config).read_bytes(), b"mine\n")
        self.assertFalse((self.root / link).is_symlink())
        self.assertFalse((self.root / unit).exists())
        self.assertIn("systemctl stop cz-mesh-listen.service", self.device.log_file.read_text())
        self.update_from_new(files, {link: "/" + unit})
        (self.root / link).unlink()
        self.update_from_new(files, {link: "/" + unit})
        self.assertFalse((self.root / link).is_symlink())

    def test_backlight_survives_legacy_payload_only_rollback(self):
        conf = f"{SYSTEMD}/czctl.service.d/10-m5ioe1-backlight.conf"
        legacy = "usr/lib/czctl/m5ioe1-bl-init.py"
        self.write(conf, f"[Service]\nExecStartPre=-+/usr/bin/python3 /{legacy}\n".encode())
        self.write(legacy, b'print("legacy")\n')
        self.device.write("usr/bin/cz-sys", b"#!/bin/sh\necho native\n", 0o755)
        self.bash((REPO / "scripts/migrate-backlight-init.sh").read_text())
        hook = (self.root / conf).read_text().split("ExecStartPre=-+", 1)[1]
        hook = hook.replace("/usr/bin/cz-sys", str(self.root / "usr/bin/cz-sys"))
        hook = hook.replace("/" + legacy, str(self.root / legacy))
        self.assertEqual(self.bash(hook), "native\n")
        # The v0.14 updater only removes added payload files after a failed health check.
        (self.root / "usr/bin/cz-sys").unlink()
        self.assertEqual(self.bash(hook), "legacy\n")

    def test_unexpected_removal_failure_keeps_archive(self):
        name = "usr/bin/added"
        self.update_from_new({**self.new, name: b"payload"})
        path = self.root / name
        path.unlink()
        path.mkdir()
        self.assertNotEqual(self.device.run("rollback").returncode, 0)
        self.assertTrue((self.state / "rollback/prev.tar.gz").is_file())

    def test_failed_backlight_restore_keeps_backups(self):
        self.update_from_new(self.new)
        saved = self.state / "migrations/backlight-init"
        saved.mkdir(parents=True)
        conf = saved / "10-m5ioe1-backlight.conf"
        conf.write_bytes(b"[Service]\n")
        self.assertNotEqual(self.device.run("rollback").returncode, 0)
        self.assertTrue(conf.is_file())
        self.assertTrue((self.state / "rollback/prev.tar.gz").is_file())

    def test_both_ways_to_install_have_the_backlight_hook(self):
        for script in (BUILD_OTA, REPO / "scripts/deploy-live.sh"):
            self.assertIn('"$REPO_ROOT/scripts/migrate-backlight-init.sh"', script.read_text(encoding="utf-8"), script)

    def test_rollback_keeps_what_was_edited_after_the_update(self):
        self.write(WIFI, SAVING_ON)
        self.update_from_v013()
        self.write("etc/default/gpsd", b'DEVICES="/dev/after"\n')
        self.write(WIFI, b"[connection]\nwifi.powersave = 0\n")
        self.roll_back()
        self.assertEqual((self.root / "etc/default/gpsd").read_bytes(), b'DEVICES="/dev/after"\n')
        self.assertIn(b"powersave = 0", (self.root / WIFI).read_bytes())
        self.assertEqual((self.root / "usr/bin/cz-ota").read_bytes(), self.v013["usr/bin/cz-ota"])


if __name__ == "__main__":
    unittest.main()
