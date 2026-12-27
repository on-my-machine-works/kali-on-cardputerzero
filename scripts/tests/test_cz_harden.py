"""Exercise security presets and SSH rotation without invoking systemd or sudo."""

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


class VncPresets(unittest.TestCase):
    def preset(self, action, stop="ok"):
        functions, guard, _ = (Path(__file__).resolve().parents[1] / "cz-harden").read_text().partition("[[ $EUID")
        self.assertTrue(guard)
        script = functions + r"""
target_user() { echo kali; }
list_keys() { return 1; }
sudo_ask() { echo 'sudo ask'; }
ssh_password() { echo 'ssh password'; }
ssh_on() { echo 'ssh on'; }
chpasswd() { cat >/dev/null; echo 'login reset'; }
sudo_open() { echo 'sudo open'; }
runuser() {
    echo "$*" >> "$calls"
    [[ "$result" != fail || "$*" != *" vnc off" ]] &&
        [[ "$result" != lock-error || "$*" != *" -g kali -- bash "* ]]
}
result="$2"
calls="$3"
"$1" >> "$calls"
"""
        with tempfile.TemporaryDirectory() as tmp:
            calls = Path(tmp) / "calls"
            result = subprocess.run(["bash", "-c", script, "test", action, stop, str(calls)],
                                    text=True, capture_output=True)
            return result, calls.read_text().splitlines()

    def assert_vnc_calls(self, calls, action):
        self.assertTrue(calls[0].startswith("-u kali -- "))
        self.assertTrue(calls[0].endswith("/usr/bin/cz-desktop-ctl vnc off"))
        self.assertTrue(calls[1].startswith("-u kali -- "))
        self.assertTrue(calls[1].endswith("/usr/bin/czctl prepare-vnc " + action))

    def test_both_presets_stop_vnc_before_setting_credentials(self):
        result, calls = self.preset("harden")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls[:2], ["sudo ask", "ssh: unchanged, no key"])
        self.assert_vnc_calls(calls[2:], "harden")
        result, calls = self.preset("undo")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_vnc_calls(calls, "undo")

    def test_failed_stop_leaves_sudo_and_ssh_hardened(self):
        result, calls = self.preset("harden", "fail")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cannot stop Remote VNC", result.stderr)
        self.assertEqual(calls[:2], ["sudo ask", "ssh: unchanged, no key"])
        self.assertEqual(len(calls), 3)

    def test_failed_stop_blocks_factory_credentials_and_login_reset(self):
        result, calls = self.preset("undo", "fail")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cannot stop Remote VNC", result.stderr)
        self.assertEqual(len(calls), 1)

    def test_failed_lock_reset_prevents_ssh_and_login_reset(self):
        result, calls = self.preset("undo", "lock-error")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cannot reset the device lock", result.stderr)
        self.assertNotIn("ssh password", calls)
        self.assertNotIn("login reset", calls)


class LockReset(unittest.TestCase):
    def test_undo_as_kali_replaces_the_lock_settings_without_following_links(self):
        helper = Path(__file__).resolve().parents[1] / "cz-harden"
        definitions = helper.read_text().split("[[ $EUID")[0]
        script = definitions.replace("cd /home/kali", "cd \"$test_home\"") + r"""
export test_home="$1"
runuser() {
    [[ "$*" == "-u kali -g kali -- bash "* ]] || return 1
    shift 5
    "$@"
}
reset_lock kali
"""
        with tempfile.TemporaryDirectory() as tmp:
            original = Path(tmp) / "other"
            original.write_text("password\n")
            dirs = [Path(tmp) / ".config" / name for name in ("czctl", "flipctl")]
            for prefs in dirs:
                prefs.mkdir(parents=True)
                (prefs / "lock_unlock").symlink_to(original)
                (prefs / "lock_boot").write_text("on\n")
                (prefs / "lock_auto").write_text("300\n")
                (prefs / "lock_tries").write_text("12 1797750000\n")
            subprocess.run(["bash", "-c", script, "test", tmp], check=True)
            ours, old = ({f.name: f.read_text().strip() for f in prefs.iterdir()} for prefs in dirs)
            self.assertEqual(ours, {"lock_unlock": "keys", "lock_boot": "off", "lock_auto": "off",
                                    "lock_tries": "0 0"})
            self.assertEqual(old, {"lock_unlock": "password", "lock_boot": "on", "lock_auto": "300",
                                   "lock_tries": "12 1797750000"})
            self.assertEqual(original.read_text(), "password\n")
