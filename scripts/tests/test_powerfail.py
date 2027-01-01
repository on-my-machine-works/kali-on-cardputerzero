"""Runs the power switch driver as a program, with a fake kernel, switch and M5IOE1."""
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
DRIVER = ROOT / "src/powerfail_suo.c"
FAKE = ROOT / "scripts/tests/data/powerfail"
START = 100000  # ms on the fake clock
DEBOUNCED = START + 1000 + 150  # the switch moves at 1000 in these tests


@unittest.skipUnless(shutil.which("gcc"), "gcc is not installed")
class PowerfailTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        root = Path(tmp.name)
        for name in re.findall(r"#include <(linux/\S+)>", DRIVER.read_text()):
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text('#include "fake_kernel.h"\n')
        cls.program = root / "run"
        subprocess.run(
            ["gcc", "-std=gnu11", "-Wall", "-Wextra", "-Werror", "-Wno-unused-parameter", "-Wno-sign-compare",
             "-fsanitize=undefined", "-fno-sanitize-recover=all",
             f"-I{root}", f"-I{FAKE}", f"-I{DRIVER.parent}", "-o", cls.program, FAKE / "run.c"], check=True)

    def drive(self, *args):
        done = subprocess.run([self.program, *args], capture_output=True, text=True, check=False, timeout=30)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertNotIn("BUG", done.stdout)
        return done.stdout

    def when(self, out, text):
        found = re.search(rf"^(\d+) {re.escape(text)}", out, re.M)
        self.assertIsNotNone(found, f"no {text!r} in:\n{out}")
        return int(found[1])

    def test_switch_off_saves_first_and_shortens_the_hold_last(self):
        out = self.drive("move=1000", "vault=300")
        steps = ["backlight=0", "run /usr/bin/cz-vault lock", "vault: closed", "sync /boot/firmware", "sync /",
                 "sysrq s", "sysrq u", "last write", "log: power-off sync+ro finished", "chip: hold=8120",
                 "chip: hold=3000", "lcd reset=1", "the rail drops"]
        at = [out.index(f" {step}") for step in steps]
        self.assertEqual(at, sorted(at), out)
        self.assertNotIn("restart", out)
        # A chip that keeps its first hold time must still be watched until the end.
        out = self.drive("move=1000", "honour=0")
        self.assertEqual(self.when(out, "the rail drops"), START + 1000 + 100 + 8000)

    def quiet_time(self, out):
        return self.when(out, "the rail drops") - self.when(out, "last write")

    def test_the_card_has_power_after_its_last_write(self):
        for skew in (0, 100):
            out = self.drive("move=1000", f"skew={skew}")
            self.assertEqual(self.when(out, "the rail drops"), START + 1000 + 100 - skew + 3000)
            self.assertGreaterEqual(self.quiet_time(out), 500)
            # The time that is gone grows past the 3000 ms here.
            for sync in range(700, 3000, 100):
                out = self.drive("move=1000", f"skew={skew}", f"sync={sync}")
                self.assertGreaterEqual(self.quiet_time(out), 500, out)
        out = self.drive("move=1000", "sync=1200")
        gone, wanted = map(int, re.search(r"hold time 8000 ms, (\d+) ms gone, wanted (\d+) ms", out).groups())
        self.assertGreater(gone, 2600)
        self.assertEqual(wanted, gone + 600)
        self.assertEqual(self.when(out, "the rail drops"), START + 1000 + 100 + wanted)

    def test_an_earlier_pulse_still_counts(self):
        for skew in (0, 100):
            for off in range(1300, 8900, 100):
                out = self.drive("move=1000", "move=1120", f"move={off}", f"skew={skew}")
                drop, start = self.when(out, "the rail drops"), self.when(out, "chip: POWER_OFF")
                if drop < start + 8000:
                    self.assertGreaterEqual(self.quiet_time(out), 500, out)
                self.assertLessEqual(int(re.findall(r"chip: hold=(\d+)", out)[-1]), 8000, out)
        out = self.drive("move=1000", "move=1120", "move=5120")
        self.assertIn("chip: POWER_OFF, hold 8000", out)
        self.assertGreater(self.when(out, "the rail drops"), START + 5120 + 1000)

    def test_a_later_pulse_does_not_move_the_start(self):
        out = self.drive("move=1000", "move=1120", "move=3000", "move=3120", "move=5120")
        gone = int(re.search(r"hold time 8000 ms, (\d+) ms gone", out)[1])
        self.assertEqual(START + 1000 + gone, self.when(out, "log: hold time"))
        self.assertGreaterEqual(self.quiet_time(out), 500)

    def test_a_pulse_counts_no_more_when_its_countdown_is_over(self):
        out = self.drive("move=1000", "move=1120", "move=12000")
        self.assertIn("M5IOE1 is in POWER_ON again", out)
        self.assertIn("chip: hold=3000", out)
        self.assertEqual(self.when(out, "the rail drops"), START + 12000 + 100 + 3000)

    def test_without_proof_of_the_save_the_hold_time_stays(self):
        for fault in ("writable=/", "writable=/boot/firmware", "remount=5000", "syncerror=/", "syncerror=/boot/firmware",
                      "flusherror=-5", "vault=60000"):
            out = self.drive("move=1000", fault)
            self.assertIn("power-off sync+ro NOT finished", out)
            self.assertNotIn("chip: hold=", out.split("ready\n")[1])
            self.assertEqual(self.when(out, "the rail drops"), START + 1000 + 100 + 8000, fault)
            # The switch still works in that time.
            out = self.drive("move=1000", "move=8000", fault)
            self.assertLess(self.when(out, "log: power switch is ON again") - START, 8050)

    def test_the_hold_time_never_goes_below_the_wanted_one(self):
        for sync in range(0, 3000, 37):
            out = self.drive("move=1000", f"sync={sync}")
            holds = [int(n) for n in re.findall(r"chip: hold=(\d+)", out.split("ready\n")[1])]
            self.assertEqual(len(holds), 2, out)
            self.assertGreaterEqual(holds[0], holds[1])
            self.assertEqual(holds[1], int(re.search(r"wanted (\d+) ms", out)[1]))

    def test_switch_back_on_while_it_saves_restarts(self):
        out = self.drive("move=1000", "move=1600", "vault=300")
        self.assertIn("is ON again after", out)
        self.assertLess(out.index("sysrq u"), out.index("is ON again after"))
        self.assertLess(out.index("cz-cyw43439-reset reboot"), out.index(" restart\n"))
        for text in ("lcd reset=1", "chip: hold=3000", " halt"):
            self.assertNotIn(text, out)

    def test_switch_back_on_while_the_rail_is_still_up_restarts(self):
        out = self.drive("move=1000", "move=3900")
        self.assertLess(out.index("lcd reset=1"), out.index("lcd reset=0"))
        self.assertLess(out.index("chip: hold=3000"), out.rindex("chip: hold=8000"))
        self.assertLess(self.when(out, "log: power switch is ON again") - START, 3950)
        self.assertIn(" restart\n", out)

    def test_other_power_on_the_rail_ends_in_a_halt(self):
        out = self.drive("move=1000", "powered=1")
        self.assertGreater(self.when(out, "halt"), DEBOUNCED + 8000)
        self.assertEqual(out.count("chip: hold=3000"), 1)

    def test_a_short_pulse_gets_ready_and_the_hold_time_back(self):
        out = self.drive("move=1000", "move=1120")
        self.assertIn("transient cleared", out)
        back = self.when(out, "chip: POWER_ON")
        self.assertGreater(back, START + 9000)
        self.assertLessEqual(self.when(out, "chip: READY=1") - back, 250)
        self.assertIn("end: READY=1 hold=8000 irq on", out)

    def test_a_pulse_that_the_chip_did_not_see_changes_nothing(self):
        out = self.drive("move=1000", "move=1050")
        self.assertIn("transient cleared", out)
        self.assertNotIn("POWER_ON again", out)
        self.assertNotIn("READY=1\n", out)
        self.assertIn("end: READY=1 hold=8000 irq on", out)

    def test_switch_off_during_a_countdown_has_less_time_for_the_vault(self):
        for off, want in ((1500, 3675), (4000, 970), (6500, 470)):
            out = self.drive("move=1000", "move=1120", f"move={off}", "vault=60000")
            hold, limit = map(int, re.search(r"hold=(\d+) ms, helpers=(\d+) ms", out).groups())
            self.assertAlmostEqual(hold, 8000 - (off - 1000 + 150), delta=5)
            self.assertAlmostEqual(limit, want, delta=5)
            self.assertLess(self.when(out, "log: power-off sync+ro"), self.when(out, "the rail drops"))

    def test_the_vault_gets_little_time_without_a_known_hold_time(self):
        for bad in ("error=-1", "error=0xB2"):
            for uptime in (3000, 100000):
                out = self.drive(f"uptime={uptime}", "move=1000", "vault=60000", bad)
                self.assertIn("hold=0 ms, helpers=400 ms", out)
        out = self.drive("move=1000", "vault=60000")
        self.assertIn("hold=8000 ms, helpers=4000 ms", out)
        self.assertIn("not done at cutoff deadline", out)

    def test_unload_at_any_time_leaves_nothing_behind(self):
        for args in ((), ("move=1000",), ("move=1000", "move=1120"), ("move=1000", "move=1050", "move=1100")):
            for at in (0, 1, 999, 1000, 1001, 1149, 1151, 1260, 5000):
                if len(args) % 2 and at >= 1149:
                    continue  # the switch-off goes to its end
                out = self.drive(*args, f"unload={at}", "run=12000")
                self.assertIn(" unloaded\n", out)
                # Without the driver, only the chip still acts on a switch that stays OFF.
                last = " the rail drops\n" if len(args) % 2 else " irq free\n"
                self.assertTrue(out.endswith(last), (args, at, out))

    def test_power_off_from_the_menu(self):
        out = self.drive("halt=500")
        self.assertLess(out.index("chip: hold=250"), out.index(" halt\n"))
        self.assertNotIn("lcd reset", out)
        self.assertNotIn("sysrq", out)
        # The switch moves during the shutdown, before or after the chip sees it.
        for at in (1000, 1050, 1149):
            out = self.drive("move=1000", f"halt={at}")
            self.assertIn("lcd reset=1", out)
            self.assertIn("chip: hold=3000", out)
            self.assertNotIn("chip: hold=250", out)
            self.assertNotIn("sysrq", out)

    def test_power_off_from_the_menu_during_a_countdown(self):
        out = self.drive("move=1000", "move=1120", "halt=5000")
        self.assertIn("chip: hold=4600", out)
        self.assertNotIn("chip: hold=250", out)
        # Nobody knows when this one started, and the other time the chip gives no answer.
        # In the last case the chip saw a pulse that GPIO6 did not.
        for args in (("state=3", "halt=100"), ("error=0xB6", "halt=100"),
                     ("move=1000", "move=1120", "deaf=1", "halt=5000")):
            out = self.drive(*args)
            self.assertNotIn("chip: hold=", out.split("ready\n")[1])
        # Too short for the chip, as far as anybody can tell so soon.
        out = self.drive("move=1000", "move=1060", "halt=1070")
        self.assertIn("chip: hold=3000", out)
        self.assertNotIn("chip: hold=250", out)

    def test_switch_off_in_a_countdown_from_before_the_driver(self):
        out = self.drive("state=3", "move=500", "run=3000")
        self.assertNotIn("log: hold time", out)

    def test_a_countdown_from_before_the_restart(self):
        out = self.drive("state=3")
        self.assertIn("chip: READY=1", out)
        self.assertIn("end: READY=1 hold=8000 irq on", out)

    def test_status(self):
        out = self.drive("show=10", "show=255", "show=261", "run=300")
        self.assertEqual(re.findall(r"status 0, (\d+) reads, 0 writes", out), ["20", "0", "20"])
        first = out.split("writes\n")[1].split("\n1")[0]
        self.assertEqual(first.splitlines(), [
            "uid=0x1234", "rev=0x5a", "ready=1", "gpio_lock=1", "pwr_off_delay_ms=8000", "pwr_det_th_mv=1000",
            "pwr_state=1", "hw_version=0x06", "pwr_led_status=0x13", "minor_version=0x01", "pwr_det_mv=2100",
            "key_led1=0", "key_led2=2", "key_led3=3"])

    def test_status_of_another_firmware_has_only_the_identity(self):
        out = self.drive("rev=0x41", "show=10", "run=20")
        self.assertIn("status 0, 3 reads, 0 writes\nuid=0x1234\nrev=0x41\n", out)
        self.assertNotIn("hw_version", out)

    def test_a_bus_error_is_kept_as_long_as_a_result(self):
        out = self.drive("error=0xB8", "show=10", "show=100", "show=261", "run=300")
        reads = re.findall(r"status -5, (\d+) reads, 0 writes", out)
        self.assertEqual([int(n) > 0 for n in reads], [True, False, True])


if __name__ == "__main__":
    unittest.main()
