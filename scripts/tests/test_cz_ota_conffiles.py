#!/usr/bin/env python3
"""An update keeps edited config files, and rolls itself back when it fails."""

import hashlib
import io
import os
import re
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

if __package__:
    from .ota_device import COMMIT_LOG, Device
else:
    from ota_device import COMMIT_LOG, Device

REPO_ROOT = Path(__file__).resolve().parents[2]
CONFIGS_RS = REPO_ROOT / "deck/crates/cz-ota/src/configs.rs"
BUILD_OTA = REPO_ROOT / "scripts/build-ota-bundle.sh"
STOCK_CONFIGS = REPO_ROOT / "scripts/lib/stock-configs.sh"


def extract_function(path: Path, name: str) -> str:
    text = path.read_text(encoding="utf-8")
    m = re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", text, re.M | re.S)
    assert m, f"{name} not found in {path}"
    return m.group(0)


def fill_stock_configs(text: str) -> str:
    """What the build puts in the script that goes to the device."""
    cmd = ["bash", "-euo", "pipefail", "-c", f'source "{STOCK_CONFIGS}"; fill_stock_configs']
    return subprocess.run(cmd, input=text, capture_output=True, text=True, check=True).stdout


RESCUE_FUNCTION = fill_stock_configs(extract_function(BUILD_OTA, "rescue_v013_conffiles"))


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class ConffileThreeWayTests(unittest.TestCase):
    """The file on the device, the one of the last update and the one of this update."""

    def setUp(self):
        self.device = Device(self)
        self.root = self.device.root

    def update(self, files, **options) -> int:
        return self.device.install(files, **options)[0]

    def edit(self, rel: str, data: bytes) -> Path:
        path = self.device.write(rel, data)
        os.utime(path, ns=(0, path.stat().st_mtime_ns + 5_000_000_000))
        return path

    def test_an_unmodified_file_is_replaced(self):
        first = {"etc/default/gpsd": b'DEVICES="/dev/ttyS0"\n', "usr/bin/cz-tool": b"#!/bin/sh\necho 1\n"}
        self.update(first)
        self.assertEqual(self.device.read("etc/default/gpsd"), first["etc/default/gpsd"])
        second = {**first, "etc/default/gpsd": b'DEVICES="/dev/ttyS0 /dev/ttyACM0"\n'}
        self.assertEqual(self.update(second), 1)
        self.assertEqual(self.device.read("etc/default/gpsd"), second["etc/default/gpsd"])
        self.assertFalse((self.root / "etc/default/gpsd.cz-new").exists())

    def test_an_edit_stays_without_cz_new_when_our_default_is_the_same(self):
        first = {
            "etc/default/gpsd": b'DEVICES="/dev/ttyS0"\n',
            "etc/umtprd/umtprd.conf": b'storage "/home/kali/Public" "Public" "rw"\n',
            "usr/bin/cz-tool": b"#!/bin/sh\necho 1\n",
        }
        self.update(first)
        mine = b'DEVICES="/dev/ttyUSB0"\nGPSD_OPTIONS="-n"\n'
        self.edit("etc/default/gpsd", mine)
        second = {**first, "usr/bin/cz-tool": b"#!/bin/sh\necho 2\n"}
        self.assertEqual(self.update(second), 1, "only the tool")
        for full in (False, True):
            self.update(second, full=full)
            self.assertEqual(self.device.read("etc/default/gpsd"), mine)
            self.assertFalse((self.root / "etc/default/gpsd.cz-new").exists())
            self.assertFalse((self.device.state / "last-cz-new.list").exists())

    def test_a_new_default_goes_next_to_an_edit_once(self):
        gtk = b"[Settings]\ngtk-theme-name=Adwaita\n"
        self.update({"etc/default/earlyoom": b'EARLYOOM_ARGS="-r 60"\n', "etc/gtk-3.0/settings.ini": gtk})
        mine, ours = b'EARLYOOM_ARGS="-r 30 -m 5"\n', b'EARLYOOM_ARGS="-r 120 --avoid ^czctl$"\n'
        self.edit("etc/default/earlyoom", mine)
        second = {"etc/default/earlyoom": ours, "etc/gtk-3.0/settings.ini": gtk}
        out = self.device.ok("install", str(self.device.bundle(second)), "--allow-unsigned")
        self.assertIn("1 of 2 files changed", out)
        self.assertIn("[i] Preserved 1 customized config(s); new defaults written to *.cz-new", out)
        self.assertEqual(self.device.read("etc/default/earlyoom"), mine)
        beside = self.root / "etc/default/earlyoom.cz-new"
        self.assertEqual(beside.read_bytes(), ours)
        self.assertEqual((self.device.state / "last-cz-new.list").read_text(), "/etc/default/earlyoom.cz-new\n")
        record = dict(line.split("\t")[5:1:-3] for line in (self.device.state / "installed.files").read_text().splitlines())
        self.assertEqual(record["etc/default/earlyoom"], sha256_bytes(ours))

        beside.unlink()
        self.assertEqual(self.update(second), 0)
        self.assertFalse(beside.exists(), "the user has seen it")

    def test_a_new_time_is_no_edit(self):
        files = {"etc/xdg/mimeapps.list": b"[Default Applications]\ntext/html=netsurf-gtk.desktop\n"}
        self.update(files)
        self.edit("etc/xdg/mimeapps.list", files["etc/xdg/mimeapps.list"])
        self.assertEqual(self.update(files), 0)
        self.assertFalse((self.root / "etc/xdg/mimeapps.list.cz-new").exists())

    def test_records_of_old_releases_and_the_table_of_known_defaults(self):
        stock_modules = (REPO_ROOT / "overlays/rootfs/etc/initramfs-tools/modules").read_bytes()
        stock_gpsd = (REPO_ROOT / "overlays/rootfs/etc/default/gpsd").read_bytes()
        now = {
            "etc/initramfs-tools/modules": stock_modules,
            "etc/default/gpsd": b'DEVICES="/dev/ttyACM9"\n',
            "etc/default/zramswap": b"ALGO=zstd\nPERCENT=75\n",
        }
        record = ""
        for rel, data in now.items():
            meta = self.device.write(rel, data).stat()
            hashed = f"\t{sha256_bytes(b'ALGO=lz4 PERCENT=50')}" if rel.endswith("zramswap") else ""
            record += f"{rel}\t{meta.st_size}\t{meta.st_mtime_ns}{hashed}\n"
        (self.device.state / "installed.files").write_text(record)
        new_modules, new_zram = stock_modules + b"# extra module\n", b"ALGO=zstd\nPERCENT=100\n"
        self.update({"etc/initramfs-tools/modules": new_modules, "etc/default/gpsd": stock_gpsd,
                     "etc/default/zramswap": new_zram})
        after = self.device.snapshot()
        self.assertEqual(after["etc/initramfs-tools/modules"], new_modules)
        self.assertEqual(after["etc/default/gpsd"], now["etc/default/gpsd"])
        self.assertEqual(after["etc/default/zramswap"], now["etc/default/zramswap"])
        self.assertEqual(after["etc/default/zramswap.cz-new"], new_zram)
        self.assertEqual([rel for rel in after if rel.endswith(".cz-new")], ["etc/default/zramswap.cz-new"])

    def test_edits_settings_and_waiting_defaults_are_never_removed(self):
        lowram = (REPO_ROOT / "overlays/rootfs/etc/chromium.d/50-cz-lowram").read_bytes()
        self.update({
            "etc/chromium.d/50-cz-lowram": lowram,
            "etc/default/gpsd": (REPO_ROOT / "overlays/rootfs/etc/default/gpsd").read_bytes(),
            "etc/default/cz-board": b"BOARD_MODE=v3\n",
            "etc/default/cz-ui-mode": b"UI_MODE=czctl\n",
        })
        self.edit("etc/chromium.d/50-cz-lowram", b'CHROMIUM_FLAGS="--custom"\n')
        self.edit("etc/default/gpsd.cz-new", b"pending review\n")
        self.edit("etc/default/cz-board", b"# my comment\nBOARD_MODE=v3\n")
        self.update({"etc/chromium.d/zz-cz-lowram": lowram, "etc/default/cz-board": b"BOARD_MODE=auto\n"})
        after = self.device.snapshot()
        self.assertEqual(after["etc/chromium.d/50-cz-lowram"], b'CHROMIUM_FLAGS="--custom"\n')
        self.assertNotIn("etc/default/gpsd", after, "an old default without an edit goes away")
        self.assertIn("etc/default/gpsd.cz-new", after)
        self.assertEqual(after["etc/default/cz-board"], b"# my comment\nBOARD_MODE=v3\n")
        self.assertIn("etc/default/cz-ui-mode", after)

    def test_chromium_does_not_read_the_new_default_next_to_an_edit(self):
        rel = "etc/chromium.d/50-cz-lowram"
        self.update({rel: b"export CHROMIUM_FLAGS=one\n"})
        self.edit(rel, b"export CHROMIUM_FLAGS=mine\n")
        self.update({rel: b"export CHROMIUM_FLAGS=two\n"})
        # The loop in Debian's /usr/bin/chromium.
        flags = subprocess.run(
            ["sh", "-c", 'for file in "$1"/*; do expr $file : ".*\\.dpkg" > /dev/null || . $file; done; echo $CHROMIUM_FLAGS',
             "sh", str(self.root / "etc/chromium.d")],
            capture_output=True, text=True, check=True,
        ).stdout.strip()
        self.assertEqual(flags, "mine")
        self.assertEqual(self.device.status()["preserved_cz_new"], [f"/{rel}.dpkg.cz-new"])

    def test_status_counts_the_waiting_defaults(self):
        self.edit("etc/default/gpsd.cz-new", b"new\n")
        self.edit("etc/umtprd/umtprd.conf.cz-new", b"new\n")
        status = self.device.status()
        self.assertEqual(status["preserved_cz_new_count"], 2)
        self.assertEqual(status["preserved_cz_new"], ["/etc/default/gpsd.cz-new", "/etc/umtprd/umtprd.conf.cz-new"])
        self.assertIn("Preserved Configs : 2 (*.cz-new pending review)", self.device.ok("status"))


