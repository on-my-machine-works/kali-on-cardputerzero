"""How cz-vault is packaged, started and stopped.

What it does is tested where it is written, in deck/crates/cz-vault.
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / "deck/crates/cz-vault/src"


def constant(file, name):
    return re.search(rf"\bconst {name}: [^=]+ = (.+);", (SOURCE / file).read_text())[1]


class Integration(unittest.TestCase):
    UNIT = "cz-vault-shutdown.service"

    def test_the_release_build_makes_and_checks_the_program(self):
        text = (ROOT / "scripts/build-cz-shell.sh").read_text()
        self.assertIn(" -p cz-vault ", text)
        self.assertIn('/cz-vault:cz-vault"\n', text)
        self.assertIn('/cz-vault"\n', text)
        self.assertIn(" /usr/bin/cz-vault ", re.search(r"verify_bins=\((.+)\)", (ROOT / "build.sh").read_text())[1])

    def test_every_install_path_ships_the_program_and_its_unit(self):
        self.assertFalse((ROOT / "scripts/cz-vault").exists())
        for script, lists in (("build.sh", 2), ("scripts/deploy-live.sh", 1), ("scripts/build-ota-bundle.sh", 2)):
            text = (ROOT / script).read_text()
            self.assertEqual(text.count("czctl kali-usb-deck cz-deck cz-cap cz-vault "), lists, script)
            for names in re.findall(r"\bfor s in ([^;]+); do", text):
                self.assertNotIn("cz-vault", names.split(), f"{script} copies it from scripts/")
            self.assertIn("cryptsetup-bin", text, script)
            self.assertIn(f"shutdown.target.wants/{self.UNIT}", text, script)

    def test_updates_leave_a_locked_folder_alone(self):
        for script in ("scripts/deploy-live.sh", "scripts/cz-ota"):
            for line in (ROOT / script).read_text().splitlines():
                if "/home/kali/captures" in line:
                    self.assertIn("[[ -d /home/kali/captures ]] ||", line, script)

    def test_the_unit_is_bounded_and_runs_before_the_card_is_read_only(self):
        unit = (ROOT / "overlays/systemd" / self.UNIT).read_text()
        self.assertIn("Before=umount.target shutdown.target\n", unit)
        self.assertIn("DefaultDependencies=no\n", unit)
        self.assertIn("ExecStart=/usr/bin/cz-vault lock --force\n", unit)
        self.assertIn("TimeoutStartFailureMode=kill", unit)
        self.assertLess(int(re.search(r"TimeoutStartSec=(\d+)", unit)[1]), 8)
        driver = (ROOT / "src/powerfail_suo.c").read_text()
        self.assertLess(driver.index("close_vault(data->dev"), driver.index("root_sb = sync_and_pin_mount"))
        self.assertIn("UMH_NO_WAIT", driver)
        self.assertIn('"/usr/bin/cz-vault", "lock", "--force"', driver)

    def test_the_shell_and_the_helper_agree(self):
        hub = (ROOT / "deck/crates/cz-hub/src/vault.rs").read_text()
        self.assertIn(f"const IMAGE: &str = {constant('config.rs', 'IMAGE')};", hub)
        self.assertIn(f"const MAPPER: &str = {constant('mounts.rs', 'MAPPER')};", hub)
        self.assertIn('WIPE_PIN: &str = "/var/lib/cz-vault/wipe-pin.json";', hub)
        posture = (ROOT / "deck/crates/cz-hub/src/posture.rs").read_text()
        self.assertIn(f"const FILE: &str = {constant('wipe.rs', 'POSTURE')};", posture)
        shell = (ROOT / "shell/bin/flipctl/src/cz/vault.rs").read_text()
        self.assertIn(f"MIN_PASSPHRASE: usize = {constant('secret.rs', 'MIN_PASSPHRASE')};", shell)
        self.assertIn(f"MIN_WIPE_PIN: usize = {constant('wipe.rs', 'MIN_PIN')};", shell)
        self.assertIn(f"WRONG_PASSPHRASE: i32 = {constant('error.rs', 'WRONG_PASSPHRASE')};", shell)
        self.assertIn(f"KEEP_FREE: u64 = {constant('lib.rs', 'KEEP_FREE')};", shell)

    def test_mtp_does_not_share_the_vault(self):
        shared = (ROOT / "overlays/etc/umtprd/umtprd.conf").read_text()
        self.assertEqual(re.findall(r'^storage "([^"]+)"', shared, re.M), ["/home/kali/Public"])


if __name__ == "__main__":
    unittest.main()
