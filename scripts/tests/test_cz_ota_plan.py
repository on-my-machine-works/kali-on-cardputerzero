#!/usr/bin/env python3
"""An update writes only what changed. A file wrongly taken for unchanged is a file left old on the
device, so every way in which a file can change is checked."""

import os
import re
import stat
import subprocess
import unittest
from pathlib import Path

if __package__:
    from .ota_device import Device, sha256
else:
    from ota_device import Device, sha256

SCRIPTS = Path(__file__).resolve().parent.parent
RECORD = "installed.files"


class Plan(unittest.TestCase):
    def setUp(self):
        self.device = Device(self)
        self.files = {f"usr/bin/tool{i}": (f"tool {i}\n".encode(), 0o755) for i in range(6)}
        self.files["etc/cz-release"] = b'CZ_VERSION="v2"\nCZ_BUILD_NUM="200"\n'
        self.links = {"etc/link": "/usr/bin/tool0"}
        self.total = 8

    def update(self, **options) -> int:
        writing, total = self.device.install(self.files, self.links, **options)
        self.assertEqual(total, len(self.files) + len(self.links))
        return writing

    def test_without_a_record_every_file_is_written(self):
        old_list = self.device.write("var/lib/cz-ota/rollback/prev.installed.list", b"of an older backup\n")
        self.assertEqual(self.update(), self.total)
        self.assertFalse(old_list.exists())
        present, added = self.device.backup()
        self.assertEqual(present, ["etc/cz-release"])
        self.assertEqual(len(added), self.total - 1, "nothing else was there")

    def test_the_same_release_again_writes_nothing(self):
        self.update()
        self.assertEqual(self.update(), 0)
        self.assertEqual(self.device.backup(), ([], []))

    def test_a_changed_file_is_written_and_saved_before(self):
        self.update()
        self.files["usr/bin/tool3"] = (b"tool 3, newer\n", 0o755)
        self.assertEqual(self.update(), 1)
        self.assertEqual(self.device.read("usr/bin/tool3"), b"tool 3, newer\n")
        self.assertEqual(self.device.backup(), (["usr/bin/tool3"], []))

    def test_what_changed_on_the_device_is_written_again(self):
        def edited(path):
            path.write_bytes(b"by hand"[:len(b"tool 2\n")])
            os.utime(path, ns=(0, path.stat().st_mtime_ns + 1_000_000_000))

        def longer(path):
            old = path.stat()
            path.write_bytes(b"longer than it was\n")
            os.utime(path, ns=(old.st_atime_ns, old.st_mtime_ns))

        def linked(path):
            path.unlink()
            path.symlink_to("tool0")

        changes = {"edited": edited, "longer": longer, "mode": lambda path: path.chmod(0o700),
                   "gone": Path.unlink, "a link": linked}
        self.update()
        path = self.device.root / "usr/bin/tool2"
        for name, change in changes.items():
            with self.subTest(name):
                change(path)
                self.assertEqual(self.update(), 1)
                self.assertFalse(path.is_symlink())
                self.assertEqual((path.read_bytes(), stat.S_IMODE(path.stat().st_mode)), (b"tool 2\n", 0o755))

    def test_a_new_mode_or_link_target_is_written(self):
        self.update()
        self.files["usr/bin/tool4"] = (b"tool 4\n", 0o700)
        self.links["etc/link"] = "/usr/bin/tool1"
        self.assertEqual(self.update(), 2)
        self.assertEqual(stat.S_IMODE((self.device.root / "usr/bin/tool4").stat().st_mode), 0o700)
        self.assertEqual(os.readlink(self.device.root / "etc/link"), "/usr/bin/tool1")

    def test_a_new_file_is_added_and_a_dropped_one_is_removed_with_a_backup(self):
        self.update()
        del self.files["usr/bin/tool5"]
        self.files["usr/bin/newtool"] = (b"new\n", 0o755)
        self.assertEqual(self.update(), 1)
        self.assertEqual(self.device.backup(), (["usr/bin/tool5"], ["usr/bin/newtool"]))
        self.assertFalse((self.device.root / "usr/bin/tool5").exists())
        self.device.ok("rollback")
        self.assertEqual(self.device.read("usr/bin/tool5"), b"tool 5\n")
        self.assertFalse((self.device.root / "usr/bin/newtool").exists())

    def test_drivers_for_another_kernel_are_never_removed(self):
        old, new = (f"usr/lib/modules/6.18.{n}/extra/keypad.ko" for n in (39, 65))
        self.files[old] = b"old kernel\n"
        self.update()
        del self.files[old]
        self.files[new] = b"new kernel\n"
        self.update()
        self.assertEqual(self.device.backup(), ([], [new]))
        self.assertTrue((self.device.root / old).exists())

    def test_a_full_update_and_one_without_hashes_write_every_file(self):
        self.update()
        self.assertEqual(self.update(full=True), self.total)
        self.assertEqual(self.device.backup()[1], [], "a link to a missing file is there too")
        self.assertEqual(self.update(with_hashes=False), self.total)
        self.assertFalse((self.device.state / RECORD).exists(), "an old record is not true any more")

    def test_the_record_holds_what_is_on_disk(self):
        self.update()
        rows = [line.split("\t") for line in (self.device.state / RECORD).read_text().splitlines()]
        self.assertEqual(len(rows), self.total)
        row = next(row for row in rows if row[5] == "usr/bin/tool0")
        meta = (self.device.root / "usr/bin/tool0").lstat()
        self.assertEqual(row[:5], ["f", "0755", sha256(b"tool 0\n"), str(meta.st_size), str(meta.st_mtime_ns)])

    def test_a_file_can_become_a_folder(self):
        self.files["usr/share/x"] = b"a file\n"
        self.update()
        del self.files["usr/share/x"]
        self.files["usr/share/x/y"] = b"in a folder\n"
        self.update()
        self.assertEqual(self.device.read("usr/share/x/y"), b"in a folder\n")

    def test_archives_of_every_kind_and_broken_ones(self):
        for name in ("a.tar", "a.tar.gz", "a.tar.xz", "a.txz"):
            with self.subTest(name):
                self.files["usr/bin/tool0"] = (name.encode(), 0o755)
                path = self.device.bundle(self.files, self.links, name=name)
                if name.endswith(".txz"):
                    path = (self.device.base / "a.tar.xz").rename(path)
                self.device.ok("install", str(path), "--allow-unsigned")
                if not name.endswith(".txz"):
                    self.assertEqual(self.device.read("usr/bin/tool0"), name.encode())
        self.files["usr/bin/tool0"] = (os.urandom(200_000), 0o755)
        path = self.device.bundle(self.files, self.links)
        good = path.read_bytes()
        path.write_bytes(good[:100_000])
        # Only gzip sees this one, after tar has every file.
        checksum = path.with_name("checksum.tar.gz")
        checksum.write_bytes(good[:-8] + bytes(4) + good[-4:])
        before = self.device.snapshot()
        for args, why in (([str(path)], "Cannot unpack the update"), ([str(checksum)], "Cannot unpack the update"), (["/dev/null"], "no update file"),
                          ([str(self.device.bin / "nft")], "missing FILELIST.txt")):
            done = self.device.run("install", *args, "--allow-unsigned")
            self.assertEqual(done.returncode, 1)
            self.assertIn(why, done.stderr)
        self.assertEqual(self.device.snapshot(), before)
        self.assertFalse((self.device.state / "staging").exists())

    def test_the_links_of_a_bundle_come_after_its_files(self):
        script = (SCRIPTS / "build-ota-bundle.sh").read_text()
        body = re.search(r"^list_payload\(\) \{\n.*?^\}\n", script, re.M | re.S)
        payload = self.device.base / "payload"
        for rel in ("usr/bin/cz-sys", "etc/z", "FILEHASH.txt"):
            (payload / rel).parent.mkdir(parents=True, exist_ok=True)
            (payload / rel).write_text("x")
        for name in ("cz-boot-config", "cz-tunnel"):
            (payload / "usr/bin" / name).symlink_to("cz-sys")
        listed = subprocess.run(["bash", "-euo", "pipefail", "-c", f'{body[0]}\nlist_payload "{payload}"'],
                                capture_output=True, text=True, check=True).stdout.split()
        self.assertEqual(listed, ["etc/z", "usr/bin/cz-sys", "usr/bin/cz-boot-config", "usr/bin/cz-tunnel"])