class StockHashTests(unittest.TestCase):
    """A default that a table does not know looks like an edit, so it is never updated."""

    SHIPPED = {
        "etc/default/gpsd": "overlays/rootfs/etc/default/gpsd",
        "etc/default/earlyoom": "overlays/desktop/earlyoom.default",
        "etc/umtprd/umtprd.conf": "overlays/etc/umtprd/umtprd.conf",
        "etc/gtk-3.0/settings.ini": "overlays/rootfs/etc/gtk-3.0/settings.ini",
        "etc/xdg/mimeapps.list": "overlays/rootfs/etc/xdg/mimeapps.list",
        "etc/initramfs-tools/modules": "overlays/rootfs/etc/initramfs-tools/modules",
        "etc/chromium.d/50-cz-lowram": "overlays/rootfs/etc/chromium.d/50-cz-lowram",
    }

    @staticmethod
    def table(text: str, name: str) -> dict[str, set[str]]:
        found = re.findall(rf"^{name} = (dict\(\(\n.*?^\)\))\n", text, re.M | re.S)
        assert len(found) == 1, f"{name}: {len(found)}"
        return eval(found[0], {"dict": dict})

    def test_every_script_knows_what_we_ship(self):
        known: dict[str, set[str]] = {}
        for row in (REPO_ROOT / "scripts/lib/known-stock-conffiles.tsv").read_text().splitlines():
            if not row.startswith("#"):
                rel, digest = row.split("\t")
                known.setdefault(rel, set()).add(digest)
        for rel, src in self.SHIPPED.items():
            self.assertIn(sha256_bytes((REPO_ROOT / src).read_bytes()), known[rel], rel)
        for name in ("scripts/build-ota-bundle.sh", "scripts/deploy-live.sh"):
            text = (REPO_ROOT / name).read_text(encoding="utf-8")
            self.assertNotIn("KNOWN_STOCK_SHA256 = ", text, name)
            script = re.search(r"^fill_stock_configs > \S+ <<'(\w+)'\n(.*?)^\1\n", text, re.M | re.S)[2]
            filled = fill_stock_configs(script)
            self.assertEqual(self.table(filled, "KNOWN_STOCK_SHA256"), known, name)
            before, after = script.split("@KNOWN_STOCK_SHA256@\n")
            self.assertTrue(filled.startswith(before) and filled.endswith(after), name)

    def test_cz_ota_replaces_each_default_that_we_ship(self):
        device = Device(self)
        shipped = {rel: (REPO_ROOT / src).read_bytes() for rel, src in self.SHIPPED.items()}
        for rel, data in shipped.items():
            device.write(rel, data)
        newer = {rel: data + b"# newer\n" for rel, data in shipped.items()}
        device.install(newer)
        self.assertEqual({rel: device.read(rel) for rel in shipped}, newer)

    def test_a_missing_table_or_mark_stops_the_build(self):
        with tempfile.TemporaryDirectory() as td:
            other = Path(td) / "table.tsv"
            row, text = f"etc/x\t{'0' * 64}\n", "a\n@KNOWN_STOCK_SHA256@\nb\n"
            cmd = f'source "{STOCK_CONFIGS}"; STOCK_CONFIGS_FROM="{other}"; fill_stock_configs'

            def fill(text, table):
                other.write_text(table)
                return subprocess.run(["bash", "-euo", "pipefail", "-c", cmd], input=text, capture_output=True, text=True)

            self.assertEqual(self.table(fill(text, row).stdout, "KNOWN_STOCK_SHA256"), {"etc/x": {"0" * 64}})
            for text, table in (("a\nb\n", row), ("a\n@KNOWN_STOCK_SHA256@\n" * 2 + "b\n", row), (text, ""), (text, "# note\n"),
                                (text, row + "etc/y\n"), (text, row + "etc/y\t123\n"), (text, row + f"/etc/y\t{'0' * 64}\n"),
                                (text, row.replace("etc/x", 'etc/x"')), (text, row.replace("\t", " "))):
                with self.subTest(text=text, table=table):
                    res = fill(text, table)
                    self.assertEqual((res.returncode, res.stdout), (1, ""))
                    self.assertIn("cannot fill in KNOWN_STOCK_SHA256", res.stderr)

    def test_retired_files_match_in_every_script(self):
        ota = BUILD_OTA.read_text(encoding="utf-8")
        retired = self.table(ota, "RETIRED_STOCK_SHA256")
        deploy = (REPO_ROOT / "scripts/deploy-live.sh").read_text(encoding="utf-8")
        rows = dict(re.findall(r"^(etc/\S+?):([0-9a-f,]+)$", deploy, re.M))
        rows.pop("etc/chromium.d/zz-cz-lowram")
        self.assertEqual({rel: set(hashes.split(",")) for rel, hashes in rows.items()}, retired)
        desktop = self.table(ota, "LEGACY_DESKTOP_STOCK_SHA256")
        moved = re.search(r"^const MOVED_FROM_ETC: .*? = \[(.*?)^\];", CONFIGS_RS.read_text(encoding="utf-8"), re.M | re.S)
        self.assertEqual(set(re.findall(r'"(etc/\S+)"', moved.group(1))), {*retired, *desktop})
        ctl = (REPO_ROOT / "scripts/cz-desktop-ctl").read_text(encoding="utf-8")
        for rel in ("etc/czctl/ov-config.yaml", "etc/czctl/tealdeer/config.toml", *desktop):
            for digest in {**retired, **desktop}[rel]:
                self.assertIn(digest, ctl, rel)


