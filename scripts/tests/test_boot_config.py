#!/usr/bin/env python3
"""Tests for fenced config.txt management (cz-board + cz-cap-uart) and cmdline.txt loglevel preservation."""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

if __package__:
    from .sys_program import tool
else:
    from sys_program import tool

REPO_ROOT = Path(__file__).resolve().parents[2]
CZ_BOARD = REPO_ROOT / "scripts/cz-board"
CZ_CAP_UART = REPO_ROOT / "scripts/cz-cap-uart"
BUILD_SH = REPO_ROOT / "build.sh"
BUILD_OTA = REPO_ROOT / "scripts/build-ota-bundle.sh"
STOCK_CONFIG = (REPO_ROOT / "overlays/boot/config.txt").read_text(encoding="utf-8")


def extract_function(path: Path, name: str) -> str:
    text = path.read_text(encoding="utf-8")
    m = re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", text, re.M | re.S)
    assert m, f"{name} not found in {path}"
    return m.group(0)


class FencedBootConfigTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.boot = self.root / "boot/firmware"
        self.config = self.boot / "config.txt"
        self.hw_id = self.root / "proc/cardputerzero_hw_id"
        self.nodes = self.root / "sys/firmware/devicetree/base/soc/i2c@7e804000"
        self.sound = self.root / "sys/firmware/devicetree/base/sound"
        self.driver = self.root / "sys/bus/i2c/drivers/tca8418_keypad"
        self.calls = self.root / "calls"
        store = self.root / "usr/share/czctl/board"
        for p in (
            self.boot / "overlays",
            self.hw_id.parent,
            store,
            self.nodes / "tca8418@34",
            self.nodes / "bq27220@55",
            self.sound,
            self.driver / "1-0034",
            self.root / "bin",
        ):
            p.mkdir(parents=True, exist_ok=True)
        for name in ("cz-v3-keys", "cz-v3-board", "cz-v3-headphones"):
            (store / f"{name}.dtbo").write_text(name, encoding="utf-8")
        self.config.write_text(STOCK_CONFIG, encoding="utf-8")
        self.hw_id.write_text("0x06\n", encoding="utf-8")
        (self.sound / "simple-audio-card,routing").write_text("Headphones\0HPOL\0", encoding="utf-8")
        (self.nodes / "tca8418@34/linux,keymap1").write_bytes((0x01020046).to_bytes(4, "big"))
        (self.nodes / "bq27220@55/ti,design-capacity-nanoamp-hours").write_bytes(
            (1750 * 10**6).to_bytes(8, "big")
        )
        self._install_stub("i2cget", '[ -e "$CZ_BOARD_ROOT/amp" ]')
        self._install_stub("dtoverlay", "exit 0")
        self._install_stub("alsactl", 'echo "alsactl $*" >> "$CZ_BOARD_ROOT/calls"')
        self._install_stub(
            "amixer",
            'echo "amixer $*" >> "$CZ_BOARD_ROOT/calls"\n'
            'case "$*" in\n'
            '  *cget*) cat "$CZ_BOARD_ROOT/level" ;;\n'
            '  *cset*) echo "  : values=32" > "$CZ_BOARD_ROOT/level" ;;\n'
            "esac\n",
        )

    def _install_stub(self, name: str, body: str):
        p = self.root / "bin" / name
        p.write_text(f"#!/bin/sh\n{body}\n", encoding="utf-8")
        p.chmod(0o755)

    def run_board(self, *args: str) -> str:
        self.calls.write_text("", encoding="utf-8")
        env = {
            **os.environ,
            "PATH": f"{self.root}/bin:/usr/bin:/bin",
            "CZ_BOARD_ROOT": str(self.root),
            "CZ_BOOT_CONFIG": tool("cz-boot-config"),
        }
        res = subprocess.run([str(CZ_BOARD), *args], env=env, capture_output=True, text=True, check=True)
        return res.stdout

    def run_uart(self, *args: str) -> str:
        env = {
            **os.environ,
            "PATH": f"{self.root}/bin:/usr/bin:/bin",
            "CZ_CAP_UART_ROOT": str(self.root),
            "CZ_BOOT_CONFIG": tool("cz-boot-config"),
        }
        res = subprocess.run([str(CZ_CAP_UART), *args], env=env, capture_output=True, text=True, check=True)
        return res.stdout

    def split_fence(self) -> tuple[str, list[str], str]:
        txt = self.config.read_text(encoding="utf-8")
        m = re.search(
            r"^(.*?\n)# BEGIN CZ-MANAGED\n(.*?)# END CZ-MANAGED\n(.*)$",
            txt,
            re.S,
        )
        self.assertIsNotNone(m, f"Missing single CZ-MANAGED fence in:\n{txt}")
        assert m is not None
        before, inside, after = m.group(1), m.group(2), m.group(3)
        self.assertEqual(txt.count("# BEGIN CZ-MANAGED"), 1)
        self.assertEqual(txt.count("# END CZ-MANAGED"), 1)
        return before, [ln for ln in inside.splitlines() if ln], after

    def test_fenced_updates_preserve_user_core_freq_min_200_and_custom_overlays(self):
        customized = STOCK_CONFIG.replace(
            "arm_freq=1000\n",
            "arm_freq=1000\ncore_freq_min=200\ndtoverlay=i2c-rtc,ds3231\n",
        ) + "\n# User tail overlay\ndtoverlay=pps-gpio,gpiopin=18\n"
        self.config.write_text(customized, encoding="utf-8")
        self.hw_id.write_text("0x03\n", encoding="utf-8")

        self.run_uart("on")
        self.run_board("apply")
        before, inside_on_v3, after = self.split_fence()
        self.assertIn("core_freq_min=200\n", before)
        self.assertIn("dtoverlay=i2c-rtc,ds3231\n", before)
        self.assertIn("dtoverlay=pps-gpio,gpiopin=18\n", after)
        self.assertIn("enable_uart=1", inside_on_v3)
        self.assertIn("dtoverlay=cz-v3-keys", inside_on_v3)
        self.assertIn("dtoverlay=cz-v3-board", inside_on_v3)
        self.assertNotIn("core_freq_min=150", inside_on_v3)

        self.run_uart("off")
        before2, inside_off_v3, after2 = self.split_fence()
        self.assertEqual(before2, before)
        self.assertEqual(after2, after)
        self.assertIn("enable_uart=0", inside_off_v3)
        self.assertIn("dtoverlay=cz-v3-keys", inside_off_v3)
        self.assertIn("dtoverlay=cz-v3-board", inside_off_v3)
        self.assertNotIn("core_freq_min=150", inside_off_v3)

        self.run_board("retail")
        before3, inside_off_retail, after3 = self.split_fence()
        self.assertEqual(before3, before)
        self.assertEqual(after3, after)
        self.assertEqual(inside_off_retail, ["enable_uart=0"])

    def test_legacy_unfenced_config_migrates_stock_lines_and_keeps_custom_core_freq_min(self):
        legacy_custom = (
            "arm_freq=1000\n"
            "core_freq_min=200\n"
            "dtoverlay=my-custom-spi\n"
            "[all]\n"
            "# CardputerZero Cap GNSS/LoRa UART\n"
            "enable_uart=0\n"
            "dtoverlay=cardputerzero-v5-overlay\n"
            "dtoverlay=bq27220_v5\n"
            "# CardputerZero V0.3 (set by cz-board)\n"
            "dtoverlay=cz-v3-keys\n"
            "dtoverlay=cz-v3-board\n"
        )
        self.config.write_text(legacy_custom, encoding="utf-8")
        self.run_uart("on")
        before, inside, _ = self.split_fence()
        self.assertIn("core_freq_min=200\n", before)
        self.assertIn("dtoverlay=my-custom-spi\n", before)
        self.assertNotIn("enable_uart=", before)
        self.assertNotIn("cz-v3-", before)
        self.assertIn("enable_uart=1", inside)
        self.assertIn("dtoverlay=cz-v3-keys", inside)
        self.assertIn("dtoverlay=cz-v3-board", inside)

        legacy_stock = (
            "arm_freq=1000\n"
            "core_freq_min=150\n"
            "[all]\n"
            "enable_uart=0\n"
            "dtoverlay=cardputerzero-v5-overlay\n"
            "dtoverlay=bq27220_v5\n"
        )
        self.config.write_text(legacy_stock, encoding="utf-8")
        self.hw_id.write_text("0x03\n", encoding="utf-8")
        self.run_board("apply")
        before_s, inside_s, _ = self.split_fence()
        self.assertNotIn("core_freq_min=150", before_s)
        self.assertNotIn("enable_uart=0", before_s)
        self.assertIn("enable_uart=0", inside_s)
        self.assertIn("core_freq_min=150", inside_s)
        self.assertIn("dtoverlay=cz-v3-keys", inside_s)

    def uart_state(self) -> str:
        return (self.root / "etc/default/cz-cap-uart").read_text(encoding="utf-8")

    def test_an_update_keeps_a_uart_set_by_hand(self):
        state = self.root / "etc/default/cz-cap-uart"
        state.parent.mkdir(parents=True)
        fenced = "arm_freq=1000\n# BEGIN CZ-MANAGED\nenable_uart=0\ncore_freq_min=150\n# END CZ-MANAGED\n"
        for name, config, before_or_after in (
            ("before the managed block existed", "arm_freq=1000\ncore_freq_min=150\n[all]\nenable_uart=1\n", None),
            ("inside the block", fenced.replace("uart=0", "uart=1"), None),
            ("above the block", "enable_uart=1\n" + fenced, 0),
            ("below the block", fenced + "[all]\nenable_uart=1\n", 2),
        ):
            with self.subTest(name):
                state.write_text("# mine\nCAP_UART_MODE=off\n", encoding="utf-8")
                self.config.write_text(config, encoding="utf-8")
                for _ in range(2):
                    self.run_uart("sync")
                    self.assertEqual(self.split_fence()[1], ["enable_uart=1"])
                    if before_or_after is not None:
                        self.assertIn("enable_uart=1\n", self.split_fence()[before_or_after])
                    self.assertEqual(self.uart_state(), "# mine\nCAP_UART_MODE=on\n")
                self.assertIn("(config.txt) : ON", self.run_uart("status"))
                self.run_uart("off")
                text = self.config.read_text(encoding="utf-8")
                self.assertNotIn("enable_uart=1", text)
                self.run_uart("sync")
                self.assertEqual(self.config.read_text(encoding="utf-8"), text)
                self.assertEqual(self.uart_state(), "# mine\nCAP_UART_MODE=off\n")

    def test_sync_uses_the_saved_mode_only_when_config_has_none(self):
        state = self.root / "etc/default/cz-cap-uart"
        state.parent.mkdir(parents=True)
        state.write_text("export CAP_UART_MODE='on' # LoRa\n", encoding="utf-8")
        self.config.write_text("arm_freq=1000\n", encoding="utf-8")
        self.run_uart("sync")
        self.assertEqual(self.split_fence()[1], ["enable_uart=1"])
        self.assertEqual(self.uart_state(), "export CAP_UART_MODE='on' # LoRa\n")

    def test_the_block_never_lands_under_the_filter_of_another_board(self):
        user = "[all]\ndtoverlay=cardputerzero-v5-overlay\nenable_uart=0\n[cm5]\nenable_uart=1\ndtoverlay=foo\n"
        moved = (
            "[all]\ndtoverlay=cardputerzero-v5-overlay\n[cm5]\nenable_uart=1\ndtoverlay=foo\n\n"
            "# BEGIN CZ-MANAGED\n[all]\nenable_uart={}\n# END CZ-MANAGED\n"
        )
        self.config.write_text(user, encoding="utf-8")
        self.assertIn("(config.txt) : OFF", self.run_uart("status"))
        self.run_uart("on")
        self.assertEqual(self.config.read_text(encoding="utf-8"), moved.format(1))
        self.assertIn("(config.txt) : ON", self.run_uart("status"))

        self.config.write_text(moved.format(1) + "dtoverlay=bar\n", encoding="utf-8")
        self.hw_id.write_text("0x03\n", encoding="utf-8")
        self.run_board("apply")
        before, inside, after = self.split_fence()
        self.assertEqual(before, moved.split("# BEGIN")[0])
        self.assertEqual(inside[:2], ["[all]", "enable_uart=1"])
        self.assertIn("dtoverlay=cz-v3-keys", inside)
        self.assertEqual(after, "dtoverlay=bar\n")

        self.config.write_text(
            "dtoverlay=cardputerzero-v5-overlay\n[cm5]\n# BEGIN CZ-MANAGED\nenable_uart=0\n"
            "dtoverlay=cz-v3-keys\ndtoverlay=cz-v3-board\n# END CZ-MANAGED\ndtoverlay=mine\n",
            encoding="utf-8",
        )
        self.run_board("apply")
        self.assertEqual(
            self.config.read_text(encoding="utf-8"),
            "dtoverlay=cardputerzero-v5-overlay\n[cm5]\ndtoverlay=mine\n\n# BEGIN CZ-MANAGED\n[all]\n"
            "enable_uart=0\n# CardputerZero V0.3 (set by cz-board)\ndtoverlay=cz-v3-keys\n"
            "dtoverlay=cz-v3-board\n# END CZ-MANAGED\n",
        )

    def test_a_damaged_block_loses_no_lines(self):
        begin, end = "# BEGIN CZ-MANAGED\n", "# END CZ-MANAGED\n"
        for name, config in (
            ("second start, no end", begin + "enable_uart=0\n" + end + begin + "dtoverlay=important\narm_freq=900\n"),
            ("no end", "arm_freq=900\n" + begin + "enable_uart=0\ndtoverlay=important\n"),
            ("no start", "enable_uart=0\ndtoverlay=important\n" + end + "arm_freq=900\n"),
            ("wrong order", end + "dtoverlay=important\n" + begin + "arm_freq=900\n"),
            ("two blocks", (begin + "enable_uart=0\ndtoverlay=important\n" + end) + (begin + "arm_freq=900\n" + end)),
        ):
            with self.subTest(name):
                self.config.write_text(config, encoding="utf-8")
                self.run_uart("off")
                before, inside, after = self.split_fence()
                self.assertEqual(inside, ["enable_uart=0", "core_freq_min=150"])
                for line in ("dtoverlay=important\n", "arm_freq=900\n"):
                    self.assertIn(line, before + after)

    def test_a_core_clock_minimum_written_in_the_block_stays(self):
        self.config.write_text(STOCK_CONFIG.replace("core_freq_min=150", "core_freq_min=250"), encoding="utf-8")
        for mode in ("off", "on", "off"):
            self.run_uart(mode)
            self.assertIn("core_freq_min=250", self.split_fence()[1])

    def test_only_our_lines_change_in_a_file_from_another_system(self):
        edit = [tool("cz-boot-config"), self.config]
        for end in ("\n", "\r\n"):
            with self.subTest(end=end):
                # The bytes that are no text and the blank line keep their own form.
                user = b"# \xff\xfe note  " + end.encode() + b"\n[all]" + end.encode() + b"arm_freq=900"
                self.config.write_bytes(user)
                subprocess.run([*edit, "uart", "on"], check=True)
                block = end.join(("", "# BEGIN CZ-MANAGED", "enable_uart=1", "# END CZ-MANAGED", "")).encode()
                self.assertEqual(self.config.read_bytes(), user + b"\n" + block)
                before = self.config.stat()
                subprocess.run([*edit, "uart", "on"], check=True)
                self.assertEqual(self.config.stat().st_ino, before.st_ino, "written without a change")
                self.assertEqual([path.name for path in self.boot.iterdir() if path.is_file()], ["config.txt"])

    def test_the_answers_of_cz_boot_config(self):
        def run(*args, config="enable_uart=1\n"):
            self.config.write_text(config, encoding="utf-8")
            done = subprocess.run([tool("cz-boot-config"), *args], capture_output=True, text=True)
            return done.returncode, done.stdout, bool(done.stderr), self.config.read_text(encoding="utf-8") != config

        path, fenced = str(self.config), "# BEGIN CZ-MANAGED\n# END CZ-MANAGED\n"
        for args, config, want in (
            ((path, "check"), fenced, (0, "", False, False)),
            ((path, "check"), "[cm5]\n" + fenced, (1, "", False, False)),
            ((path, "check"), "", (1, "", False, False)),
            ((path, "uart-get"), "enable_uart=1\n[cm5]\nenable_uart=0\n", (0, "on\n", False, False)),
            ((path, "uart-get"), "", (0, "off\n", False, False)),
            ((path, "uart-sync", "off"), "enable_uart=1\n", (0, "on\n", False, True)),
            ((path, "uart-sync", "off"), "", (0, "off\n", False, True)),
            ((path, "board", "cz-v3-keys"), "arm_64bit=1\n", (3, "", False, False)),
            ((path, "uart", "maybe"), "", (2, "", True, False)),
            ((path, "board"), "", (2, "", True, False)),
            ((path,), "", (2, "", True, False)),
            ((), "", (2, "", True, False)),
            ((path + ".none", "check"), "", (1, "", True, False)),
        ):
            with self.subTest(args=args, config=config):
                self.assertEqual(run(*args, config=config), want)

    def test_headphone_init_stamp_runs_once_and_preserves_intentional_mute(self):
        self.hw_id.write_text("0x03\n", encoding="utf-8")
        (self.root / "amp").touch()
        self.run_board("apply")

        (self.sound / "simple-audio-card,routing").write_text("TPA6130A2 LEFTIN\0HPOL\0", encoding="utf-8")
        (self.nodes / "tca8418@34/linux,keymap1").write_bytes((0x01020048).to_bytes(4, "big"))
        (self.nodes / "bq27220@55/ti,design-capacity-nanoamp-hours").write_bytes(
            (1200 * 10**6).to_bytes(8, "big")
        )
        (self.root / "level").write_text("  : values=0\n", encoding="utf-8")

        self.run_board("apply")
        self.assertEqual((self.root / "level").read_text(encoding="utf-8").strip(), ": values=32")
        self.assertTrue((self.root / "var/lib/cz-board/headphone-init").is_file())

        (self.root / "level").write_text("  : values=0\n", encoding="utf-8")
        self.run_board("apply")
        self.assertEqual((self.root / "level").read_text(encoding="utf-8").strip(), ": values=0")
        self.assertNotIn("cset", self.calls.read_text(encoding="utf-8"))

    def test_comment_preserving_etc_default_writers(self):
        board_state = self.root / "etc/default/cz-board"
        uart_state = self.root / "etc/default/cz-cap-uart"
        board_state.parent.mkdir(parents=True, exist_ok=True)
        board_state.write_text(
            "# Custom operator note for board config\n"
            "EXTRA_BOARD_VAR=keep_me\n"
            "BOARD_MODE=auto\n",
            encoding="utf-8",
        )
        uart_state.write_text(
            "# Custom operator note for LoRa Cap\n"
            "CAP_UART_MODE=off\n"
            "CAP_BAUD_HINT=115200\n",
            encoding="utf-8",
        )

        self.run_board("v3")
        self.assertEqual(
            board_state.read_text(encoding="utf-8"),
            "# Custom operator note for board config\n"
            "EXTRA_BOARD_VAR=keep_me\n"
            "BOARD_MODE=v3\n",
        )

        self.run_uart("on")
        self.assertEqual(
            uart_state.read_text(encoding="utf-8"),
            "# Custom operator note for LoRa Cap\n"
            "CAP_UART_MODE=on\n"
            "CAP_BAUD_HINT=115200\n",
        )


