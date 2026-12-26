#!/usr/bin/env python3
"""Unit tests for cz-ui-mode ensure anti-lockout guard and headless opt-out matrix."""

from __future__ import annotations

import os
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest

REPO_ROOT = Path(__file__).resolve().parents[2]
CZ_UI_MODE = REPO_ROOT / "scripts" / "cz-ui-mode"

FAKE_SYSTEMCTL = """#!/usr/bin/env python3
import os
import sys

calls_file = os.environ["CALLS_FILE"]
with open(calls_file, "a", encoding="utf-8") as fh:
    fh.write("systemctl " + " ".join(sys.argv[1:]) + "\\n")

args = [a for a in sys.argv[1:] if a != "--quiet"]
quiet = "--quiet" in sys.argv[1:]
subcmd = args[0] if args else ""
unit = args[-1] if len(args) >= 2 else ""

def in_env(var_name: str, name: str) -> bool:
    raw = os.environ.get(var_name, "").replace(",", " ")
    return name in raw.split()

if subcmd == "is-active":
    if in_env("MOCK_ACTIVE_UNITS", unit):
        if not quiet:
            print("active")
        sys.exit(0)
    if not quiet:
        print("inactive")
    sys.exit(3)

if subcmd == "is-enabled":
    if in_env("MOCK_MASKED_UNITS", unit):
        if not quiet:
            print("masked")
        sys.exit(1)
    if in_env("MOCK_ENABLED_UNITS", unit):
        if not quiet:
            print("enabled")
        sys.exit(0)
    if not quiet:
        print("disabled")
    sys.exit(1)

sys.exit(0)
"""

FAKE_LOGGER = """#!/bin/sh
echo "logger $*" >> "$CALLS_FILE"
exit 0
"""


class CzUiModeEnsureTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name) / "rootfs"
        self.root.mkdir()
        (self.root / "etc/systemd/system/czctl.service").parent.mkdir(parents=True, exist_ok=True)
        (self.root / "etc/systemd/system/czctl.service").write_text("[Unit]\nDescription=czctl\n", encoding="utf-8")

        self.bin_dir = Path(self.tmp.name) / "bin"
        self.bin_dir.mkdir()
        self.calls_file = Path(self.tmp.name) / "calls.log"

        systemctl_p = self.bin_dir / "systemctl"
        systemctl_p.write_text(FAKE_SYSTEMCTL, encoding="utf-8")
        systemctl_p.chmod(0o755)

        logger_p = self.bin_dir / "logger"
        logger_p.write_text(FAKE_LOGGER, encoding="utf-8")
        logger_p.chmod(0o755)

    def run_ui_mode(
        self,
        *args: str,
        extra_env: dict[str, str] | None = None,
        expect_rc: int = 0,
    ) -> tuple[subprocess.CompletedProcess[str], list[str]]:
        self.calls_file.write_text("", encoding="utf-8")
        env = dict(os.environ)
        env["PATH"] = f"{self.bin_dir}:/usr/bin:/bin"
        env["CALLS_FILE"] = str(self.calls_file)
        env["CZ_UI_MODE_ROOT"] = str(self.root)
        for k in (
            "MOCK_ACTIVE_UNITS",
            "MOCK_ENABLED_UNITS",
            "MOCK_MASKED_UNITS",
            "CZ_UI_ACTIVE_USER_UNITS",
            "CZ_UI_ENABLED_USER_UNITS",
            "CZ_UI_APPLAUNCH_RUNNING",
        ):
            env.pop(k, None)
        if extra_env:
            env.update(extra_env)

        proc = subprocess.run(
            [str(CZ_UI_MODE), *args],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, expect_rc, f"stdout={proc.stdout}\nstderr={proc.stderr}")
        calls = [ln for ln in self.calls_file.read_text(encoding="utf-8").splitlines() if ln.strip()]
        return proc, calls

    def czctl_wants_links(self) -> list[Path]:
        return [
            self.root / "etc/systemd/system/sysinit.target.wants/czctl.service",
            self.root / "etc/systemd/system/multi-user.target.wants/czctl.service",
            self.root / "etc/systemd/system/graphical.target.wants/czctl.service",
        ]

    def test_masked_czctl_symlink_stays_untouched(self) -> None:
        unit_p = self.root / "etc/systemd/system/czctl.service"
        unit_p.unlink()
        unit_p.symlink_to("/dev/null")

        proc, calls = self.run_ui_mode("ensure")
        self.assertEqual(proc.stderr, "")
        self.assertTrue(unit_p.is_symlink())
        self.assertEqual(os.readlink(unit_p), "/dev/null")
        for link in self.czctl_wants_links():
            self.assertFalse(link.exists() or link.is_symlink())
        self.assertFalse(any("start czctl.service" in c for c in calls), calls)
        self.assertFalse(any(c.startswith("logger ") for c in calls), calls)

    def test_masked_czctl_via_systemctl_stays_untouched(self) -> None:
        proc, calls = self.run_ui_mode("ensure", extra_env={"MOCK_MASKED_UNITS": "czctl.service"})
        self.assertEqual(proc.stderr, "")
        for link in self.czctl_wants_links():
            self.assertFalse(link.exists() or link.is_symlink())
        self.assertFalse(any("start czctl.service" in c for c in calls), calls)

    def test_headless_ui_mode_conf_stays_untouched(self) -> None:
        conf = self.root / "etc/default/cz-ui-mode"
        conf.parent.mkdir(parents=True, exist_ok=True)
        conf.write_text('# Headless pocket server\nUI_MODE="headless" # keep LCD off\n', encoding="utf-8")

        applaunch_link = self.root / "home/kali/.config/systemd/user/default.target.wants/APPLaunch.service"
        applaunch_link.parent.mkdir(parents=True, exist_ok=True)
        applaunch_link.symlink_to("/usr/lib/systemd/user/APPLaunch.service")

        proc, calls = self.run_ui_mode("ensure")
        self.assertEqual(proc.stderr, "")
        self.assertTrue(applaunch_link.is_symlink(), "headless opt-out must not touch user services")
        for link in self.czctl_wants_links():
            self.assertFalse(link.exists() or link.is_symlink())
        self.assertFalse(any("start czctl.service" in c for c in calls), calls)

    def test_disabled_czctl_with_ssh_enabled_or_active_is_respected(self) -> None:
        ssh_link = self.root / "etc/systemd/system/multi-user.target.wants/ssh.service"
        ssh_link.parent.mkdir(parents=True, exist_ok=True)
        ssh_link.symlink_to("/usr/lib/systemd/system/ssh.service")
        # Alias /etc/systemd/system/flipctl.service -> czctl.service is present on every install
        # and must not be mistaken for an enabled legacy unit.
        (self.root / "etc/systemd/system/flipctl.service").symlink_to("/etc/systemd/system/czctl.service")

        proc, calls = self.run_ui_mode("ensure")
        self.assertEqual(proc.stderr, "")
        for link in self.czctl_wants_links():
            self.assertFalse(link.exists() or link.is_symlink())
        self.assertFalse(any("start czctl.service" in c for c in calls), calls)
        self.assertFalse(any(c.startswith("logger ") for c in calls), calls)

        ssh_link.unlink()
        proc2, calls2 = self.run_ui_mode("ensure", extra_env={"MOCK_ACTIVE_UNITS": "sshd.service"})
        self.assertEqual(proc2.stderr, "")
        for link in self.czctl_wants_links():
            self.assertFalse(link.exists() or link.is_symlink())
        self.assertFalse(any("start czctl.service" in c for c in calls2), calls2)

    def test_disabled_czctl_with_applaunch_enabled_is_respected(self) -> None:
        app_link = self.root / "home/kali/.config/systemd/user/default.target.wants/APPLaunch.service"
        app_link.parent.mkdir(parents=True, exist_ok=True)
        app_link.symlink_to("/usr/lib/systemd/user/APPLaunch.service")

        proc, calls = self.run_ui_mode("ensure")
        self.assertEqual(proc.stderr, "")
        self.assertTrue(app_link.is_symlink(), "APPLaunch autostart must not be clobbered when czctl is disabled")
        for link in self.czctl_wants_links():
            self.assertFalse(link.exists() or link.is_symlink())
        self.assertFalse(any("start czctl.service" in c for c in calls), calls)

    def test_a_ui_mode_that_nothing_starts_does_not_lock_the_user_out(self) -> None:
        conf = self.root / "etc/default/cz-ui-mode"
        conf.parent.mkdir(parents=True, exist_ok=True)
        for line in ("UI_MODE=stock\n", "export UI_MODE='applaunch' # M5\n"):
            with self.subTest(line):
                conf.write_text(line, encoding="utf-8")
                proc, calls = self.run_ui_mode("ensure")
                self.assertIn("WARNING:", proc.stderr)
                self.assertIn("systemctl start czctl.service", calls)
                for link in self.czctl_wants_links():
                    link.unlink()

    def test_disabled_czctl_with_alternate_display_manager_is_respected(self) -> None:
        dm_link = self.root / "etc/systemd/system/display-manager.service"
        dm_link.symlink_to("/usr/lib/systemd/system/greetd.service")

        proc, calls = self.run_ui_mode("ensure")
        self.assertEqual(proc.stderr, "")
        for link in self.czctl_wants_links():
            self.assertFalse(link.exists() or link.is_symlink())
        self.assertFalse(any("start czctl.service" in c for c in calls), calls)

        dm_link.unlink()
        proc2, calls2 = self.run_ui_mode("ensure", extra_env={"MOCK_ACTIVE_UNITS": "cz-desktop.service"})
        self.assertEqual(proc2.stderr, "")
        self.assertFalse(any("start czctl.service" in c for c in calls2), calls2)

    def test_antibrick_recovery_fires_when_no_ui_and_no_ssh_enabled(self) -> None:
        proc, calls = self.run_ui_mode("ensure")
        self.assertIn("WARNING:", proc.stderr)
        self.assertIn("czctl.service", proc.stderr)
        self.assertIn("ssh", proc.stderr)
        self.assertNotIn("flipctl", proc.stderr.lower())
        self.assertNotIn("flipper", proc.stderr.lower())
        self.assertTrue(
            any(c.startswith("logger -t cz-ui-ensure -p daemon.warning ") for c in calls),
            calls,
        )
        for link in self.czctl_wants_links():
            self.assertTrue(link.is_symlink(), f"missing re-enabled symlink {link}")
            self.assertEqual(os.readlink(link), "/etc/systemd/system/czctl.service")
        self.assertIn("systemctl daemon-reload", calls)
        self.assertIn("systemctl start czctl.service", calls)

    def test_already_enabled_czctl_starts_when_inactive_and_sanitizes_applaunch(self) -> None:
        wants = self.root / "etc/systemd/system/multi-user.target.wants/czctl.service"
        wants.parent.mkdir(parents=True, exist_ok=True)
        wants.symlink_to("/etc/systemd/system/czctl.service")

        stray_app = self.root / "etc/systemd/user/default.target.wants/APPLaunch.service"
        stray_app.parent.mkdir(parents=True, exist_ok=True)
        stray_app.symlink_to("/usr/lib/systemd/user/APPLaunch.service")

        proc, calls = self.run_ui_mode("ensure")
        self.assertEqual(proc.stderr, "")
        self.assertFalse(stray_app.exists() or stray_app.is_symlink())
        self.assertIn("systemctl start czctl.service", calls)
        self.assertFalse(any(c.startswith("logger ") for c in calls), calls)

    def launcher_updated(self, active: str = "", enabled: bool = True, ui_mode: str = "") -> tuple[bool, bool]:
        """Is the launcher still on at boot, and was it stopped?"""
        at_boot = self.root / "home/kali/.config/systemd/user/default.target.wants/APPLaunch.service"
        at_boot.parent.mkdir(parents=True, exist_ok=True)
        at_boot.unlink(missing_ok=True)
        at_boot.symlink_to("/usr/lib/systemd/user/APPLaunch.service")
        wants = self.root / "etc/systemd/system/multi-user.target.wants/czctl.service"
        wants.parent.mkdir(parents=True, exist_ok=True)
        wants.unlink(missing_ok=True)
        if enabled:
            wants.symlink_to("/etc/systemd/system/czctl.service")
        conf = self.root / "etc/default/cz-ui-mode"
        conf.parent.mkdir(parents=True, exist_ok=True)
        conf.write_text(f"UI_MODE={ui_mode}\n", encoding="utf-8")
        _, calls = self.run_ui_mode("launcher-updated", extra_env={
            "MOCK_ACTIVE_UNITS": active, "CZ_UI_USER_SYSTEMCTL": str(self.bin_dir / "systemctl"),
        })
        self.assertFalse(any("czctl.service" in c and " st" in c for c in calls), calls)
        return at_boot.is_symlink(), "systemctl stop APPLaunch.service" in calls

    def test_a_launcher_update_leaves_no_second_launcher(self) -> None:
        self.assertEqual(self.launcher_updated(active="czctl.service"), (False, True))

    def test_a_launcher_update_keeps_the_session_it_was_started_from(self) -> None:
        self.assertEqual(self.launcher_updated(), (False, False))

    def test_a_launcher_update_keeps_the_launcher_as_the_main_ui(self) -> None:
        self.assertEqual(self.launcher_updated(enabled=False), (True, False))
        for mode in ("applaunch", "stock"):
            self.assertEqual(self.launcher_updated(ui_mode=mode), (True, False), mode)
            self.assertEqual(self.launcher_updated(active="czctl.service", ui_mode=mode), (False, True), mode)

    def test_legacy_flipctl_wants_symlink_migrates_to_czctl(self) -> None:
        legacy_wants = self.root / "etc/systemd/system/multi-user.target.wants/flipctl.service"
        legacy_wants.parent.mkdir(parents=True, exist_ok=True)
        legacy_wants.symlink_to("/etc/systemd/system/flipctl.service")
        legacy_unit = self.root / "etc/systemd/system/flipctl.service"
        legacy_unit.write_text("[Unit]\nDescription=legacy\n", encoding="utf-8")

        proc, calls = self.run_ui_mode("ensure")
        self.assertEqual(proc.stderr, "")
        self.assertFalse(legacy_wants.exists() or legacy_wants.is_symlink())
        self.assertTrue(legacy_unit.is_symlink())
        self.assertEqual(os.readlink(legacy_unit), "/etc/systemd/system/czctl.service")
        for link in self.czctl_wants_links():
            self.assertTrue(link.is_symlink(), f"missing migrated symlink {link}")
        self.assertIn("systemctl daemon-reload", calls)
        self.assertIn("systemctl start czctl.service", calls)

    def test_usage_message_has_zero_legacy_brand_leaks(self) -> None:
        proc, _ = self.run_ui_mode("invalid-subcommand", expect_rc=1)
        self.assertNotIn("flipctl", proc.stderr.lower())
        self.assertNotIn("flipper", proc.stderr.lower())
        self.assertTrue(bool(CZ_UI_MODE.stat().st_mode & stat.S_IXUSR))


if __name__ == "__main__":
    unittest.main()
