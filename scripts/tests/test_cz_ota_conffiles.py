#!/usr/bin/env python3
"""Tests for cz-ota 3-way SHA-256 conffile tracking and v0.13.0 prev.tar.gz rescue."""

import hashlib
import io
import json
import os
import re
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
CZ_OTA = REPO_ROOT / "scripts/cz-ota"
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


OTA_FUNCTIONS = "".join(
    extract_function(CZ_OTA, fn)
    for fn in (
        "conffile_policy_py",
        "list_preserved_cz_new",
        "prune_obsolete_files",
        "atomic_install_tree",
        "plan_staged_update",
        "record_installed_files",
    )
)
RESCUE_FUNCTION = fill_stock_configs(extract_function(BUILD_OTA, "rescue_v013_conffiles"))


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class ConffileThreeWayTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        base = Path(self.tmp.name)
        self.root = base / "root"
        self.staging = base / "staging"
        self.state = base / "state"
        for d in (self.root, self.staging, self.state):
            d.mkdir()

    def stage_bundle(self, files: dict[str, tuple[bytes, int]]):
        for p in list(self.staging.iterdir()):
            if p.is_dir():
                for sub in sorted(p.rglob("*"), reverse=True):
                    if sub.is_file() or sub.is_symlink():
                        sub.unlink()
                    elif sub.is_dir():
                        sub.rmdir()
                p.rmdir()
            else:
                p.unlink()
        rels = sorted(files)
        (self.staging / "FILELIST.txt").write_text("".join(f"{r}\n" for r in rels), encoding="utf-8")
        hash_lines = []
        for r in rels:
            body, mode = files[r]
            dst = self.staging / r
            dst.parent.mkdir(parents=True, exist_ok=True)
            dst.write_bytes(body)
            dst.chmod(mode)
            hash_lines.append(f"f\t{mode:04o}\t{sha256_bytes(body)}\t{r}\n")
        (self.staging / "FILEHASH.txt").write_text("".join(hash_lines), encoding="utf-8")

    def run_ota_bash(self, body: str, full: bool = False) -> str:
        env = {
            **os.environ,
            "CZ_OTA_ROOT": str(self.root),
            "CZ_OTA_FULL": "1" if full else "0",
        }
        script = (
            "set -euo pipefail\n"
            f'STAGING_DIR="{self.staging}"\n'
            f'STATE_DIR="{self.state}"\n'
            f'PLAN_DIR="{self.state}/plan"\n'
            f'INSTALLED_FILES="{self.state}/installed.files"\n'
            f'SAVED_LIST="{self.state}/saved-configs.list"\n'
            + OTA_FUNCTIONS
            + body
            + "\n"
        )
        return subprocess.run(
            ["bash", "-c", script],
            env=env,
            check=True,
            capture_output=True,
            text=True,
        ).stdout

    def commit_staged(self, full: bool = False) -> tuple[int, int]:
        out = self.run_ota_bash(
            'plan_out="$(plan_staged_update)"\n'
            'if [[ -f "$STATE_DIR/installed.list" ]]; then\n'
            '    prune_obsolete_files "$STATE_DIR/installed.list" "$STAGING_DIR/FILELIST.txt" "$INSTALLED_FILES"\n'
            'fi\n'
            'rm -f "$STATE_DIR/last-cz-new.list"\n'
            'atomic_install_tree "$STAGING_DIR" "$STAGING_DIR/FILELIST.txt" 1 "$INSTALLED_FILES" "$STATE_DIR/last-cz-new.list"\n'
            'install -m 644 "$STAGING_DIR/FILELIST.txt" "$STATE_DIR/installed.list"\n'
            'record_installed_files\n'
            'echo "$plan_out"',
            full=full,
        )
        w, tot = out.strip().split()
        return int(w), int(tot)

    def test_unmodified_conffile_is_replaced_cleanly(self):
        v1 = {
            "etc/default/gpsd": (b'DEVICES="/dev/ttyS0"\n', 0o644),
            "usr/bin/cz-tool": (b"#!/bin/sh\necho 1\n", 0o755),
        }
        self.stage_bundle(v1)
        self.commit_staged()
        self.assertEqual((self.root / "etc/default/gpsd").read_bytes(), b'DEVICES="/dev/ttyS0"\n')

        v2 = {
            "etc/default/gpsd": (b'DEVICES="/dev/ttyS0 /dev/ttyACM0"\n', 0o644),
            "usr/bin/cz-tool": (b"#!/bin/sh\necho 1\n", 0o755),
        }
        self.stage_bundle(v2)
        writing, _ = self.commit_staged()
        self.assertEqual(writing, 1)
        self.assertEqual(
            (self.root / "etc/default/gpsd").read_bytes(),
            b'DEVICES="/dev/ttyS0 /dev/ttyACM0"\n',
        )
        self.assertFalse((self.root / "etc/default/gpsd.cz-new").exists())

    def test_user_modified_conffile_kept_without_cz_new_when_upstream_unchanged(self):
        v1 = {
            "etc/default/gpsd": (b'DEVICES="/dev/ttyS0"\n', 0o644),
            "etc/umtprd/umtprd.conf": (b'storage "/home/kali/Public" "Public" "rw"\n', 0o644),
            "usr/bin/cz-tool": (b"#!/bin/sh\necho 1\n", 0o755),
        }
        self.stage_bundle(v1)
        self.commit_staged()

        gpsd = self.root / "etc/default/gpsd"
        user_gpsd = b'DEVICES="/dev/ttyUSB0"\nGPSD_OPTIONS="-n"\n'
        gpsd.write_bytes(user_gpsd)
        st = gpsd.stat()
        os.utime(gpsd, ns=(st.st_atime_ns, st.st_mtime_ns + 5_000_000_000))

        v2 = dict(v1, **{"usr/bin/cz-tool": (b"#!/bin/sh\necho 2\n", 0o755)})
        self.stage_bundle(v2)
        writing, _ = self.commit_staged()
        self.assertEqual(writing, 1, "unchanged upstream conffile must not be marked for rewrite")
        self.assertEqual(gpsd.read_bytes(), user_gpsd)
        self.assertFalse((self.root / "etc/default/gpsd.cz-new").exists())
        self.assertFalse((self.state / "last-cz-new.list").exists())

        self.stage_bundle(v2)
        self.commit_staged(full=True)
        self.assertEqual(gpsd.read_bytes(), user_gpsd)
        self.assertFalse((self.root / "etc/default/gpsd.cz-new").exists())

    def test_user_modified_conffile_writes_cz_new_when_upstream_changed_and_records_new_baseline(self):
        v1 = {
            "etc/default/earlyoom": (b'EARLYOOM_ARGS="-r 60"\n', 0o644),
            "etc/gtk-3.0/settings.ini": (b"[Settings]\ngtk-theme-name=Adwaita\n", 0o644),
        }
        self.stage_bundle(v1)
        self.commit_staged()

        earlyoom = self.root / "etc/default/earlyoom"
        user_earlyoom = b'EARLYOOM_ARGS="-r 30 -m 5"\n'
        earlyoom.write_bytes(user_earlyoom)

        upstream_v2 = b'EARLYOOM_ARGS="-r 120 --avoid ^czctl$"\n'
        v2 = {
            "etc/default/earlyoom": (upstream_v2, 0o644),
            "etc/gtk-3.0/settings.ini": (b"[Settings]\ngtk-theme-name=Adwaita\n", 0o644),
        }
        self.stage_bundle(v2)
        writing, _ = self.commit_staged()
        self.assertEqual(writing, 1)
        self.assertEqual(earlyoom.read_bytes(), user_earlyoom)
        self.assertEqual((self.root / "etc/default/earlyoom.cz-new").read_bytes(), upstream_v2)
        self.assertEqual(
            (self.state / "last-cz-new.list").read_text(encoding="utf-8").splitlines(),
            ["/etc/default/earlyoom.cz-new"],
        )

        rec_lines = (self.state / "installed.files").read_text(encoding="utf-8").splitlines()
        rec_by_rel = {ln.split("\t")[5]: ln.split("\t") for ln in rec_lines}
        self.assertEqual(rec_by_rel["etc/default/earlyoom"][2], sha256_bytes(upstream_v2))

        (self.root / "etc/default/earlyoom.cz-new").unlink()
        self.stage_bundle(v2)
        writing_again, _ = self.commit_staged()
        self.assertEqual(writing_again, 0)
        self.assertFalse((self.root / "etc/default/earlyoom.cz-new").exists())

    def test_mtime_only_touch_does_not_trigger_rewrite_or_false_conflict(self):
        v1 = {
            "etc/xdg/mimeapps.list": (b"[Default Applications]\ntext/html=netsurf-gtk.desktop\n", 0o644),
        }
        self.stage_bundle(v1)
        self.commit_staged()

        mime = self.root / "etc/xdg/mimeapps.list"
        st = mime.stat()
        os.utime(mime, ns=(st.st_atime_ns, st.st_mtime_ns + 9_000_000_000))

        self.stage_bundle(v1)
        writing, _ = self.commit_staged()
        self.assertEqual(writing, 0)
        self.assertFalse((self.root / "etc/xdg/mimeapps.list.cz-new").exists())

    def test_legacy_3_and_4_column_installed_files_and_known_stock_fallback(self):
        stock_modules = (REPO_ROOT / "overlays/rootfs/etc/initramfs-tools/modules").read_bytes()
        stock_gpsd = (REPO_ROOT / "overlays/rootfs/etc/default/gpsd").read_bytes()
        for rel, body in (
            ("etc/initramfs-tools/modules", stock_modules),
            ("etc/default/gpsd", b'DEVICES="/dev/ttyACM9"\n'),
            ("etc/default/zramswap", b"ALGO=zstd\nPERCENT=75\n"),
        ):
            p = self.root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(body)

        m_st = (self.root / "etc/initramfs-tools/modules").stat()
        g_st = (self.root / "etc/default/gpsd").stat()
        z_st = (self.root / "etc/default/zramswap").stat()
        old_zram_sha = sha256_bytes(b"ALGO=lz4\nPERCENT=50\n")
        (self.state / "installed.files").write_text(
            f"etc/initramfs-tools/modules\t{m_st.st_size}\t{m_st.st_mtime_ns}\n"
            f"etc/default/gpsd\t{g_st.st_size}\t{g_st.st_mtime_ns}\n"
            f"etc/default/zramswap\t{z_st.st_size}\t{z_st.st_mtime_ns}\t{old_zram_sha}\n",
            encoding="utf-8",
        )

        new_modules = stock_modules + b"# extra module\n"
        self.stage_bundle(
            {
                "etc/initramfs-tools/modules": (new_modules, 0o644),
                "etc/default/gpsd": (stock_gpsd, 0o644),
                "etc/default/zramswap": (b"ALGO=zstd\nPERCENT=100\n", 0o644),
            }
        )
        self.commit_staged()

        self.assertEqual((self.root / "etc/initramfs-tools/modules").read_bytes(), new_modules)
        self.assertFalse((self.root / "etc/initramfs-tools/modules.cz-new").exists())
        self.assertEqual((self.root / "etc/default/gpsd").read_bytes(), b'DEVICES="/dev/ttyACM9"\n')
        self.assertFalse((self.root / "etc/default/gpsd.cz-new").exists())
        self.assertEqual((self.root / "etc/default/zramswap").read_bytes(), b"ALGO=zstd\nPERCENT=75\n")
        self.assertEqual(
            (self.root / "etc/default/zramswap.cz-new").read_bytes(),
            b"ALGO=zstd\nPERCENT=100\n",
        )

    def test_never_prunes_user_modified_conffiles_runtime_state_or_cz_new_sidecars(self):
        v1 = {
            "etc/chromium.d/50-cz-lowram": (
                (REPO_ROOT / "overlays/rootfs/etc/chromium.d/50-cz-lowram").read_bytes(),
                0o644,
            ),
            "etc/default/gpsd": (
                (REPO_ROOT / "overlays/rootfs/etc/default/gpsd").read_bytes(),
                0o644,
            ),
            "etc/default/cz-board": (b"BOARD_MODE=v3\n", 0o644),
            "etc/default/cz-ui-mode": (b"UI_MODE=czctl\n", 0o644),
        }
        self.stage_bundle(v1)
        self.commit_staged()

        (self.root / "etc/chromium.d/50-cz-lowram").write_bytes(b'CHROMIUM_FLAGS="--custom"\n')
        (self.root / "etc/default/gpsd.cz-new").write_bytes(b"pending review\n")
        (self.root / "etc/default/cz-board").write_bytes(b"# my comment\nBOARD_MODE=v3\n")

        v2 = {
            "etc/chromium.d/zz-cz-lowram": (
                (REPO_ROOT / "overlays/rootfs/etc/chromium.d/50-cz-lowram").read_bytes(),
                0o644,
            ),
        }
        self.stage_bundle(v2)
        self.commit_staged()

        self.assertTrue((self.root / "etc/chromium.d/50-cz-lowram").exists())
        self.assertFalse((self.root / "etc/default/gpsd").exists(), "unmodified dropped conffile is pruned")
        self.assertTrue((self.root / "etc/default/gpsd.cz-new").exists())
        self.assertEqual((self.root / "etc/default/cz-board").read_bytes(), b"# my comment\nBOARD_MODE=v3\n")
        self.assertTrue((self.root / "etc/default/cz-ui-mode").exists())

    def test_chromium_does_not_read_the_new_default_next_to_an_edit(self):
        rel = "etc/chromium.d/50-cz-lowram"
        self.stage_bundle({rel: (b"export CHROMIUM_FLAGS=one\n", 0o644)})
        self.commit_staged()
        (self.root / rel).write_bytes(b"export CHROMIUM_FLAGS=mine\n")
        self.stage_bundle({rel: (b"export CHROMIUM_FLAGS=two\n", 0o644)})
        self.commit_staged()
        # The loop in Debian's /usr/bin/chromium.
        flags = subprocess.run(
            ["sh", "-c", 'for file in "$1"/*; do expr $file : ".*\\.dpkg" > /dev/null || . $file; done; echo $CHROMIUM_FLAGS',
             "sh", str(self.root / "etc/chromium.d")],
            capture_output=True, text=True, check=True,
        ).stdout.strip()
        self.assertEqual(flags, "mine")
        self.assertEqual(self.run_ota_bash("list_preserved_cz_new").strip(), f"/{rel}.dpkg.cz-new")

    def test_status_json_and_text_surface_preserved_cz_new_count(self):
        (self.root / "etc/default").mkdir(parents=True)
        (self.root / "etc/default/gpsd.cz-new").write_text("new\n", encoding="utf-8")
        (self.root / "etc/umtprd").mkdir(parents=True)
        (self.root / "etc/umtprd/umtprd.conf.cz-new").write_text("new\n", encoding="utf-8")

        env = {**os.environ, "CZ_OTA_ROOT": str(self.root)}
        json_out = subprocess.check_output(
            ["bash", str(CZ_OTA), "status", "--json"], env=env, text=True
        )
        data = json.loads(json_out)
        self.assertEqual(data["preserved_cz_new_count"], 2)
        self.assertEqual(
            data["preserved_cz_new"],
            ["/etc/default/gpsd.cz-new", "/etc/umtprd/umtprd.conf.cz-new"],
        )

        txt_out = subprocess.check_output(["bash", str(CZ_OTA), "status"], env=env, text=True)
        self.assertIn("Preserved Configs : 2 (*.cz-new pending review)", txt_out)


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
        known = self.table(CZ_OTA.read_text(encoding="utf-8"), "KNOWN_STOCK_SHA256")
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
        moved = re.search(r"^MOVED_FROM_ETC = set\(\((.*?)^\)\)", CZ_OTA.read_text(encoding="utf-8"), re.M | re.S)
        self.assertEqual(set(re.findall(r'"(etc/\S+)"', moved.group(1))), {*retired, *desktop})
        ctl = (REPO_ROOT / "scripts/cz-desktop-ctl").read_text(encoding="utf-8")
        for rel in ("etc/czctl/ov-config.yaml", "etc/czctl/tealdeer/config.toml", *desktop):
            for digest in {**retired, **desktop}[rel]:
                self.assertIn(digest, ctl, rel)