class CmdlineTokenPatchTests(unittest.TestCase):
    def _run_patcher(self, fn_src: str, fn_name: str, initial: str) -> str:
        with tempfile.TemporaryDirectory() as td:
            cmd_path = Path(td) / "cmdline.txt"
            cmd_path.write_text(initial, encoding="utf-8")
            subprocess.run(
                ["bash", "-c", f"set -euo pipefail\n{fn_src}\n{fn_name} \"{cmd_path}\"\n"],
                check=True,
            )
            return cmd_path.read_text(encoding="utf-8").strip()

    def test_preserves_custom_loglevel_and_debug_in_build_and_ota(self):
        patchers = [
            (extract_function(BUILD_SH, "patch_cmdline_tokens"), "patch_cmdline_tokens"),
            (extract_function(BUILD_OTA, "patch_ota_cmdline"), "patch_ota_cmdline"),
        ]
        for fn_src, fn_name in patchers:
            with self.subTest(patcher=fn_name):
                out7 = self._run_patcher(fn_src, fn_name, "console=tty1 loglevel=7\n")
                self.assertIn("loglevel=7", out7.split())
                self.assertNotIn("loglevel=3", out7.split())
                self.assertIn("logo.nologo", out7.split())
                self.assertIn("vt.global_cursor_default=0", out7.split())

                out_dbg = self._run_patcher(fn_src, fn_name, "console=tty1 debug\n")
                self.assertIn("debug", out_dbg.split())
                self.assertNotIn("loglevel=3", out_dbg.split())

                out_def = self._run_patcher(fn_src, fn_name, "console=tty1 quiet mydebug=1\n")
                self.assertIn("loglevel=3", out_def.split())


if __name__ == "__main__":
    unittest.main()
