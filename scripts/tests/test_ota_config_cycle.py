"""A device with edited settings goes from v0.13 to the new release, back, and forward again."""

import hashlib
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

if __package__:
    from .sys_program import tool
else:
    from sys_program import tool

REPO = Path(__file__).resolve().parents[2]
ROOTFS = REPO / "overlays/rootfs"
CZ_OTA = REPO / "scripts/cz-ota"
BUILD_OTA = REPO / "scripts/build-ota-bundle.sh"
SYSTEMD = "etc/systemd/system"

# The updater of v0.13: every file of the bundle replaces the one on the device, and every
# file that the bundle no longer has is deleted. Its only copy of an edit is the rollback archive.
V013_PLAN = r"""
import os, sys
root, staging, state = sys.argv[1:4]
new = open(f"{staging}/FILELIST.txt").read().split()
old = open(f"{state}/installed.list").read().split() if os.path.exists(f"{state}/installed.list") else []
os.makedirs(f"{state}/plan", exist_ok=True)
with open(f"{state}/plan/present.list", "w") as f:
    f.writelines(f"{rel}\n" for rel in sorted({*new, *old}) if os.path.lexists(f"{root}/{rel}"))
with open(f"{state}/plan/added.list", "w") as f:
    f.writelines(f"{rel}\n" for rel in new if not os.path.lexists(f"{root}/{rel}"))
"""
V013_COMMIT = r"""
import os, shutil, sys
root, staging, state = sys.argv[1:4]
new = open(f"{staging}/FILELIST.txt").read().split()
if os.path.exists(f"{state}/installed.list"):
    for rel in set(open(f"{state}/installed.list").read().split()) - set(new):
        if os.path.lexists(f"{root}/{rel}"):
            os.unlink(f"{root}/{rel}")
for rel in new:
    dst = f"{root}/{rel}"
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    if os.path.lexists(dst):
        os.unlink(dst)
    shutil.copy2(f"{staging}/{rel}", dst, follow_symlinks=False)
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


OTA = functions(
    CZ_OTA, "conffile_policy_py", "list_preserved_cz_new", "list_saved_configs", "prune_obsolete_files",
    "atomic_install_tree", "plan_staged_update", "record_installed_files", "pack_rollback_archive",
    "restore_rollback_tree",
)
# The steps of postinstall.sh that touch the user's settings, in its order.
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
)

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
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / "root"
        self.staging = Path(tmp.name) / "staging"
        self.state = self.root / "var/lib/cz-ota"
        for d in (self.staging, self.state / "rollback", self.root / "boot/firmware", self.root / "home/kali"):
            d.mkdir(parents=True)
        (self.root / "boot/firmware/config.txt").write_text(BOOT)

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
            "usr/bin/cz-ota": CZ_OTA.read_bytes(),
        }
        self.stage(self.v013, self.v013_links)
        self.commit_v013()
        for target in ("multi-user", "graphical"):
            self.link(f"{SYSTEMD}/{target}.target.wants/czctl.service", f"/{SYSTEMD}/czctl.service")
        self.link(f"{SYSTEMD}/graphical.target.wants/cz-desktop.service", f"/{SYSTEMD}/cz-desktop.service")

    def link(self, rel: str, to: str):
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.symlink_to(to)

    def stage(self, files: dict[str, bytes], links: dict[str, str]):
        shutil.rmtree(self.staging)
        self.staging.mkdir()
        hashes = []
        for rel, data in files.items():
            path = self.staging / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
            mode = 0o755 if data.startswith(b"#!") else 0o644
            path.chmod(mode)
            hashes.append(f"f\t{mode:04o}\t{hashlib.sha256(data).hexdigest()}\t{rel}\n")
        for rel, to in links.items():
            path = self.staging / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.symlink_to(to)
            hashes.append(f"l\t0777\t{hashlib.sha256(to.encode()).hexdigest()}\t{rel}\n")
        (self.staging / "FILEHASH.txt").write_text("".join(hashes))
        (self.staging / "FILELIST.txt").write_text("".join(f"{rel}\n" for rel in (*files, *links)))

    def bash(self, body: str) -> str:
        script = (
            "set -Eeuo pipefail\n"
            f'STAGING_DIR="{self.staging}"\nSTATE_DIR="{self.state}"\nPLAN_DIR="{self.state}/plan"\n'
            'ROLLBACK_DIR="$STATE_DIR/rollback"\nINSTALLED_FILES="$STATE_DIR/installed.files"\n'
            'SAVED_LIST="$STATE_DIR/saved-configs.list"\n' + OTA + body
        )
        env = {**os.environ, "CZ_OTA_ROOT": str(self.root), "CZ_BOOT_CONFIG": tool("cz-boot-config")}
        res = subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True)
        self.assertEqual(res.returncode, 0, res.stderr)
        return res.stdout

    def pack(self):
        self.bash(
            'pack_rollback_archive "$ROLLBACK_DIR/prev.tar.gz"\n'
            '[[ ! -f "$STATE_DIR/installed.list" ]] || cp "$STATE_DIR/installed.list" "$ROLLBACK_DIR/prev.installed.list"'
        )

    def commit_v013(self):
        files = [self.root, self.staging, self.state]
        subprocess.run(["python3", "-c", V013_PLAN, *files], check=True)
        # v0.13 has no PREV_INSTALLED.files in its archive.
        record = self.state / "installed.files"
        record.unlink(missing_ok=True)
        self.pack()
        subprocess.run(["python3", "-c", V013_COMMIT, *files], check=True)
        self.bash('cp "$STAGING_DIR/FILELIST.txt" "$STATE_DIR/installed.list"; record_installed_files')

    def update_from_v013(self):
        self.stage(self.new, self.v013_links)
        self.commit_v013()
        self.bash(POSTINSTALL)

    def update_from_new(self, files: dict[str, bytes], links: dict[str, str] | None = None):
        self.stage(files, {**self.v013_links, **(links or {})})
        self.bash("plan_staged_update")
        self.pack()
        self.bash(
            'prune_obsolete_files "$STATE_DIR/installed.list" "$STAGING_DIR/FILELIST.txt"\n'
            'rm -f "$STATE_DIR/last-cz-new.list"\n'
            'atomic_install_tree "$STAGING_DIR" "$STAGING_DIR/FILELIST.txt" 1 "$INSTALLED_FILES" "$STATE_DIR/last-cz-new.list"\n'
            'cp "$STAGING_DIR/FILELIST.txt" "$STATE_DIR/installed.list"; record_installed_files\n' + POSTINSTALL
        )

    def roll_back(self):
        self.bash(
            'restore_rollback_tree "$STATE_DIR/unpack"; rm -rf "$STATE_DIR/unpack" "$ROLLBACK_DIR/prev.tar.gz"\n'
            'mv "$ROLLBACK_DIR/prev.installed.list" "$STATE_DIR/installed.list"'
        )

    def write(self, rel: str, data: bytes):
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)

    def snapshot(self) -> dict[str, bytes | str]:
        out = {}
        for path in sorted(self.root.rglob("*")):
            rel = str(path.relative_to(self.root))
            if rel.startswith("var/lib/cz-ota/"):
                continue
            if path.is_symlink():
                out[rel] = f"-> {os.readlink(path)}"
            elif path.is_file():
                out[rel] = path.read_bytes()
        return out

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
        dirty = self.snapshot()

        def check_updated():
            now = self.snapshot()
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
        back = self.snapshot()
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
        before = self.snapshot()
        gone = ("etc/udev/rules.d/90-cz.rules", "etc/NetworkManager/dispatcher.d/90-cz-hook", f"{SYSTEMD}/cz-new.service")
        record = (self.state / "installed.files").read_bytes()
        self.update_from_new({rel: data for rel, data in self.new.items() if rel not in gone})
        now = check_updated()
        self.assertFalse(set(gone) & set(now))
        for rel in gone[:2]:
            self.assertEqual(now[f"{rel}.cz-save"], before[rel])
        hook = self.root / f"{gone[1]}.cz-save"
        self.assertEqual(hook.stat().st_mode & 0o111, 0, "NetworkManager runs what is executable")
        self.assertEqual(self.bash("list_saved_configs").split(), sorted(f"/{rel}.cz-save" for rel in gone[:2]))

        self.roll_back()
        self.assertEqual(self.snapshot(), before)
        self.assertTrue(os.access(self.root / gone[1], os.X_OK))
        self.assertTrue((self.state / "migrations/v014-conffile-rescue.done").exists(), "this updater keeps edits")
        self.assertEqual(self.bash("list_saved_configs"), "")
        self.assertEqual((self.state / "installed.files").read_bytes(), record)

    def test_a_clean_device_ends_with_our_defaults_only(self):
        self.update_from_v013()
        now = self.snapshot()
        for rel, data in self.new.items():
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
                self.write("var/lib/cz-ota/rollback/prev.cz-release", f'CZ_BUILD_NUM="{build}"\n'.encode())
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
        names = ("cz-boot-config", "cz-tunnel", "cz-vault")
        apart = {**self.new, **{f"usr/bin/{name}": f"#!old {name}".encode() for name in names}}
        merged = {**self.new, "usr/bin/cz-sys": b"#!all"}
        links = {f"usr/bin/{name}": "cz-sys" for name in names}
        tools = ("cz-sys", *names)

        def installed():
            now = self.snapshot()
            return [now.get(f"usr/bin/{tool}") for tool in tools]

        def update_from_v013():
            self.stage(merged, {**self.v013_links, **links})
            self.commit_v013()

        old = [None, *(apart[f"usr/bin/{name}"] for name in names)]
        new = [b"#!all", *["-> cz-sys"] * len(names)]
        for name, update in {"v0.13": update_from_v013, "new": lambda: self.update_from_new(merged, links)}.items():
            with self.subTest(updater=name):
                self.update_from_new(apart)
                self.assertEqual(installed()[1:], old[1:])
                before = installed()
                update()
                self.assertEqual(installed(), new)
                self.roll_back()
                self.assertEqual(installed(), before)
                update()
                self.assertEqual(installed(), new)

                # The kernel can start cz-vault at every moment of a step back to the older release.
                self.stage(apart, self.v013_links)
                self.bash('prune_obsolete_files "$STATE_DIR/installed.list" "$STAGING_DIR/FILELIST.txt"')
                self.assertEqual(installed(), new)
                self.update_from_new(apart)
                self.assertEqual(installed(), [b"#!all", *old[1:]])
                self.roll_back()
                self.assertEqual(installed(), new)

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
