"""A driver package with an old powerfail_suo.ko must not leave the build machine."""

import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
LIB = ROOT / "scripts/lib/drivers.sh"
SOURCE = ROOT / "src/powerfail_suo.c"
KERNEL = "6.18.39+rpt-rpi-v8"


def call(command):
    return subprocess.run(["bash", "-euo", "pipefail", "-c", f'source "{LIB}"\n{command}'], capture_output=True, text=True)


def fake_driver(path, **fields):
    """An object file with only the part that modinfo reads."""
    text = "".join(f"{key}={value}\\0" for key, value in fields.items())
    code = f'__attribute__((section(".modinfo"), used)) static const char info[] = "{text}";\n'
    subprocess.run(["gcc", "-x", "c", "-c", "-", "-o", path], input=code, text=True, check=True)


class Drivers(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.version = re.search(r'^MODULE_VERSION\("(\d+)"\);$', SOURCE.read_text(), re.M)[1]

    def test_the_version_comes_from_the_source(self):
        got = call(f'powerfail_version "{SOURCE}"')
        self.assertEqual((got.returncode, got.stdout), (0, self.version + "\n"), got.stderr)
        other = self.dir / "powerfail_suo.c"
        for text in ("", '// MODULE_VERSION("9");\n', 'MODULE_VERSION("1");\nMODULE_VERSION("2");\n'):
            other.write_text(text)
            got = call(f'powerfail_version "{other}"')
            self.assertEqual((got.returncode, got.stdout), (1, ""), text)
            self.assertIn("no MODULE_VERSION", got.stderr)

    @unittest.skipUnless(shutil.which("modinfo", path="/usr/sbin:/sbin:/usr/bin:/bin"), "needs modinfo")
    def test_only_the_right_kernel_and_version_pass(self):
        driver = self.dir / "powerfail_suo.ko"
        magic = KERNEL + " SMP preempt mod_unload modversions aarch64"
        for fields, problem in (
            ({"version": self.version, "vermagic": magic}, ""),
            ({"version": "2", "vermagic": magic}, f"has version 2, its source has {self.version}"),
            ({"vermagic": magic}, "has version (none)"),
            ({"version": self.version, "vermagic": magic.replace("39", "40", 1)}, f"no powerfail_suo.ko for {KERNEL}"),
            ({"version": self.version, "vermagic": "6.18.39+rpt-rpi-v8-rt SMP"}, f"no powerfail_suo.ko for {KERNEL}"),
            (None, f"no powerfail_suo.ko for {KERNEL}"),
        ):
            with self.subTest(fields):
                driver.unlink(missing_ok=True)
                if fields:
                    fake_driver(driver, **fields)
                got = call(f'check_driver "{driver}" "{KERNEL}" "$(powerfail_version "{SOURCE}")"')
                self.assertEqual(got.returncode, 1 if problem else 0, got.stderr)
                self.assertIn(problem, got.stderr)
        fake_driver(driver, vermagic=magic)
        self.assertEqual(call(f'check_driver "{driver}" "{KERNEL}"').returncode, 0)

    def test_nothing_from_the_library_goes_on_a_device(self):
        for script in ("build.sh", "scripts/build-ota-bundle.sh", "scripts/deploy-live.sh"):
            for line in (ROOT / script).read_text().splitlines():
                # deploy-live.sh runs this one on the device, from a temporary folder.
                line = line.replace('cp -a "$SCRIPT_DIR/lib/live_files.py" "$TMP_BUNDLE/"', "")
                if re.search(r"scripts/lib\b|scripts/\*|SCRIPT_DIR/lib\b", line):
                    self.assertRegex(line, r"^\s*(source|#)", f"{script}: {line}")


if __name__ == "__main__":
    unittest.main()
