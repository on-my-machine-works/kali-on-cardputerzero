"""Tests for cz-board and its V0.3 overlays. A fake device tree replaces the hardware."""
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

if __package__:
    from .sys_program import tool
else:
    from sys_program import tool

ROOT = Path(__file__).resolve().parents[2]
TOOL = ROOT / "scripts/cz-board"
KEYS_DTS = ROOT / "overlays/boot/cz-v3-keys.dts"
BOARD_DTS = ROOT / "overlays/boot/cz-v3-board.dts"
HEADPHONES_DTS = ROOT / "overlays/boot/cz-v3-headphones.dts"
CONFIG = (ROOT / "overlays/boot/config.txt").read_text()
SYMBOLS = ROOT / "shell/crates/flipper-ui/src/evdev.rs"
NOTE = "# CardputerZero V0.3 (set by cz-board)\n"
KEYS, PARTS = "dtoverlay=cz-v3-keys\n", "dtoverlay=cz-v3-board\n"
AMP = "dtoverlay=cz-v3-headphones\n"
RETAIL_E, V3_E = 0x01020046, 0x01020048  # Sym + E: _ and +
RETAIL_MAH, V3_MAH = 1750, 1200

# (row, column) in the keypad matrix
POSITION = {"1": (4, 4)}
for row, first, keys in ((0, 0, "234567890"), (1, 0, "QWERTYUIOP"), (2, 0, "ASDFGHJKL"), (3, 2, "ZXCVBNM")):
    POSITION.update({key: (row, first + i) for i, key in enumerate(keys)})

PRINTED = dict(zip("1234567890", "!@#$%^&*()"))
PRINTED.update(zip("QWERTYUIOP", "~`+-/\\{}[]"))
PRINTED.update({"A": ",", "S": ".", "D": "|", "G": "=", "H": ":", "J": ";", "K": "_", "L": "?"})
PRINTED.update({"V": "<", "B": ">", "N": "'", "M": '"'})


def layer(name):
    text = re.sub(r"/\*.*?\*/", "", KEYS_DTS.read_text(), flags=re.S)
    cells = [int(cell, 16) for cell in re.search(rf"linux,{name} = <(.*?)>;", text, re.S)[1].split()]
    codes = {(cell >> 24, cell >> 16 & 0xFF): cell & 0xFFFF for cell in cells}
    assert len(codes) == len(cells), "a key is there twice"
    return codes


class OverlayTests(unittest.TestCase):
    def test_sym_gives_the_printed_symbols(self):
        table = {
            int(code): char.replace("\\\\", "\\").replace("\\'", "'")
            for code, char in re.findall(r"m\[(\d+)\] = b'(\\?.)';", SYMBOLS.read_text())
        }
        self.assertEqual(len(PRINTED), 32)
        sym = layer("keymap1")
        self.assertEqual({key: table.get(sym[POSITION[key]]) for key in PRINTED}, PRINTED)
        self.assertEqual({key: sym[POSITION[key]] for key in "FZXC"}, {"F": 103, "Z": 105, "X": 108, "C": 106})

    def test_the_key_that_tells_the_layouts_apart(self):
        code = layer("keymap1")[POSITION["E"]]
        self.assertEqual(1 << 24 | 2 << 16 | code, V3_E)
        self.assertNotEqual(V3_E, RETAIL_E)

    def test_fn_keeps_the_shortcuts_of_the_apps(self):
        fn = layer("keymap2")
        want = {str(n): 58 + n for n in range(1, 10)} | {"0": 68, "O": 87, "P": 88}  # F1 to F12
        want |= {"T": 20, "G": 34, "V": 47, "H": 138, "J": 99, "Q": 164, "W": 165, "E": 163}
        want |= {"U": 224, "I": 225, "A": 113, "S": 114, "D": 115, "F": 103, "Z": 105, "X": 108, "C": 106}
        want |= {"K": 104, "L": 109, "N": 102, "M": 110, "B": 107}
        self.assertEqual({key: fn[POSITION[key]] for key in want}, want)

    def test_both_layers_keep_the_layer_keys(self):
        for name in ("keymap1", "keymap2"):
            codes = layer(name)
            self.assertEqual(len(codes), 46)
            # Esc, Sym, Fn, Tab, Backspace, Enter, Ctrl, Alt, Space
            keys = ((4, 0), (4, 2), (4, 3), (4, 9), (0, 9), (2, 9), (3, 0), (3, 1), (3, 9))
            wanted = [1, 389, 383, 15, 111 if name == "keymap2" else 14, 28, 29, 56, 57]
            self.assertEqual([codes[key] for key in keys], wanted)

    @unittest.skipUnless(shutil.which("dtc"), "dtc is not installed")
    def test_the_overlays_compile(self):
        for source in (KEYS_DTS, BOARD_DTS, HEADPHONES_DTS):
            done = subprocess.run(
                ["dtc", "-@", "-I", "dts", "-O", "dtb", "-o", "/dev/null", source], capture_output=True, text=True, check=False
            )
            self.assertEqual(done.returncode, 0, done.stderr)


class CzBoardTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.boot = self.root / "boot/firmware"
        self.config = self.boot / "config.txt"
        self.id = self.root / "proc/cardputerzero_hw_id"
        self.nodes = self.root / "sys/firmware/devicetree/base/soc/i2c@7e804000"
        self.driver = self.root / "sys/bus/i2c/drivers/tca8418_keypad"
        self.calls = self.root / "calls"
        store = self.root / "usr/share/czctl/board"
        for path in (self.boot / "overlays", self.id.parent, store, self.nodes / "tca8418@34",
                     self.nodes / "bq27220@55", self.driver / "1-0034", self.root / "bin"):
            path.mkdir(parents=True)
        for name in ("cz-v3-keys", "cz-v3-board", "cz-v3-headphones"):
            (store / f"{name}.dtbo").write_text(name)
        self.config.write_text(CONFIG)
        self.boot_as(RETAIL_E, RETAIL_MAH)
        self.fake("i2cget", 'echo "i2cget $*" >> "$CZ_BOARD_ROOT/calls"; [ -e "$CZ_BOARD_ROOT/amp" ]')
        self.fake("alsactl", 'echo "alsactl $*" >> "$CZ_BOARD_ROOT/calls"')
        self.fake(
            "amixer",
            'echo "amixer $*" >> "$CZ_BOARD_ROOT/calls"\n'
            'case "$*" in *cget*) cat "$CZ_BOARD_ROOT/level" ;; *cset*) echo "  : values=32" > "$CZ_BOARD_ROOT/level" ;; esac',
        )
        fake = self.root / "bin/dtoverlay"
        fake.write_text(
            '#!/bin/sh\necho "$*" >> "$CZ_BOARD_ROOT/calls"\n'
            'cd "$CZ_BOARD_ROOT/sys/firmware/devicetree/base/soc/i2c@7e804000/tca8418@34"\n'
            'case "$1" in\n'
            '-l) if [ -e "$CZ_BOARD_ROOT/live" ]; then echo "0:  cz-v3-keys"; fi ;;\n'
            '-d) touch "$CZ_BOARD_ROOT/live"; printf "\\001\\002\\000\\110" > linux,keymap1 ;;\n'
            '-r) rm "$CZ_BOARD_ROOT/live"; printf "\\001\\002\\000\\106" > linux,keymap1 ;;\n'
            "esac\n"
        )
        fake.chmod(0o755)

    def fake(self, name, script):
        path = self.root / "bin" / name
        path.write_text(f"#!/bin/sh\n{script}\n")
        path.chmod(0o755)

    def boot_as(self, e_key, mah, routing="Headphones\0HPOL\0"):
        sound = self.root / "sys/firmware/devicetree/base/sound"
        sound.mkdir(exist_ok=True)
        (sound / "simple-audio-card,routing").write_text(routing)
        (self.nodes / "tca8418@34/linux,keymap1").write_bytes(e_key.to_bytes(4, "big"))
        (self.nodes / "bq27220@55/ti,design-capacity-nanoamp-hours").write_bytes((mah * 10**6).to_bytes(8, "big"))

    def run_tool(self, *args, code=0):
        self.calls.write_text("")
        env = {"PATH": f"{self.root}/bin:/usr/bin:/bin", "CZ_BOARD_ROOT": str(self.root),
               "CZ_BOOT_CONFIG": tool("cz-boot-config")}
        done = subprocess.run([TOOL, *args], env=env, capture_output=True, text=True, check=False)
        self.assertEqual(done.returncode, code, done.stdout + done.stderr)
        return done.stdout + done.stderr

    def expected(self, *lines, base=CONFIG):
        end_fence = "# END CZ-MANAGED\n"
        return base.replace(end_fence, "".join(lines) + end_fence)

    def assert_status(self, **rows):
        shown = dict(re.findall(r"(?m)^([\w ]+?) +: (.*)$", self.run_tool("status")))
        for name, value in rows.items():
            self.assertEqual(shown[name.replace("_", " ")], value)

    def test_a_retail_board_is_left_alone(self):
        self.id.write_text("0x06\n")
        self.assertEqual(self.run_tool("apply"), "")
        self.assertEqual(self.config.read_text(), CONFIG)
        self.assertEqual(list((self.boot / "overlays").iterdir()), [])
        self.assertEqual(self.calls.read_text(), "")
        self.assert_status(Board="V0.6 (retail)", Setting="auto", Key_layout="retail", Reboot_Pending="no")

    def test_a_v3_board_gets_its_settings_and_its_keys_at_once(self):
        self.id.write_text("0x03\n")
        self.assertIn("Reboot to finish", self.run_tool("apply"))
        self.assertEqual(self.config.read_text(), self.expected(NOTE, KEYS, PARTS))
        self.assertEqual((self.boot / "overlays/cz-v3-board.dtbo").read_text(), "cz-v3-board")
        self.assertIn("cz-v3-keys", self.calls.read_text())
        self.assertNotIn("cz-v3-board", self.calls.read_text())
        self.assertNotIn("sset Speaker on", self.calls.read_text())
        self.assertFalse((self.root / "var/lib/cz-board/sound-reset").exists())
        self.assertEqual((self.driver / "bind").read_text(), "1-0034\n")
        self.assert_status(Board="V0.3 (pre-release)", Key_layout="v3", Reboot_Pending="YES (run 'sudo reboot' to apply)")

        self.boot_as(V3_E, V3_MAH)
        self.assertEqual(self.run_tool("apply"), "")
        self.assertEqual(self.config.read_text(), self.expected(NOTE, KEYS, PARTS))
        for wanted in ("sset Speaker on", "sset PGAL Select DifferentialL", "sset PGAR Select DifferentialR", "alsactl store"):
            self.assertIn(wanted, self.calls.read_text())
        self.assertTrue((self.root / "var/lib/cz-board/sound-reset").exists())
        self.assert_status(Boot_overlays="cz-v3-keys cz-v3-board", Reboot_Pending="no")

        self.assertEqual(self.run_tool("apply"), "")
        self.assertEqual(set(self.calls.read_text().splitlines()), {"i2cget -y 1 0x60 4"})

    def test_the_amplifier_is_used_only_if_it_answers(self):
        self.id.write_text("0x03\n")
        (self.root / "amp").touch()
        self.run_tool("apply")
        with_amp = self.expected(NOTE, KEYS, PARTS, AMP)
        self.assertEqual(self.config.read_text(), with_amp)
        self.assertEqual((self.boot / "overlays/cz-v3-headphones.dtbo").read_text(), "cz-v3-headphones")
        self.assertNotIn("sset Speaker on", self.calls.read_text())

        self.boot_as(V3_E, V3_MAH, routing="TPA6130A2 LEFTIN\0HPOL\0")
        (self.root / "amp").unlink()  # The loaded driver keeps 0x60 busy
        (self.root / "level").write_text("  : values=0\n")
        self.assertEqual(self.run_tool("apply"), "")
        self.assertEqual(self.config.read_text(), with_amp)
        for wanted in ("sset Speaker on", "sset PGAL Select DifferentialL", "sset PGAR Select DifferentialR"):
            self.assertIn(wanted, self.calls.read_text())
        self.assertIn("cset name=TPA6130A2 Headphone Playback Volume 32", self.calls.read_text())
        self.assertIn("alsactl store", self.calls.read_text())
        self.assert_status(Boot_overlays="cz-v3-keys cz-v3-board cz-v3-headphones", Reboot_Pending="no")

        # The mixer settings of the user stay
        (self.root / "level").write_text("  : values=45\n")
        self.run_tool("apply")
        self.assertNotIn("set", self.calls.read_text().replace("cget", ""))
        self.run_tool("retail")
        self.assertEqual(self.config.read_text(), CONFIG)
        self.assertFalse((self.root / "var/lib/cz-board/sound-reset").exists())

        self.run_tool("auto")
        self.assertEqual(self.config.read_text(), with_amp)
        self.assertNotIn("i2cget", self.calls.read_text())

    def test_a_retail_board_is_never_asked_for_the_amplifier(self):
        self.id.write_text("0x06\n")
        (self.root / "amp").touch()
        self.run_tool("v3")
        self.assertEqual(self.config.read_text(), self.expected(NOTE, KEYS))
        self.assertNotIn("i2cget", self.calls.read_text())
        self.assertNotIn("amixer", self.calls.read_text())

    def test_the_battery_settings_never_go_to_another_board(self):
        for board in ("0x06\n", "0x00\n"):
            with self.subTest(board):
                self.config.write_text(CONFIG)
                self.id.write_text(board)
                self.run_tool("v3")
                self.assertEqual(self.config.read_text(), self.expected(NOTE, KEYS))
        self.run_tool("retail")
        self.assertEqual(self.config.read_text(), CONFIG)

    def test_retail_puts_the_keys_back(self):
        self.id.write_text("0x03\n")
        self.run_tool("apply")
        self.assertIn("Setting        : retail", self.run_tool("retail"))
        self.assertEqual(self.config.read_text(), CONFIG)
        self.assertIn("-r cz-v3-keys", self.calls.read_text())
        self.assert_status(Setting="retail", Key_layout="retail", Reboot_Pending="no")
        self.assertEqual(self.run_tool("apply"), "")
        self.assertEqual(self.config.read_text(), CONFIG)
        self.run_tool("auto")
        self.assertEqual(self.config.read_text(), self.expected(NOTE, KEYS, PARTS))

    def test_a_card_that_moves_to_a_retail_board_loses_the_v3_settings(self):
        self.id.write_text("0x03\n")
        self.run_tool("apply")
        (self.root / "live").unlink()
        self.boot_as(V3_E, V3_MAH)
        self.run_tool("apply")
        self.assertTrue((self.root / "var/lib/cz-board/sound-reset").exists())
        self.id.write_text("0x06\n")
        self.assertIn("Reboot to finish", self.run_tool("apply"))
        self.assertEqual(self.config.read_text(), CONFIG)
        self.assertFalse((self.root / "var/lib/cz-board/sound-reset").exists())

        self.boot_as(RETAIL_E, RETAIL_MAH)
        self.id.write_text("0x03\n")
        self.run_tool("apply")
        self.assertNotIn("sset Speaker on", self.calls.read_text())
        self.boot_as(V3_E, V3_MAH)
        self.run_tool("apply")
        self.assertIn("sset Speaker on", self.calls.read_text())

    def test_the_voltage_gives_the_version_on_older_firmware(self):
        early, retail = "V0.3 (pre-release)", "V0.6 (retail)"
        cases = [(3070, "0.814453125", early), (2414, "0.814453125", retail), (1200, "0.814453125", "unknown")]
        for lowest, highest, shown in ((2300, 2700, early), (1800, 2200, retail)):
            cases += [(lowest - 1, 1, "unknown"), (lowest, 1, shown), (highest, 1, shown), (highest + 1, 1, "unknown")]
        # The middle of V7, and a pin that reads nothing
        cases += [(1500, 1, "unknown"), (0, 1, "unknown")]
        for raw, scale, shown in cases:
            with self.subTest(raw=raw, scale=scale):
                for number, (name, value) in enumerate((("bmi270", 9999), ("m5ioe1", raw))):
                    device = self.root / f"sys/bus/iio/devices/iio:device{number}"
                    device.mkdir(parents=True, exist_ok=True)
                    (device / "name").write_text(f"{name}\n")
                    (device / "in_voltage0_raw").write_text(f"{value}\n")
                    (device / "in_voltage0_scale").write_text(f"{scale}\n")
                self.assert_status(Board=shown)

    def test_a_new_board_gets_the_retail_settings(self):
        self.id.write_text("0x07\n")
        # 2500 mV is a V0.3 board, but the ID comes first
        device = self.root / "sys/bus/iio/devices/iio:device0"
        device.mkdir(parents=True)
        for name, value in (("name", "m5ioe1"), ("in_voltage0_raw", "2500"), ("in_voltage0_scale", "1")):
            (device / name).write_text(f"{value}\n")
        self.assertEqual(self.run_tool("apply"), "")
        self.assertEqual(self.config.read_text(), CONFIG)
        self.assert_status(Board="V7 (retail)", Reboot_Pending="no")

        self.config.write_text(self.expected(NOTE, KEYS, PARTS, AMP))
        self.boot_as(V3_E, V3_MAH)
        self.assertIn("Reboot to finish", self.run_tool("apply"))
        self.assertEqual(self.config.read_text(), CONFIG)

        for empty in ("0x00\n", "0xFF\n", "0xff\n"):
            with self.subTest(empty):
                self.config.write_text(CONFIG)
                self.boot_as(RETAIL_E, RETAIL_MAH)
                self.id.write_text(empty)
                self.assert_status(Board="V0.3 (pre-release)")
                self.run_tool("apply")
                self.assertEqual(self.config.read_text(), self.expected(NOTE, KEYS, PARTS))

    def test_every_board_id_has_a_name_and_the_right_settings(self):
        names = {3: "V0.3 (pre-release)", 4: "unknown (0x04)", 5: "unknown (0x05)", 6: "V0.6 (retail)",
                 7: "V7 (retail)", 8: "V8 (retail)", 9: "V9 (retail)", 10: "V10 (retail)", 11: "unknown (0x0B)"}
        for number, name in names.items():
            with self.subTest(number):
                self.config.write_text(CONFIG)
                self.id.write_text(f"0x{number:02X}\n")
                self.assert_status(Board=name)
                self.run_tool("apply")
                want = self.expected(NOTE, KEYS, PARTS) if number == 3 else CONFIG
                self.assertEqual(self.config.read_text(), want)

    def test_no_board_version_at_all_changes_nothing(self):
        before = self.expected(NOTE, KEYS, PARTS)
        self.config.write_text(before)
        self.assertIn("Nothing changed", self.run_tool("apply"))
        self.assertEqual(self.config.read_text(), before)

    def test_dual_boot_changes_only_the_kali_configs(self):
        kali = "[all]\nos_prefix=kali/\n" + CONFIG
        (self.boot / "kali/overlays").mkdir(parents=True)
        (self.boot / "kali/config.txt").write_text(CONFIG)
        (self.boot / "config.kali.txt").write_text(kali)
        self.id.write_text("0x03\n")
        for active, wanted in ((CONFIG, CONFIG), (kali, self.expected(NOTE, KEYS, PARTS, base=kali))):
            self.config.write_text(active)
            self.run_tool("apply")
            self.assertEqual(self.config.read_text(), wanted)
        self.assertEqual((self.boot / "config.kali.txt").read_text(), self.expected(NOTE, KEYS, PARTS, base=kali))
        self.assertEqual((self.boot / "kali/config.txt").read_text(), self.expected(NOTE, KEYS, PARTS))
        self.assertTrue((self.boot / "kali/overlays/cz-v3-keys.dtbo").exists())
        self.assertEqual(list((self.boot / "overlays").iterdir()), [])

    def test_the_v3_overlays_of_m5stack_are_replaced(self):
        self.config.write_text(CONFIG.replace("=cardputerzero-v5", "=cardputerzero-v3").replace("=bq27220_v5", "=bq27220_v3"))
        self.id.write_text("0x03\n")
        self.run_tool("apply")
        self.assertEqual(self.config.read_text(), self.expected(NOTE, KEYS, PARTS))

    def test_a_config_without_the_board_overlay_is_not_changed(self):
        self.config.write_text("arm_64bit=1\n")
        self.id.write_text("0x03\n")
        self.assertIn("Nothing changed", self.run_tool("apply", code=1))
        self.assertEqual([p.name for p in self.boot.iterdir() if p.is_file()], ["config.txt"])
        self.assertEqual(self.config.read_text(), "arm_64bit=1\n")

    def test_crlf_boot_configs_work(self):
        self.id.write_text("0x03\n")

        def crlf(text):
            return text.replace("\n", "\r\n")

        crlf_base = crlf(CONFIG)
        self.config.write_bytes(crlf_base.encode())
        self.run_tool("apply")
        self.assertEqual(self.config.read_bytes().decode(), crlf(self.expected(NOTE, KEYS, PARTS)))

        with_amp_crlf = crlf(self.expected(NOTE, KEYS, PARTS, AMP))
        self.config.write_bytes(with_amp_crlf.encode())
        self.assertEqual(self.run_tool("apply"), "")
        self.assertEqual(self.config.read_bytes().decode(), with_amp_crlf)
        self.assertNotIn("i2cget", self.calls.read_text())

        self.boot_as(V3_E, V3_MAH, routing="TPA6130A2 LEFTIN\0HPOL\0")
        (self.root / "level").write_text("  : values=32\n")
        self.assert_status(Boot_overlays="cz-v3-keys cz-v3-board cz-v3-headphones", Reboot_Pending="no")
        self.run_tool("retail")
        self.assertEqual(self.config.read_bytes().decode(), crlf_base)

        self.boot_as(RETAIL_E, RETAIL_MAH)
        kali_lf = "[all]\nos_prefix=kali/\n" + CONFIG
        (self.boot / "kali/overlays").mkdir(parents=True)
        (self.boot / "kali/config.txt").write_bytes(crlf_base.encode())
        (self.boot / "config.kali.txt").write_bytes(crlf(kali_lf).encode())
        self.config.write_bytes(crlf_base.encode())
        self.run_tool("auto")
        self.assertEqual(self.config.read_bytes().decode(), crlf_base)
        self.assertEqual((self.boot / "config.kali.txt").read_bytes().decode(), crlf(self.expected(NOTE, KEYS, PARTS, base=kali_lf)))
        self.assertEqual((self.boot / "kali/config.txt").read_bytes().decode(), crlf(self.expected(NOTE, KEYS, PARTS)))


if __name__ == "__main__":
    unittest.main()
