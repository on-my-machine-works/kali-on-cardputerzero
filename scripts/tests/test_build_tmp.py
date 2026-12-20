"""Check that the image build refuses a /tmp on the SD card."""

from pathlib import Path
import subprocess
import tempfile
import unittest

BUILD = (Path(__file__).resolve().parents[2] / "build.sh").read_text()
CHECK = BUILD[BUILD.index("tmp_in_ram() {"):BUILD.index("stage_verify() {")]


class TmpInRam(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.vendor, self.local = (self.root / d / "systemd/system" for d in ("usr/lib", "etc"))
        for folder in (self.vendor, self.local):
            (folder / "local-fs.target.wants").mkdir(parents=True)
        self.unit = self.vendor / "tmp.mount"
        self.unit.write_text("[Mount]\nWhat=tmpfs\nWhere=/tmp\nType=tmpfs\n")
        self.want = self.vendor / "local-fs.target.wants/tmp.mount"
        self.want.symlink_to("../tmp.mount")
        self.fstab = self.root / "etc/fstab"
        self.fstab.write_text("proc /proc proc defaults 0 0\n# tmpfs /tmp tmpfs\n")

    def ok(self):
        return subprocess.run(["bash", "-euc", CHECK + 'if tmp_in_ram "$1"; then exit 0; fi; exit 9',
                               "sh", self.root]).returncode == 0

    def test_the_unit_of_systemd_passes(self):
        self.assertTrue(self.ok())
        self.want.unlink()
        (self.local / "local-fs.target.wants/tmp.mount").symlink_to("/usr/lib/systemd/system/tmp.mount")
        self.assertTrue(self.ok(), "enabled in /etc")

    def test_anything_that_puts_tmp_on_the_card_fails(self):
        (self.local / "tmp.mount").symlink_to("/dev/null")
        self.assertFalse(self.ok(), "masked")
        (self.local / "tmp.mount").unlink()
        (self.local / "tmp.mount").write_text("[Mount]\nWhat=/dev/mmcblk0p3\nType=ext4\n")
        self.assertFalse(self.ok(), "replaced")
        (self.local / "tmp.mount").unlink()
        self.assertTrue(self.ok())
        self.fstab.write_text("/dev/mmcblk0p3 /tmp ext4 defaults 0 0\n")
        self.assertFalse(self.ok(), "fstab")
        self.fstab.write_text("")
        self.want.unlink()
        self.assertFalse(self.ok(), "not enabled")
        self.unit.unlink()
        self.assertFalse(self.ok(), "missing")


if __name__ == "__main__":
    unittest.main()