class FailedSetupTests(unittest.TestCase):
    def test_a_failed_setup_step_rolls_the_update_back(self):
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            for d in ("staging", "run", "tools"):
                (base / d).mkdir()
            (base / "staging/FILELIST.txt").write_text("etc/x\n")
            hook = base / "tools/postinstall.sh"
            hook.write_text("#!/bin/sh\nexit 1\n")
            hook.chmod(0o755)
            body = extract_function(CZ_OTA, "roll_back_failed_update") + extract_function(CZ_OTA, "commit_staged_internal")
            body = body.replace("/usr/share/czctl/ota-tools", str(base / "tools")).replace("/run/cz-ota", f"{base}/run/cz-ota")
            script = (
                "set -euo pipefail\n"
                f'STAGING_DIR="{base}/staging"\nSTATE_DIR="{base}"\nINSTALLED_FILES="{base}/installed.files"\n'
                f'log() {{ echo "$*" >> "{base}/log"; }}\n'
                'systemctl() { log "systemctl $*"; }\nprune_obsolete_files() { :; }\natomic_install_tree() { log install; }\n'
                "record_installed_files() { :; }\nrestore_rollback_files() { log restore; }\n" + body + "commit_staged_internal\n"
            )
            res = subprocess.run(["bash", "-c", script], capture_output=True, text=True)
            self.assertEqual(res.returncode, 1, res.stderr)
            self.assertIn("auto-rolling back", res.stderr)
            self.assertEqual((base / "run/cz-ota-commit.status").read_text(), "rolled_back setup\n")
            self.assertTrue((base / "run/cz-ota-commit.done").exists())
            self.assertEqual(
                (base / "log").read_text().splitlines(),
                ["systemctl is-active --quiet czctl.service", "install", "restore", "systemctl restart czctl.service"],
            )

    def test_a_terminal_update_says_why_it_failed(self):
        source = CZ_OTA.read_text(encoding="utf-8")
        start = source.index('    run_ota_commit_unit "cz-ota-commit"')
        report = source[start:source.index("    local cz_new_count=0", start)]
        body = extract_function(CZ_OTA, "run_ota_commit_unit") + "apply() {\n" + report + "}\n"
        for status, message in (
            ("rolled_back setup", "Update setup failed and rolled back to v1"),
            ("rolled_back health", "Update failed health check and rolled back to v1"),
            ("", "The update did not finish"),
        ):
            with self.subTest(status=status), tempfile.TemporaryDirectory() as td:
                script = (
                    "set -euo pipefail\nCUR_VERSION=v1\nfrom_ui=0\nwait_ota_units_idle() { :; }\n"
                    f'systemd-run() {{ [[ -z "{status}" ]] || echo "{status}" > "{td}/cz-ota-commit.status"; return 1; }}\n'
                    + body.replace("/run/cz-ota", f"{td}/cz-ota") + "apply\n"
                )
                res = subprocess.run(["bash", "-c", script], capture_output=True, text=True)
                self.assertEqual(res.returncode, 1)
                self.assertIn(message, res.stderr)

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
