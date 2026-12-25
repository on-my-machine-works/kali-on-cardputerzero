"""Tests for the overlays of the pre-release board (V0.3)."""
from pathlib import Path
import re
import shutil
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[2]
KEYS_DTS = ROOT / "overlays/boot/cz-v3-keys.dts"
BOARD_DTS = ROOT / "overlays/boot/cz-v3-board.dts"
HEADPHONES_DTS = ROOT / "overlays/boot/cz-v3-headphones.dts"
SYMBOLS = ROOT / "shell/crates/flipper-ui/src/evdev.rs"
RETAIL_E, V3_E = 0x01020046, 0x01020048  # Sym + E: _ and +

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


if __name__ == "__main__":
    unittest.main()
