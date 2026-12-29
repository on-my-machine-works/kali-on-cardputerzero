"""The service that receives Meshtastic messages while Mesh is closed.

What it does is tested where it is written, in deck/apps/cz-mesh-pipe.
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
UNIT = "cz-mesh-listen.service"


class Integration(unittest.TestCase):
    def test_every_install_path_ships_the_unit_and_its_link(self):
        for script in ("build.sh", "scripts/deploy-live.sh", "scripts/build-ota-bundle.sh"):
            text = (ROOT / script).read_text()
            self.assertIn(f"overlays/systemd/{UNIT}", text, script)
            self.assertRegex(text, rf"meshtasticd\.service\.wants/{UNIT}|link_unit {UNIT} meshtasticd\.service\n", script)

    def test_an_update_starts_it_when_the_radio_runs(self):
        for script in ("scripts/deploy-live.sh", "scripts/build-ota-bundle.sh"):
            text = (ROOT / script).read_text()
            started = re.search(rf"if systemctl is-active --quiet meshtasticd\.service.*?restart {UNIT}", text, re.S)
            self.assertIsNotNone(started, script)
            self.assertLess(text.index("daemon-reload"), started.start(), script)

    def test_it_runs_as_long_as_the_radio_service_and_not_as_root(self):
        unit = (ROOT / "overlays/systemd" / UNIT).read_text()
        for line in ("BindsTo=meshtasticd.service", "After=meshtasticd.service", "WantedBy=meshtasticd.service",
                     "User=kali", "ExecStart=/usr/bin/cz-mesh-pipe --listen"):
            self.assertIn(line + "\n", unit)


if __name__ == "__main__":
    unittest.main()
