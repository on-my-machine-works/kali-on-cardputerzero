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


class DeployConfigRespectTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        m_args = subprocess.run(
            ["python3", "-c", (
                "import pathlib, re; t = pathlib.Path(r'" + str(SCRIPTS / "deploy-live.sh") + "').read_text();"
                "print(re.search(r'^parse_deploy_args\\(\\) \\{\\n.*?^\\}\\n', t, re.M | re.S).group(0))"
            )],
            check=True,
            capture_output=True,
            text=True,
        )
        cls.parse_fn = m_args.stdout
        start = DEPLOY.index("cat > \"$TMP_BUNDLE/_deploy_helpers.sh\" <<'HELPERS'\n") + len(
            "cat > \"$TMP_BUNDLE/_deploy_helpers.sh\" <<'HELPERS'\n"
        )
        end = DEPLOY.index("\nHELPERS\n", start)
        cls.helpers = DEPLOY[start:end]

    def test_flag_parsing_accepts_reset_configs_before_or_after_target(self):
        def parse(*args):
            script = (
                "set -euo pipefail\n"
                + self.parse_fn
                + 'parse_deploy_args "$@"\n'
                + 'printf "%s|%s|%s|%s|%s\\n" "$TARGET" "$REBUILD" "$SKIP_APT" "$RESET_CONFIGS" "$UI_MODE"\n'
            )
            return subprocess.run(
                ["bash", "-c", script, "deploy-live.sh", *args],
                capture_output=True,
                text=True,
                check=False,
            )

        r1 = parse("kali@198.51.100.10")
        self.assertEqual(r1.returncode, 0)
        self.assertEqual(r1.stdout.strip(), "kali@198.51.100.10|0|0|0|czctl")

        r2 = parse("--reset-configs", "kali@198.51.100.10", "--skip-apt")
        self.assertEqual(r2.returncode, 0)
        self.assertEqual(r2.stdout.strip(), "kali@198.51.100.10|0|1|1|czctl")

        r3 = parse("kali@198.51.100.10", "--rebuild", "--reset-configs", "--keep-applaunch")
        self.assertEqual(r3.returncode, 0)
        self.assertEqual(r3.stdout.strip(), "kali@198.51.100.10|1|0|1|applaunch")

        r_help = parse("--help")
        self.assertEqual(r_help.returncode, 0)
        self.assertIn("--reset-configs", r_help.stdout)

        r_bad = parse("--unknown-flag", "kali@198.51.100.10")
        self.assertNotEqual(r_bad.returncode, 0)

    def test_default_preserves_conffiles_boot_tuning_hushlogin_and_xdg_while_reset_restores_baseline(self):
        repo_root = SCRIPTS.parent
        stock_gpsd = (repo_root / "overlays/rootfs/etc/default/gpsd").read_bytes()
        stock_umtprd = (repo_root / "overlays/etc/umtprd/umtprd.conf").read_bytes()
        stock_boot = (repo_root / "overlays/boot/config.txt").read_text(encoding="utf-8")

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "root"
            src = Path(tmp) / "src"
            for d in (
                root / "etc/default",
                root / "etc/umtprd",
                root / "boot/firmware",
                root / "home/kali/.config/sway",
                root / "home/kali/.config/foot",
                root / "home/kali/.config/cardputerzero",
                root / "usr/share/APPLaunch",
                src,
            ):
                d.mkdir(parents=True, exist_ok=True)

            user_gpsd = b'DEVICES="/dev/ttyUSB9"\n'
            (root / "etc/default/gpsd").write_bytes(user_gpsd)
            (root / "etc/umtprd/umtprd.conf").write_bytes(stock_umtprd)
            (root / "home/kali/.config/sway/config").write_text("# user sway\n", encoding="utf-8")
            (root / "home/kali/.config/foot/foot.ini").write_text("# user foot\n", encoding="utf-8")
            (root / "home/kali/.config/cardputerzero/config.json").write_text(
                '{"custom_key": 1}\n', encoding="utf-8"
            )

            tuned_boot = (
                stock_boot.replace("arm_freq=1000", "arm_freq=1100\narm_boost=1\ncore_freq_min=200")
                .replace("over_voltage_min=-2", "over_voltage_min=0")
                .replace("gpu_freq_min=150\n", "")
            )
            (root / "boot/firmware/config.txt").write_text(tuned_boot, encoding="utf-8")
            (root / "boot/firmware/cmdline.txt").write_text(
                "console=tty1 loglevel=7 debug\n", encoding="utf-8"
            )

            new_gpsd = stock_gpsd + b"# new upstream comment\n"
            new_umtprd = stock_umtprd + b"# new upstream comment\n"
            (src / "gpsd").write_bytes(new_gpsd)
            (src / "umtprd.conf").write_bytes(new_umtprd)

            launcher_py = str(SCRIPTS / "configure-kali-launcher.py")

            def run_helpers(reset: int):
                env = {
                    **os.environ,
                    "CZ_DEPLOY_ROOT": str(root),
                    "RESET_CONFIGS": str(reset),
                }
                cmd = (
                    "set -euo pipefail\n"
                    + self.helpers
                    + "\n"
                    + (
                        "clear_cz_new_sidecars\n" if reset else ""
                    )
                    + f'deploy_conffile "{src}/gpsd" etc/default/gpsd 0644\n'
                    + f'deploy_conffile "{src}/umtprd.conf" etc/umtprd/umtprd.conf 0644\n'
                    + f'sync_boot_config_file "{root}/boot/firmware/config.txt"\n'
                    + f'patch_deploy_cmdline "{root}/boot/firmware/cmdline.txt"\n'
                    + f'sync_kali_user_configs "{launcher_py}"\n'
                )
                subprocess.run(["bash", "-c", cmd], env=env, check=True)

            run_helpers(0)
            self.assertEqual((root / "etc/default/gpsd").read_bytes(), user_gpsd)
            self.assertEqual((root / "etc/default/gpsd.cz-new").read_bytes(), new_gpsd)
            self.assertEqual((root / "etc/umtprd/umtprd.conf").read_bytes(), new_umtprd)
            self.assertFalse((root / "etc/umtprd/umtprd.conf.cz-new").exists())

            boot_after_default = (root / "boot/firmware/config.txt").read_text(encoding="utf-8")
            self.assertIn("arm_freq=1100", boot_after_default)
            self.assertIn("arm_boost=1", boot_after_default)
            self.assertIn("core_freq_min=200", boot_after_default)
            self.assertIn("over_voltage_min=0", boot_after_default)
            self.assertIn("gpu_freq_min=150", boot_after_default, "missing DVFS key is seeded")

            cmd_after_default = (root / "boot/firmware/cmdline.txt").read_text(encoding="utf-8").split()
            self.assertIn("loglevel=7", cmd_after_default)
            self.assertIn("debug", cmd_after_default)
            self.assertNotIn("loglevel=3", cmd_after_default)

            self.assertFalse((root / "home/kali/.hushlogin").exists())
            self.assertEqual(
                (root / "home/kali/.config/sway/config").read_text(encoding="utf-8"),
                "# user sway\n",
            )
            self.assertEqual(
                (root / "home/kali/.config/foot/foot.ini").read_text(encoding="utf-8"),
                "# user foot\n",
            )
            self.assertIn(
                '"custom_key": 1',
                (root / "home/kali/.config/cardputerzero/config.json").read_text(encoding="utf-8"),
            )

            self.assertNotIn("chown -R kali:kali /home/kali/.config", DEPLOY)

            run_helpers(1)
            self.assertEqual((root / "etc/default/gpsd").read_bytes(), new_gpsd)
            self.assertFalse((root / "etc/default/gpsd.cz-new").exists())

            boot_after_reset = (root / "boot/firmware/config.txt").read_text(encoding="utf-8")
            self.assertIn("arm_freq=1000", boot_after_reset)
            self.assertIn("over_voltage_min=-2", boot_after_reset)
            self.assertNotIn("arm_boost=1", boot_after_reset)
            self.assertNotIn("core_freq_min=200", boot_after_reset)

            cmd_after_reset = (root / "boot/firmware/cmdline.txt").read_text(encoding="utf-8").split()
            self.assertIn("loglevel=3", cmd_after_reset)
            self.assertNotIn("loglevel=7", cmd_after_reset)
            self.assertNotIn("debug", cmd_after_reset)

            self.assertTrue((root / "home/kali/.hushlogin").is_file())
            self.assertFalse((root / "home/kali/.config/sway").exists())
            self.assertFalse((root / "home/kali/.config/foot").exists())
            self.assertNotIn(
                '"custom_key": 1',
                (root / "home/kali/.config/cardputerzero/config.json").read_text(encoding="utf-8"),
            )


if __name__ == "__main__":
    unittest.main()
