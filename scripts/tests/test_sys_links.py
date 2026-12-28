"""Every packaging script makes the same links to cz-sys, and cz-sys knows each of their names."""
import re
import subprocess
import unittest
from pathlib import Path

if __package__:
    from .sys_program import tool
else:
    from sys_program import tool

ROOT = Path(__file__).resolve().parents[2]


def links(script: str) -> list[str]:
    text = (ROOT / script).read_text()
    return re.search(r"for tool in ([^;]+); do\n +ln -sfn cz-sys ", text)[1].split()


class SysLinks(unittest.TestCase):
    def test_the_same_links_are_made_everywhere(self):
        names = links("build.sh")
        self.assertEqual(names, sorted(names))
        for script in ("scripts/build-ota-bundle.sh", "scripts/build-cz-shell.sh"):
            self.assertEqual(links(script), names, script)
        checked = re.search(r"for tool in ([^;]+); do\n +vcheck .*== cz-sys ", (ROOT / "build.sh").read_text())
        self.assertEqual(checked[1].split(), names)

    def test_each_link_starts_its_tool_and_is_no_script_any_more(self):
        for name in links("build.sh"):
            with self.subTest(name):
                self.assertFalse((ROOT / "scripts" / name).exists())
                done = subprocess.run([tool(name), "--no-such-option"], capture_output=True, text=True)
                self.assertNotEqual(done.returncode, 0)
                self.assertNotIn("cz-sys", done.stderr)


if __name__ == "__main__":
    unittest.main()
