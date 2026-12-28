"""The check for ARMv8.1 atomics skips only the exact bytes that already passed the same check."""

import re
import subprocess
import tempfile
import unittest
from pathlib import Path

BUILD = (Path(__file__).resolve().parents[1] / "build-cz-shell.sh").read_text()
PLAIN = "  10:\t885ffc20 \tldaxr\tw0, [x1]\n"
GUARDED = """\
  20:\t39400210 \tldrb\tw16, [x16]
  24:\t34000070 \tcbz\tw16, 30 <plain>
  28:\tb8a00020 \tldadd\tw0, w0, [x1]
"""
UNGUARDED = "  28:\tb8a00020 \tldadd\tw0, w0, [x1]\n"


def function(name):
    return re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", BUILD, re.M | re.S)[0]


class Atomics(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.record = self.dir / "record"
        # These programs are their own disassembly.
        self.objdump = self.dir / "objdump"
        self.tool("1")
        for name, text in (("czctl", PLAIN + GUARDED), ("cz-sys", PLAIN), ("ov", PLAIN + UNGUARDED)):
            (self.dir / name).write_text(text)
        self.script("")

    def tool(self, version):
        self.objdump.write_text(f"""#!/bin/sh
[ "$1" != --version ] || {{ echo "objdump {version}"; exit; }}
echo "${{2##*/}}" >> "{self.dir}/calls"
exec cat "$2"
""")
        self.objdump.chmod(0o755)

    def script(self, extra):
        (self.dir / "build.sh").write_text(
            "set -euo pipefail\n" + "".join(map(function, ("unguarded_lse", "has_plain_atomics", "audit_binaries")))
            + f'cd "{self.dir}"\nOBJDUMP_ARM=./objdump\nAUDIT_BINS=(./czctl ./cz-sys)\nAUDIT_OV=./ov\nAUDIT_RECORD=record\n'
            + 'audit_binaries\nprintf "%s\\n" "$AUDIT_PASSED" > "$AUDIT_RECORD"\n' + extra)

    def audit(self):
        """The programs that were disassembled, or the error."""
        calls = self.dir / "calls"
        calls.write_text("")
        done = subprocess.run(["bash", str(self.dir / "build.sh")], capture_output=True, text=True)
        self.assertEqual(done.returncode, int("ERROR" in done.stderr), done.stderr)
        return done.stderr or calls.read_text().split()

    def test_only_changed_programs_are_checked_again(self):
        everything = ["czctl", "cz-sys", "ov"]
        self.assertEqual(self.audit(), everything)
        self.assertEqual(self.audit(), [])
        (self.dir / "cz-sys").write_text(PLAIN * 2)
        self.assertEqual(self.audit(), ["cz-sys"])
        self.assertEqual(self.audit(), [])
        self.tool("2")
        self.assertEqual(self.audit(), everything, "another disassembler")
        self.script("# another rule\n")
        self.assertEqual(self.audit(), everything, "another script")
        self.record.write_text(self.record.read_text().split("\n", 1)[1])
        self.assertEqual(self.audit(), everything, "a record without its first line")

    def test_a_bad_program_never_enters_the_record(self):
        self.audit()
        before = self.record.read_text()
        (self.dir / "cz-sys").write_text(PLAIN + UNGUARDED * 100_000)
        for _ in range(2):
            error = self.audit()
            self.assertIn("Unguarded ARMv8.1+ LSE instructions detected in ./cz-sys", error)
            self.assertEqual(error.count("ldadd"), 5)
        self.assertEqual(self.record.read_text(), before)
        # The bytes that passed as `ov` do not count for another program.
        (self.dir / "cz-sys").write_text((self.dir / "ov").read_text())
        self.assertIn("in ./cz-sys", self.audit())

    def test_ov_must_have_plain_atomics(self):
        (self.dir / "ov").write_text(UNGUARDED)
        self.assertIn("missing ARMv8.0 ldaxr", self.audit())
        self.assertFalse(self.record.exists())


if __name__ == "__main__":
    unittest.main()