class Restart(unittest.TestCase):
    """What waits for a restart of the device."""

    def setUp(self):
        self.device = Device(self)

    def pending(self, **programs) -> bool:
        for name, body in programs.items():
            self.device.program(name.replace("_", "-"), body)
        code = self.device.run("restart-pending").returncode
        self.assertIn(code, (0, 1))
        self.assertEqual(self.device.status()["restart_pending"], code == 0)
        return code == 0

    def test_only_a_different_gpu_mem(self):
        self.device.write("boot/firmware/config.txt", b"[all]\ngpu_mem=48\n[cm4]\ngpu_mem=128\n[all]\ndtoverlay=dwc2\n")
        self.assertTrue(self.pending(vcgencmd="echo gpu=64M"))
        self.assertFalse(self.pending(vcgencmd="echo gpu=48M"))

    def test_what_cannot_be_read_asks_for_nothing(self):
        self.assertFalse(self.pending(vcgencmd="echo gpu=64M"))
        self.device.write("boot/firmware/config.txt", b"gpu_mem=48\n")
        self.assertFalse(self.pending(vcgencmd="exit 1"))

    def test_a_new_driver(self):
        folder = f"usr/lib/modules/{os.uname().release}/extra"
        versions = {"m5-keypad": "AAA", "panel": "BBB"}
        for name, version in versions.items():
            self.device.write(f"{folder}/{name}.ko", b"")
            self.device.write(f"sys/module/{name.replace('-', '_')}/srcversion", f"{version}\n".encode())
        self.device.write(f"{folder}/not-loaded.ko", b"")
        modinfo = "shift 2; for f; do case $f in *m5-keypad.ko) echo AAA ;; *panel.ko) echo %s ;; *) echo other ;; esac; done"
        self.assertFalse(self.pending(modinfo=modinfo % "BBB"))
        self.assertTrue(self.pending(modinfo=modinfo % "NEW"))
        self.assertTrue(self.pending(modinfo="exit 1"))

    def test_a_board_setting(self):
        self.assertTrue(self.pending(cz_board="echo 'Board : V0.3'; echo \"Reboot Pending : YES (run 'sudo reboot' to apply)\""))
        self.assertFalse(self.pending(cz_board="exit 1"))


if __name__ == "__main__":
    unittest.main()
