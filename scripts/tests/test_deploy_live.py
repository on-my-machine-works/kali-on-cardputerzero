"""Exercise the live deploy checks without building or updating a device."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parents[1]
DEPLOY = (SCRIPTS / "deploy-live.sh").read_text()


class StagedInputs(unittest.TestCase):
    def test_rebuild_after_edit_add_delete_and_rename(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ("shell/bin/flipctl/src/main.rs", "shell/Cargo.lock", "deck/Cargo.toml",
                         "shell/crates/flipper-ui/ui/root.slint", "emulation/cz-unleashed/Cargo.toml",
                         "src/cz-qr-scan.cpp", "src/cz-camera-engine.cpp", "src/qr-decoder.h", "overlays/apps/a.fap.sh",
                         "upstream.lock.json", "scripts/zmx.wrapper", "scripts/build-cz-shell.sh"):
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch()
            script = shutil.copy(SCRIPTS / "cz-shell-inputs.sh", root / "scripts")

            def fingerprint():
                return subprocess.check_output([script], text=True).strip()

            before = fingerprint()
            self.assertRegex(before, r"^[0-9a-f]{64}$")
            for name in ("shell/target/release/flipctl", "deck/README.md", "shell/bin/x/tests/a.rs"):
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch()
            self.assertEqual(fingerprint(), before)
            source = root / "shell/Cargo.lock"
            source.write_text("changed")
            os.utime(source, (1, 1))
            self.assertNotEqual(fingerprint(), before)
            source.write_text("")
            launcher = root / "overlays/apps/a.fap.sh"
            launcher.unlink()
            self.assertNotEqual(fingerprint(), before)
            other = launcher.with_name("b.fap.sh")
            other.touch()
            self.assertNotEqual(fingerprint(), before)
            other.rename(launcher)
            self.assertEqual(fingerprint(), before)

            # Run the real deploy decision, stopping before packaging or SSH.
            driver = root / "scripts/deploy-live.sh"
            driver.write_text(DEPLOY.split("# Ensure SHA256-verified")[0])
            builder = root / "scripts/build-cz-shell.sh"
            builder.write_text("#!/bin/bash\necho BUILD\n")
            builder.chmod(0o755)
            staged = root / "work/prebuilt-shell"
            for folder, names in [
                ("bin", "czctl kali-usb-deck cz-deck cz-cap cz-wardrive-mon cz-timesync cz-mesh-pipe cz-term cz-qr-scan cz-camera-engine cz-unleashed "
                        "cz-jack-guard ov hev-socks5-tunnel zmx zmx.real"),
                ("lib/cz-unleashed", "panel qemu-system-arm"),
            ]:
                (staged / folder).mkdir(parents=True)
                for name in names.split():
                    (staged / folder / name).touch(mode=0o755)

            def rebuild():
                output = subprocess.check_output(
                    ["bash", str(driver), "test"], text=True,
                    env=dict(os.environ, PREBUILT_SHELL_DIR=str(staged)))
                return "BUILD" in output.splitlines()

            self.assertTrue(rebuild(), "legacy staging without a fingerprint")
            (staged / ".inputs.sha256").write_text(fingerprint() + "\n")
            self.assertFalse(rebuild())
            launcher.unlink()
            self.assertTrue(rebuild(), "removed launcher must disappear from the staged apps")


class MtpUpdate(unittest.TestCase):
    def test_no_update_with_any_active_responder(self):
        guard = DEPLOY[DEPLOY.index("check_mtp_idle() {"):DEPLOY.index("exec 9>")]
        guard = guard.replace("/sys/kernel/config/usb_gadget/kali_cz/configs/c.1/ffs.mtp",
                              '"$GADGET"')
        with tempfile.TemporaryDirectory() as tmp:
            link = Path(tmp) / "ffs.mtp"
            for active in ("none", "service", "legacy", "gadget"):
                with self.subTest(active=active):
                    if active == "gadget":
                        link.touch()
                    result = subprocess.run(["bash", "-euc", guard + """
systemctl() { [[ "$ACTIVE" == service ]]; }
pgrep() { [[ "$ACTIVE" == legacy ]]; }
check_mtp_idle
"""], env=dict(os.environ, ACTIVE=active, GADGET=str(link)), capture_output=True)
                    self.assertEqual(result.returncode, int(active != "none"), result.stderr)


if __name__ == "__main__":
    unittest.main()
