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


if __name__ == "__main__":
    unittest.main()
