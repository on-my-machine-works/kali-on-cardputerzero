"""cz-usb-gadget without touching USB, the real home or systemd."""

import fcntl
import hashlib
import os
import pwd
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

if __package__:
    from .sys_program import tool
else:
    from sys_program import tool

ROOT = Path(__file__).resolve().parents[2]
CONFIG = ROOT / "overlays/etc/umtprd/umtprd.conf"


@unittest.skipUnless(shutil.which("cc"), "needs a C compiler")
class BuiltGate(unittest.TestCase):

    @classmethod
    def setUpClass(cls):
        cls.build = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.build.cleanup)
        cls.lib = Path(cls.build.name) / "gate.so"
        subprocess.run(["cc", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
                        ROOT / "src/libcz_mtp_gate.c", "-o", cls.lib, "-ldl"], check=True)


class Rig(BuiltGate):
    """cz-usb-gadget with a folder in the place of /, and programs that only write down their call."""

    PROGRAMS = {
        "modprobe": 'case "$1" in\nusb_f_mass_storage) mkdir -p "$GADGET/functions/mass_storage.0/lun.0" ;;\nesac\n',
        "mount": 'case "$*" in *functionfs*) touch "$ROOT/dev/ffs-mtp/ep1" ;; esac\n',
        "setpriv": '[ "$1 $2 $3 $4 $5" = "--reuid kali --regid kali --clear-groups" ] || exit 1\nshift 5\nexec "$@"\n',
        "runuser": 'shift 3\nexec "$@"\n',
        "ip": 'case "$*" in *"addr show"*) cat "$ROOT/address" 2>/dev/null ;; esac\n',
        "systemd-run": '[ ! -e "$ROOT/no-start" ]\n',
        "umtprd": "exit 1\n", "mkfs.vfat": '[ ! -e "$ROOT/no-format" ]\n',
        **dict.fromkeys(("umount", "pkill", "dnsmasq", "systemctl", "dmesg", "udevadm"), ""),
    }

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.gadget = self.root / "sys/kernel/config/usb_gadget/kali_cz"
        self.home = self.root / "home/kali"
        self.isos = self.home / "isos"
        self.public = self.home / "Public"
        self.gate = self.root / "usr/lib/cz-kali/libcz_mtp_gate.so"
        self.config = self.root / "etc/umtprd/umtprd.conf"
        self.used_config = self.root / "run/umtprd.conf"
        for name in ("bin", "dev", "run/user/1000/czctl", "etc/umtprd", "usr/lib/cz-kali", "proc",
                     "home/kali/isos", "sys/class/net/usb0", "sys/class/udc/3f980000.usb"):
            (self.root / name).mkdir(parents=True)
        for name, body in self.PROGRAMS.items():
            program = self.root / "bin" / name
            program.write_text(f"#!/bin/sh\nprintf '%s\\n' \"{name} $*\" >> \"$ROOT/calls\"\n{body}")
            program.chmod(0o755)
        self.me = pwd.getpwuid(os.getuid()).pw_name
        self.accounts(os.getuid())
        (self.root / "etc/machine-id").write_text("0123456789abcdef\n")
        shutil.copy(self.lib, self.gate)
        shutil.copy(CONFIG, self.config)
        self.permit = (self.root / "run/user/1000/czctl/mtp-permit").open("w")
        self.addCleanup(self.permit.close)
        self.env = {"PATH": f"{self.root}/bin:/usr/sbin:/usr/bin:/bin", "ROOT": str(self.root),
                    "GADGET": str(self.gadget), "CZ_GADGET_ROOT": str(self.root)}

    def accounts(self, uid):
        (self.root / "etc/passwd").write_text(f"kali:x:1000:1000::/home/kali:/bin/sh\n"
                                              f"{self.me}:x:{uid}:{uid}::/home/kali:/bin/sh\n")

    def unlock(self):
        fcntl.flock(self.permit, fcntl.LOCK_EX)

    def run_tool(self, *args, code=0, name="cz-usb-gadget", **env):
        (self.root / "calls").write_text("")
        done = subprocess.run([tool(name), *args], env={**self.env, **env}, capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, code, f"{args}: {done}")
        self.calls = (self.root / "calls").read_text()
        return done.stderr if code else done.stdout

    def read(self, name):
        return (self.gadget / name).read_text().strip()

    def functions(self):
        return sorted(link.name for link in (self.gadget / "configs/c.1").iterdir() if link.is_symlink())


