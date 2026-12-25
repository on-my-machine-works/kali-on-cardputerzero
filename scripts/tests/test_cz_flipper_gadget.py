"""Exercise MTP preparation without touching USB, the real home or systemd."""

import fcntl
import os
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import unittest
import unittest.mock
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CONFIG = ROOT / "overlays/etc/umtprd/umtprd.conf"
SCRIPT = ROOT / "scripts/cz-flipper-gadget"


@unittest.skipUnless(shutil.which("cc"), "needs a C compiler")
class BuiltGate(unittest.TestCase):

    @classmethod
    def setUpClass(cls):
        cls.build = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.build.cleanup)
        cls.lib = Path(cls.build.name) / "gate.so"
        subprocess.run(["cc", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
                        ROOT / "src/libcz_mtp_gate.c", "-o", cls.lib, "-ldl"], check=True)


class Mtp(BuiltGate):
    def setUp(self):
        home = tempfile.TemporaryDirectory()
        self.addCleanup(home.cleanup)
        self.base = Path(home.name)
        self.permit = (self.base / "permit").open("w")
        self.addCleanup(self.permit.close)
        self.config = self.base / "template"
        self.config.write_text(CONFIG.read_text())
        self.public = self.base / "Public"
        self.gate = self.base / "gate.so"
        shutil.copy(self.lib, self.gate)

    def run_helper(self, action):
        script = SCRIPT.read_text().split('cmd="${1:-status}"')[0]
        script = script.replace('/run/user/$(id -u "$MTP_USER")/czctl/mtp-permit', self.permit.name)
        script = script.replace("/usr/lib/cz-kali/libcz_mtp_gate.so", str(self.gate))
        script = script.replace("/etc/umtprd/umtprd.conf", str(self.config))
        script = script.replace("/run/umtprd.conf", str(self.base / "generated"))
        script = script.replace("/run/cz-mtp-update.lock", str(self.base / "update.lock"))
        script = script.replace("cd /home/kali", 'cd "$home"') + r"""
export home="$1"
FFS_DIR="$home/ffs"
GADGET_DIR="$home/gadget"
mkdir -p "$GADGET_DIR/configs/c.1"
setpriv() {
    [[ "$*" == "--reuid kali --regid kali --clear-groups "* ]] || return 1
    shift 5
    "$@"
}
id() { echo 1000; }
umtprd() { return 1; }
modprobe() { :; }
mount() { touch "$FFS_DIR/ep1"; }
systemd-run() { echo "$*"; }
systemctl() { [[ "$*" == "is-active --quiet cz-mtp.service" ]]; }
device_serial() { echo DEVICE; }
"""
        return subprocess.run(["bash", "-c", script + action, "test", str(self.base)],
                              capture_output=True, text=True)

    def test_locked_or_stale_permit_refuses_before_creating_public(self):
        result = self.run_helper("prepare_mtp")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Unlock", result.stderr)
        self.assertFalse(self.public.exists())

    def test_unlocked_shares_only_public_even_with_old_storage_rules(self):
        fcntl.flock(self.permit, fcntl.LOCK_EX)
        with self.config.open("a") as template:
            template.write('  storage "/home/kali" "Kali Home" "rw"\n')
        result = self.run_helper("prepare_mtp; add_mtp_func")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.public.stat().st_mode & 0o777, 0o755)
        self.assertIn("--uid=kali", result.stdout)
        self.assertIn("ProtectHome=tmpfs", result.stdout)
        self.assertIn(f"LD_PRELOAD={self.gate}", result.stdout)
        self.assertIn("--service-type=notify", result.stdout)
        self.assertIn("NotifyAccess=main", result.stdout)
        self.assertIn(f"CZ_MTP_PERMIT={self.permit.name}", result.stdout)
        self.assertIn(f"BindReadOnlyPaths={self.permit.name}", result.stdout)
        for config in [CONFIG, self.base / "generated"]:
            stores = [s.strip() for s in config.read_text().splitlines()
                      if s.strip().lower().startswith("storage")]
            self.assertEqual(stores, ['storage "/home/kali/Public" "Public" "rw"'])

    def test_preserves_user_defined_non_default_storage_shares(self):
        fcntl.flock(self.permit, fcntl.LOCK_EX)
        with self.config.open("a") as template:
            template.write('storage "/mnt/loot" "Loot" "rw"\n')
            template.write('storage "/srv/drop" "Drop" "ro"\n')
        result = self.run_helper("prepare_mtp; add_mtp_func")
        self.assertEqual(result.returncode, 0, result.stderr)
        generated = (self.base / "generated").read_text()
        stores = [
            s.strip() for s in generated.splitlines() if s.strip().lower().startswith("storage")
        ]
        self.assertEqual(
            stores,
            [
                'storage "/home/kali/Public" "Public" "rw"',
                'storage "/mnt/loot" "Loot" "rw"',
                'storage "/srv/drop" "Drop" "ro"',
            ],
        )
        self.assertIn('serial "DEVICE"', generated)

    def test_a_share_name_that_systemd_would_split(self):
        fcntl.flock(self.permit, fcntl.LOCK_EX)
        names = ["My Files", "a:b", "it's", "back\\\\slash", 'say \\"hi\\"']
        with self.config.open("a") as template:
            for name in names:
                template.write(f'storage "/home/kali/{name}" "Share" "rw"\n')
        with unittest.mock.patch.dict(os.environ, {"PYTHONPATH": str(self.base)}):
            # The folders do not exist here: let the helper see them in the temporary home.
            (self.base / "sitecustomize.py").write_text(
                "import os.path\n_isdir = os.path.isdir\n"
                "os.path.isdir = lambda p: str(p).startswith('/home/kali/') or _isdir(p)\n"
            )
            result = self.run_helper("prepare_mtp; add_mtp_func")
        self.assertEqual(result.returncode, 0, result.stderr)
        for path in (r"My\ Files", r"a\:b", r"it\'s", r"back\\slash"):
            self.assertIn(f"--property=BindPaths=/home/kali/{path}:/home/kali/{path}:norbind", result.stdout)
        self.assertNotIn("hi", result.stdout)
        self.assertNotIn("hi", (self.base / "generated").read_text())
        self.assertIn("its name has a quote", result.stderr)

    def test_refuses_to_share_without_the_gate(self):
        fcntl.flock(self.permit, fcntl.LOCK_EX)
        self.gate.unlink()
        result = self.run_helper("prepare_mtp")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("gate.so", result.stderr)

    def test_broken_library_refused_before_gadget_teardown(self):
        fcntl.flock(self.permit, fcntl.LOCK_EX)
        self.gate.write_bytes(b"")
        result = self.run_helper("prepare_mtp")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Cannot load MTP", result.stderr)
        self.assertFalse(self.public.exists())

    def test_no_ready_signal_refuses_even_when_ep1_exists(self):
        fcntl.flock(self.permit, fcntl.LOCK_EX)
        result = self.run_helper("systemd-run() { return 1; }; prepare_mtp; add_mtp_func")
        self.assertTrue((self.base / "ffs/ep1").exists())
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("did not confirm", result.stderr)

    def test_no_start_during_deployment(self):
        fcntl.flock(self.permit, fcntl.LOCK_EX)
        with (self.base / "update.lock").open("w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            result = self.run_helper("prepare_mtp")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("update", result.stderr)

    def test_refuses_a_symlink_to_a_private_directory(self):
        fcntl.flock(self.permit, fcntl.LOCK_EX)
        self.public.symlink_to(self.base)
        result = self.run_helper("prepare_mtp")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Check /home/kali/Public", result.stderr)


class Gate(BuiltGate):
    """The preload library, with a FIFO as the USB endpoint."""

    def setUp(self):
        home = tempfile.TemporaryDirectory()
        self.addCleanup(home.cleanup)
        self.base = Path(home.name)
        (self.base / "ffs-mtp").mkdir()
        self.permit = (self.base / "permit").open("w")
        self.addCleanup(self.permit.close)

    def endpoint(self, name, code, permit=None):
        """Run `code` with endpoint `name` open as `fd`. Returns the child and our end."""
        path = self.base / "ffs-mtp" / name
        os.mkfifo(path)
        ours = os.open(path, os.O_RDWR)
        self.addCleanup(os.close, ours)
        theirs = os.open(path, os.O_RDWR)
        child = subprocess.Popen(
            [sys.executable, "-I", "-c", f"import os; fd={theirs}\n" + code],
            env={"LD_PRELOAD": str(self.lib), "CZ_MTP_PERMIT": permit or self.permit.name},
            pass_fds=[theirs], stdout=subprocess.PIPE)
        os.close(theirs)
        self.addCleanup(child.stdout.close)
        self.addCleanup(child.wait)
        self.addCleanup(child.kill)
        return child, ours

    @staticmethod
    def ready(fd, seconds):
        return bool(select.select([fd], [], [], seconds)[0])

    def test_write_waits_for_the_unlock_and_loses_nothing(self):
        _, ours = self.endpoint("ep1", "os.write(fd, b'data')")
        self.assertFalse(self.ready(ours, 1))
        fcntl.flock(self.permit, fcntl.LOCK_EX)
        self.assertTrue(self.ready(ours, 5))
        self.assertEqual(os.read(ours, 16), b"data")

    def test_only_a_running_gate_with_an_open_permit_notifies_systemd(self):
        path = str(self.base / "notify")
        with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as receiver:
            receiver.bind(path)
            receiver.setblocking(False)
            env = dict(LD_PRELOAD=str(self.lib), NOTIFY_SOCKET=path,
                       CZ_MTP_PERMIT=self.permit.name)
            subprocess.run(["/usr/bin/true"], env=env, check=True)
            self.assertEqual(receiver.recv(64), b"READY=1")
            bad = dict(env, CZ_MTP_PERMIT="/nonexistent")
            self.assertNotEqual(subprocess.run(["/usr/bin/true"], env=bad).returncode, 0)
            with self.assertRaises(BlockingIOError):
                receiver.recv(64)
            # The loader can ignore a corrupt .so and still run the responder.
            bad = dict(env, LD_PRELOAD="/dev/null")
            subprocess.run(["/usr/bin/true"], env=bad, check=True, stderr=subprocess.PIPE)
            with self.assertRaises(BlockingIOError):
                receiver.recv(64)

    def test_request_that_arrives_while_locked_is_held(self):
        child, ours = self.endpoint("ep2", "os.write(1, os.read(fd, 16))")
        os.write(ours, b"delete")
        self.assertFalse(self.ready(child.stdout, 1))
        fcntl.flock(self.permit, fcntl.LOCK_EX)
        self.assertEqual(child.stdout.read(), b"delete")

    def test_control_endpoint_is_never_held(self):
        _, ours = self.endpoint("ep0", "os.write(fd, b'status')")
        self.assertTrue(self.ready(ours, 5))

    def test_missing_permit_stays_locked(self):
        child, ours = self.endpoint("ep1", "os.write(fd, b'data')", permit="/nonexistent")
        self.assertFalse(self.ready(ours, 1))
        self.assertIsNone(child.poll())
