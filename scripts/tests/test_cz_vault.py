"""Exercise cz-vault on normal folders. No root, no cryptsetup, no mounts."""

import contextlib
import importlib.machinery
import importlib.util
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
HELPER = ROOT / "scripts/cz-vault"


def load():
    loader = importlib.machinery.SourceFileLoader("cz_vault", str(HELPER))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader("cz_vault", loader))
    loader.exec_module(module)
    return module


vault = load()
MIB = vault.MIB


class Limits(unittest.TestCase):
    def test_key_derivation_stays_inside_the_cm0_memory(self):
        options = dict(zip(vault.KDF[::2], vault.KDF[1::2]))
        self.assertEqual(options["--pbkdf"], "argon2id")
        self.assertLessEqual(int(options["--pbkdf-memory"]), 32768)
        self.assertLessEqual(int(options["--pbkdf-parallel"]), 2)
        self.assertNotIn("--iter-time", options)
        self.assertGreaterEqual(int(options["--pbkdf-force-iterations"]), 4)

    def test_every_key_slot_is_made_with_the_cap(self):
        source = HELPER.read_text()
        for action in ("luksFormat", "luksChangeKey"):
            call, = re.findall(rf'"{action}".*?keys=', source, re.S)
            self.assertIn("*KDF", call)

    def test_size_keeps_half_a_gibibyte_free(self):
        free = 1024 * MIB
        vault.check_size(512, free, 0)
        for size in (513, 1024, 63, vault.MAX_MB + 1):
            with self.assertRaises(vault.Refused):
                vault.check_size(size, free, 0)

    def test_existing_captures_have_to_fit(self):
        free = 10240 * MIB
        vault.check_size(256, free, 200 * MIB)
        with self.assertRaisesRegex(vault.Refused, "larger vault"):
            vault.check_size(256, free, 230 * MIB)

    def test_passphrase_length(self):
        vault.check_new(b"12345678")
        for bad in (b"", b"1234567", b"x" * 256):
            with self.assertRaises(vault.Refused):
                vault.check_new(bad)


