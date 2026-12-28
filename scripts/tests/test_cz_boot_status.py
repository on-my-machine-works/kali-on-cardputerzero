"""Tests for cz-boot-status. A folder replaces the root of the device."""

import getpass
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[2]
TOOL = ROOT / "scripts/cz-boot-status"
UNIT = "cz-boot-status.service"
KEYS = ["boot_utc", "last_saved_utc", "clock_gap_s", "rsts", "throttled", "ext4_recovery",
        "batt_pct", "batt_mv", "persist", "prev_stop"]
MOUNTED = "[    2.2] EXT4-fs (mmcblk0p2): mounted filesystem 6b7db162-e814-4c88-8891-1cda89158315 ro\n"


class Device(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.record = self.root / "run/cz-boot-status"
        self.saved = self.root / "var/lib/cz-boot"
        self.log = self.saved / "boots.log"
        self.clock = self.root / "var/lib/systemd/timesync/clock"
        self.battery = self.root / "sys/class/power_supply/bq27220-0"
        self.errors = self.root / "sys/fs/ext4/mmcblk0p2/errors_count"
        self.rtc = self.root / "sys/class/rtc/rtc0/since_epoch"
        for path in (self.root / "bin", self.record.parent, self.clock.parent, self.battery, self.errors.parent,
                     self.rtc.parent, self.root / "sys/dev/block"):
            path.mkdir(parents=True)
        for name, text in (("type", "Battery"), ("capacity", "95"), ("voltage_now", "4122000")):
            (self.battery / name).write_text(text + "\n")
        self.errors.write_text("0\n")
        (self.root / "sys/dev/block/179:2").symlink_to("../../devices/mmcblk0/mmcblk0p2")
        self.fake("mountpoint", "echo 179:2")
        self.fake("sleep", "")
        self.fake("vcgencmd", 'case $1 in get_rsts) echo get_rsts=1020 ;; get_throttled) echo throttled=0x50000 ;; esac')
        self.kernel_log(MOUNTED)
        self.clock.touch()
        self.set_saved_clock(-100)

    def fake(self, name, script):
        path = self.root / "bin" / name
        path.write_text(f"#!/bin/sh\n{script}\n")
        path.chmod(0o755)

    def kernel_log(self, text):
        (self.root / "log").write_text(text)
        self.fake("dmesg", f"cat '{self.root}/log'")

    def set_saved_clock(self, seconds):
        os.utime(self.clock, (0, time.time() + seconds))

    def run_tool(self, *args, code=0):
        env = {"PATH": f"{self.root}/bin:/usr/bin:/bin", "CZ_BOOT_ROOT": str(self.root)}
        # Its own modes must hold with any umask
        done = subprocess.run([TOOL, *args], env=env, capture_output=True, text=True, check=False, umask=0)
        self.assertEqual(done.returncode, code, done.stdout + done.stderr)
        self.assertEqual(done.stderr if code == 0 else "", "")
        return done.stdout + done.stderr

    def boot(self):
        self.record.unlink(missing_ok=True)
        self.rtc.write_text(f"{int(time.time())}\n")
        self.run_tool("boot")
        return self.read()

    def read(self):
        self.assertEqual(self.record.stat().st_mode & 0o7777, 0o600)
        text = self.record.read_text()
        self.assertEqual(text.count("\n"), 1)
        pairs = [pair.split("=") for pair in text.split()]
        self.assertEqual([key for key, _ in pairs], KEYS)
        return dict(pairs)

    def assert_private(self):
        ids = [Path("/proc/sys/kernel/random/boot_id").read_text().strip(), "6b7db162", "boot_id"]
        for path in (self.record, *self.saved.glob("*")):
            text = path.read_text()
            for secret in (*ids, ids[0].replace("-", ""), socket.gethostname(), getpass.getuser()):
                self.assertNotIn(secret, text, path)


class DefaultMode(Device):
    def test_the_record_is_only_in_ram(self):
        before = {p for p in (self.root / "var").rglob("*")}
        got = self.boot()
        self.run_tool("stop", "clean")
        self.run_tool("stop", "powerfail")
        self.assertEqual({p for p in (self.root / "var").rglob("*")}, before)
        self.assertEqual(sorted(p.name for p in self.record.parent.iterdir()), ["cz-boot-status"])
        self.assertRegex(got["boot_utc"], r"^20\d\d-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
        self.assertRegex(got["last_saved_utc"], r"^20\d\d-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
        self.assertIn(int(got["clock_gap_s"]), range(99, 104))
        want = {"rsts": "0x1020", "throttled": "0x50000", "ext4_recovery": "0", "batt_pct": "95", "batt_mv": "4122",
                "persist": "0", "prev_stop": "na"}
        self.assertEqual({key: got[key] for key in want}, want)
        self.assert_private()

    def test_a_second_start_keeps_the_record(self):
        self.boot()
        first = self.record.read_text()
        self.fake("vcgencmd", "echo get_rsts=20")
        self.run_tool("boot")
        self.assertEqual(self.record.read_text(), first)

    def test_a_clock_that_went_back_gives_a_negative_gap(self):
        self.set_saved_clock(500)
        self.assertIn(int(self.boot()["clock_gap_s"]), range(-500, -490))

    def test_no_gap_without_the_rtc_or_the_time_of_the_last_boot(self):
        self.run_tool("boot")
        got = self.read()
        self.assertNotEqual(got["last_saved_utc"], "na")
        self.assertEqual(got["clock_gap_s"], "na")

        (self.root / "run/systemd/timesync").mkdir(parents=True)
        got = self.boot()
        self.assertEqual((got["last_saved_utc"], got["clock_gap_s"]), ("na", "na"))

        (self.root / "run/systemd/timesync").rmdir()
        self.clock.unlink()
        got = self.boot()
        self.assertEqual((got["last_saved_utc"], got["clock_gap_s"]), ("na", "na"))

    def test_it_waits_for_the_rtc_but_reads_the_saved_clock_first(self):
        self.record.unlink(missing_ok=True)
        self.fake("sleep", f"touch '{self.clock}'; date +%s > '{self.rtc}'")
        self.run_tool("boot")
        self.assertIn(int(self.read()["clock_gap_s"]), range(99, 106))

    def test_an_ext4_repair_is_seen(self):
        for log, errors, want in (
            (MOUNTED, "0", "0"),
            ("[ 2.1] EXT4-fs (mmcblk0p2): recovery complete\n" + MOUNTED, "0", "1"),
            ("[ 2.1] EXT4-fs (mmcblk0p2): orphan cleanup on readonly fs\n" + MOUNTED, "0", "1"),
            ("[ 2.1] EXT4-fs (sda1): recovery complete\n" + MOUNTED, "0", "0"),
            (MOUNTED, "3", "1"),
            ("[ 900.0] usb 1-1: new device\n", "0", "na"),
            ("", "2", "1"),
        ):
            self.kernel_log(log)
            self.errors.write_text(errors + "\n")
            self.assertEqual(self.boot()["ext4_recovery"], want, (log, errors))

    def test_a_computer_without_the_hardware_gets_na(self):
        for script in ("exit 127", "echo 'VCHI initialization failed'; exit 255", "echo 'error=1 bad'"):
            self.fake("vcgencmd", script)
            got = self.boot()
            self.assertEqual((got["rsts"], got["throttled"]), ("na", "na"), script)
        (self.battery / "type").write_text("Mains\n")
        self.fake("dmesg", "exit 1")
        self.errors.unlink()
        got = self.boot()
        self.assertEqual([got[key] for key in ("batt_pct", "batt_mv", "ext4_recovery")], ["na"] * 3)

    def test_status_and_wrong_usage(self):
        self.assertIn("no record", self.run_tool("status", code=1))
        self.assertIn("no record", self.run_tool("persist", "on", code=1))
        self.boot()
        self.assertEqual([line.split("=")[0] for line in self.run_tool().splitlines()], KEYS)
        for args in (("persist",), ("stop",), ("stop", "x"), ("x",)):
            self.assertIn("Usage", self.run_tool(*args, code=2))
        self.assertFalse(self.saved.exists())


class SavedRecords(Device):
    def lines(self):
        return self.log.read_text().splitlines()

    def assert_modes(self):
        self.assertEqual(self.saved.stat().st_mode & 0o7777, 0o700)
        for path in self.saved.iterdir():
            self.assertEqual(path.stat().st_mode & 0o7777, 0o600, path)

    def test_every_kind_of_stop(self):
        self.assertEqual(self.boot()["persist"], "0")
        self.run_tool("persist", "on")
        got = self.read()
        self.assertEqual((got["persist"], got["prev_stop"]), ("1", "first"))
        for stop, want in ((("clean",), "clean"), (("powerfail",), "powerfail"), ((), "unclean"), ((), "unclean"),
                           (("clean", "powerfail"), "clean")):
            for kind in stop:
                self.run_tool("stop", kind)
                self.assertRegex((self.saved / "stop").read_text(), rf"^{stop[0]} stop_utc=20\S+Z\n$")
            self.assertEqual((self.saved / "open").exists(), not stop)
            got = self.boot()
            self.assertEqual((got["persist"], got["prev_stop"]), ("1", want))
            self.assert_modes()
            self.assertEqual(sorted(p.name for p in self.saved.iterdir()), ["boots.log", "open", "persist"])
        self.assertEqual([re.search(r"prev_stop=(\w+)$", line)[1] for line in self.lines()],
                         ["first", "clean", "powerfail", "unclean", "unclean", "clean"])
        self.assertEqual(self.lines()[-1] + "\n", self.record.read_text())
        self.assertIn(self.log.read_text(), self.run_tool("status"))
        self.assert_private()

    def test_a_power_cut_while_a_boot_is_saved(self):
        self.boot()
        self.run_tool("persist", "on")
        self.run_tool("stop", "clean")
        (self.saved / "open").touch()
        self.assertEqual(self.boot()["prev_stop"], "unclean")

    def test_the_log_keeps_the_last_32(self):
        self.boot()
        self.run_tool("persist", "on")
        for level in range(35):
            (self.battery / "capacity").write_text(f"{level}\n")
            self.boot()
        self.assertEqual([re.search(r"batt_pct=(\d+)", line)[1] for line in self.lines()],
                         [str(level) for level in range(3, 35)])

    def test_open_modes_are_closed_again(self):
        self.boot()
        self.run_tool("persist", "on")
        self.saved.chmod(0o755)
        (self.saved / "persist").chmod(0o644)
        self.boot()
        self.assert_modes()

    def test_on_and_off_can_be_repeated(self):
        self.run_tool("persist", "off")
        self.boot()
        self.saved.mkdir()
        (self.saved / "boots.log").write_text("left by a stop in the middle\n")
        for _ in range(2):
            self.run_tool("persist", "on")
            self.assertEqual(len(self.lines()), 1)
        for _ in range(2):
            self.run_tool("persist", "off")
            self.assertFalse(self.saved.exists())

    def test_off_and_every_replacement_leave_only_zeros(self):
        self.boot()
        self.run_tool("persist", "on")
        old = self.log.open("rb")
        self.addCleanup(old.close)
        size = self.log.stat().st_size
        self.run_tool("stop", "clean")
        self.boot()
        self.assertEqual(old.read(), bytes(size))
        self.run_tool("stop", "clean")
        files = {path.name: (path.open("rb"), path.stat().st_size) for path in self.saved.iterdir()}
        self.assertEqual(sorted(files), ["boots.log", "persist", "stop"])
        outside = self.root / "outside"
        outside.write_text("kept")
        (self.saved / "link").symlink_to(outside)

        self.run_tool("persist", "off")
        self.assertFalse(self.saved.exists())
        self.assertEqual(outside.read_text(), "kept")
        for name, (file, size) in files.items():
            with file:
                self.assertEqual(file.read(), bytes(size), name)
        got = self.read()
        self.assertEqual((got["persist"], got["prev_stop"]), ("0", "na"))
        self.assertEqual(self.boot()["persist"], "0")
        self.assertFalse(self.saved.exists())


class Integration(unittest.TestCase):
    def test_every_install_path_ships_the_tool_and_its_unit(self):
        for script in ("build.sh", "scripts/deploy-live.sh", "scripts/build-ota-bundle.sh"):
            text = (ROOT / script).read_text()
            self.assertRegex(text, r"for s in [^;]*\bcz-boot-status\b[^;]*; do", script)
            self.assertIn(f"overlays/systemd/{UNIT}", text, script)
            self.assertIn(f"sysinit.target.wants/{UNIT}", text, script)

    def test_the_unit_reads_the_saved_clock_before_timesyncd(self):
        unit = (ROOT / "overlays/systemd" / UNIT).read_text()
        for line in ("Before=systemd-timesyncd.service shutdown.target", "Conflicts=shutdown.target",
                     "After=systemd-remount-fs.service", "Type=notify", "RemainAfterExit=yes",
                     "ExecStop=/usr/bin/cz-boot-status stop clean"):
            self.assertIn(line + "\n", unit)
        tool = TOOL.read_text()
        self.assertLess(tool.index('stat -c %Y "$CLOCK"'), tool.index("systemd-notify --ready"))

    def test_the_power_switch_uses_the_same_folder(self):
        driver = (ROOT / "src/powerfail_suo.c").read_text()
        self.assertIn('"/usr/bin/cz-boot-status", "stop", "powerfail", NULL', driver)
        self.assertIn('"/var/lib/cz-boot/open"', driver)
        self.assertLess(driver.index("note_powerfail(data->dev"), driver.index("boot_sb = sync_and_pin_mount"))
        self.assertIn('DIR="$ROOT/var/lib/cz-boot"', TOOL.read_text())

    def test_the_wipe_deletes_the_same_folder(self):
        self.assertIn('c"cz-boot"', (ROOT / "deck/crates/cz-vault/src/wipe.rs").read_text())


if __name__ == "__main__":
    unittest.main()
