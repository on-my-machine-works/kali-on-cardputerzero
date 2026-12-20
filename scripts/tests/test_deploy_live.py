"""Exercise the stale-source check of deploy-live.sh on a small copy of the tree."""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path


class StaleSource(unittest.TestCase):
    def test_only_a_newer_source_is_stale(self):
        text = (Path(__file__).resolve().parents[1] / "deploy-live.sh").read_text()
        function = "stale_source() {" + text.split("stale_source() {")[1].split("\n}\n")[0] + "\n}\n"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            def put(name, age):
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch()
                os.utime(path, (2_000_000_000 - age,) * 2)

            for name in ("shell/bin/flipctl/src/main.rs", "shell/Cargo.lock", "deck/Cargo.toml",
                         "shell/crates/flipper-ui/ui/root.slint", "emulation/cz-unleashed/Cargo.toml",
                         "src/cz-qr-scan.cpp", "src/qr-decoder.h", "overlays/apps/a.fap.sh",
                         "upstream.lock.json", "scripts/zmx.wrapper", "scripts/build-cz-shell.sh"):
                put(name, 100)
            put("work/bin/czctl", 50)
            put("work/bin/cz-term", 10)
            put("work/lib/cz-unleashed/panel", 10)

            def stale():
                return subprocess.run(
                    ["bash", "-euo", "pipefail", "-c", function + "stale_source"], check=True,
                    env=dict(os.environ, REPO_ROOT=tmp, PREBUILT_DIR=tmp + "/work"),
                    capture_output=True, text=True).stdout.strip()

            for name in ("shell/target/release/flipctl", "deck/README.md", "shell/bin/x/tests/a.rs"):
                put(name, 0)
            self.assertEqual(stale(), "")
            for name in ("shell/bin/flipctl/src/main.rs", "shell/crates/flipper-ui/ui/root.slint",
                         "shell/Cargo.lock", "deck/Cargo.toml", "src/cz-qr-scan.cpp"):
                with self.subTest(name):
                    # Newer than the oldest binary is enough.
                    put(name, 40)
                    self.assertEqual(stale(), name)
                    put(name, 100)


if __name__ == "__main__":
    unittest.main()
