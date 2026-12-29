"""Unit tests for cz-stealth. Fake tools record each call, so no root access is needed."""
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest

if __package__:
    from .sys_program import tool
else:
    from sys_program import tool

ROOT = Path(__file__).resolve().parents[2]
FAKE = '#!/bin/sh\necho "${0##*/} $*" >> "$CALLS"\n'
# Keeps the rules it gets, and refuses what is in "refused".
NFT = FAKE + """rules=$(cat)
if [ -e "$REFUSED" ] && printf %s "$rules" | grep -qf "$REFUSED"; then echo "nft: refused" >&2; exit 1; fi
printf '%s\\n' "$rules" > "$RULES"
"""
PORTS = '{ "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*", "usb*" } drop'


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
        for name in ("nft", "iptables", "ip6tables", "nmcli", "sysctl", "systemctl", "sudo"):
            fake = bin_dir / name
            fake.write_text(NFT if name == "nft" else FAKE)
            fake.chmod(fake.stat().st_mode | stat.S_IXUSR)
        self.env = {
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "CALLS": str(self.calls),
            "RULES": str(self.root / "rules"),
            "REFUSED": str(self.root / "refused"),
            "CZ_STEALTH_ROOT": str(self.root),
        }

    def run_tool(self, *args, code=0):
        self.calls.write_text("")
        done = subprocess.run([tool("cz-stealth"), *args], env=self.env, capture_output=True, text=True, check=False)
        self.assertEqual(done.returncode, code, done.stderr)
        return done.stdout, self.calls.read_text().splitlines()

    def rules(self, mode):
        self.run_tool(mode)
        return (self.root / "rules").read_text()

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

        fake = self.root / "bin/systemctl"
        # An unloaded unit fails stop (exit 5) while reporting inactive.
        fake.write_text(
            FAKE
            + 'case "$1 $2" in\n'
            + '  "stop meshtasticd.service") exit 5 ;;\n'
            + '  "is-active meshtasticd.service") echo inactive; exit 4 ;;\n'
            + 'esac\n'
        )
        self.run_tool("passive")

        fake.write_text(
            FAKE
            + 'case "$1 $2" in\n'
            + '  "is-active meshtasticd.service") echo active; exit 0 ;;\n'
            + 'esac\n'
        )
        done = subprocess.run(
            [tool("cz-stealth"), "passive"], env=self.env, capture_output=True, text=True, check=False
        )
        self.assertEqual(done.returncode, 1)
        self.assertIn("meshtasticd.service did not stop", done.stderr)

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
                for key in ("net.ipv6.conf.all.use_tempaddr=2", "net.ipv6.conf.default.use_tempaddr=2"):
                    self.assertIn(f"sysctl -qw {key}", calls)
                self.assertIn(f"iifname {PORTS}", (self.root / "rules").read_text())
        self.assertNotIn(PORTS, self.rules("off"))
        self.assertFalse(self.policy.exists())

    def test_a_ping_is_answered_over_usb_only(self):
        ping = "net.ipv4.icmp_echo_ignore_all="
        for mode in ("stealth", "passive"):
            with self.subTest(mode):
                self.assertIn(f"sysctl -qw {ping}0", self.run_tool(mode)[1])
                lines = [line.strip() for line in (self.root / "rules").read_text().splitlines()]
                self.assertNotIn('iifname "usb*" accept', lines)
                usb = lines.index('iifname "usb0" accept')
                drops = [lines.index(f"iifname != @shared {proto} type echo-request drop") for proto in ("icmp", "icmpv6")]
                self.assertLess(usb, min(drops))
                self.assertLess(max(drops), lines.index("ct state established,related accept"))
        calls = self.run_tool("off")[1]
        self.assertIn(f"sysctl -qw {ping}0", calls)
        self.assertNotIn("echo-request", (self.root / "rules").read_text())
        # Without the rules, the device answers no ping at all.
        (self.root / "refused").write_text("table")
        for mode, value in (("stealth", 1), ("passive", 1), ("off", 0)):
            self.assertIn(f"sysctl -qw {ping}{value}", self.run_tool(mode, code=1)[1], mode)

    def test_the_iq_server_is_reachable_in_stealth_only(self):
        def opened(mode):
            return [line for line in self.rules(mode).splitlines() if "dport 1234" in line]

        self.assertEqual(opened("off"), [])
        self.assertEqual(opened("passive"), [])
        (rule,) = opened("stealth")
        # Only while a server listens, and never for the USB address.
        self.assertIn("socket wildcard { 0, 1 } accept", rule)
        self.assertIn("ip daddr != 10.55.0.1", rule)
        # A kernel without this match still gets all the other rules.
        (self.root / "refused").write_text("socket wildcard")
        self.assertEqual(opened("stealth"), [])
        self.assertIn(PORTS, (self.root / "rules").read_text())

    def test_the_usb_proxy_is_guarded_in_every_mode(self):
        for mode in ("off", "stealth", "passive"):
            with self.subTest(mode):
                self.assertIn('ip daddr 10.55.0.1 tcp dport 1080 iifname != { "lo", "usb0", "flipusb0" } drop',
                              self.rules(mode))

    def test_the_port_of_cz_share_stays_open(self):
        state = self.root / "run/cz-share/state"
        state.parent.mkdir(parents=True)
        for text, wanted in (("MODE=hotspot\nIFACE=wlan0\n", True), ("MODE=off\nIFACE=wlan0\n", False)):
            state.write_text(text)
            for mode in ("off", "stealth", "passive"):
                self.assertEqual('add element inet cz_stealth shared { "wlan0" }' in self.rules(mode), wanted, mode)

    def test_the_rules_of_old_releases_go_after_the_new_ones_are_there(self):
        for name in ("iptables", "ip6tables"):
            (self.root / "bin" / name).write_text(FAKE + """[ "$*" = -S ] && printf '%s\\n' "-N CZ_STEALTH" \\
                "-N CZ_USB_GUARD" "-N MINE" "-A INPUT -j CZ_STEALTH" "-A INPUT -j MINE" "-A CZ_USB_GUARD -j DROP"\n""")
        for mode in ("off", "apply", "stealth", "passive"):
            calls = [call for call in self.run_tool(mode)[1] if call.startswith(("nft", "ip"))]
            removed = ["-S", "-D INPUT -j CZ_STEALTH", "-F CZ_STEALTH", "-X CZ_STEALTH", "-F CZ_USB_GUARD", "-X CZ_USB_GUARD"]
            self.assertEqual(calls, ["nft -f -", *(f"{ipt} {args}" for ipt in ("iptables", "ip6tables") for args in removed)])

    def test_a_firewall_that_fails_is_told_and_keeps_the_old_rules(self):
        (self.root / "refused").write_text("table")
        for mode in ("stealth", "passive"):
            out, calls = self.run_tool(mode, code=1)
            self.assertEqual(out, "")
            self.assertFalse([call for call in calls if call.startswith("ip")])
            self.assertTrue(self.policy.exists())
        self.assertIn("systemctl stop meshtasticd.service", calls)
        self.assertIn("nmcli general reload", calls)

    def test_toggle_leaves_any_mode_first(self):
        for start, after in (("off", "STEALTH"), ("stealth", "OFF"), ("passive", "OFF")):
            with self.subTest(start):
                self.run_tool(start)
                self.run_tool("toggle")
                self.assertRegex(self.run_tool("status")[0], rf"(?m)^Mode +: {after}$")

    def test_a_wrong_mode_is_refused(self):
        done = subprocess.run([tool("cz-stealth"), "loud"], env=self.env, capture_output=True, text=True, check=False)
        self.assertEqual(done.returncode, 1)
        self.assertIn("off|stealth|passive", done.stderr)


if __name__ == "__main__":
    unittest.main()