class Modes(Rig):
    def test_each_mode_has_its_functions(self):
        for args, product, number, functions in (
            (["net"], "CardputerZero Kali Net", "0x0104", ["ncm.usb0"]),
            (["router-lan"], "CardputerZero Kali Router LAN", "0x0104", ["ncm.usb0"]),
            (["hid"], "CardputerZero Kali HID", "0x0105", ["hid.usb0"]),
            (["combo"], "CardputerZero Kali Net+HID", "0x0106", ["hid.usb0", "ncm.usb0"]),
        ):
            for name in ("cz-usb-gadget", "cz-flipper-gadget"):
                with self.subTest(args, name=name):
                    self.run_tool(*args, name=name)
                    self.assertEqual(self.functions(), functions)
                    self.assertEqual((self.read("strings/0x409/product"), self.read("idProduct")), (product, number))
                    self.assertEqual(self.read("configs/c.1/strings/0x409/configuration"), f"Config 1: {product}")
                    self.assertEqual(self.read("UDC"), "3f980000.usb")
                    has_net = "ncm.usb0" in functions
                    self.assertEqual("ip link set usb0 up" in self.calls, has_net)
                    is_alone = has_net and args != ["router-lan"]
                    self.assertEqual("ip addr replace 10.55.0.1/24 dev usb0" in self.calls, is_alone)
                    self.assertEqual("--dhcp-range=10.55.0.2,10.55.0.2,255.255.255.0,1h" in self.calls, is_alone)
        self.assertNotIn("udevadm", self.calls)
        (self.root / "dev/hidg0").touch()
        self.run_tool("combo")
        self.assertIn("udevadm settle", self.calls, "the keyboard is ready when the tool ends")
        self.assertEqual(len((self.gadget / "functions/hid.usb0/report_desc").read_bytes()), 63)
        out = self.run_tool("status")
        self.assertIn("USB gadget     : ACTIVE (UDC=3f980000.usb)\n  function: ncm.usb0\n  function: hid.usb0\n", out)
        self.assertEqual(self.run_tool("off"), "USB gadget disabled.\n")
        self.assertEqual((self.functions(), self.read("UDC")), ([], ""))

    def test_a_computer_knows_the_device_again(self):
        self.run_tool("net")
        first = [self.read(name) for name in ("strings/0x409/serialnumber", "functions/ncm.usb0/dev_addr")]
        serial = "CZFLIP-" + hashlib.sha256(b"0123456789abcdef\n").hexdigest()[:8].upper()
        ends = hashlib.sha256(serial.encode()).hexdigest()
        self.assertEqual(first, [serial, f"02:55:00:00:{ends[:2]}:{ends[2:4]}"])
        board = self.root / "sys/firmware/devicetree/base/serial-number"
        board.parent.mkdir(parents=True)
        board.write_bytes(b"10000000abcdef12\0")
        self.run_tool("net")
        self.assertEqual(self.read("strings/0x409/serialnumber"), "10000000ABCDEF12")
        ends = hashlib.sha256(b"10000000ABCDEF12").hexdigest()
        self.assertEqual(self.read("functions/ncm.usb0/host_addr"), f"02:55:00:01:{ends[:2]}:{ends[2:4]}")

    def test_the_end_of_a_mode(self):
        state = self.root / "run/cz-tunnel/state.json"
        state.parent.mkdir()
        state.touch()
        (self.root / "usr/bin").mkdir()
        shutil.copy(self.root / "bin/umount", self.root / "usr/bin/cz-tunnel")
        lease = self.root / "run/cz-flipper-usb-dhcp.pid"
        # The number of a dnsmasq that ended can belong to any program now, like to this one.
        lease.write_text(f"{os.getpid()}\n")
        self.run_tool("off")
        self.assertIn("umount _usb-event remove usb0\n", self.calls)
        self.assertFalse(lease.exists())

    def test_the_end_of_a_mode_ends_the_proxy_of_the_user_and_nothing_else(self):
        me = os.getuid()
        folder = self.root / f"run/user/{me}"
        folder.mkdir(exist_ok=True)
        passwd = self.root / "etc/passwd"
        file = folder / "cz-microsocks.pid"
        programs = {}
        for name in ("microsocks", "microsock2"):
            (self.root / name).write_text("#!/bin/sh\nread line\n")
            (self.root / name).chmod(0o755)
            programs[name] = subprocess.Popen([self.root / name], stdin=subprocess.PIPE)
            self.addCleanup(lambda p=programs[name]: (p.kill(), p.wait(), p.stdin.close()))
            while Path(f"/proc/{programs[name].pid}/comm").read_text().strip() != name:
                time.sleep(0.01)
        proxy, other = programs.values()

        def owner(uid):
            passwd.write_text(f"kali:x:{uid}:{uid}::/home/kali:/bin/sh\n")

        def a_link():
            (folder / "real.pid").write_text(f"{proxy.pid}\n")
            file.symlink_to(folder / "real.pid")

        def a_file_of_somebody_else():
            other_folder = self.root / f"run/user/{me + 1}"
            other_folder.mkdir()
            (other_folder / file.name).write_text(f"{proxy.pid}\n")
            owner(me + 1)

        for name, make in {"a link": a_link, "a pipe": lambda: os.mkfifo(file), "a folder": file.mkdir,
                           "a file of somebody else": a_file_of_somebody_else,
                           "another program": lambda: file.write_text(f"{other.pid}\n"),
                           "more than a number": lambda: file.write_text(f"{proxy.pid} 1\n"),
                           "all programs": lambda: file.write_text("-1\n")}.items():
            with self.subTest(name):
                owner(me)
                make()
                self.run_tool("off")
                self.assertEqual([proxy.poll(), other.poll()], [None, None])
                if file.is_dir():
                    file.rmdir()
                else:
                    file.unlink(missing_ok=True)
        owner(me)
        file.write_text(f"{proxy.pid}\n")
        self.run_tool("off")
        self.assertEqual(proxy.wait(1), -15)
        self.assertIsNone(other.poll())
        self.run_tool("off")  # (the number belongs to nobody now)

    def test_the_hubs_stay_awake_only_with_a_gadget(self):
        hubs = [self.root / f"sys/bus/usb/devices/{hub}/power/control" for hub in ("usb1", "1-1")]
        for hub in hubs:
            hub.parent.mkdir(parents=True)
            hub.write_text("auto\n")
        def power():
            return [hub.read_text().strip() for hub in hubs]
        self.run_tool("combo")
        self.assertEqual(power(), ["on", "on"])
        self.run_tool("off")
        self.assertEqual(power(), ["auto", "auto"])
        # The mode before a start of MTP that fails is gone too.
        self.run_tool("hid")
        self.unlock()
        (self.root / "no-start").touch()
        self.run_tool("mtp", code=1)
        self.assertEqual(power(), ["auto", "auto"])

    def test_no_controller_and_wrong_words(self):
        (self.root / "sys/class/udc/3f980000.usb").rmdir()
        self.assertIn("No USB Device Controller", self.run_tool("net", code=1))
        for args in (["loud"], ["iso"], ["loot"]):
            self.assertIn("Usage: cz-usb-gadget ", self.run_tool(*args, code=1, name="cz-flipper-gadget"))