class FailedUpdateTests(unittest.TestCase):
    SETUP = "usr/share/czctl/ota-tools/postinstall.sh"

    def setUp(self):
        self.device = Device(self)
        self.old = {"usr/bin/tool": b"#!old\n", "usr/bin/cz-stealth": b"#!/bin/sh\n"}
        self.device.install(self.old)
        (self.device.base / "shell-is-on").touch()
        self.device.log()
        self.before = self.device.snapshot()

    def fail(self, files) -> tuple[str, list[str]]:
        path = self.device.bundle({**self.old, "usr/bin/tool": b"#!new\n", "usr/bin/added": b"#!new\n", **files})
        done = self.device.run("install", str(path), "--allow-unsigned")
        self.assertEqual(done.returncode, 1, done.stdout)
        self.assertEqual(self.device.snapshot(), self.before)
        self.assertFalse((self.device.state / "staging").exists())
        self.assertFalse((self.device.state / "rollback/prev.tar.gz").exists())
        self.assertTrue((self.device.root / "run/cz-ota-commit.done").exists())
        said = (self.device.root / "run/cz-ota-commit.status").read_text()
        return said + done.stderr, [line for line in self.device.log() if line.startswith(COMMIT_LOG)]

    def test_a_failed_setup_step(self):
        mark = '"$CZ_OTA_ROOT/var/lib/cz-ota/postinstall.failed"'
        said, log = self.fail({self.SETUP: f'#!/bin/sh\necho "postinstall" >> "$LOG"\necho no > {mark}\nexit 1\n'.encode()})
        self.assertFalse(self.device.status()["setup_failed"], "the release that is back works")
        self.assertTrue(said.startswith("rolled_back setup\n"))
        self.assertIn("The setup step of the update failed; auto-rolling back!", said)
        self.assertTrue(said.endswith("Update setup failed and rolled back to v1. See: journalctl -u cz-ota-commit\n"))
        self.assertIn("postinstall", log)
        self.assertEqual(log[-1], "systemctl restart czctl.service")
        self.assertEqual(log.count("systemctl restart czctl.service"), 1, "never with the new files")

    def test_a_file_that_cannot_be_installed(self):
        (self.device.root / "usr/bin/added").mkdir()
        said, _ = self.fail({})
        self.assertIn("usr/bin/added: Is a directory; auto-rolling back!", said)

    def test_a_shell_that_does_not_start(self):
        (self.device.base / "shell-breaks").touch()
        said, log = self.fail({})
        self.assertTrue(said.startswith("rolled_back health\n"))
        self.assertTrue(said.endswith("Update failed health check and rolled back to v1\n"))
        self.assertEqual(log.count("systemctl restart czctl.service"), 2)

    def test_a_unit_that_ends_too_early(self):
        path = str(self.device.bundle(self.old))
        for says, message in (("rolled_back setup", "Update setup failed and rolled back to v1"),
                              ("rolled_back health", "Update failed health check and rolled back to v1"),
                              ("", "The update did not finish")):
            with self.subTest(says):
                (self.device.base / "unit-says").write_text(says)
                done = self.device.run("install", path, "--allow-unsigned")
                self.assertEqual(done.returncode, 1)
                self.assertIn(message, done.stderr)

    def test_no_restart_leaves_the_shell_alone(self):
        self.device.install({**self.old, "usr/bin/tool": b"#!new\n"}, CZ_OTA_NO_RESTART="1")
        self.assertNotIn("systemctl restart czctl.service", self.device.log())
        self.device.ok("rollback", CZ_OTA_NO_RESTART="1")
        self.assertNotIn("systemctl restart czctl.service", self.device.log())
        self.assertEqual(self.device.snapshot(), self.before)

    def test_the_firewall_tables_go_away_with_the_release_that_knows_them(self):
        # The scripts of v0.14 use iptables.
        logs = {f"usr/bin/{name}": f'#!/bin/sh\necho "old {name} $*" >> "$LOG"\n'.encode() for name in ("cz-stealth", "cz-share")}
        for has_sharing in (False, True):
            with self.subTest(has_sharing=has_sharing):
                self.device.program("nft", f'echo "nft $*" >> "$LOG"; [ "$1" != list ] || exit {int(not has_sharing)}')
                self.device.install(logs)
                self.device.install({"usr/bin/cz-sys": b"#!/bin/sh\n"}, {name: "cz-sys" for name in logs})
                self.device.log()
                self.device.ok("rollback")
                log = [line for line in self.device.log() if line.startswith(("nft", "old"))]
                off = ["old cz-share off", "nft delete table inet cz_share"] * has_sharing
                self.assertEqual(log, ["nft list table inet cz_share", *off, "old cz-stealth apply",
                                       "nft delete table inet cz_stealth"])

    def test_example_files_and_a_locked_folder(self):
        self.device.write("etc/passwd", b"root:x:0:0::/root:/bin/sh\nkali:x:1000:1000::/home/kali:/bin/zsh\n")
        home = self.device.root / "home/kali"
        self.device.write("home/kali/payloads/a.duck", b"mine\n")
        (home / "captures").mkdir()
        examples = {f"usr/share/czctl/payloads/{name}": b"example\n" for name in ("a.duck", "b.duck", "tv.ir", "README")}
        self.device.install({**self.old, **examples})
        made = {str(path.relative_to(home)): path.read_bytes() for path in home.rglob("*") if path.is_file()}
        self.assertEqual(made, {"payloads/a.duck": b"mine\n", "payloads/b.duck": b"example\n", "ir/tv.ir": b"example\n"})
        self.assertTrue((home / "Recordings").is_dir())
        made = [line for line in self.device.log() if line.startswith("runuser")]
        self.assertTrue(all(line.startswith("runuser -u kali -- install -m ") for line in made), "never as root")
        self.assertNotIn("captures", "".join(made), "a locked vault is mounted there")

    def test_the_setup_step_leaves_a_mark_for_an_older_updater(self):
        text = BUILD_OTA.read_text(encoding="utf-8")
        head = text[text.index("set -Eeuo pipefail\numask 022\n"):text.index("\nrescue_v013_conffiles() {")]
        with tempfile.TemporaryDirectory() as td:
            mark = Path(td) / "var/lib/cz-ota/postinstall.failed"
            env = {**os.environ, "CZ_OTA_ROOT": td}
            run = lambda body: subprocess.run(["bash", "-c", f"{head}\n{body}\n"], env=env, capture_output=True, text=True)
            self.assertNotEqual(run("step() { ls /none/such; }\nstep").returncode, 0)
            self.assertIn("ls /none/such", mark.read_text())
            res = run("step() { [[ a == b ]] && true; return 0; }\nstep\nfalse || true")
            self.assertEqual((res.returncode, res.stderr), (0, ""))
            self.assertFalse(mark.exists())


