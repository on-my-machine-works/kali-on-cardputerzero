"""The Rust reader (deck/crates/cz-hub/src/conf.rs) runs the same cases."""

from __future__ import annotations

import importlib.machinery
import importlib.util
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]
CASES = Path(__file__).with_name("data") / "conf-values.tsv"
SHELL_READERS = ("cz-stealth", "cz-ui-mode", "cz-hdmi-hotplug", "cz-board", "cz-cap-uart")


def load_cases() -> list[tuple[str, str | None]]:
    lines = CASES.read_text(encoding="utf-8").splitlines()
    while lines[0].startswith("# "):
        lines.pop(0)
    cases = []
    for line in lines:
        text, want = line.rsplit("\t", 1)
        text = text.replace("\\r", "\r").replace("\\n", "\n")
        cases.append((text, None if want == "-" else want))
    return cases


def shell_reader(name: str) -> str:
    text = (SCRIPTS / name).read_text(encoding="utf-8")
    m = re.search(r"^conf_get\(\) \{\n.*?^\}\n", text, re.M | re.S)
    assert m, f"conf_get not found in {name}"
    return m.group(0)


class ConfValueTests(unittest.TestCase):
    def test_shell_readers_are_the_same(self):
        self.assertEqual(len({shell_reader(name) for name in SHELL_READERS}), 1)

    def test_shell_reader(self):
        cases = load_cases()
        with tempfile.TemporaryDirectory() as td:
            for i, (text, _) in enumerate(cases):
                (Path(td) / str(i)).write_bytes(text.encode())
            script = shell_reader("cz-stealth") + (
                f'for ((i = 0; i < {len(cases)}; i++)); do printf "[%s]\\n" "$(conf_get "$1/$i" KEY)"; done\n'
                'printf "[%s]\\n" "$(conf_get "$1/none" KEY)"\n'
            )
            out = subprocess.run(["bash", "-euo", "pipefail", "-c", script, "sh", td],
                                 capture_output=True, text=True, check=True).stdout.splitlines()
        self.assertEqual(out.pop(), "[]")
        for (text, want), got in zip(cases, out, strict=True):
            self.assertEqual(got, f"[{want or ''}]", repr(text))

    def test_vault_reader(self):
        prev, sys.dont_write_bytecode = sys.dont_write_bytecode, True
        try:
            loader = importlib.machinery.SourceFileLoader("cz_vault_conf", str(SCRIPTS / "cz-vault"))
            mod = importlib.util.module_from_spec(importlib.util.spec_from_loader("cz_vault_conf", loader))
            loader.exec_module(mod)
        finally:
            sys.dont_write_bytecode = prev
        for text, want in load_cases():
            self.assertEqual(mod.conf_get(text, "KEY"), want, repr(text))


if __name__ == "__main__":
    unittest.main()
