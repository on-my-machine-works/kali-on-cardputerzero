"""Shell code inside a systemd unit or an apt hook passes through another parser first."""

import re
import subprocess
import unittest
from pathlib import Path

OVERLAYS = Path(__file__).resolve().parents[2] / "overlays"
ESCAPES = {"n": "\n", "t": "\t", "s": " ", "\\": "\\", '"': '"', "'": "'"}


def systemd_words(line: str) -> list[str]:
    words, word, quote, i = [], None, "", 0
    while i < len(line):
        c = line[i]
        if c == "\\" and i + 1 < len(line):
            i += 1
            word = (word or "") + ESCAPES.get(line[i], "\\" + line[i])
        elif quote:
            if c == quote:
                quote = ""
            else:
                word += c
        elif c in "\"'":
            quote, word = c, word or ""
        elif c.isspace():
            if word is not None:
                words.append(word)
            word = None
        else:
            word = (word or "") + c
        i += 1
    if word is not None:
        words.append(word)
    return [re.sub(r"%([%a-zA-Z])", lambda m: "%" if m[1] == "%" else "x", w.replace("$$", "$")) for w in words]


class InlineCommandTests(unittest.TestCase):
    def check(self, shell: str, code: str, where: str):
        parsed = subprocess.run(["bash" if "bash" in shell else "sh", "-n", "-c", code], capture_output=True, text=True)
        self.assertEqual((parsed.returncode, parsed.stderr), (0, ""), f"{where}: {code}")

    def test_units(self):
        seen = 0
        for path in sorted([*OVERLAYS.rglob("*.service"), *OVERLAYS.rglob("*.service.d/*.conf")]):
            text = path.read_text(encoding="utf-8").replace("\\\n", " ")
            for line in re.findall(r"^Exec\w+=[-@:+!]*(.*)$", text, re.M):
                raw = re.search(r"/(?:ba|da|z)?sh\s+-\w*c\s", line)
                if not raw:
                    continue
                # systemd itself replaces ${NAME}: for the shell to see it, it needs $$.
                self.assertNotIn("${", line.replace("$$", ""), path.name)
                words = systemd_words(line)
                at = next(i for i, w in enumerate(words) if re.fullmatch(r"-\w*c", w))
                self.assertEqual(len(words), at + 2, f"{path.name}: the code is more than one argument")
                self.check(words[0], words[at + 1], path.name)
                seen += 1
        self.assertGreaterEqual(seen, 3)

    def test_apt_hooks(self):
        hooks = 0
        for path in sorted((OVERLAYS / "rootfs/etc/apt/apt.conf.d").iterdir()):
            for body in re.findall(r"Invoke\s*\{(.*?)\};", path.read_text(encoding="utf-8"), re.S):
                for code in re.findall(r'"((?:[^"\\]|\\.)*)"', body):
                    self.check("sh", code.replace('\\"', '"'), path.name)
                    hooks += 1
        self.assertGreaterEqual(hooks, 1)


if __name__ == "__main__":
    unittest.main()
