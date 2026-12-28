"""Compare and place files in a folder that stands in for the device."""

import contextlib
import importlib.util
import io
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch


SOURCE = Path(__file__).resolve().parents[1] / "lib/live_files.py"
KERNEL = os.uname().release


class Device(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root, self.bundle, self.staged = (Path(tmp.name) / name for name in ("device", "bundle", "staged"))
        for folder in (self.root / "var/lib/dpkg", self.bundle, self.staged):
            folder.mkdir(parents=True)
        (self.root / "var/lib/dpkg/diversions").touch()
        spec = importlib.util.spec_from_file_location("live_files", SOURCE)
        self.tool = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.tool)
        for name, path in (("HERE", self.bundle), ("ROOT", self.root), ("FILES", self.bundle / "files"),
                           ("RECORDS", self.root / "var/lib/cz-ota/live")):
            setattr(self.tool, name, path)
        self.steps = []

    def run_tool(self, *args):
        out = io.StringIO()
        with patch.object(self.tool.sys, "argv", ["live_files.py", *args]), contextlib.redirect_stdout(out):
            self.tool.main()
        return out.getvalue().split("\n")[:-1]

    def write(self, base, path, text="", mode=0o644):
        path = base / path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        path.chmod(mode)
        return path

    def link(self, base, path, target):
        path = base / path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.symlink_to(target)

    def write_manifest(self):
        (self.bundle / "manifest").write_text("\n".join([*self.run_tool("list", str(self.staged)), *self.steps, ""]))

    def deploy(self, *full):
        """What deploy-live.sh does with this tool."""
        self.write_manifest()
        wanted = self.run_tool("probe", *full)
        for path in wanted:
            if path.startswith("files/"):
                self.write(self.bundle, path, (self.staged / path[6:]).read_text())
        changes = self.run_tool("changed")
        self.run_tool("place", *full)
        for path in (p for p in (self.bundle / "files").rglob("*") if p.is_file()):
            path.unlink()
        return wanted, changes

    def state(self, base):
        return {str(p.relative_to(base)): os.readlink(p) if p.is_symlink() else (p.read_text(), p.stat().st_mode & 0o777)
                for p in base.rglob("*") if p.is_symlink() or p.is_file()}

    def assert_placed(self):
        device = self.state(self.root)
        device.pop("var/lib/dpkg/diversions")
        self.assertEqual(device, self.state(self.staged))

    def test_only_what_differs_is_sent_and_placed(self):
        self.write(self.staged, "usr/bin/cz-sys", "one", 0o755)
        self.write(self.staged, "usr/bin/ov", "same", 0o755)
        self.write(self.staged, "etc/a b.conf", "conf")
        self.link(self.staged, "usr/bin/cz-vault", "cz-sys")
        everything = ["etc/a b.conf", "usr/bin/cz-sys", "usr/bin/cz-vault", "usr/bin/ov"]
        wanted, changes = self.deploy()
        self.assertEqual(wanted, ["files/etc/a b.conf", "files/usr/bin/cz-sys", "files/usr/bin/ov"])
        self.assertEqual(changes, everything)
        self.assert_placed()

        untouched = (self.root / "usr/bin/ov").stat().st_ino
        self.assertEqual(self.deploy(), ([], []))
        self.write(self.staged, "usr/bin/cz-sys", "two", 0o755)
        self.assertEqual(self.deploy(), (["files/usr/bin/cz-sys"], ["usr/bin/cz-sys"]))
        self.assert_placed()
        self.assertEqual((self.root / "usr/bin/ov").stat().st_ino, untouched)

        self.assertEqual(self.deploy("--full"), (wanted, []))
        self.assertNotEqual((self.root / "usr/bin/ov").stat().st_ino, untouched)
        self.assert_placed()

    def test_changes_made_on_the_device_are_undone(self):
        for name in ("edited", "deleted", "linked", "locked"):
            self.write(self.staged, f"usr/lib/x/{name}", name, 0o755)
        for name in ("moved", "replaced"):
            self.link(self.staged, f"usr/lib/x/{name}", "edited")
        self.deploy()
        folder = self.root / "usr/lib/x"
        (folder / "edited").write_text("mine")
        (folder / "deleted").unlink()
        (folder / "linked").rename(folder / "elsewhere")
        (folder / "linked").symlink_to("elsewhere")
        (folder / "locked").chmod(0o700)
        for name in ("moved", "replaced"):
            (folder / name).unlink()
        (folder / "moved").symlink_to("nowhere")
        (folder / "replaced").write_text("a file")
        wanted, changes = self.deploy()
        self.assertEqual(wanted, [f"files/usr/lib/x/{name}" for name in ("deleted", "edited", "linked")])
        self.assertEqual(changes, [f"usr/lib/x/{name}" for name in ("deleted", "edited", "linked", "locked", "moved", "replaced")])
        self.assertEqual((folder / "elsewhere").read_text(), "linked")
        (folder / "elsewhere").unlink()
        self.assert_placed()

    def test_the_vault_tool_can_start_at_every_step(self):
        self.write(self.staged, "usr/bin/cz-sys", "#!/bin/sh\necho new\n", 0o755)
        # "cz-boot-config" comes before "cz-sys" in the list, and the old "cz-sys" does not know it.
        names = ("cz-boot-config", "cz-tunnel", "cz-vault")
        for name in names:
            self.link(self.staged, f"usr/bin/{name}", "cz-sys")
        device = self.root / "usr/bin"
        for before in ("programs", "links"):
            for path in (*(device / name for name in names), device / "cz-sys"):
                path.unlink(missing_ok=True)
            for name in names:
                if before == "links" and name != "cz-boot-config":
                    self.link(self.root, f"usr/bin/{name}", "cz-sys")
                else:
                    self.write(self.root, f"usr/bin/{name}", "#!/bin/sh\necho old\n", 0o755)
            if before == "links":
                self.write(self.root, "usr/bin/cz-sys", "#!/bin/sh\n[ ${0##*/} != cz-boot-config ] && echo old\n", 0o755)
            seen = []

            def start_all(*_):
                seen.append([subprocess.run([device / name], capture_output=True, text=True, check=True).stdout.strip()
                             for name in names])

            def watch(function):
                def call(*args, **kwargs):
                    start_all()
                    result = function(*args, **kwargs)
                    start_all()
                    return result
                return call

            with self.subTest(before=before), patch.object(os, "replace", watch(os.replace)), \
                    patch.object(os, "chown", watch(os.chown)), patch.object(self.tool.shutil, "copyfile", watch(self.tool.shutil.copyfile)):
                self.deploy()
            self.assertGreater(len(seen), 4)
            self.assertEqual((seen[0], seen[-1]), (["old"] * 3, ["new"] * 3))
            self.assertEqual([p.name for p in device.iterdir() if p.name.endswith(".new")], [])
            self.assert_placed()

    def test_folders_that_are_only_ours_lose_what_no_longer_ships(self):
        self.steps = ["d\t-\t-\tusr/share/czctl/apps"]
        for path in ("Net/a.fap.sh", "Old/b.fap.sh"):
            self.write(self.staged, f"usr/share/czctl/apps/{path}")
        self.write(self.staged, "usr/share/czctl/payloads/x.duck")
        self.deploy()
        self.write(self.root, "usr/share/czctl/payloads/mine.duck")
        self.link(self.root, "usr/share/czctl/apps/Net/link", "/etc")
        (self.staged / "usr/share/czctl/apps/Old/b.fap.sh").unlink()
        self.assertEqual(self.deploy(), ([], ["usr/share/czctl/apps/Net/link", "usr/share/czctl/apps/Old/b.fap.sh"]))
        self.assertEqual(sorted(p.name for p in (self.root / "usr/share/czctl/apps").iterdir()), ["Net"])
        self.assertTrue((self.root / "usr/share/czctl/payloads/mine.duck").exists())
        self.assertEqual(self.deploy(), ([], []))

    def test_a_masked_unit_stays_off(self):
        self.write(self.staged, "etc/systemd/system/cz-stealth.service", "[Unit]\n")
        self.write(self.staged, "etc/systemd/system/cz-board.service", "[Unit]\n")
        self.link(self.root, "etc/systemd/system/cz-stealth.service", "/dev/null")
        self.assertEqual(self.deploy("--full")[0], ["files/etc/systemd/system/cz-board.service"])
        self.assertEqual(os.readlink(self.root / "etc/systemd/system/cz-stealth.service"), "/dev/null")

    def test_drivers_go_only_to_their_own_kernel(self):
        self.write(self.staged, f"usr/lib/modules/{KERNEL}/extra/a.ko", "a")
        self.write(self.staged, "usr/lib/modules/1.0-other/extra/a.ko", "a")
        self.assertEqual(self.deploy()[0], [f"files/usr/lib/modules/{KERNEL}/extra/a.ko"])
        self.assertFalse((self.root / "usr/lib/modules/1.0-other").exists())

    def test_nothing_is_placed_when_a_file_disappears_after_the_check(self):
        self.write(self.staged, "usr/bin/a", "a")
        self.write(self.staged, "usr/bin/b", "b")
        self.deploy()
        self.write(self.staged, "usr/bin/a", "new")
        self.write_manifest()
        self.write(self.bundle, "files/usr/bin/a", "new")
        (self.root / "usr/bin/b").unlink()
        for command in ("changed", "place"):
            with self.assertRaisesRegex(SystemExit, "/usr/bin/b is gone"):
                self.run_tool(command)
        self.assertEqual((self.root / "usr/bin/a").read_text(), "a")

    def test_a_step_runs_again_when_its_input_or_a_result_is_new(self):
        self.steps = ["s\t-\tinput1\tcamera"]
        result = self.write(self.root, "opt/camera/lib/x.so", "x")
        self.link(self.root, "opt/camera/lib/x.so.1", "x.so")
        splash = self.write(self.root, "usr/share/splash.bmp", "splash")
        self.write_manifest()

        def needed(*full):
            return self.run_tool("probe", *full) == ["step:camera"]

        def run_step():
            self.run_tool("record", "camera", "/opt/camera", "/usr/share/splash.bmp")
            self.assertFalse(needed())

        self.assertTrue(needed())
        run_step()
        self.assertTrue(needed("--full"))
        splash.write_text("other")
        self.assertTrue(needed())
        run_step()
        result.unlink()
        self.assertTrue(needed())
        self.write(self.root, "opt/camera/lib/x.so", "x")
        run_step()
        (self.root / "opt/camera/lib/x.so.1").unlink()
        self.assertTrue(needed())
        run_step()
        self.steps = ["s\t-\tinput2\tcamera"]
        self.write_manifest()
        self.assertTrue(needed())
        run_step()
        for broken in ("", "input2\n", "\0"):
            (self.root / "var/lib/cz-ota/live/camera").write_text(broken)
            self.assertTrue(needed(), repr(broken))

    def test_the_launcher_is_sent_when_it_is_older_or_changed_by_us(self):
        self.steps = ["p\t-\t0.6.111\tapplaunch"]
        self.write_manifest()
        card = self.write(self.root, "usr/share/APPLaunch/applications/zclaw.desktop")
        diversions = self.root / "var/lib/dpkg/diversions"

        def needed(installed):
            def run(command, **_):
                if command[0] == "dpkg-query":
                    return subprocess.CompletedProcess(command, 0, installed, "")
                older = [int(n) for n in installed.split(".") if n] < [0, 6, 111]
                self.assertEqual(command, ["dpkg", "--compare-versions", installed, "lt", "0.6.111"])
                return subprocess.CompletedProcess(command, 0 if older else 1)

            with patch.object(self.tool.subprocess, "run", run):
                return self.run_tool("probe") == ["step:applaunch"]

        self.assertEqual([needed(v) for v in ("", "0.6.105", "0.6.111", "0.7.0")], [True, True, False, False])
        diversions.write_text("/usr/share/APPLaunch/bin/ZClaw\n/usr/lib/cz-kali/ZClaw.disabled\n:\n")
        self.assertTrue(needed("0.6.111"))
        diversions.write_text("/usr/share/APPLaunch/bin/ZClaw2\n/x\n:\n")
        self.assertFalse(needed("0.6.111"))
        moved = self.write(self.root, "usr/lib/cz-kali/logo_lcd.png.m5")
        self.assertTrue(needed("0.6.111"))
        moved.unlink()
        card.unlink()
        self.assertTrue(needed("0.6.111"))
        self.assertFalse(needed("0.7.0"))


if __name__ == "__main__":
    unittest.main()
