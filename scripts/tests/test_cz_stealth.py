"""Unit tests for cz-stealth. Fake tools record each call, so no root access is needed."""
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
TOOL = ROOT / "scripts/cz-stealth"
FAKE = """#!/bin/sh
echo "${0##*/} $*" >> "$CALLS"
case "$*" in *" -C "*|"-C "*) exit 1 ;; esac
"""


class CzStealthTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.calls = self.root / "calls"
        self.conf = self.root / "etc/default/cz-stealth"
        self.policy = self.root / "etc/NetworkManager/conf.d/90-cz-stealth.conf"
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        for name in ("iptables", "ip6tables", "nmcli", "sysctl", "systemctl", "sudo"):
            fake = bin_dir / name
            fake.write_text(FAKE)
            fake.chmod(fake.stat().st_mode | stat.S_IXUSR)
        self.env = {
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "CALLS": str(self.calls),
            "CZ_STEALTH_ROOT": str(self.root),
        }

    def run_tool(self, *args):
        self.calls.write_text("")
        done = subprocess.run([TOOL, *args], env=self.env, capture_output=True, text=True, check=False)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout, self.calls.read_text().splitlines()

    def saved(self):
        return dict(
            line.split("=", 1) for line in self.conf.read_text().splitlines() if "=" in line and line[0] != "#"
        )

    def test_the_three_modes_are_saved_and_shown(self):
        for arg, shown, lock, saved in (
            ("off", "OFF", "OFF", {"STEALTH_MODE": "off", "PASSIVE_MODE": "off"}),
            ("on", "STEALTH", "OFF", {"STEALTH_MODE": "on", "PASSIVE_MODE": "off"}),
            ("stealth", "STEALTH", "OFF", {"STEALTH_MODE": "on", "PASSIVE_MODE": "off"}),
            ("passive", "PASSIVE", "ON", {"STEALTH_MODE": "on", "PASSIVE_MODE": "on"}),
        ):
            with self.subTest(arg):
                self.run_tool(arg)
                self.assertEqual(self.saved(), saved)
                status = self.run_tool("status")[0]
                self.assertRegex(status, rf"(?m)^Mode +: {shown}$")
                self.assertRegex(status, rf"(?m)^Transmit Lock +: {lock}\b")
                # The boot hook keeps the mode.
                self.run_tool("apply")
                self.assertEqual(self.saved(), saved)

    def test_older_and_hand_written_files_are_read(self):
        self.conf.parent.mkdir(parents=True)
        for text, shown in (
            ("STEALTH_MODE=on\n", "STEALTH"),
            ('STEALTH_MODE="on"\n', "STEALTH"),
            ("STEALTH_MODE=stealth\n", "STEALTH"),
            ("STEALTH_MODE=passive\n", "PASSIVE"),
            ("STEALTH_MODE='passive'\n", "PASSIVE"),
            ("STEALTH_MODE=off\nPASSIVE_MODE=on\n", "OFF"),
            ("STEALTH_MODE=on\nSTEALTH_MODE=off\n", "OFF"),
            ("# STEALTH_MODE=on\n", "OFF"),
        ):
            with self.subTest(text):
                self.conf.write_text(text)
                self.assertRegex(self.run_tool("status")[0], rf"(?m)^Mode +: {shown}$")

    def test_only_passive_stops_the_mesh_node(self):
        stop = "systemctl stop meshtasticd.service"
        self.assertNotIn(stop, self.run_tool("off")[1])
        self.assertNotIn(stop, self.run_tool("stealth")[1])
        self.assertIn(stop, self.run_tool("passive")[1])
        self.assertIn(stop, self.run_tool("apply")[1])

    def test_only_passive_pauses_internet_time(self):
        stop = "systemctl stop systemd-timesyncd.service"
        start = "systemctl start --no-block systemd-timesyncd.service"

        def calls(mode):
            found = self.run_tool(mode)[1]
            return stop in found, start in found

        for mode in ("off", "stealth", "apply"):
            self.assertEqual(calls(mode), (False, False), mode)
        for mode in ("off", "stealth"):
            self.assertEqual(calls("passive"), (True, False))
            self.assertEqual(calls("apply"), (True, False), "also after a restart")
            self.assertEqual(calls(mode), (False, True), mode)

    def test_internet_time_that_is_off_stays_off(self):
        self.run_tool("passive")
        fake = self.root / "bin/systemctl"
        fake.write_text(FAKE + 'case "$1" in is-enabled) exit 1 ;; esac\n')
        self.assertNotIn("systemctl start --no-block systemd-timesyncd.service", self.run_tool("off")[1])

    def test_the_service_checks_the_mode_that_is_saved(self):
        unit = ROOT / "overlays/rootfs/usr/lib/systemd/system/systemd-timesyncd.service.d/50-cz-passive.conf"
        check = next(
            line.split("=", 1)[1] for line in unit.read_text().splitlines() if line.startswith("ExecCondition=")
        ).replace("/etc/default/cz-stealth", str(self.conf))
        for mode, runs in (("off", True), ("stealth", True), ("passive", False)):
            self.run_tool(mode)
            done = subprocess.run(["sh", "-c", check], check=False)
            self.assertEqual(done.returncode == 0, runs, mode)

    def test_both_modes_hide_the_device(self):
        for mode in ("stealth", "passive"):
            with self.subTest(mode):
                calls = self.run_tool(mode)[1]
                policy = self.policy.read_text().splitlines()
                for line in ("wifi.cloned-mac-address=random", "ethernet.cloned-mac-address=random",
                             "connection.mdns=0", "connection.llmnr=0"):
                    self.assertIn(line, policy)
                for tool in ("iptables", "ip6tables"):
                    for iface in ("wlan+", "lan+"):
                        self.assertIn(f"{tool} -A CZ_STEALTH -i {iface} -j DROP", calls)
        self.run_tool("off")
        self.assertFalse(self.policy.exists())

    def test_the_iq_server_is_reachable_in_stealth_only(self):
        def opened(mode):
            return [c for c in self.run_tool(mode)[1] if "--dport 1234" in c]

        self.assertEqual(opened("off"), [])
        self.assertEqual(opened("passive"), [])
        (rule,) = opened("stealth")
        # Only while a server listens, and never for the USB address.
        self.assertIn("-m socket", rule)
        self.assertIn("! -d 10.55.0.1", rule)

    def test_the_usb_proxy_is_guarded_in_every_mode(self):
        for mode in ("off", "stealth", "passive"):
            with self.subTest(mode):
                chain = [c.split("-A CZ_USB_GUARD ")[1] for c in self.run_tool(mode)[1] if "-A CZ_USB_GUARD" in c]
                self.assertEqual(chain, ["-i lo -j RETURN", "-i usb0 -j RETURN", "-i flipusb0 -j RETURN", "-j DROP"])
                self.assertIn("iptables -I INPUT 1 -d 10.55.0.1 -p tcp --dport 1080 -j CZ_USB_GUARD",
                              self.calls.read_text())

    def test_toggle_leaves_any_mode_first(self):
        for start, after in (("off", "STEALTH"), ("stealth", "OFF"), ("passive", "OFF")):
            with self.subTest(start):
                self.run_tool(start)
                self.run_tool("toggle")
                self.assertRegex(self.run_tool("status")[0], rf"(?m)^Mode +: {after}$")

    def test_a_wrong_mode_is_refused(self):
        done = subprocess.run([TOOL, "loud"], env=self.env, capture_output=True, text=True, check=False)
        self.assertEqual(done.returncode, 1)
        self.assertIn("off|stealth|passive", done.stderr)


if __name__ == "__main__":
    unittest.main()
