"""Release staging must be complete, current and unchanged."""
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]


class ReleaseShell(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = root = Path(tmp.name)
        for name in ("bin", "lib", "share"):
            (root / name).mkdir()
        (root / "bin/program").write_text("original")
        (root / "bin/alias").symlink_to("program")
        (root / ".profile").write_text("release")
        (root / ".inputs.sha256").write_text("current")
        script = root / "cz-shell-inputs.sh"
        script.write_text("#!/bin/sh\necho current\n")
        script.chmod(0o755)
        self.env = dict(os.environ, OTA_SIGNING_KEY="", OTA_SIGNING_KEY_FILE="", CZ_ALLOW_STALE_PREBUILT="0")
        self.check('shell_payload_hash . > .payload.sha256')

    def check(self, command='verify_release_shell . . "$version"', ok=True, **env):
        result = subprocess.run(["bash", "-euc", 'set -o pipefail; source "$1"; ' + command, "test",
                                 SCRIPTS / "lib/release-shell.sh"], cwd=self.root, capture_output=True,
                                env={**self.env, "version": "v0.16.0", **env}, text=True)
        self.assertEqual(result.returncode == 0, ok, result.stderr)

    def test_only_stale_sources_can_be_overridden_and_only_in_development(self):
        self.check()
        (self.root / ".inputs.sha256").write_text("old")
        self.check(ok=False)
        self.check(ok=False, CZ_ALLOW_STALE_PREBUILT="1")
        dev = dict(CZ_ALLOW_STALE_PREBUILT="1", version="dev-local")
        self.check(**dev)
        self.check(ok=False, OTA_SIGNING_KEY_FILE="key", **dev)
        (self.root / ".profile").write_text("dev-opt")
        self.check(ok=False, **dev)
        (self.root / ".profile").unlink()
        self.check(ok=False, **dev)

    def test_swapped_file_mode_and_link_are_detected(self):
        program = self.root / "bin/program"
        program.write_text("different")
        self.check(ok=False, CZ_ALLOW_STALE_PREBUILT="1", version="dev")
        program.write_text("original")
        program.chmod(0o755)
        self.check(ok=False)
        program.chmod(0o644)
        link = self.root / "bin/alias"
        link.unlink()
        link.symlink_to("different")
        self.check(ok=False)

    def test_unsafe_code_for_the_cortex_a53_is_rejected(self):
        words = 0xB00000E1, 0xA904FFFF, 0xB9427021  # adrp x1; stp xzr, xzr, [sp, #72]; ldr w1, [x1, #624]
        header = b"\x7fELF\x02\x01\x01".ljust(16, b"\0") + struct.pack(
            "<HHIQQQIHHHHHH", 3, 183, 1, 0, 64, 0, 0, 64, 56, 1, 64, 0, 0)
        for address, ok in ((0x2FF0, True), (0x2FF8, False)):
            segment = struct.pack("<IIQQQQQQ", 1, 5, 120, address, address, 12, 12, 4096)
            (self.root / "bin/program").write_bytes(header + segment + struct.pack("<3I", *words))
            self.check('shell_payload_hash . > .payload.sha256')
            self.check(ok=ok)
        (self.root / ".inputs.sha256").write_text("old")
        self.check(ok=False, CZ_ALLOW_STALE_PREBUILT="1", version="dev-local")

    def test_release_and_signed_builds_reject_fast_compression_before_staging(self):
        for version, flag, key in (("v0.15.0", ["--fast-xz"], ""), ("v2026.12.20", [], ""),
                                   ("dev-local", ["--fast-xz"], "signing-key")):
            env = dict(self.env, OTA_VERSION=version, OTA_SIGNING_KEY_FILE=key, OTA_FAST_XZ="0" if flag else "1",
                       PREBUILT_SHELL_DIR=str(self.root), PREBUILT_KMOD_DIR=str(self.root), OUT_DIR=str(self.root / "out"))
            result = subprocess.run([SCRIPTS / "build-ota-bundle.sh", *flag], env=env, text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("--fast-xz requires", result.stderr)
            self.assertFalse((self.root / "out").exists())
