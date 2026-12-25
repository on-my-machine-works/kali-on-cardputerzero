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
import time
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
                     ["set-wipe-pin", "1234"], ["clear-container", "/a"],
                     ["lock", "--no-adopt-loot"], ["adopt-loot", "--no-adopt-loot"],
                     ["--no-adopt-loot", "open"], ["adopt-loot", "/a"]):
            self.assertEqual(self.run_helper(*args).returncode, vault.USAGE, args)

    @unittest.skipUnless(os.geteuid(), "needs a normal user")
    def test_changes_need_root(self):
        for args in (["open"], ["unlock"], ["open", "--no-adopt-loot"], ["adopt-loot"],
                     ["lock", "--force"], ["passwd"],
                     ["set-wipe-pin"], ["clear-wipe-pin"],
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

    def test_empty_app_folders_move_and_leave_nothing_under_the_mount(self):
        for name, mode in (("cz-nfc", 0o700), ("photos/2026", 0o750), ("notes", 0o755)):
            (self.src / name).mkdir(parents=True)
            (self.src / name).chmod(mode)
        (self.dst / "notes").mkdir()  # (the vault has captures of this app already)
        (self.dst / "notes/a.log").write_text("kept")
        vault.absorb(*self.fds, {})
        self.assertEqual(list(self.src.iterdir()), [])
        modes = {str(p.relative_to(self.dst)): p.stat().st_mode & 0o777 for p in self.dst.rglob("*") if p.is_dir()}
        self.assertEqual((modes["cz-nfc"], modes["photos/2026"], modes["notes"]), (0o700, 0o750, 0o755))
        self.assertEqual(self.tree(self.dst), {"notes/a.log": b"kept"})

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
            "CZ_VAULT_STEALTH_CMD": "",
            "CZ_VAULT_REBOOT_STOCK_CMD": "",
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


@unittest.skipUnless(os.path.exists("/usr/sbin/cryptsetup"), "requires cryptsetup-bin")
class EmergencyWipeLuks2Tests(unittest.TestCase):
    UNLOCK_PASS = b"correct-horse-88"
    WIPE_PIN = b"9911"

    def setUp(self):
        self._tmp = tempfile.mkdtemp(prefix="cz-vault-luks2-test-")
        self.addCleanup(lambda: shutil.rmtree(self._tmp, ignore_errors=True))
        self.root = Path(self._tmp)
        self.home = self.root / "home"
        self.tmp_dir = self.root / "tmp"
        self.runtime_dir = self.root / "runtime"
        self.usb_dir = self.root / "usb"
        self.hooks_dir = self.root / "hooks"
        for folder in (self.home, self.home / "captures", self.tmp_dir,
                       self.runtime_dir, self.usb_dir, self.hooks_dir):
            folder.mkdir(mode=0o700, parents=True, exist_ok=True)

        self.hook_log = self.hooks_dir / "events.log"
        self.stealth_hook = self.hooks_dir / "mock-stealth.sh"
        self.reboot_hook = self.hooks_dir / "mock-boot-stock.sh"
        self.stealth_hook.write_text(
            f"#!/bin/sh\necho \"stealth:$*\" >> '{self.hook_log}'\n",
            encoding="utf-8",
        )
        self.reboot_hook.write_text(
            f"#!/bin/sh\necho \"boot-stock:$*\" >> '{self.hook_log}'\n",
            encoding="utf-8",
        )
        self.stealth_hook.chmod(0o755)
        self.reboot_hook.chmod(0o755)

        self.container = self.usb_dir / "test-vault.img"
        with open(self.container, "wb") as f:
            f.truncate(16 * MIB)
        fmt = subprocess.run(
            [
                "/usr/sbin/cryptsetup", "luksFormat", "-q", "--type", "luks2",
                *vault.CIPHER, *vault.KDF, "--key-file", "-", str(self.container),
            ],
            input=self.UNLOCK_PASS,
            capture_output=True,
            check=False,
        )
        if fmt.returncode != 0:
            self.fail(f"userland cryptsetup luksFormat failed: {fmt.stderr.decode(errors='replace')}")

        self.env = {
            **os.environ,
            "CZ_VAULT_HOME": str(self.home),
            "CZ_VAULT_TMP": str(self.tmp_dir),
            "CZ_VAULT_RUNTIME_DIR": str(self.runtime_dir),
            "CZ_VAULT_STEALTH_CMD": str(self.stealth_hook),
            "CZ_VAULT_REBOOT_STOCK_CMD": str(self.reboot_hook),
        }

    def run_cli(self, *args, stdin_bytes=b""):
        return subprocess.run(
            [sys.executable, "-B", "-I", str(HELPER), *args],
            input=stdin_bytes,
            capture_output=True,
            env=self.env,
            check=False,
        )

    def active_keyslot_count(self):
        dump = subprocess.run(
            ["/usr/sbin/cryptsetup", "luksDump", "--dump-json-metadata", str(self.container)],
            capture_output=True,
            text=True,
            check=True,
        )
        return len(json.loads(dump.stdout).get("keyslots", {}))

    def test_edit_distance_guard_and_salted_verifier_storage(self):
        bad_auth = self.run_cli(
            "set-wipe-pin", "--container", str(self.container),
            stdin_bytes=b"wrong-passphrase\n9911\n",
        )
        self.assertEqual(bad_auth.returncode, vault.WRONG_PASSPHRASE, bad_auth.stderr)

        # Too short, or too close to the passphrase to type apart.
        rejected_pins = [
            b"",
            b"9",
            b"999",
            self.UNLOCK_PASS,                      # distance 0
            b"correct-horse-89",                   # Hamming 1, Levenshtein 1 (substitution)
            b"correct-horse-99",                   # Hamming 2, Levenshtein 2 (2 substitutions)
            b"correct-horse-8",                    # Levenshtein 1 (1 deletion)
            b"correct-horse-",                     # Levenshtein 2 (2 deletions)
            b"correct-horse-88x",                  # Levenshtein 1 (1 insertion)
            b"correct-horse-88xy",                 # Levenshtein 2 (2 insertions)
            b"orrect-horse-88c",                   # Levenshtein 2 (1 deletion + 1 insertion, Hamming > 2)
            b"ocrrect-horse-88",                   # Hamming 2, Levenshtein 2 (adjacent transposition)
        ]
        for candidate in rejected_pins:
            with self.subTest(candidate=candidate):
                with self.assertRaises(vault.Refused):
                    vault.validate_wipe_pin(self.UNLOCK_PASS, candidate)

        too_close = self.run_cli(
            "set-wipe-pin", "--container", str(self.container),
            stdin_bytes=self.UNLOCK_PASS + b"\ncorrect-horse-99\n",
        )
        self.assertEqual(too_close.returncode, 1)
        self.assertIn(b"too close to the vault passphrase", too_close.stderr)

        # Not a hex string: the file holds a random hex salt and verifier, and
        # those contain "9911" by chance about once in 700 runs.
        wipe_pin = b"wipe-9911"
        ok = self.run_cli(
            "set-wipe-pin", "--container", str(self.container),
            stdin_bytes=self.UNLOCK_PASS + b"\n" + wipe_pin + b"\n",
        )
        self.assertEqual(ok.returncode, 0, ok.stderr)
        self.assertEqual(self.active_keyslot_count(), 1)

        with mock.patch.dict(os.environ, self.env, clear=False):
            vpath = Path(vault.wipe_pin_path(str(self.container)))
        self.assertTrue(vpath.is_file())
        self.assertEqual(vpath.stat().st_mode & 0o777, 0o600)
        raw_verifier = vpath.read_bytes()
        self.assertNotIn(wipe_pin, raw_verifier)
        self.assertNotIn(self.UNLOCK_PASS, raw_verifier)
        parsed = json.loads(raw_verifier.decode())
        self.assertEqual(parsed["kdf"], "scrypt")

        cleared = self.run_cli("clear-wipe-pin", "--container", str(self.container))
        self.assertEqual(cleared.returncode, 0, cleared.stderr)
        self.assertFalse(vpath.exists())

    def test_normal_unlock_vs_emergency_wipe_revokes_keyslots_and_cleans_within_2s(self):
        res_set = self.run_cli(
            "set-wipe-pin", "--container", str(self.container),
            stdin_bytes=self.UNLOCK_PASS + b"\n" + self.WIPE_PIN + b"\n",
        )
        self.assertEqual(res_set.returncode, 0, res_set.stderr)

        outside_keep = self.root / "outside_host_survivor.txt"
        outside_keep.write_text("must survive symlink unlink", encoding="utf-8")

        histories = [self.home / name for name in (".bash_history", ".zsh_history", ".lesshst")]
        for h in histories:
            h.write_text("sensitive command --token secret\n", encoding="utf-8")
        targets_file = self.runtime_dir / "cz-targets.json"
        targets_file.write_text('{"targets":["192.0.2.99"]}\n', encoding="utf-8")
        # Captures of a locked vault, and a link in them that leads out.
        ram_captures = self.runtime_dir / "cz-loot" / "wardrive"

        def fill_ram_captures():
            ram_captures.mkdir(parents=True, exist_ok=True)
            (ram_captures / "handshake.pcapng").write_bytes(b"frame")
            if not (ram_captures / "escape").is_symlink():
                (ram_captures / "escape").symlink_to(outside_keep)

        fill_ram_captures()
        other_runtime = self.runtime_dir / "wayland-1"
        other_runtime.write_text("", encoding="utf-8")
        nested_tmp = self.tmp_dir / "cz-pktlens-session" / "sub"
        nested_tmp.mkdir(parents=True)
        artifact = nested_tmp / "capture.tmp"
        artifact.write_text("ephemeral packet summary", encoding="utf-8")
        escape_link = self.tmp_dir / "cz-escape-link"
        escape_link.symlink_to(outside_keep)

        wrong = self.run_cli(
            "unlock", "--container", str(self.container),
            stdin_bytes=b"wrong-attempt-00\n",
        )
        self.assertEqual(wrong.returncode, vault.WRONG_PASSPHRASE)
        self.assertEqual(self.active_keyslot_count(), 1)
        self.assertTrue(all(h.exists() for h in histories))
        self.assertTrue(targets_file.exists())
        self.assertTrue(artifact.exists())
        self.assertFalse(self.hook_log.exists())

        normal = self.run_cli(
            "unlock", "--container", str(self.container),
            stdin_bytes=self.UNLOCK_PASS + b"\n",
        )
        self.assertEqual(normal.returncode, 0, normal.stderr)
        adopted = self.home / "captures" / "wardrive"
        self.assertEqual([p.name for p in adopted.iterdir()], ["handshake.pcapng"])
        self.assertEqual(self.active_keyslot_count(), 1)
        fill_ram_captures()
        self.assertTrue(all(h.exists() for h in histories))
        self.assertTrue(targets_file.exists())
        self.assertTrue(artifact.exists())
        self.assertFalse(self.hook_log.exists())

        t0 = time.monotonic()
        wiped = self.run_cli(
            "unlock", "--container", str(self.container),
            stdin_bytes=self.WIPE_PIN + b"\n",
        )
        elapsed = time.monotonic() - t0

        self.assertEqual(wiped.returncode, 0, wiped.stderr)
        self.assertEqual(wiped.stdout, b"")
        self.assertEqual(wiped.stderr, b"")
        self.assertLessEqual(elapsed, 2.0, f"Emergency wipe exceeded 2s budget ({elapsed:.3f}s)")

        self.assertEqual(self.active_keyslot_count(), 0)
        retest = subprocess.run(
            [
                "/usr/sbin/cryptsetup", "luksOpen", "--test-passphrase",
                "--key-file", "-", str(self.container),
            ],
            input=self.UNLOCK_PASS,
            capture_output=True,
            check=False,
        )
        self.assertNotEqual(retest.returncode, 0)

        with mock.patch.dict(os.environ, self.env, clear=False):
            self.assertFalse(Path(vault.wipe_pin_path(str(self.container))).exists())
        for h in histories:
            self.assertFalse(h.exists(), f"{h} was not removed")
        self.assertFalse(targets_file.exists())
        self.assertEqual([p.name for p in adopted.iterdir()], ["handshake.pcapng"])
        self.assertEqual(list(self.runtime_dir.iterdir()), [other_runtime])
        self.assertEqual(list(self.tmp_dir.iterdir()), [])
        self.assertEqual(outside_keep.read_text(encoding="utf-8"), "must survive symlink unlink")

        self.assertEqual(
            self.hook_log.read_text(encoding="utf-8").splitlines(),
            ["stealth:on", "boot-stock:"],
        )

    def test_persisted_usb_container_wipe_pin_triggers_via_open_even_when_unplugged(self):
        # With the container from set-container, and no CZ_VAULT_RUNTIME_DIR.
        four_var_env = {
            k: v for k, v in self.env.items() if k != "CZ_VAULT_RUNTIME_DIR"
        }
        subprocess.run(
            [sys.executable, "-B", "-I", str(HELPER), "set-container", str(self.container)],
            env=four_var_env,
            check=True,
            capture_output=True,
        )
        subprocess.run(
            [sys.executable, "-B", "-I", str(HELPER), "set-wipe-pin"],
            input=self.UNLOCK_PASS + b"\n" + self.WIPE_PIN + b"\n",
            env=four_var_env,
            check=True,
            capture_output=True,
        )

        # The wipe must run even when the drive is unplugged.
        self.container.unlink()
        (self.home / ".bash_history").write_text("secret\n", encoding="utf-8")
        (self.tmp_dir / "cz-targets.json").write_text('{"targets":[]}\n', encoding="utf-8")

        t0 = time.monotonic()
        wiped = subprocess.run(
            [sys.executable, "-B", "-I", str(HELPER), "open"],
            input=self.WIPE_PIN + b"\n",
            env=four_var_env,
            capture_output=True,
            check=False,
        )
        elapsed = time.monotonic() - t0
        self.assertEqual(wiped.returncode, 0, wiped.stderr)
        self.assertEqual(wiped.stdout, b"")
        self.assertEqual(wiped.stderr, b"")
        self.assertLessEqual(elapsed, 2.0)
        self.assertFalse((self.home / ".bash_history").exists())
        self.assertFalse((self.tmp_dir / "cz-targets.json").exists())
        self.assertEqual(
            self.hook_log.read_text(encoding="utf-8").splitlines(),
            ["stealth:on", "boot-stock:"],
        )

    def ram(self, path, data=b"frame"):
        file = self.runtime_dir / "cz-loot" / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_bytes(data)
        os.utime(file, (1_700_000_000, 1_700_000_000))
        return file

    def unlock(self, *args):
        done = self.run_cli("unlock", *args, "--container", str(self.container),
                            stdin_bytes=self.UNLOCK_PASS + b"\n")
        self.assertEqual((done.returncode, done.stderr), (0, b""))
        return done.stdout.decode().splitlines()

    def status(self):
        done = self.run_cli("status", "--json", "--container", str(self.container))
        now = json.loads(done.stdout)
        return now["ram_captures"], now["adopted_captures"]

    def test_unlocking_moves_the_ram_captures_of_every_app(self):
        captures = self.home / "captures"
        files = {"nfc/card.json": b"uid", "wardrive/hs_1.pcapng": os.urandom(3 * MIB + 7),
                 "subghz/a/b/raw.sub": b""}
        sources = [self.ram(path, data) for path, data in files.items()]
        (self.runtime_dir / "cz-loot" / "loramon").mkdir()
        self.assertEqual(self.status(), (3, 0))

        self.assertEqual(self.unlock(), ["Vault open.", "Moved 3 RAM captures into ~/captures."])
        self.assertFalse(any(p.exists() for p in sources))
        for path, data in files.items():
            st = (captures / path).stat()
            self.assertEqual((captures / path).read_bytes(), data)
            self.assertEqual((st.st_mode & 0o7777, st.st_uid, st.st_nlink, int(st.st_mtime)),
                             (0o600, os.getuid(), 1, 1_700_000_000))
            self.assertEqual((captures / path).parent.stat().st_mode & 0o7777, 0o700)
        self.assertFalse((captures / "loramon").exists())
        self.assertEqual(self.status(), (0, 3))

        self.assertEqual(self.unlock(), ["Vault open."])
        self.ram("nfc/two.json")
        self.assertEqual(self.unlock(), ["Vault open.", "Moved 1 RAM capture into ~/captures."])
        self.assertEqual(self.status(), (0, 4))
        with mock.patch.dict(os.environ, self.env):
            vault.lock_vault(force=True)
        self.assertEqual(self.status(), (0, 0))

    def test_a_ram_capture_goes_into_an_empty_folder_of_its_app(self):
        captures = self.home / "captures"
        for name in ("nfc", "photos"):
            (captures / name).mkdir(parents=True, mode=0o755)
        self.ram("nfc/card.json", b"uid")
        self.assertEqual(self.unlock(), ["Vault open.", "Moved 1 RAM capture into ~/captures."])
        self.assertEqual((captures / "nfc/card.json").read_bytes(), b"uid")
        self.assertEqual(sorted(p.name for p in captures.iterdir()), ["nfc", "photos"])
        self.assertEqual((captures / "nfc").stat().st_mode & 0o777, 0o755)

    def test_no_adopt_loot_leaves_them_until_adopt_loot(self):
        kept = self.ram("nfc/card.json")
        self.assertEqual(self.unlock("--no-adopt-loot"), ["Vault open."])
        self.assertTrue(kept.exists())
        self.assertEqual(self.status(), (1, 0))
        for want in ("Moved 1 RAM capture into ~/captures.", "No RAM captures to move."):
            done = self.run_cli("adopt-loot", "--container", str(self.container))
            self.assertEqual((done.returncode, done.stdout.decode()), (0, want + "\n"))
        self.assertFalse(kept.exists())

    def test_a_wrong_passphrase_moves_nothing(self):
        kept = self.ram("nfc/card.json")
        done = self.run_cli("unlock", "--container", str(self.container), stdin_bytes=b"not this\n")
        self.assertEqual((done.returncode, done.stdout), (vault.WRONG_PASSPHRASE, b""))
        self.assertTrue(kept.exists())
        self.assertFalse((self.home / "captures" / "nfc").exists())

    def test_the_same_name_gets_a_number_and_replaces_nothing(self):
        for i in range(3):
            self.ram("wardrive/hs_1.pcapng", b"%d" % i)
            self.unlock()
        folder = self.home / "captures" / "wardrive"
        self.assertEqual({p.name: p.read_bytes() for p in folder.iterdir()},
                         {"hs_1.pcapng": b"0", "hs_1-1.pcapng": b"1", "hs_1-2.pcapng": b"2"})

    def test_links_and_odd_files_stay_in_ram(self):
        secret = self.root / "secret"
        secret.mkdir()
        (secret / "key").write_bytes(b"not a capture")
        self.ram("nfc/card.json")
        loot = self.runtime_dir / "cz-loot"
        (loot / "nfc" / "link").symlink_to(secret / "key")
        (loot / "linked").symlink_to(secret)
        os.mkfifo(loot / "nfc" / "fifo")
        os.link(self.ram("nfc/twice"), loot / "nfc" / "twice-2")
        self.assertEqual(self.unlock(), ["Vault open.", "Moved 1 RAM capture into ~/captures.",
                                         "Left 5 files in RAM: not a plain file."])
        captures = self.home / "captures"
        self.assertEqual(sorted(str(p.relative_to(captures)) for p in captures.rglob("*")),
                         ["nfc", "nfc/card.json"])
        self.assertEqual((secret / "key").read_bytes(), b"not a capture")

    def test_a_link_in_the_vault_is_not_followed(self):
        outside = self.root / "outside"
        outside.mkdir()
        (self.home / "captures").mkdir(exist_ok=True)
        (self.home / "captures" / "nfc").symlink_to(outside)
        kept = self.ram("nfc/card.json")
        self.assertEqual(self.unlock(),
                         ["Vault open.", "Left 1 file in RAM: could not be copied."])
        self.assertTrue(kept.exists())
        self.assertEqual(list(outside.iterdir()), [])

    def test_a_link_in_place_of_the_ram_folder_is_not_followed(self):
        outside = self.root / "outside"
        outside.mkdir()
        (outside / "file").write_bytes(b"x")
        (self.runtime_dir / "cz-loot").symlink_to(outside)
        self.assertEqual(self.unlock(), ["Vault open."])
        self.assertTrue((outside / "file").exists())
        self.assertEqual(self.status(), (0, 0))

    def test_no_ram_folder_is_no_work(self):
        self.assertEqual(self.unlock(), ["Vault open."])
        done = self.run_cli("adopt-loot")
        self.assertEqual((done.returncode, done.stdout), (0, b"No RAM captures to move.\n"))
        self.assertEqual(self.status(), (0, 0))

    def test_a_file_that_is_being_written_stays(self):
        busy, half = self.ram("wardrive/hs_2.pcapng"), self.ram(f"nfc/.card.json.tmp.{os.getpid()}")
        self.ram("wardrive/hs_1.pcapng")
        with open(busy, "ab") as writer:
            self.assertEqual(self.unlock(), ["Vault open.", "Moved 1 RAM capture into ~/captures.",
                                             "Left 2 files in RAM: in use."])
            writer.write(b" and more")
        half.unlink()
        self.assertEqual(self.unlock(), ["Vault open.", "Moved 1 RAM capture into ~/captures."])
        self.assertEqual((self.home / "captures/wardrive/hs_2.pcapng").read_bytes(),
                         b"frame and more")

    def adopt(self):
        with mock.patch.dict(os.environ, self.env):
            return vault.adopt_loot()

    def test_a_file_that_changes_during_the_copy_stays(self):
        kept = self.ram("nfc/log.csv")
        real = os.fsync

        def fsync(fd):
            # Opening it for writing would wait for the lease, so do not wait.
            with contextlib.suppress(BlockingIOError):
                os.open(kept, os.O_WRONLY | os.O_NONBLOCK)
            real(fd)

        with mock.patch.object(vault.os, "fsync", fsync):
            self.assertEqual(self.adopt(), ["Left 1 file in RAM: in use."])
        self.assertTrue(kept.exists())
        self.assertEqual(list((self.home / "captures" / "nfc").iterdir()), [])

    def test_a_copy_is_on_disk_before_its_source_goes(self):
        kept = self.ram("nfc/card.json")
        steps, real_sync, real_unlink = [], os.fsync, os.unlink

        def fsync(fd):
            real_sync(fd)
            steps.append(("sync", os.path.basename(os.readlink(f"/proc/self/fd/{fd}")).split()[0]))

        def unlink(name, **at):
            real_unlink(name, **at)
            steps.append(("unlink", name))

        with mock.patch.multiple(vault.os, fsync=fsync, unlink=unlink):
            self.assertEqual(self.adopt(), ["Moved 1 RAM capture into ~/captures."])
        self.assertFalse(kept.exists())
        self.assertEqual(steps[-3][0], "sync")
        self.assertEqual(steps[-2:], [("sync", "nfc"), ("unlink", "card.json")])
        self.assertEqual(steps[0], ("sync", "captures"))

    def test_an_error_a_full_vault_and_a_late_one_keep_the_source(self):
        class Full:
            f_bavail, f_frsize = 1, 4096

        def failing(*_, **__):
            raise OSError(5, "I/O error")

        def stopping(*_, **__):
            vault.interrupted()

        for name, patch, why in (
            ("error", mock.patch.object(vault.os, "utime", failing), "could not be copied"),
            ("full", mock.patch.object(vault.os, "fstatvfs", lambda _: Full), "the vault is full"),
            ("late", mock.patch.object(vault, "ADOPT_SECONDS", 0), "out of time"),
            ("stop", mock.patch.object(vault.os, "utime", stopping), "stopped"),
        ):
            with self.subTest(name):
                files = [self.ram(f"{name}/{i}") for i in range(2)]
                with patch:
                    self.assertEqual(self.adopt(), [f"Left 2 files in RAM: {why}."])
                self.assertTrue(all(f.exists() for f in files))
                there = self.home / "captures" / name
                self.assertEqual(list(there.iterdir()) if there.exists() else [], [])
                shutil.rmtree(self.runtime_dir / "cz-loot")

    def test_a_failed_move_does_not_fail_the_unlock(self):
        self.ram("nfc/card.json")
        with mock.patch.dict(os.environ, self.env), \
                mock.patch.object(vault, "open_vault_root", side_effect=OSError(5, "I/O error")):
            self.assertEqual(vault.adopt_after_open(),
                             ["Left 1 file in RAM: could not be copied."])

    def test_adopt_loot_needs_an_open_vault(self):
        with mock.patch.object(vault, "userland_harness_active", lambda: False), \
                mock.patch.object(vault, "mapping_dev", lambda: None), \
                self.assertRaisesRegex(vault.Refused, "open the vault first"):
            vault.adopt_loot()

    def test_a_wipe_goes_on_when_the_erase_fails_or_hangs(self):
        real_run = vault.run
        for broken in (subprocess.TimeoutExpired("cryptsetup", 1.2), OSError("gone"), 1):
            def run(*args, **kwargs):
                if args[:2] != ("cryptsetup", "erase"):
                    return real_run(*args, **kwargs)
                if isinstance(broken, Exception):
                    raise broken
                return subprocess.CompletedProcess(args, broken, b"", b"")

            with self.subTest(broken=broken), \
                    mock.patch.dict(os.environ, self.env, clear=False), \
                    mock.patch.object(vault, "run", run), \
                    mock.patch.object(vault, "lock_vault"):
                vault.store_wipe_verifier(str(self.container), self.WIPE_PIN)
                self.hook_log.unlink(missing_ok=True)
                (self.home / ".bash_history").write_text("secret\n", encoding="utf-8")
                self.container.write_bytes(b"\xa5" * 17 * MIB)
                vault.emergency_wipe(str(self.container))
                self.assertFalse(any(self.container.read_bytes()[:16 * MIB]))
                self.assertFalse(Path(vault.wipe_pin_path(str(self.container))).exists())
                self.assertFalse((self.home / ".bash_history").exists())
                self.assertEqual(self.hook_log.read_text(encoding="utf-8").splitlines(),
                                 ["stealth:on", "boot-stock:"])

    def test_a_link_in_place_of_the_ram_captures_is_removed_and_not_followed(self):
        kept = self.root / "elsewhere"
        kept.mkdir()
        (kept / "file").write_text("must survive", encoding="utf-8")
        (self.runtime_dir / "cz-loot").symlink_to(kept)
        vault.clear_runtime_dir(str(self.runtime_dir))
        self.assertFalse((self.runtime_dir / "cz-loot").is_symlink())
        self.assertTrue((kept / "file").exists())

    def test_status_does_not_tell_that_a_wipe_pin_is_set(self):
        def shown():
            return [self.run_cli("status", *extra, "--container", str(self.container)).stdout
                    for extra in ((), ("--json",))]

        before = shown()
        self.assertIn("locked", before[0].decode())
        with mock.patch.dict(os.environ, self.env, clear=False):
            vault.store_wipe_verifier(str(self.container), self.WIPE_PIN)
        self.assertEqual(shown(), before)
        self.assertNotIn(b"wipe", b"".join(before).lower())

    def test_the_wipe_restarts_kali_when_there_is_no_stock_os(self):
        stock, systemctl, reboot = "/usr/bin/cz-boot-stock", "/usr/bin/systemctl", "/usr/sbin/reboot"
        for present, failing, want in (
            ({stock, systemctl, reboot}, set(), [stock]),
            ({systemctl, reboot}, set(), [systemctl]),
            ({stock, systemctl, reboot}, {stock}, [stock, systemctl]),
            ({systemctl, reboot}, {systemctl}, [systemctl, reboot]),
        ):
            ran = []

            def run(argv, ran=ran, failing=failing, **_):
                ran.append(argv)
                return subprocess.CompletedProcess(argv, int(argv[0] in failing))

            # subprocess.run is replaced, so nothing here can restart this computer.
            with self.subTest(present=present, failing=failing), \
                    mock.patch.dict(os.environ, {}, clear=True), \
                    mock.patch.object(vault.os, "access", lambda p, _, present=present: p in present), \
                    mock.patch.object(vault.subprocess, "run", run):
                vault.reboot_after_wipe()
            self.assertEqual([argv[0] for argv in ran], want)
            self.assertTrue(all(argv[1:] == ["reboot"] for argv in ran if argv[0] == systemctl))

        # The test hook alone decides, also when it fails.
        with mock.patch.dict(os.environ, {"CZ_VAULT_REBOOT_STOCK_CMD": "/bin/false"}, clear=True), \
                mock.patch.object(vault.subprocess, "run", return_value=mock.Mock(returncode=1)) as run:
            vault.reboot_after_wipe()
        self.assertEqual([c.args[0] for c in run.call_args_list], [["/bin/false"]])

    def test_the_wipe_keeps_passive(self):
        saved = self.root / "posture"
        with mock.patch.dict(os.environ, {}, clear=True), mock.patch.object(vault, "POSTURE", str(saved)):
            self.assertEqual(vault.wipe_posture(), "on")
            for text, want in (("STEALTH_MODE=off\nPASSIVE_MODE=off\n", "on"),
                               ("STEALTH_MODE=on\nPASSIVE_MODE=on\n", "passive")):
                saved.write_text(text, encoding="utf-8")
                self.assertEqual(vault.wipe_posture(), want)

    def test_the_wipe_pin_stays_when_the_keys_could_not_be_erased(self):
        with mock.patch.dict(os.environ, self.env, clear=False), \
                mock.patch.object(vault, "lock_vault"), \
                mock.patch.object(vault, "revoke_keyslots", side_effect=OSError("read-only")):
            vault.store_wipe_verifier(str(self.container), self.WIPE_PIN)
            vault.emergency_wipe(str(self.container))
            self.assertTrue(Path(vault.wipe_pin_path(str(self.container))).exists())
        self.assertEqual(self.hook_log.read_text(encoding="utf-8").splitlines(),
                         ["stealth:on", "boot-stock:"])

    def test_emergency_wipe_unmounts_and_preserves_immutable_guard(self):
        with mock.patch.dict(os.environ, self.env, clear=False), \
                mock.patch.object(vault.os, "geteuid", return_value=0), \
                mock.patch.object(vault, "lock_vault") as lock_mock, \
                mock.patch.object(vault, "mapping_dev", return_value=None), \
                mock.patch.object(vault, "set_immutable") as imm_mock:
            vault.emergency_wipe(str(self.container))
        lock_mock.assert_called_once_with(force=True, container=str(self.container), emergency=True)
        self.assertNotIn(mock.call(mock.ANY, False), imm_mock.call_args_list)
        self.assertTrue(any(call.args[1] is True for call in imm_mock.call_args_list))
        self.assertEqual(self.active_keyslot_count(), 0)


if __name__ == "__main__":
    unittest.main()
