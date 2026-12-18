"""Exercise SSH rotation with disposable keys, without invoking systemd or sudo."""

import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


@unittest.skipUnless(shutil.which("ssh-keygen"), "needs OpenSSH tools")
class HostKeyRotation(unittest.TestCase):
    def test_rotation_rolls_back_on_reload_failure(self):
        helper = Path(__file__).resolve().parents[1] / "cz-harden"
        functions, guard, _ = helper.read_text().partition("[[ $EUID")
        self.assertTrue(guard)
        script = functions + r"""
sshd_test() { return 0; }
sshd() {
    echo 'HostKeyAlgorithms ssh-ed25519'
    for key in "$dir"/ssh_host_*_key; do echo "HostKey $key"; done
}
result="$2"
sshd_reload() { test "$result" = ok; }
rotate_host_keys "$1"
"""
        with tempfile.TemporaryDirectory() as tmp:
            # Every type this OpenSSH makes, as on the image (ML-DSA since 10.x).
            (Path(tmp) / "etc/ssh").mkdir(parents=True)
            subprocess.run(["ssh-keygen", "-A", "-f", tmp], check=True, capture_output=True)
            for made in (Path(tmp) / "etc/ssh").iterdir():
                made.rename(Path(tmp) / made.name)
            (Path(tmp) / "etc/ssh").rmdir()
            (Path(tmp) / "etc").rmdir()

            def files():
                return {p.name: (p.read_bytes(), p.stat().st_mode) for p in Path(tmp).iterdir()}

            original = files()
            self.assertIn("ssh_host_ed25519_key", original)

            def rotate(result):
                return subprocess.run(["bash", "-c", script, "test", tmp, result],
                                      capture_output=True, text=True)

            failure = rotate("fail")
            self.assertIn("SSH rejected", failure.stderr)
            self.assertNotEqual(failure.returncode, 0)
            self.assertEqual(files(), original)
            success = rotate("ok")
            self.assertEqual(success.returncode, 0, success.stderr)
            rotated = files()
            self.assertEqual(rotated.keys(), original.keys())
            for name, (content, mode) in rotated.items():
                self.assertNotEqual(content, original[name][0], name)
                self.assertEqual(mode, original[name][1], name)
                if not name.endswith(".pub"):
                    key = Path(tmp) / name
                    derived = subprocess.check_output(["ssh-keygen", "-y", "-f", key])
                    self.assertEqual(derived.split()[:2], rotated[name + ".pub"][0].split()[:2])
