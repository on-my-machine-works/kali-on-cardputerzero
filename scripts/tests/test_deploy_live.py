"""Exercise the live deploy checks without building or updating a device."""

import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parents[1]
DEPLOY = (SCRIPTS / "deploy-live.sh").read_text()


def fill_stock_configs(text: str) -> str:
    cmd = ["bash", "-c", f'source "{SCRIPTS}/lib/stock-configs.sh"; fill_stock_configs']
    return subprocess.run(cmd, input=text, capture_output=True, text=True, check=True).stdout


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
            shutil.copytree(SCRIPTS / "lib", root / "scripts/lib")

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
                ("bin", "czctl kali-usb-deck cz-deck cz-cap cz-sys cz-wardrive-mon cz-timesync cz-mesh-pipe cz-term cz-qr-scan cz-camera-engine cz-unleashed "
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


class InstallPrograms(unittest.TestCase):
    def test_the_vault_tool_can_start_at_every_step(self):
        start = DEPLOY.index("# With renames, and the links last")
        steps = DEPLOY[start:DEPLOY.index("ln -sfn czctl /usr/bin/flipctl", start)].replace("\\$", "$")
        for before in ("programs", "links"):
            with self.subTest(before=before), tempfile.TemporaryDirectory() as tmp:
                new, device = Path(tmp, "usr/bin"), Path(tmp, "device")
                new.mkdir(parents=True)
                device.mkdir()
                (new / "cz-sys").write_text("#!/bin/sh\necho new\n")
                for tool in ("cz-tunnel", "cz-vault"):
                    (new / tool).symlink_to("cz-sys")
                    if before == "links":
                        (device / tool).symlink_to("cz-sys")
                    else:
                        (device / tool).write_text("#!/bin/sh\necho old\n")
                        (device / tool).chmod(0o755)
                if before == "links":
                    (device / "cz-sys").write_text("#!/bin/sh\necho old\n")
                    (device / "cz-sys").chmod(0o755)
                watch = "".join(f'{cmd}() {{ command {cmd} "$@"; "$DEVICE/cz-vault"; }}\n' for cmd in ("install", "ln", "mv"))
                done = subprocess.run(["bash", "-euc", watch + steps.replace("/usr/bin/", "$DEVICE/")], cwd=tmp,
                                      env=dict(os.environ, DEVICE=str(device)), capture_output=True, text=True)
                self.assertEqual((done.returncode, done.stderr), (0, ""))
                self.assertEqual(sorted(set(done.stdout.split())), ["new", "old"])
                self.assertEqual({p.name: p.is_symlink() for p in device.iterdir()},
                                 {"cz-sys": False, "cz-tunnel": True, "cz-vault": True})
                self.assertEqual(os.readlink(device / "cz-vault"), "cz-sys")
                self.assertEqual((device / "cz-sys").stat().st_mode & 0o777, 0o755)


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
        cls.helpers = fill_stock_configs(DEPLOY.split("<<'HELPERS'\n")[1].split("HELPERS\n")[0])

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

    def run_helper(self, root: Path, body: str, reset: int = 0) -> subprocess.CompletedProcess:
        return subprocess.run(
            ["bash", "-c", f"set -euo pipefail\n{self.helpers}\n{body}\n"],
            env={**os.environ, "CZ_DEPLOY_ROOT": str(root), "RESET_CONFIGS": str(reset)},
            capture_output=True, text=True,
        )

    def test_a_device_without_an_update_record_gets_one(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, src = Path(tmp) / "root", Path(tmp) / "gpsd"
            src.write_bytes(b"DEVICES=ours\n")
            res = self.run_helper(root, f'deploy_conffile "{src}" etc/default/gpsd 0644')
            self.assertEqual(res.returncode, 0, res.stderr)
            record = (root / "var/lib/cz-ota/installed.files").read_text().split("\t")
            self.assertEqual(record[:3], ["f", "0644", hashlib.sha256(b"DEVICES=ours\n").hexdigest()])
            self.assertEqual(record[5], "etc/default/gpsd\n")

    def test_edited_drop_ins_stay_and_do_not_stop_the_deploy(self):
        shipped = SCRIPTS.parent / "overlays/rootfs/etc/chromium.d/50-cz-lowram"
        rels = {
            "etc/NetworkManager/conf.d/20-wifi-powersave.conf": b"[connection]\nwifi.powersave = 3\n",
            "etc/modules-load.d/cardputerzero.conf": b"mine\n",
            "etc/czctl/tealdeer/config.toml": b"mine\n",
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for rel, data in {**rels, "etc/chromium.d/zz-cz-lowram": b"mine\n"}.items():
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_bytes(data)
            stock = root / "etc/sysctl.d/50-cz-network.conf"
            stock.parent.mkdir(parents=True)
            stock.write_bytes((SCRIPTS.parent / "overlays/rootfs/usr/lib/sysctl.d/50-cz-network.conf").read_bytes())
            shutil.copy(shipped, root / "etc/chromium.d/50-cz-lowram")
            res = self.run_helper(root, "cleanup_legacy_vendor_etc_dropins\necho finished")
            self.assertEqual((res.returncode, res.stdout), (0, "finished\n"), res.stderr)
            for rel, data in rels.items():
                self.assertEqual((root / rel).read_bytes(), data)
            self.assertFalse(stock.exists())
            self.assertEqual((root / "etc/chromium.d/50-cz-lowram").read_bytes(), b"mine\n")
            self.assertFalse((root / "etc/chromium.d/zz-cz-lowram").exists())
            self.assertEqual(self.run_helper(root, "cleanup_legacy_vendor_etc_dropins", reset=1).returncode, 0)
            self.assertFalse([rel for rel in rels if (root / rel).exists()])

    def test_the_old_chromium_file_moves_the_same_way_in_a_deploy_and_an_update(self):
        ota = (SCRIPTS / "build-ota-bundle.sh").read_text()
        start = ota.index("move_chromium_conf() {")
        update = ota[start:ota.index("\n}\n", start) + 3] + "move_chromium_conf"
        stock = (SCRIPTS.parent / "overlays/rootfs/etc/chromium.d/50-cz-lowram").read_bytes()
        for old, new, want in (
            (stock, stock, {"50": stock}),
            (b"mine\n", None, {"50": b"mine\n"}),
            (b"mine\n", stock, {"50": b"mine\n"}),
            (b"mine\n", b"mine\n", {"50": b"mine\n"}),
            (b"mine\n", b"other\n", {"50": b"other\n", "zz": b"mine\n"}),
        ):
            for how in ("deploy", "update"):
                with self.subTest(how=how, old=old[:8], new=new and new[:8]), tempfile.TemporaryDirectory() as tmp:
                    folder = Path(tmp) / "etc/chromium.d"
                    folder.mkdir(parents=True)
                    (folder / "zz-cz-lowram").write_bytes(old)
                    if new is not None:
                        (folder / "50-cz-lowram").write_bytes(new)
                    if how == "deploy":
                        res = self.run_helper(Path(tmp), "cleanup_legacy_vendor_etc_dropins")
                    else:
                        res = subprocess.run(["bash", "-euo", "pipefail", "-c", update], capture_output=True,
                                             text=True, env={**os.environ, "CZ_OTA_ROOT": tmp})
                    self.assertEqual(res.returncode, 0, res.stderr)
                    self.assertEqual({p.name[:2]: p.read_bytes() for p in folder.iterdir()}, want)

    def test_a_service_that_the_user_turned_off_is_noticed(self):
        with tempfile.TemporaryDirectory() as tmp:
            units = Path(tmp) / "etc/systemd/system"
            wants = units / "multi-user.target.wants"
            wants.mkdir(parents=True)

            def off() -> bool:
                return self.run_helper(Path(tmp), "boot_unit_off czctl.service flipctl.service").returncode == 0

            self.assertFalse(off(), "not installed yet")
            unit = units / "czctl.service"
            unit.write_text("[Service]\n")
            self.assertTrue(off())
            for name in ("czctl.service", "flipctl.service"):
                (wants / name).symlink_to(unit)
                self.assertFalse(off(), name)
                (wants / name).unlink()
            unit.unlink()
            unit.symlink_to("/dev/null")
            (wants / "czctl.service").symlink_to(unit)
            self.assertTrue(off(), "masked")

    def test_boot_values_of_the_user_stay(self):
        old = "[all]\ndisable_overscan=1\ninitial_turbo=15\nauto_initramfs=1\nboot_delay=2\ndisable_splash=0\n"
        ota = (SCRIPTS / "build-ota-bundle.sh").read_text()
        loop = ota[ota.index("for _bcfg in /boot/firmware/config.txt"):]
        loop = loop[:loop.index("\ndone\n") + 6]
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / "config.txt"
            for name, body in (
                ("deploy", f'sync_boot_config_file "{config}"'),
                ("ota", loop.replace("/boot/firmware/config.txt /boot/firmware/config.kali.txt /boot/firmware/kali/config.txt", str(config))),
            ):
                with self.subTest(name):
                    config.write_text(old)
                    for _ in range(2):
                        res = self.run_helper(Path(tmp), body)
                        self.assertEqual(res.returncode, 0, res.stderr)
                    lines = config.read_text().splitlines()
                    for want in ("initial_turbo=20", "auto_initramfs=0", "boot_delay=2", "disable_splash=0", "ignore_lcd=1"):
                        self.assertEqual(lines.count(want), 1, want)
                    self.assertFalse({"initial_turbo=15", "auto_initramfs=1", "boot_delay=0"} & set(lines))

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
