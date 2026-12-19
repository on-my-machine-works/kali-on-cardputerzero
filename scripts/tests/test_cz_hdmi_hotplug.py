"""The CPU speed follows the HDMI cable. Uses plain files in place of sysfs."""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path


class CpuSpeed(unittest.TestCase):
    def test_full_speed_only_while_connected(self):
        helper = Path(__file__).resolve().parents[1] / "cz-hdmi-hotplug"
        functions, found, _ = helper.read_text().partition('\ncmd="${1:-status}"')
        self.assertTrue(found)
        with tempfile.TemporaryDirectory() as tmp:
            status, governor, held = (Path(tmp) / n for n in ("status", "governor", "held"))
            env = {**os.environ, "CZ_HDMI_DRM_GLOB": str(status), "CZ_HDMI_GOVERNOR": str(governor),
                   "CZ_HDMI_CPU_HELD": str(held)}
            script = functions + """
udevadm() { echo ondemand > "$CPU_GOVERNOR"; }
sync_cpu_speed
"""

            def sync(cable):
                status.write_text(cable + "\n")
                subprocess.run(["bash", "-c", script], env=env, check=True)
                return governor.read_text().strip()

            governor.write_text("ondemand\n")
            self.assertEqual(sync("disconnected"), "ondemand")
            self.assertEqual(sync("connected"), "performance")
            self.assertEqual(sync("connected"), "performance")
            self.assertEqual(sync("disconnected"), "ondemand")
            governor.write_text("performance\n")
            self.assertEqual(sync("connected"), "performance")
            self.assertEqual(sync("disconnected"), "performance")


class WebDesktop(unittest.TestCase):
    def test_browser_tabs_leave_native_clients_connected(self):
        helper = Path(__file__).resolve().parents[1] / "cz-hdmi-hotplug"
        functions, found, _ = helper.read_text().partition('\ncmd="${1:-status}"')
        self.assertTrue(found)
        with tempfile.TemporaryDirectory() as tmp:
            script = functions + """
require_root() { :; }
sync_cpu_speed() { :; }
map_hdmi_consoles() { :; }
hdmi_connected() { return 1; }
systemctl() {
    if [[ $1 == is-active ]]; then
        [[ $3 != lightdm.service ]]
    else
        echo "$@"
    fi
}
LOCK_FILE="$1/lock"
CONF_FILE="$1/conf"
VNC_MODE_FILE="$1/mode"
WEB_FLAG="$1/web"
echo lan > "$VNC_MODE_FILE"
touch "$WEB_FLAG"
do_sync
rm "$WEB_FLAG"
do_sync
"""
            result = subprocess.run(["bash", "-c", script, "test", tmp],
                                    text=True, capture_output=True, check=True)
            self.assertEqual(result.stdout.splitlines(), [
                "start cz-desktop-web.service", "stop cz-desktop-web.service",
            ])


if __name__ == "__main__":
    unittest.main()
