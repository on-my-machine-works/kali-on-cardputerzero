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


class RelrFlags(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.cc = self.dir / "cc"
        self.readelf = self.dir / "readelf"
        (self.dir / "probe.sh").write_text(
            "set -euo pipefail\n"
            + "".join(map(function, ("valid_relr_probe", "release_rustflags_config")))
            + 'CC_ARM="$1" READELF_ARM="$2" HOST_ARCH="$3" release_rustflags_config\n'
        )

    def configure_tools(self, *, lld_ok=True, lld_glibc_ver=True, bfd_glibc_ver=True, exit_code=0):
        self.cc.write_text(
            "#!/bin/bash\nset -eu\n"
            "args=\"$*\"\n"
            f"if [[ \"$args\" == *-fuse-ld=lld* && '{int(lld_ok)}' == 0 ]]; then exit 1; fi\n"
            "while (( $# )); do\n"
            "  if [[ \"$1\" == -o ]]; then out=\"$2\"; shift 2; else shift; fi\n"
            "done\n"
            "cat >/dev/null\n"
            "{\n"
            "  echo '#!/bin/sh'\n"
            "  echo \"# $args\"\n"
            f"  echo 'exit {exit_code}'\n"
            "} > \"$out\"\n"
            "chmod 0755 \"$out\"\n"
        )
        self.cc.chmod(0o755)
        self.readelf.write_text(
            "#!/bin/bash\nset -eu\n"
            "mode=\"$1\"; bin=\"$2\"\n"
            "meta=\"$(cat \"$bin\")\"\n"
            "if [[ \"$mode\" == -d ]]; then\n"
            "  echo '0x0000000000000024 (RELR) 0x3780'\n"
            "elif [[ \"$mode\" == -V ]]; then\n"
            "  if [[ \"$meta\" == *--pack-dyn-relocs=relr* ]]; then exit 0; fi\n"
            f"  if [[ \"$meta\" == *-fuse-ld=lld* ]]; then [[ '{int(lld_glibc_ver)}' == 1 ]] && echo 'Name: GLIBC_ABI_DT_RELR'; exit 0; fi\n"
            f"  [[ '{int(bfd_glibc_ver)}' == 1 ]] && echo 'Name: GLIBC_ABI_DT_RELR'\n"
            "fi\n"
        )
        self.readelf.chmod(0o755)

    def run_config(self, host_arch="aarch64") -> str:
        res = subprocess.run(
            ["bash", str(self.dir / "probe.sh"), str(self.cc), str(self.readelf), host_arch],
            capture_output=True,
            text=True,
            check=True,
        )
        return res.stdout.strip()

    def test_lld_uses_glibc_pack_relative_relocs_and_erratum_843419_fix(self):
        self.assertNotIn("--pack-dyn-relocs=relr", BUILD)
        self.configure_tools()
        out = self.run_config()
        self.assertEqual(
            out,
            'target.aarch64-unknown-linux-gnu.rustflags=["-C","force-unwind-tables=no",'
            '"-C","link-arg=-fuse-ld=lld","-C","link-arg=-Wl,--fix-cortex-a53-843419",'
            '"-C","link-arg=-Wl,-z,pack-relative-relocs"]',
        )

    def test_falls_back_when_lld_lacks_glibc_abi_relr_or_probe_cannot_run(self):
        self.configure_tools(lld_glibc_ver=False, bfd_glibc_ver=True)
        self.assertEqual(
            self.run_config(),
            'target.aarch64-unknown-linux-gnu.rustflags=["-C","force-unwind-tables=no",'
            '"-C","link-arg=-Wl,-z,pack-relative-relocs"]',
        )
        self.configure_tools(lld_glibc_ver=False, bfd_glibc_ver=False)
        self.assertEqual(
            self.run_config(),
            'target.aarch64-unknown-linux-gnu.rustflags=["-C","force-unwind-tables=no"]',
        )
        self.configure_tools(lld_glibc_ver=True, bfd_glibc_ver=True, exit_code=127)
        self.assertEqual(
            self.run_config(host_arch="aarch64"),
            'target.aarch64-unknown-linux-gnu.rustflags=["-C","force-unwind-tables=no"]',
        )
        self.assertIn("-Wl,-z,pack-relative-relocs", self.run_config(host_arch="x86_64"))


if __name__ == "__main__":
    unittest.main()