class RollbackRescueV013Tests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        for rel in ("var/lib/cz-ota/rollback", "home/kali", "etc/default", "etc/czctl/desktop", "etc/czctl/chawan"):
            (self.root / rel).mkdir(parents=True, exist_ok=True)

    def make_prev_tar(self, members: dict[str, bytes]):
        tar_path = self.root / "var/lib/cz-ota/rollback/prev.tar.gz"
        with tarfile.open(tar_path, "w:gz") as tf:
            for rel, data in members.items():
                info = tarfile.TarInfo(name=rel)
                info.size = len(data)
                info.mode = 0o644
                tf.addfile(info, io.BytesIO(data))

    def run_rescue(self):
        env = {**os.environ, "CZ_OTA_ROOT": str(self.root)}
        subprocess.run(
            ["bash", "-c", "set -euo pipefail\n" + RESCUE_FUNCTION + "rescue_v013_conffiles\n"],
            env=env,
            check=True,
        )

    def test_rescues_customized_conffiles_and_legacy_desktop_configs_once(self):
        stock_gpsd = (REPO_ROOT / "overlays/rootfs/etc/default/gpsd").read_bytes()
        stock_earlyoom = (REPO_ROOT / "overlays/desktop/earlyoom.default").read_bytes()
        stock_sway = (
            (REPO_ROOT / "overlays/desktop/sway-config")
            .read_text(encoding="utf-8")
            .replace("Edition - Sway", "Edition \u2014 Sway", 1)
            .replace(
                "# Enable lazy Xwayland (0 MiB RAM until an X11-only GUI tool is launched).\n"
                "# cz-desktop-session writes xwayland disable to its runtime drop-in when Xwayland is absent.\n"
                "xwayland enable\n"
                "include /run/user/*/cz-sway-runtime-*.conf",
                "# Enable lazy Xwayland (0 MiB RAM until an X11-only GUI tool is launched)\n"
                "xwayland enable",
                1,
            )
            .replace("bar bar-0 {", "bar {", 1)
            .replace(
                "# The guide loads Python and GTK, so a dismissed one must not start at all.\n"
                "exec sh -c '[ -e \"$HOME/.config/czctl/tutorial-dismissed\" ] || exec /usr/bin/cz-tiling-tutorial --autostart'\n",
                "exec /usr/bin/cz-tiling-tutorial --autostart\n",
                1,
            )
            .encode("utf-8")
        )
        stock_chawan = (
            (REPO_ROOT / "overlays/rootfs/usr/share/czctl/chawan/base.toml")
            .read_text(encoding="utf-8")
            .replace("/usr/share/czctl/chawan/base.toml", "/etc/czctl/chawan/config.toml", 1)
            .replace("handheld UI", "\x46lipper UI", 1)
            .encode("utf-8")
        )
        stock_foot = (
            (REPO_ROOT / "overlays/desktop/foot.ini")
            .read_text(encoding="utf-8")
            .replace("Dark - foot", "Dark \u2014 foot", 1)
            .encode("utf-8")
        )
        self.assertEqual(
            hashlib.sha256(stock_sway).hexdigest(),
            "9d46edd545637699bee3360e493336a2b0737d2bb9037f8cb4a9b7f0508192b9",
        )
        self.assertEqual(
            hashlib.sha256(stock_chawan).hexdigest(),
            "8b359723b5716eb3c7fdd65937db583a1b95ac3a4a5dede774e45bf033b67b71",
        )
        self.assertEqual(
            hashlib.sha256(stock_foot).hexdigest(),
            "4cb5d2e061466f4ae1ebe9d3d0bcd3b6ae038967345831df3b81c8a9585b10db",
        )

        user_gpsd = b'DEVICES="/dev/ttyAMA1"\n'
        user_earlyoom = b'EARLYOOM_ARGS="-r 15"\n'
        user_sway = b"# user custom sway config\nset $mod Mod1\n"
        user_chawan = b"[buffer]\nimages = false\n"

        self.make_prev_tar(
            {
                "etc/default/gpsd": user_gpsd,
                "etc/default/earlyoom": user_earlyoom,
                "etc/czctl/desktop/sway-config": user_sway,
                "etc/czctl/desktop/foot.ini": stock_foot,
                "etc/czctl/chawan/config.toml": user_chawan,
            }
        )

        # v0.13.0 cz-ota overwrote disk files before invoking v0.14.0's postinstall.sh.
        new_v014_earlyoom = stock_earlyoom + b"# new v0.14 tuning\n"
        (self.root / "etc/default/gpsd").write_bytes(stock_gpsd)
        (self.root / "etc/default/earlyoom").write_bytes(new_v014_earlyoom)
        (self.root / "etc/czctl/desktop/sway-config").write_bytes(stock_sway)
        (self.root / "etc/czctl/desktop/foot.ini").write_bytes(stock_foot)
        (self.root / "etc/czctl/chawan/config.toml").write_bytes(stock_chawan)

        self.run_rescue()

        self.assertEqual((self.root / "etc/default/gpsd").read_bytes(), user_gpsd)
        self.assertFalse((self.root / "etc/default/gpsd.cz-new").exists())

        self.assertEqual((self.root / "etc/default/earlyoom").read_bytes(), user_earlyoom)
        self.assertEqual((self.root / "etc/default/earlyoom.cz-new").read_bytes(), new_v014_earlyoom)

        self.assertEqual((self.root / "etc/czctl/desktop/sway-config").read_bytes(), user_sway)
        self.assertEqual((self.root / "etc/czctl/chawan/config.toml").read_bytes(), user_chawan)

        self.assertEqual((self.root / "etc/czctl/desktop/foot.ini").read_bytes(), stock_foot)
        self.assertFalse((self.root / "home/kali/.config").exists(), "cz-desktop-ctl ensure-xdg moves these")

        stamp = self.root / "var/lib/cz-ota/migrations/v014-conffile-rescue.done"
        self.assertTrue(stamp.is_file())
        (self.root / "etc/default/gpsd").write_bytes(b'DEVICES="/dev/ttyS0"\n')
        self.run_rescue()
        self.assertEqual((self.root / "etc/default/gpsd").read_bytes(), b'DEVICES="/dev/ttyS0"\n')