class Images(Rig):
    LUN = "functions/mass_storage.0/lun.0/"

    def test_an_image_of_the_user_reaches_the_kernel_as_an_open_file(self):
        for name, mode, is_iso, is_read_only in (("a.iso", "iso", "1", "1"), ("B.ISO", "loot", "1", "1"),
                                                 ("c.img", "iso", "0", "1"), ("d.img", "loot", "0", "0")):
            with self.subTest(name, mode=mode):
                (self.isos / name).touch()
                out = self.run_tool(mode, f"/home/kali/isos/{name}", SUDO_USER=self.me)
                self.assertIn(f"gadget active: /home/kali/isos/{name}", out)
                self.assertRegex(self.read(self.LUN + "file"), r"^/proc/self/fd/[0-9]+$")
                self.assertEqual((self.read(self.LUN + "cdrom"), self.read(self.LUN + "ro")), (is_iso, is_read_only))
                inquiry = (self.gadget / (self.LUN + "inquiry_string")).read_text().rstrip("\n")
                self.assertEqual((len(inquiry), inquiry[:8], inquiry[8:24], inquiry[24:28]),
                                 (28, "Kali    ", "CardputerZero   ", "0100"))
                self.assertNotIn("Flipper", inquiry)
                self.assertEqual(self.functions(), ["hid.usb0", "mass_storage.0", "ncm.usb0"])

    def test_a_refused_image_leaves_the_gadget_alone(self):
        self.run_tool("hid")
        (self.isos / "good.img").touch()
        (self.isos / "link.img").symlink_to("good.img")
        (self.isos / "folder.img").mkdir()
        os.mkfifo(self.isos / "pipe.img")
        (self.isos / "sub").mkdir()
        (self.isos / "sub/x.img").touch()
        (self.home / "x.img").touch()
        refused = [("link.img", "cannot open"), ("folder.img", "not a regular file"), ("pipe.img", "not a regular file"),
                   ("none.img", "cannot open"), ("sub/x.img", "put the image in"), ("../x.img", "put the image in"),
                   ("..", "put the image in"), ("", "put the image in")]
        for name, why in refused:
            with self.subTest(name):
                self.assertIn(why, self.run_tool("loot", f"/home/kali/isos/{name}", code=1, SUDO_USER=self.me))
        self.accounts(os.getuid() + 1)
        why = self.run_tool("loot", "/home/kali/isos/good.img", code=1, SUDO_USER=self.me)
        self.assertIn("does not belong to the user", why)
        self.accounts(os.getuid())
        self.isos.rename(self.home / "real")
        self.isos.symlink_to("real")
        self.assertIn("cannot open", self.run_tool("loot", "/home/kali/isos/good.img", code=1, SUDO_USER=self.me))
        self.assertIn("Image file not found", self.run_tool("iso", "/none.img", code=1))
        self.assertEqual((self.functions(), self.read("UDC")), (["hid.usb0"], "3f980000.usb"))

    def test_root_can_use_any_image(self):
        image = self.root / "any.img"
        image.touch()
        self.run_tool("loot", str(image))
        self.assertEqual(self.read(self.LUN + "file"), str(image))
        self.assertIn(f"  backing : {image} (ro=0)\n", self.run_tool("status"))

    def test_the_user_makes_the_loot_image(self):
        image = self.isos / "kali-loot-8m.img"
        out = self.run_tool("create-loot", "8", SUDO_USER=self.me)
        self.assertIn(f"Created FAT32 loot image: {image}", out)
        self.assertEqual(image.stat().st_size, 8 << 20)
        steps = [f"runuser -u {self.me} -- {rest}" for rest in (
            f"install -d -m 755 {self.isos}", f"truncate -s 8M {image}", f"mkfs.vfat -F 32 -n KALILOOT {image}")]
        self.assertEqual([call for call in self.calls.splitlines() if call.startswith("runuser")], steps)
        self.assertIn("exists; move or delete it first", self.run_tool("create-loot", "8", code=1))
        image.unlink()
        image.symlink_to(self.root / "nowhere")
        self.assertIn("exists; move or delete it first", self.run_tool("create-loot", "8", code=1))
        (self.root / "no-format").touch()
        self.assertIn("mkfs.vfat failed", self.run_tool("create-loot", code=1))
        self.assertIn("runuser -u kali -- truncate -s 64M", self.calls)
        self.assertFalse((self.isos / "kali-loot-64m.img").exists(), "no half-made image")
        for size in ("0", "-1", "8M", "x"):
            self.assertIn("not a size", self.run_tool("create-loot", size, code=1))


