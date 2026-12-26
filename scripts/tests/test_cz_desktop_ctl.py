"""Switch the Remote VNC mode with simulated service failures."""

import subprocess
import tempfile
import unittest
from pathlib import Path


class VncMode(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.applied = self.tmp / "cz-desktop-vnc.mode"
        helper = Path(__file__).resolve().parents[1] / "cz-desktop-ctl"
        self.script = helper.read_text().replace("/run/user/1000", str(self.tmp))
        self.script = self.script.replace("/home/kali/.config/czctl", str(self.tmp))

    def switch(self, mode, *failing, setup=""):
        functions, found, _ = self.script.partition('\ncmd="${1:-status}"')
        self.assertTrue(found)
        script = functions + r"""
install() { :; }
chown() { :; }
notify_czctl() { :; }
as_root() { "$@"; }
systemctl() {
    [[ "$1" == is-active ]] || echo "$1"
    [[ " $failing " != *" $1 "* ]]
}
failing="$2"
""" + setup + '\nset_vnc_mode "$1"\n'
        script = script.replace("as_root " + "/usr/bin/cz-hdmi-hotplug", "true")
        return subprocess.run(["bash", "-c", script, "test", mode, " ".join(failing)],
                              text=True, capture_output=True)

    def status(self, *args):
        script = self.script.replace("/usr/bin/cz-desktop-ctl audio-status", "echo speaker")
        return subprocess.check_output(["bash", "-c", script, "test", *args], text=True).strip()

    def assert_switch(self, result, ok, calls, applied):
        self.assertEqual(result.returncode == 0, ok, result.stderr)
        self.assertEqual(result.stdout.split(), calls)
        self.assertEqual(self.applied.read_text().strip() if self.applied.exists() else None, applied)

    def test_a_mode_already_served_keeps_its_viewers(self):
        self.assert_switch(self.switch("lan"), True, ["restart"], "lan")
        self.assert_switch(self.switch("lan"), True, [], "lan")
        self.assert_switch(self.switch("usb"), True, ["restart"], "usb")
        self.assert_switch(self.switch("off"), True, ["stop"], "off")

    def test_a_failed_switch_stops_vnc_and_is_tried_again(self):
        self.switch("lan")
        failed = self.switch("usb", "restart")
        self.assert_switch(failed, False, ["restart", "stop"], None)
        self.assertIn("VNC did not start", failed.stderr)
        self.assert_switch(self.switch("usb"), True, ["restart"], "usb")

    def test_vnc_that_does_not_stop_is_reported(self):
        self.switch("lan")
        failed = self.switch("usb", "restart", "stop")
        self.assert_switch(failed, False, ["restart", "stop"], "stuck")
        self.assertIn("Reboot to apply", failed.stderr)
        self.assert_switch(self.switch("off", "stop"), False, ["stop"], "stuck")
        self.assert_switch(self.switch("off"), True, ["stop"], "off")

    def test_a_failed_write_keeps_the_mode_and_the_service(self):
        self.switch("lan")
        failed = self.switch("off", setup="trap '' XFSZ; ulimit -f 0")
        self.assert_switch(failed, False, [], "lan")
        self.assertIn("Could not save VNC mode", failed.stderr)
        self.assertEqual(self.status("vnc", "status"), "lan")
        self.assertEqual(list(self.tmp.glob("*.new")), [])

    def test_status_reports_a_failed_stop_until_a_successful_retry(self):
        self.assertEqual(self.status("vnc", "status"), "off")
        self.switch("lan")
        self.assertEqual(self.status("vnc", "status"), "lan")
        self.switch("off", "stop")
        self.assertEqual(self.status("vnc", "status"), "stuck")
        self.assertIn("VNC Mode     : stuck", self.status("status"))
        self.switch("off")
        self.assertEqual(self.status("vnc", "status"), "off")
        self.assertIn("VNC Mode     : off", self.status("status"))


class DisplayMode(unittest.TestCase):
    def sway_calls(self, saved=None, headless=None):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            for name, text in (("desktop_display_mode", saved), ("desktop_headless_mode", headless)):
                if text is not None:
                    (tmp / name).write_text(text + "\n")
            script = (Path(__file__).resolve().parents[1] / "cz-desktop-ctl").read_text()
            script = script.replace("/run/user/1000", str(tmp)).replace("/home/kali/.config/czctl", str(tmp))
            functions, start, commands = script.partition('\ncmd="${1:-status}"')
            stubs = f"""
sway_exec() {{ echo "$*" >> {tmp}/calls; }}
systemctl() {{ :; }}
find_sink_ids() {{ echo "1||speaker"; }}
notify_czctl() {{ :; }}
"""
            env = {"PATH": "/usr/bin:/bin", "XDG_RUNTIME_DIR": str(tmp), "HOME": str(tmp)}
            subprocess.run(["bash", "-c", functions + stubs + start + commands, "test", "on-ready"],
                           env=env, check=True, text=True, capture_output=True)
            calls = tmp / "calls"
            return calls.read_text().splitlines() if calls.exists() else []

    def test_auto_leaves_the_outputs_alone(self):
        for saved in (None, "preferred", "", "9999x9999; exit"):
            self.assertEqual(self.sway_calls(saved), [], saved)

    def test_a_chosen_mode_is_set_on_the_monitor_and_the_headless_desktop(self):
        self.assertEqual(self.sway_calls("1280x720"),
                         ["output HEADLESS-1 mode 1280x720@30Hz", "output HDMI-A-1 mode 1280x720"])

    def test_the_headless_size_file_counts_only_with_auto(self):
        self.assertEqual(self.sway_calls("preferred", "1600x900"), ["output HEADLESS-1 mode 1600x900@30Hz"])
        self.assertEqual(self.sway_calls("1920x1080", "1600x900"),
                         ["output HEADLESS-1 mode 1920x1080@30Hz", "output HDMI-A-1 mode 1920x1080"])


if __name__ == "__main__":
    unittest.main()