class KaliPkgsAndMigrationsTests(unittest.TestCase):
    def test_cz_kali_pkgs_disables_only_newly_enabled_heavy_services(self):
        kali_pkgs = (REPO_ROOT / "scripts/cz-kali-pkgs").read_text(encoding="utf-8")
        defs = kali_pkgs.split('case "${1:-menu}" in')[0]

        with tempfile.TemporaryDirectory() as td:
            state_dir = Path(td) / "svc"
            state_dir.mkdir()
            disabled_log = Path(td) / "disabled.log"

            (state_dir / "tailscaled.service").write_text("enabled\n", encoding="utf-8")
            (state_dir / "postgresql.service").write_text("enabled-runtime\n", encoding="utf-8")
            (state_dir / "apache2.service").write_text("disabled\n", encoding="utf-8")

            harness = (
                "set -uo pipefail\n"
                f'SVC_DIR="{state_dir}"\n'
                f'DISABLED_LOG="{disabled_log}"\n'
                "sudo() { \"$@\"; }\n"
                "systemctl() {\n"
                '    if [[ "$1" == "is-enabled" ]]; then\n'
                '        [[ -f "$SVC_DIR/$2" ]] && cat "$SVC_DIR/$2" || echo "not-found"\n'
                "        return 0\n"
                "    fi\n"
                '    if [[ "$1" == "disable" && "$2" == "--now" ]]; then\n'
                '        echo "$3" >> "$DISABLED_LOG"\n'
                '        echo "disabled" > "$SVC_DIR/$3"\n'
                "        return 0\n"
                "    fi\n"
                "    return 0\n"
                "}\n"
                + defs
                + "\n"
                "snapshot_enabled_heavy_daemons\n"
                'echo "enabled" > "$SVC_DIR/apache2.service"\n'
                'echo "enabled" > "$SVC_DIR/tor.service"\n'
                "disable_newly_enabled_heavy_daemons\n"
            )
            subprocess.run(["bash", "-c", harness], check=True)

            disabled = disabled_log.read_text(encoding="utf-8").splitlines()
            self.assertEqual(sorted(disabled), ["apache2.service", "tor.service"])
            self.assertEqual(
                (state_dir / "tailscaled.service").read_text(encoding="utf-8").strip(), "enabled"
            )
            self.assertEqual(
                (state_dir / "postgresql.service").read_text(encoding="utf-8").strip(),
                "enabled-runtime",
            )

    def test_desktop_deps_uses_install_without_overriding_manual_terminal_choice(self):
        desktop_deps = (REPO_ROOT / "scripts/cz-desktop-deps").read_text(encoding="utf-8")
        self.assertIn(
            "update-alternatives --install /usr/bin/x-terminal-emulator x-terminal-emulator /usr/bin/foot 50",
            desktop_deps,
        )
        self.assertNotIn("update-alternatives --set x-terminal-emulator", desktop_deps)

    def test_one_time_migration_stamps_match_across_build_ota_and_deploy(self):
        build_sh = (REPO_ROOT / "build.sh").read_text(encoding="utf-8")
        ota_sh = BUILD_OTA.read_text(encoding="utf-8")
        deploy_sh = (REPO_ROOT / "scripts/deploy-live.sh").read_text(encoding="utf-8")

        for mig in (
            "purge-mousepad-bloat",
            "apt-sources-https",
            "bt-deviceid-off",
            "retire-legacy-user-apps",
            "shell-integration-rc",
        ):
            with self.subTest(migration=mig):
                self.assertIn(mig, build_sh)
                self.assertIn(mig, ota_sh)
                self.assertIn(mig, deploy_sh)
        self.assertIn("v014-conffile-rescue", build_sh)
        self.assertIn("v014-conffile-rescue", ota_sh)

        m_need = extract_function(REPO_ROOT / "scripts/deploy-live.sh", "deploy_migration_needed")
        m_mark = extract_function(REPO_ROOT / "scripts/deploy-live.sh", "mark_deploy_migration_done")
        with tempfile.TemporaryDirectory() as td:
            env = {**os.environ, "CZ_DEPLOY_ROOT": td, "RESET_CONFIGS": "0"}
            fn_code = "set -euo pipefail\n" + m_need + m_mark
            r1 = subprocess.run(
                ["bash", "-c", fn_code + 'deploy_migration_needed bt-deviceid-off && echo RUN && mark_deploy_migration_done bt-deviceid-off'],
                env=env,
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(r1.stdout.strip(), "RUN")
            r2 = subprocess.run(
                ["bash", "-c", fn_code + 'if deploy_migration_needed bt-deviceid-off; then echo RUN; else echo SKIP; fi'],
                env=env,
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(r2.stdout.strip(), "SKIP")
            r3 = subprocess.run(
                ["bash", "-c", fn_code + 'if deploy_migration_needed bt-deviceid-off; then echo RUN; else echo SKIP; fi'],
                env={**env, "RESET_CONFIGS": "1"},
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(r3.stdout.strip(), "RUN")


if __name__ == "__main__":
    unittest.main()
