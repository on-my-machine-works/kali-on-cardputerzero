"""cz-share with a fake NetworkManager and a fake cz-tunnel. The firewall rules and the DHCP
packets have their tests in deck/crates/cz-share, and the live checks try both on a device."""
import json
import re
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

if __package__:
    from .sys_program import tool
else:
    from sys_program import tool

NMCLI = r"""#!/bin/sh
echo "nmcli $*" >> "$FAKE/calls"
case "$*" in
"radio wifi") cat "$FAKE/radio" ;;
*"connection up"*) if [ -e "$FAKE/fail-up" ]; then echo "no luck" >&2; exit 4; fi; touch "$FAKE/connection" ;;
*"connection delete"*) rm -f "$FAKE/connection" ;;
*"connection show"*) if [ -e "$FAKE/connection" ]; then echo activated; else exit 10; fi ;;
*DHCP4.OPTION*) cat "$FAKE/lease" 2>/dev/null ;;
esac
"""
TUNNEL = r"""#!/bin/sh
echo "cz-tunnel $* auto=$CZ_TUNNEL_AUTO_SHARE keep=$CZ_SHARE_KEEP_ACTIVE" >> "$FAKE/calls"
state() { echo "{\"active\": $1, \"scene\": \"$2\", \"status\": \"$3\", \"profile\": \"$4\", \"badge\": \"GW\"}" > "$CZ_TUNNEL_STATE_FILE"; }
if [ -e "$FAKE/fail-tunnel-$1" ]; then exit 7; fi
case "$1" in
up) state true travel-router up "$5" ;;
down) state false "" off "" ;;
esac
"""
IP = r"""#!/bin/sh
case "$*" in
*"route show default"*) cat "$FAKE/routes" ;;
*"neigh show"*) echo "10.42.0.7 lladdr AA:00:00:00:00:01 REACHABLE" ;;
esac
"""


class CzShareTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.run_dir = self.root / "run"
        self.conf = self.root / "default/cz-share"
        self.tunnel_state = self.root / "state.json"
        self.kept = self.root / "etc/share-uplink"
        for folder in ("bin", "etc/profiles", "net/wlan0", "net/lan0"):
            (self.root / folder).mkdir(parents=True)
        for name, text in (("nmcli", NMCLI), ("cz-tunnel", TUNNEL), ("ip", IP),
                           ("iw", "#!/bin/sh\necho 'Station AA:00:00:00:00:02 (on wlan0)'\n")):
            path = self.root / "bin" / name
            path.write_text(text)
            path.chmod(0o755)
        self.fake("radio", "enabled\n")
        self.fake("routes", "default via 192.0.2.1 dev wlan0\ndefault via 192.0.2.2 dev usb0\n")
        self.cable(True)
        self.env = {
            "PATH": f"{self.root}/bin:/usr/bin:/bin", "FAKE": str(self.root), "CZ_SHARE_SANDBOX": "1",
            "CZ_SHARE_CONF_FILE": str(self.conf), "CZ_SHARE_RUN_DIR": str(self.run_dir),
            "CZ_SHARE_SYS_NET": f"{self.root}/net", "CZ_TUNNEL_BIN": f"{self.root}/bin/cz-tunnel",
            "CZ_TUNNEL_ETC_DIR": f"{self.root}/etc", "CZ_TUNNEL_STATE_FILE": str(self.tunnel_state),
        }

    def fake(self, name, text=""):
        (self.root / name).write_text(text)

    def cable(self, is_in):
        (self.root / "net/lan0/carrier").write_text(f"{int(is_in)}\n")

    def cz_share(self, *args, code=0, **env):
        self.fake("calls")
        done = subprocess.run([tool("cz-share"), *args], env={**self.env, **env}, capture_output=True, text=True,
                              timeout=20)
        self.assertEqual(done.returncode, code, f"{args}: {done}")
        self.calls = (self.root / "calls").read_text().splitlines()
        return done.stderr if code else done.stdout

    def state(self):
        return dict(line.split("=", 1) for line in (self.run_dir / "state").read_text().splitlines())

    def assert_state(self, **wanted):
        state = self.state()
        self.assertEqual({key: state[key] for key in wanted}, wanted)

    def test_the_hotspot_starts_stops_and_makes_its_own_name_and_password(self):
        out = self.cz_share("hotspot")
        ssid, psk = (re.search(rf'^{key}="(.*)"$', self.conf.read_text(), re.M)[1] for key in ("SHARE_SSID", "SHARE_PSK"))
        self.assertRegex(ssid, r"^CZ-[0-9a-f]{4}$")
        self.assertRegex(psk, r"^[a-hjkmnp-z2-9]{12}$")
        self.assertEqual(self.conf.stat().st_mode & 0o777, 0o600)
        self.assertEqual(out, f'Sharing: HOTSPOT "{ssid}" on wlan0 (10.42.0.1/24), upstream: usb0\n')
        add = next(call for call in self.calls if "connection add" in call)
        for part in (f"ssid {ssid} ", f"wifi-sec.psk {psk} ", "save no type wifi ifname wlan0", "autoconnect no",
                     "802-11-wireless.channel 6 ", "ipv4.method shared", "ipv6.method disabled"):
            self.assertIn(part, add)
        self.assert_state(MODE="hotspot", IFACE="wlan0", REASON="", SSID=ssid, ADDR="10.42.0.1/24", UPLINK="direct")
        self.assertLess(abs(int(self.state()["SINCE"]) - time.time()), 60)
        for name in ("state", "clients"):
            self.assertEqual((self.run_dir / name).stat().st_mode & 0o777, 0o644)
            self.assertNotIn(psk, (self.run_dir / name).read_text())
        self.assertEqual(self.cz_share("psk"), f"{psk}\n")
        self.assertEqual(self.cz_share("status"), (
            "Sharing   : HOTSPOT (Ethernet -> Wi-Fi)\nShared on : wlan0 (10.42.0.1/24)\nUplink    : Direct (usb0)\n"
            f"Upstream  : usb0\nHotspot   : {ssid} (password: sudo cz-share psk)\nClients   : 1\n"
            "            - aa:00:00:00:00:02\n"))

        self.assertEqual(self.cz_share("off"), "Sharing: OFF\n")
        self.assertIn("nmcli --wait 0 device connect wlan0", self.calls)
        self.assert_state(MODE="off", IFACE="wlan0", REASON="", ADDR="")
        self.assertFalse((self.run_dir / "clients").exists())
        self.assertEqual(self.cz_share("status"), "Sharing   : OFF\n")
        self.cz_share("hotspot")
        self.assert_state(SSID=ssid)

    def test_the_settings_of_the_user_count(self):
        self.conf.parent.mkdir()
        self.conf.write_text('# mine\nSHARE_SSID="My = CZ"\nSHARE_PSK="old password"\nSHARE_CHANNEL=11\n'
                             'SHARE_ADDR="10.9.0.1/24"\nSHARE_LAN_IFACE=lan0\n')
        self.cz_share("set-psk", "a long passphrase")
        self.cz_share("set-ssid", "Café 2")
        self.assertEqual(self.conf.read_text(), '# mine\nSHARE_SSID="Café 2"\nSHARE_PSK="a long passphrase"\n'
                         'SHARE_CHANNEL=11\nSHARE_ADDR="10.9.0.1/24"\nSHARE_LAN_IFACE=lan0\n')
        self.cz_share("hotspot")
        add = next(call for call in self.calls if "connection add" in call)
        for part in ("ssid Café 2 ", "psk a long passphrase ", "channel 11 ", "addresses 10.9.0.1/24"):
            self.assertIn(part, add)
        new = self.cz_share("new-psk").removeprefix("New hotspot password: ").strip()
        self.assertEqual(self.cz_share("psk"), f"{new}\n")
        self.assertRegex(new, r"^[a-hjkmnp-z2-9]{12}$")
        for args in (("set-ssid", ""), ("set-ssid", "x" * 33), ("set-ssid", 'a"b'), ("set-psk", "7 chars"),
                     ("set-psk", "x" * 64), ("set-psk",)):
            self.assertIn("characters", self.cz_share(*args, code=1))
        self.assertEqual(self.cz_share("psk"), f"{new}\n")
        self.conf.write_text("SHARE_SSID=ok\nSHARE_PSK=short\n")
        self.assertIn("bad SHARE_PSK", self.cz_share("hotspot", code=2))
        self.assert_state(MODE="off", REASON="failed")

    def test_the_reasons_to_refuse(self):
        lease = "dhcp_lease_time = 3600 | dhcp_server_identifier = 192.0.2.1 | routers = 192.0.2.1\n"

        def no_port():
            (self.root / "net/lan0/carrier").unlink()
            (self.root / "net/lan0").rmdir()

        for name, change, mode, reason, text in (
            ("radio off", lambda: self.fake("radio", "disabled\n"), "hotspot", "wifi-off", "Airplane mode"),
            ("up fails", lambda: self.fake("fail-up"), "hotspot", "failed", "could not start the hotspot"),
            ("up fails", lambda: self.fake("fail-up"), "lan", "failed", "could not share on lan0"),
            ("another server", lambda: self.fake("lease", lease), "lan", "dhcp-found", "DHCP server (192.0.2.1)"),
            ("no cable", lambda: self.cable(False), "lan", "no-cable", "no cable on lan0"),
            ("no port", no_port, "lan", "no-iface", "no Ethernet port lan0"),
        ):
            with self.subTest(name, mode=mode):
                change()
                self.assertIn(text, self.cz_share(mode, code=2))
                self.assert_state(MODE="off", REASON=reason)
                self.assertFalse((self.root / "connection").exists())
                self.assertEqual(self.cz_share("status"), f"Sharing   : OFF ({reason})\n")
                self.fake("radio", "enabled\n")
                for path in ("fail-up", "lease"):
                    (self.root / path).unlink(missing_ok=True)
        self.assertTrue(self.cz_share("loud", code=1).startswith("Usage: cz-share {hotspot|lan|off|"))

    def test_lan_names_its_clients_and_says_when_there_is_no_upstream(self):
        self.fake("routes", "default via 10.42.0.9 dev lan0\n")
        self.assertEqual(self.cz_share("lan"), "Sharing: LAN on lan0 (10.42.0.1/24), upstream: \n")
        self.assertIn("Upstream  : none\nClients   : 1\n            - aa:00:00:00:00:01\n", self.cz_share("status"))

    def test_a_tunneled_uplink_starts_first_and_ends_with_sharing(self):
        (self.root / "etc/profiles/hotel.json").touch()
        self.assertEqual(self.cz_share("set-uplink", "hotel"), "Sharing uplink: hotel\n")
        self.assertEqual((self.cz_share("uplink"), self.kept.read_text()), ("hotel\n", "hotel\n"))
        self.assertEqual(self.cz_share("status"), "Sharing   : OFF\nUplink    : Tunneled (hotel)\n")
        self.cz_share("lan")
        steps = [call.split(" save")[0] for call in self.calls if "cz-tunnel" in call or "add" in call or " up " in call]
        self.assertEqual(steps, ["cz-tunnel up --scene travel-router --profile hotel auto=0 keep=", "nmcli connection add",
                                 "nmcli --wait 30 connection up cz-share", "cz-tunnel _refresh-share auto= keep="])
        self.assert_state(MODE="lan", UPLINK="hotel")
        self.assertIn("Uplink    : Tunneled (hotel) [GW] (via wlan0)\n", self.cz_share("status"))
        self.cz_share("off")
        self.assertIn("cz-tunnel down auto= keep=", self.calls)
        self.assertFalse(json.loads(self.tunnel_state.read_text())["active"])

        # cz-tunnel takes care of itself when it is the one that starts sharing.
        self.cz_share("lan", CZ_TUNNEL_CALLER="1")
        self.assertFalse([call for call in self.calls if "cz-tunnel" in call])
        self.cz_share("off", CZ_TUNNEL_CALLER="1")
        self.assertFalse([call for call in self.calls if "cz-tunnel" in call])

    def test_sharing_never_goes_around_a_tunnel_that_fails(self):
        self.cz_share("set-uplink", "ram")
        self.assertFalse(self.kept.exists(), "a profile in RAM is gone after a restart")
        for failure, was_up in (("up", False), ("_refresh-share", True)):
            with self.subTest(failure):
                self.fake(f"fail-tunnel-{failure}")
                self.assertIn("tunneled uplink 'ram'", self.cz_share("hotspot", code=2))
                self.assert_state(MODE="off", REASON="tunnel-failed")
                self.assertEqual(any("connection up" in call for call in self.calls), was_up)
                self.assertFalse((self.root / "connection").exists())
                (self.root / f"fail-tunnel-{failure}").unlink()
        self.fake("fail-up")
        self.assertIn("could not start the hotspot", self.cz_share("hotspot", code=2))
        self.assertFalse(json.loads(self.tunnel_state.read_text())["active"], "a tunnel for nobody")
        self.env["CZ_TUNNEL_BIN"] = f"{self.root}/none"
        self.assertIn("cz-tunnel is missing", self.cz_share("hotspot", code=2))

    def test_the_uplink_changes_while_sharing_is_on(self):
        self.cz_share("hotspot")
        self.cz_share("set-uplink", "one")
        self.assert_state(MODE="hotspot", UPLINK="one")
        self.fake("fail-tunnel-up")
        self.assertIn("kept active tunnel 'one'", self.cz_share("set-uplink", "two", code=2))
        self.assert_state(MODE="hotspot", UPLINK="one")
        self.cz_share("set-uplink", "direct")
        self.assertIn("cz-tunnel down auto= keep=1", self.calls)
        self.assert_state(MODE="hotspot", UPLINK="direct")
        self.assertIn("instead of falling back to Direct", self.cz_share("set-uplink", "two", code=2))
        self.assert_state(MODE="off", REASON="tunnel-failed")
        for name in ("", "-x", ".x", "a/b", "a b", "x" * 65):
            self.assertIn("valid profile name", self.cz_share("set-uplink", name, code=1))
        self.assertEqual(self.cz_share("uplink"), "two\n")

    def test_the_watcher_ends_sharing_that_is_over(self):
        held = {"active": False, "status": "killswitch-hold"}

        def unplug():
            (self.root / "connection").unlink()
            self.cable(False)

        for name, mode, uplink, change, reason in (
            ("dropped", "hotspot", "direct", lambda: (self.root / "connection").unlink(), "stopped"),
            ("unplugged", "lan", "direct", unplug, "unplugged"),
            ("tunnel gone", "lan", "wg", lambda: self.tunnel_state.write_text("{}"), "tunnel-failed"),
        ):
            with self.subTest(name):
                self.cable(True)
                self.cz_share("set-uplink", uplink)
                self.cz_share(mode)
                if uplink != "direct":
                    self.tunnel_state.write_text(json.dumps(held))
                with subprocess.Popen([tool("cz-share"), "_watch"], env=self.env, stdout=subprocess.PIPE) as watcher:
                    time.sleep(0.4)
                    self.assertIsNone(watcher.poll(), "sharing is fine, also while the kill-switch holds")
                    self.assert_state(MODE=mode)
                    change()
                    watcher.communicate(timeout=10)
                self.assertEqual(watcher.returncode, 0)
                self.assert_state(MODE="off", REASON=reason)
                self.assertFalse((self.root / "connection").exists())
        # Nothing to watch.
        self.cz_share("_watch")


if __name__ == "__main__":
    unittest.main()