class Mtp(Rig):
    def binds(self):
        return next(line for line in self.calls.splitlines() if line.startswith("systemd-run"))

    def test_locked_or_stale_permit_refuses_before_creating_public(self):
        self.assertIn("Unlock", self.run_tool("mtp", code=1))
        self.assertFalse(self.public.exists())

    def test_unlocked_shares_only_public_even_with_old_storage_rules(self):
        self.unlock()
        with self.config.open("a") as template:
            template.write('  storage "/home/kali" "Kali Home" "rw"\n')
        self.run_tool("mtp")
        self.assertEqual(self.public.stat().st_mode & 0o777, 0o755)
        permit = self.permit.name
        for part in ("--uid=kali", "--gid=kali", "ProtectHome=tmpfs", "NoNewPrivileges=yes", "--service-type=notify",
                     "NotifyAccess=main", f"LD_PRELOAD={self.gate}", f"CZ_MTP_PERMIT={permit}",
                     f"BindReadOnlyPaths={permit}", "BindPaths=/home/kali/Public:/home/kali/Public:norbind",
                     f"{self.root}/bin/umtprd -conf {self.used_config}"):
            self.assertIn(part, self.binds())
        self.assertIn("-t functionfs -o uid=1000,gid=1000 mtp", self.calls)
        for config in [CONFIG, self.used_config]:
            stores = [s.strip() for s in config.read_text().splitlines()
                      if s.strip().lower().startswith("storage")]
            self.assertEqual(stores, ['storage "/home/kali/Public" "Public" "rw"'])
        self.assertEqual(self.used_config.stat().st_mode & 0o777, 0o644)
        self.assertEqual(self.functions(), ["acm.gs0", "ffs.mtp", "ncm.usb0"])
        self.assertIn("systemctl start serial-getty@ttyGS0.service", self.calls)

    def test_the_computer_loses_the_device_before_the_programs_behind_it_end(self):
        # Like the kernel: the serial login ends only when the port is read, or gone.
        (self.root / "bin/systemctl").write_text("""#!/bin/sh
        plugged() { [ -n "$(cat "$GADGET/UDC" 2>/dev/null)" ]; }
        case "$*" in "stop serial-getty@ttyGS0.service")
            echo asked >> "$ROOT/calls"
            for _ in $(seq 100); do plugged || break; sleep 0.1; done ;;
        esac
        plugged && state=plugged || state=gone
        echo "$* $state" >> "$ROOT/calls"
        """)
        self.unlock()
        for _ in range(3):
            self.run_tool("mtp")
            start = time.monotonic()
            self.run_tool("off")
            self.assertLess(time.monotonic() - start, 8)
            calls = [call for call in self.calls.splitlines() if call.startswith(("asked", "stop"))]
            self.assertEqual(calls[-2:], ["stop serial-getty@ttyGS0.service gone", "stop cz-mtp.service gone"])
            # A busy computer can start it too late.
            if calls[0] == "asked":
                return
        self.fail("the login did not get its stop before the detach, so it would start again")

    def test_preserves_user_defined_non_default_storage_shares(self):
        self.unlock()
        shares = ['storage "/mnt/loot" "Loot" "rw"', 'storage "/srv/drop" "Drop" "ro"']
        with self.config.open("a") as template:
            template.write("\n".join(shares))
        self.run_tool("mtp")
        used = self.used_config.read_text()
        stores = [s.strip() for s in used.splitlines() if s.strip().lower().startswith("storage")]
        self.assertEqual(stores, ['storage "/home/kali/Public" "Public" "rw"', *shares])
        self.assertIn('serial "CZFLIP-', used)

    def test_no_events_also_with_the_settings_of_an_older_release(self):
        self.unlock()
        settings = self.config.read_text()
        for line in ["", "no_inotify 0x0\n"]:
            self.config.write_text(settings.replace("no_inotify 0x1\n", line))
            self.run_tool("mtp")
            used = self.used_config.read_text().splitlines()
            self.assertEqual([line for line in used if line.startswith("no_inotify")], ["no_inotify 0x1"])

    def test_a_share_name_that_systemd_would_split(self):
        self.unlock()
        with self.config.open("a") as template:
            for name in ["My Files", "a:b", "it's", "back\\slash", 'say "hi"', "link"]:
                quoted = name.replace("\\", "\\\\").replace('"', '\\"')
                template.write(f'storage "/home/kali/{quoted}" "Share" "rw"\n')
                if name != "link":
                    (self.home / name).mkdir()
            template.write('storage "/home/kali/My Files" "Share" "ro"\n')
        (self.home / "link").symlink_to(self.root / "etc")
        done = subprocess.run([tool("cz-usb-gadget"), "mtp"], env=self.env, capture_output=True, text=True, timeout=30)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.calls = (self.root / "calls").read_text()
        for path in (r"My\ Files", r"a\:b", r"it\'s", r"back\\slash"):
            self.assertIn(f"--property=BindPaths=/home/kali/{path}:/home/kali/{path}:norbind", self.binds())
        self.assertIn(r"--property=BindReadOnlyPaths=/home/kali/My\ Files:", self.binds())
        for name in ("say", "link"):
            self.assertNotIn(f"/home/kali/{name}", self.binds())
        self.assertNotIn("/home/kali/say", self.used_config.read_text())
        self.assertIn("its name has a quote", done.stderr)

    def test_refuses_to_share_without_the_gate(self):
        self.unlock()
        self.gate.unlink()
        self.assertIn("gate.so", self.run_tool("mtp", code=1))

    def test_broken_library_refused_before_gadget_teardown(self):
        self.run_tool("hid")
        self.unlock()
        self.gate.write_bytes(b"")
        self.assertIn("Cannot load MTP", self.run_tool("mtp", code=1))
        self.assertFalse(self.public.exists())
        self.assertEqual(self.functions(), ["hid.usb0"])

    def test_no_ready_signal_refuses_even_when_ep1_exists(self):
        self.unlock()
        (self.root / "no-start").touch()
        self.assertIn("did not confirm", self.run_tool("mtp", code=1))
        self.assertTrue((self.root / "dev/ffs-mtp/ep1").exists())
        self.assertEqual((self.functions(), self.read("UDC")), ([], ""))

        # A network that was up comes back.
        (self.root / "address").write_text("5: usb0    inet 10.55.0.1/24 scope global usb0\n")
        self.run_tool("mtp", code=1)
        self.assertEqual((self.functions(), self.read("UDC")), (["ncm.usb0"], "3f980000.usb"))
        self.assertIn("ip addr replace 10.55.0.1/24 dev usb0", self.calls)

    def test_no_start_during_deployment(self):
        self.unlock()
        with (self.root / "run/cz-mtp-update.lock").open("w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.assertIn("update", self.run_tool("mtp", code=1))

    def test_refuses_a_symlink_to_a_private_directory(self):
        self.unlock()
        self.public.symlink_to(self.root)
        self.assertIn("Check /home/kali/Public", self.run_tool("mtp", code=1))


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