class Status(unittest.TestCase):
    def state(self, image, dev, mounts=()):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "vault.img"
            if image:
                path.write_bytes(bytes(MIB))
            with mock.patch.multiple(vault, IMAGE=str(path), mapping_dev=lambda: dev,
                                     mounts_of=lambda _: list(mounts), HOME=tmp):
                return vault.status()

    def test_states(self):
        self.assertEqual(self.state(False, None)["state"], "unconfigured")
        locked = self.state(True, None)
        self.assertEqual((locked["state"], locked["size_bytes"], locked["usage"]),
                         ("locked", MIB, None))
        self.assertEqual(self.state(True, (253, 0))["state"], "unlocked")
        self.assertFalse(self.state(True, (253, 0))["mounted"])
        self.assertTrue(self.state(True, (253, 0), [vault.TARGET])["mounted"])

    def test_lock_with_screen_is_on_until_turned_off(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(vault, "HOME", tmp):
            self.assertTrue(vault.lock_with_screen())
            for folder, value, when in (("flipctl", "off\n", 100), ("czctl", "on\n", 200),
                                        ("flipctl", "off\n", 300)):
                pref = Path(tmp) / ".config" / folder / "vault_lock"
                pref.parent.mkdir(parents=True, exist_ok=True)
                pref.write_text(value)
                os.utime(pref, (when, when))
                self.assertEqual(vault.lock_with_screen(), value == "on\n")

    def test_mountinfo(self):
        with tempfile.NamedTemporaryFile("w", suffix="mountinfo") as f:
            f.write("30 1 179:2 / / rw - ext4 /dev/root rw\n"
                    "99 30 253:0 / /home/kali/captures rw - ext4 /dev/mapper/cz_vault rw\n")
            f.flush()
            self.assertEqual(vault.mounts_of((253, 0), f.name), ["/home/kali/captures"])
            self.assertEqual(vault.mounts_of((253, 1), f.name), [])
        self.assertEqual(vault.mounts_of(None), [])


class Commands(unittest.TestCase):
    def run_helper(self, *args, **kwargs):
        return subprocess.run([sys.executable, "-B", "-I", HELPER, *args], capture_output=True,
                              text=True, stdin=subprocess.DEVNULL, **kwargs)

    def test_only_exact_commands_are_taken(self):
        for args in ([], ["lock", "--now"], ["open", "secret"], ["reset"], ["init"],
                     ["init", "--size-mb", "9" * 5000], ["lock", "--force;id"],
                     ["open", "../../etc"], ["init", "--size-mb", "1e3"], ["init", "--size-mb", "-5"],
                     ["init", "--size-mb", "٥٠٠"], ["status", "--json", "x"], ["passwd", "a", "b"],
                     ["status", "--container"], ["status", "--container="],
                     ["open", "--container", "/a", "--container", "/b"],
                     ["clear-container", "/a"]):
            self.assertEqual(self.run_helper(*args).returncode, vault.USAGE, args)

    @unittest.skipUnless(os.geteuid(), "needs a normal user")
    def test_changes_need_root(self):
        for args in (["open"], ["unlock"], ["lock", "--force"], ["passwd"],
                     ["set-container", "/media/usb/vault.img"], ["clear-container"],
                     ["reset", "--delete-data"], ["init", "--size-mb", "64"]):
            done = self.run_helper(*args)
            self.assertEqual((done.returncode, done.stderr),
                             (1, "cz-vault: run this as root\n"), args)

    def test_reset_needs_the_word(self):
        with mock.patch.multiple(vault.os, geteuid=lambda: 0, umask=lambda _: 0, chdir=lambda _: None), \
                mock.patch.object(vault.signal, "signal"), \
                mock.patch.object(vault.os.path, "exists", return_value=True), \
                mock.patch.dict(os.environ), \
                mock.patch.object(vault, "reset") as reset, \
                mock.patch.object(vault, "exclusive", contextlib.nullcontext), \
                contextlib.redirect_stdout(io.StringIO()):
            for said in ("", "yes\n", "delete\n"):
                with mock.patch.object(sys, "stdin", io.StringIO(said)), \
                        self.assertRaisesRegex(vault.Refused, "Nothing was deleted"):
                    vault.main(["reset", "--delete-data"])
            reset.assert_not_called()
            with mock.patch.object(sys, "stdin", io.StringIO("DELETE\n")):
                self.assertEqual(vault.main(["reset", "--delete-data"]), 0)
            reset.assert_called_once()

    def test_secrets_reach_a_program_only_through_a_pipe(self):
        done = vault.run(sys.executable, "-c",
                         "import os,sys; assert 'pass' not in str(sys.argv); "
                         "print(sys.stdin.read(), open(sys.argv[1]).read())",
                         keys=[b"old pass", b"new pass"])
        self.assertEqual(done.stdout, b"old pass new pass\n")

    def test_overlong_current_key_cannot_become_the_new_key(self):
        raw = io.BytesIO(b"x" * 300 + b"\nnew password\n")
        with mock.patch.object(sys, "stdin", io.TextIOWrapper(raw)), self.assertRaises(vault.Refused):
            vault.read_secrets("Old", "New")


class Migration(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.src, self.dst = Path(tmp.name) / "src", Path(tmp.name) / "dst"
        self.src.mkdir()
        self.dst.mkdir()
        self.fds = [vault.folder(str(p)) for p in (self.src, self.dst)]
        self.addCleanup(lambda: [os.close(fd) for fd in self.fds])

    def tree(self, root):
        return {str(p.relative_to(root)): os.readlink(p) if p.is_symlink() else p.read_bytes()
                for p in sorted(root.rglob("*")) if p.is_symlink() or p.is_file()}

    def test_files_move_with_metadata(self):
        (self.src / "notes/deep").mkdir(parents=True)
        (self.src / "notes/a.log").write_text("plain")
        (self.src / "notes/a.log").chmod(0o640)
        os.utime(self.src / "notes/a.log", (1000, 1000))
        (self.src / "notes/deep/big").write_bytes(os.urandom(3 * MIB + 17))
        (self.src / "link").symlink_to("notes/a.log")
        before = self.tree(self.src)
        vault.absorb(*self.fds, {})
        self.assertEqual(self.tree(self.dst), before)
        moved = (self.dst / "notes/a.log").stat()
        self.assertEqual((moved.st_mode & 0o777, moved.st_mtime), (0o640, 1000))
        self.assertEqual(list(self.src.iterdir()), [])

    def test_a_bad_copy_keeps_the_original(self):
        (self.src / "a").write_text("plain")
        digests = iter([b"one", b"two"])
        with mock.patch.object(vault, "digest", lambda _: next(digests)), \
                self.assertRaisesRegex(vault.Refused, "does not match"):
            vault.absorb(*self.fds, {})
        self.assertEqual((self.src / "a").read_text(), "plain")

    def test_a_cut_short_move_goes_on_without_a_second_copy(self):
        for root in (self.src, self.dst):
            (root / "a").write_text("same")
        vault.absorb(*self.fds, {})
        self.assertEqual(self.tree(self.dst), {"a": b"same"})
        self.assertEqual(self.tree(self.src), {})

    def test_another_file_of_the_same_name_is_kept(self):
        (self.src / "a.tar.gz").write_text("new")
        (self.dst / "a.tar.gz").write_text("old")
        vault.absorb(*self.fds, {})
        self.assertEqual(self.tree(self.dst), {"a.tar.gz": b"old", "a-1.tar.gz": b"new"})

    def test_a_file_changed_after_its_copy_is_copied_again(self):
        (self.src / "a").write_text("first")
        done = {}
        vault.copy_in(*self.fds, done)
        (self.src / "a").write_text("second")
        self.assertFalse(vault.wipe(self.fds[0], done))
        self.assertEqual((self.src / "a").read_text(), "second")
        vault.absorb(*self.fds, done)
        self.assertEqual(sorted(self.tree(self.dst).values()), [b"first", b"second"])

    def test_the_plaintext_is_overwritten_but_not_through_another_name(self):
        (self.src / "a").write_text("plain")
        (self.src / "b").write_text("kept")
        os.link(self.src / "b", self.dst.parent / "elsewhere")
        with open(self.src / "a", "rb") as held:
            vault.absorb(*self.fds, {})
            self.assertEqual(held.read(), bytes(5))
        self.assertEqual((self.dst.parent / "elsewhere").read_text(), "kept")

    def test_hard_links_preserve_both_names(self):
        (self.src / "one").write_bytes(b"data")
        os.link(self.src / "one", self.src / "two")
        vault.absorb(*self.fds, {})
        self.assertEqual(self.tree(self.dst), {"one": b"data", "two": b"data"})

    def test_conflicting_link_keeps_both_originals(self):
        (self.src / "link").symlink_to("one")
        (self.dst / "link").symlink_to("two")
        with self.assertRaises(vault.Refused):
            vault.absorb(*self.fds, {})
        self.assertEqual(os.readlink(self.src / "link"), "one")
        self.assertEqual(os.readlink(self.dst / "link"), "two")

    def test_failure_while_wiping_reinstates_guard(self):
        (self.src / "note").write_bytes(b"plain")
        with mock.patch.multiple(vault, require_under=mock.DEFAULT, mount_on=mock.DEFAULT,
                                 set_immutable=mock.DEFAULT, absorb=mock.Mock(side_effect=OSError)) as m, \
                mock.patch.object(os, "fchown"), self.assertRaises(OSError):
            vault.publish(*self.fds, {})
        self.assertEqual(m["set_immutable"].call_args_list,
                         [mock.call(self.fds[0], False), mock.call(self.fds[0], True)])
        self.src.chmod(0o700)
        self.assertEqual((self.src / "note").read_bytes(), b"plain")

    def test_failed_init_drops_only_the_unpublished_image(self):
        (self.src / "note").write_bytes(b"plain")
        (self.dst / "lost+found").mkdir()
        image, new = self.dst / "vault.img", self.dst / "new.img"
        with mock.patch.multiple(vault, HOME=str(self.src.parent), TARGET=str(self.src),
                                 VAULT_DIR=str(self.dst), NEW_IMAGE=new, IMAGE=image,
                                 open_captures=lambda: os.dup(self.fds[0]), owner=lambda: (1, 1),
                                 mapping_dev=lambda: None, writers_under=lambda _: [],
                                 staged=lambda: contextlib.nullcontext(self.fds[1]),
                                 attach=mock.DEFAULT, must=mock.DEFAULT, lock_vault=mock.DEFAULT,
                                 copy_in=mock.Mock(side_effect=vault.Refused("bad copy"))) as m, \
                mock.patch.object(os, "posix_fallocate"), self.assertRaisesRegex(vault.Refused, "bad copy"):
            vault.init(64, b"a test passphrase")
        m["lock_vault"].assert_called_once_with(force=True)
        self.assertFalse(new.exists() or image.exists())
        self.assertEqual((self.src / "note").read_bytes(), b"plain")

    def test_a_link_to_a_folder_is_not_followed(self):
        outside = self.dst.parent / "outside"
        outside.mkdir()
        (outside / "file").write_text("not ours")
        (self.src / "link").symlink_to(outside)
        vault.absorb(*self.fds, {})
        self.assertEqual((outside / "file").read_text(), "not ours")
        self.assertEqual(os.readlink(self.dst / "link"), str(outside))
        with self.assertRaises(OSError):
            vault.folder(str(self.dst / "link"))


class NetMapHistory(unittest.TestCase):
    FILES = {"netmap.db": b"database", "netmap.db-wal": b"log", "netmap.db-shm": b"index"}

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.old = self.home / ".local/share/cz-deck"
        self.new = self.home / "captures/netmap"
        self.new.parent.mkdir()
        self.old.mkdir(parents=True)
        for name, data in self.FILES.items():
            (self.old / name).write_bytes(data)

    def adopt(self, busy=()):
        fd = vault.folder(str(self.new.parent))
        with mock.patch.multiple(vault, HOME=str(self.home), writers_under=lambda _: list(busy),
                                 owner=lambda: (os.getuid(), os.getgid())):
            try:
                vault.adopt_scans(fd)
            finally:
                os.close(fd)

    def test_it_goes_into_captures_with_its_log(self):
        self.adopt()
        self.assertEqual({p.name: p.read_bytes() for p in self.new.iterdir()},
                         {"netmap.db": b"database", "netmap.db-wal": b"log"})
        self.assertFalse(self.old.exists())
        self.adopt()

    def test_a_move_cut_short_goes_on(self):
        self.new.mkdir()
        (self.old / "netmap.db-wal").rename(self.new / "netmap.db-wal")
        self.adopt()
        self.assertEqual(sorted(p.name for p in self.new.iterdir()), ["netmap.db", "netmap.db-wal"])

    def test_it_replaces_no_history_and_follows_no_link(self):
        self.new.mkdir()
        (self.new / "netmap.db").write_bytes(b"newer")
        self.adopt()
        self.assertEqual((self.new / "netmap.db").read_bytes(), b"newer")
        self.assertEqual(len(list(self.old.iterdir())), 3)
        (self.new / "netmap.db").unlink()
        away = self.home / "away"
        self.old.rename(away)
        self.old.symlink_to(away)
        self.adopt()
        self.assertEqual(len(list(away.iterdir())), 3)

    def test_it_does_not_move_under_an_open_net_map(self):
        with self.assertRaisesRegex(vault.Refused, "close cz-netmap first"):
            self.adopt(busy=["cz-netmap"])
        self.assertEqual(len(list(self.old.iterdir())), 3)


class Integration(unittest.TestCase):
    UNIT = "cz-vault-shutdown.service"

    @unittest.skipUnless(os.environ.get("CZ_TEST_VAULT_FOOTPRINT") == "1", "See scripts/tests/footprint.py for ARM64 fixtures")
    def test_vault_footprint(self):
        if __package__:
            from . import footprint
        else:
            import footprint
        footprint.check_feature("vault")

    def test_every_install_path_ships_the_helper_and_its_unit(self):
        for script in ("build.sh", "scripts/deploy-live.sh", "scripts/build-ota-bundle.sh"):
            text = (ROOT / script).read_text()
            self.assertRegex(text, r"cz-harden cz-vault; do", script)
            self.assertIn("cryptsetup-bin", text, script)
            self.assertIn(f"shutdown.target.wants/{self.UNIT}", text, script)

    def test_updates_leave_a_locked_folder_alone(self):
        for script in ("scripts/deploy-live.sh", "scripts/cz-ota"):
            for line in (ROOT / script).read_text().splitlines():
                if "/home/kali/captures" in line:
                    self.assertIn("[[ -d /home/kali/captures ]] ||", line, script)

    def test_the_unit_is_bounded_and_runs_before_the_card_is_read_only(self):
        unit = (ROOT / "overlays/systemd" / self.UNIT).read_text()
        self.assertIn("Before=umount.target shutdown.target\n", unit)
        self.assertIn("DefaultDependencies=no\n", unit)
        limit = int(re.search(r"TimeoutStartSec=(\d+)", unit)[1])
        self.assertIn("TimeoutStartFailureMode=kill", unit)
        driver = (ROOT / "src/powerfail_suo.c").read_text()
        self.assertLess(driver.index("close_vault(data->dev"), driver.index("root_sb = sync_and_pin_mount"))
        self.assertIn("UMH_NO_WAIT", driver)
        self.assertIn('"/usr/bin/cz-vault", "lock", "--force"', driver)
        self.assertLess(limit, 8)
        self.assertLess(vault.TERM_WAIT + vault.KILL_WAIT, limit)

    def test_the_shell_and_the_helper_agree(self):
        rust = (ROOT / "deck/crates/cz-hub/src/vault.rs").read_text()
        self.assertIn(f'"{vault.IMAGE}"', rust)
        self.assertIn(f'"{vault.MAPPER}"', rust)
        shell = (ROOT / "shell/bin/flipctl/src/cz/vault.rs").read_text()
        self.assertIn(f"MIN_PASSPHRASE: usize = {vault.MIN_PASSPHRASE};", shell)
        self.assertIn(f"WRONG_PASSPHRASE: i32 = {vault.WRONG_PASSPHRASE};", shell)
        self.assertIn(f"KEEP_FREE: u64 = {vault.KEEP_FREE // MIB} * MIB;", shell)

    def test_mtp_does_not_share_the_vault(self):
        shared = (ROOT / "overlays/etc/umtprd/umtprd.conf").read_text()
        self.assertEqual(re.findall(r'^storage "([^"]+)"', shared, re.M), ["/home/kali/Public"])


class ExternalContainerTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.mkdtemp(prefix="cz-vault-usb-test-")
        self.addCleanup(lambda: shutil.rmtree(self._tmp, ignore_errors=True))
        self.root = Path(self._tmp)
        self.home = self.root / "home"
        self.tmp_dir = self.root / "tmp"
        self.usb_dir = self.root / "usb"
        for folder in (self.home, self.home / "captures", self.tmp_dir, self.usb_dir):
            folder.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.env = {
            **os.environ,
            "CZ_VAULT_HOME": str(self.home),
            "CZ_VAULT_TMP": str(self.tmp_dir),
        }

    def run_cli(self, *args, stdin_bytes=b""):
        return subprocess.run(
            [sys.executable, "-B", "-I", str(HELPER), *args],
            input=stdin_bytes,
            capture_output=True,
            env=self.env,
            check=False,
        )

    def test_strict_container_path_validation(self):
        real_dir = self.root / "real_usb"
        real_dir.mkdir(mode=0o700)
        real_img = real_dir / "vault.img"
        real_img.write_bytes(b"\x00" * 4096)

        untrusted = self.root / "untrusted"
        untrusted.mkdir(mode=0o777)
        symlink_dir = untrusted / "usb_link"
        symlink_dir.symlink_to(real_dir)

        symlink_leaf = self.usb_dir / "link.img"
        symlink_leaf.symlink_to(real_img)

        not_file = self.usb_dir / "adir"
        not_file.mkdir()

        bad_paths = [
            "",
            "vault.img",
            "./vault.img",
            "../vault.img",
            "/var/tmp/vault.img",
            "/var/tmp/usb/vault.img",
            "/tmp/vault.img",
            "/dev/shm/vault.img",
            "/proc/self/vault.img",
            "/sys/kernel/vault.img",
            "/dev/null",
            f"{self.usb_dir}/../vault.img",
            f"{self.usb_dir}/./vault.img",
            f"{self.usb_dir}//vault.img",
            f"{self.usb_dir}/",
            str(self.home / "captures" / "vault.img"),
            str(symlink_dir / "vault.img"),
            str(symlink_leaf),
            str(not_file),
        ]
        with mock.patch.dict(os.environ, self.env, clear=False):
            for bad in bad_paths:
                with self.subTest(bad=bad), self.assertRaises(vault.Refused):
                    vault.validate_container_path(bad)

            good = str(self.usb_dir / "vault.img")
            self.assertEqual(vault.validate_container_path(good), good)

        res_bad = self.run_cli("status", "--container", "/var/tmp/vault.img")
        self.assertEqual(res_bad.returncode, 1)
        self.assertIn(b"/var/tmp", res_bad.stderr)

        res_sym = self.run_cli("status", "--container", str(symlink_dir / "vault.img"))
        self.assertEqual(res_sym.returncode, 1)
        self.assertIn(b"symlink", res_sym.stderr)

    def test_persisted_container_and_missing_unplugged_usb_handling(self):
        unplugged_img = self.root / "unplugged_mount" / "vault.img"

        st_cli = self.run_cli("status", "--json", "--container", str(unplugged_img))
        self.assertEqual(st_cli.returncode, 0, st_cli.stderr)
        payload = json.loads(st_cli.stdout.decode())
        self.assertEqual(payload["state"], "missing")
        self.assertEqual(payload["container"], str(unplugged_img))
        self.assertFalse(payload["backing_present"])
        self.assertTrue(payload["external"])

        st_txt = self.run_cli("status", "--container", str(unplugged_img))
        self.assertEqual(st_txt.returncode, 0)
        self.assertIn(b"missing or USB unplugged", st_txt.stdout)

        persisted = self.run_cli("set-container", str(unplugged_img))
        self.assertEqual(persisted.returncode, 0, persisted.stderr)

        st_persisted = json.loads(self.run_cli("status", "--json").stdout.decode())
        self.assertEqual(st_persisted["state"], "missing")
        self.assertEqual(st_persisted["container"], str(unplugged_img))

        for cmd in ("unlock", "open"):
            res = self.run_cli(cmd, stdin_bytes=b"some-passphrase-123\n")
            self.assertEqual(res.returncode, 1)
            self.assertIn(b"missing or unplugged", res.stderr)
            self.assertNotIn(b"Traceback", res.stderr)

        for lock_args in (["lock"], ["lock", "--force"]):
            res_lock = self.run_cli(*lock_args)
            self.assertEqual(res_lock.returncode, 0, res_lock.stderr)

        # The drive was pulled out while open: syncfs fails, and lock must still detach.
        sync_mock = mock.Mock(side_effect=OSError(5, "Input/output error"))
        unmount_mock = mock.Mock(return_value=True)
        close_mock = mock.Mock()
        with mock.patch.dict(os.environ, self.env, clear=False), \
                mock.patch.multiple(
                    vault,
                    mapping_dev=mock.Mock(side_effect=[(253, 0), (253, 0), None]),
                    mounts_of=lambda _: [str(self.home / "captures")],
                    sync_fs=sync_mock,
                    unmount=unmount_mock,
                    close_mapping=close_mock,
                ):
            vault.lock_vault(force=True, container=str(unplugged_img))
            sync_mock.assert_not_called()
            unmount_mock.assert_called_once()
            close_mock.assert_called_once()

        cleared = self.run_cli("clear-container")
        self.assertEqual(cleared.returncode, 0, cleared.stderr)
        with mock.patch.dict(os.environ, self.env, clear=False):
            self.assertIsNone(vault.read_persisted_container())


if __name__ == "__main__":
    unittest.main()
