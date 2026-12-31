#!/usr/bin/env python3
"""Transaction, rollback coverage, metadata-only repair, and reload-gating tests for cz-ota."""

import os
import re
import stat
import subprocess
import tarfile
import unittest
from pathlib import Path

if __package__:
    from .ota_device import Device, sha256
else:
    from ota_device import Device, sha256

REPO_ROOT = Path(__file__).resolve().parents[2]
BUILD_OTA = REPO_ROOT / "scripts/build-ota-bundle.sh"
BOOT_LAYOUT = REPO_ROOT / "overlays/rootfs/usr/lib/czctl/boot-layout.sh"


def extract_powerfail_script() -> str:
    text = BUILD_OTA.read_text(encoding="utf-8")
    match = re.search(
        r"cat > \"\$PAYLOAD/usr/share/czctl/ota-tools/update-powerfail-kmod\.sh\" <<'PFSCRIPT'\n(.*?)\nPFSCRIPT",
        text,
        re.S,
    )
    assert match, "update-powerfail-kmod.sh heredoc not found"
    return match.group(1) + "\n"


def one_line(text: str, prefix: str) -> str:
    matches = [ln for ln in text.splitlines() if ln.startswith(prefix)]
    assert len(matches) == 1, (prefix, matches)
    return matches[0] + "\n"


def extract_function(text: str, name: str) -> str:
    match = re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", text, re.M | re.S)
    assert match, f"{name} not found"
    return match.group(0)


class OtaTransactionTests(unittest.TestCase):
    def setUp(self):
        self.device = Device(self)
        self.root = self.device.root
        self.state = self.device.state

    def test_full_extraction_over_half_changed_never_rewrites_unchanged_or_loses_rollback(self):
        base_files = {
            **{f"usr/bin/keep{i}": (f"keep-{i}\n".encode(), 0o755) for i in range(4)},
            **{f"usr/bin/chg{i}": (f"old-{i}\n".encode(), 0o755) for i in range(4)},
            "usr/bin/obsolete": (b"retire-me\n", 0o755),
            "etc/udev/rules.d/99-custom.rules": (b"# stock rule\n", 0o644),
            "etc/default/gpsd": (
                (REPO_ROOT / "overlays/rootfs/etc/default/gpsd").read_bytes(),
                0o644,
            ),
            "etc/cz-release": b'CZ_VERSION="v1.0"\nCZ_BUILD_NUM="100"\nCZ_COMMIT="1111111"\n',
        }
        base_links = {"usr/bin/chg-link": "keep0"}
        self.device.install(base_files, base_links)

        self.device.write("etc/default/gpsd", b'DEVICES="/dev/ttyAMA1"\n')
        self.device.write("etc/udev/rules.d/99-custom.rules", b"# user edited rule\n")
        before = self.device.snapshot()

        keep_stats = {}
        for i in range(4):
            st = (self.root / f"usr/bin/keep{i}").lstat()
            keep_stats[i] = (st.st_dev, st.st_ino, st.st_mtime_ns)

        self.device.program(
            "systemd-run",
            """for last; do :; done
if [ "$last" = "_commit-staged" ] && [ -d "$CZ_OTA_ROOT/var/lib/cz-ota/staging" ]; then
    mkdir -p "$CZ_OTA_ROOT/var/lib/cz-ota/staging/usr/bin"
    printf 'rogue\\n' > "$CZ_OTA_ROOT/var/lib/cz-ota/staging/usr/bin/unlisted-rogue"
    chmod 755 "$CZ_OTA_ROOT/var/lib/cz-ota/staging/usr/bin/unlisted-rogue"
fi
exec "$CZ_OTA" "$last" """,
        )

        next_files = {
            **{f"usr/bin/keep{i}": (f"keep-{i}\n".encode(), 0o755) for i in range(4)},
            **{f"usr/bin/chg{i}": (f"new-{i}\n".encode(), 0o755) for i in range(4)},
            "usr/bin/brand-new": (b"added-bin\n", 0o755),
            "etc/default/gpsd": (b'DEVICES="/dev/ttyS0"\n# v2 default\n', 0o644),
            "etc/cz-release": b'CZ_VERSION="v2.0"\nCZ_BUILD_NUM="200"\nCZ_COMMIT="2222222"\n',
        }
        next_links = {"usr/bin/chg-link": "keep1"}

        changed, total = self.device.install(next_files, next_links)
        self.assertEqual((changed, total), (8, 12))
        self.assertFalse((self.root / "usr/bin/unlisted-rogue").exists())

        for i in range(4):
            st = (self.root / f"usr/bin/keep{i}").lstat()
            self.assertEqual(
                (st.st_dev, st.st_ino, st.st_mtime_ns),
                keep_stats[i],
                f"unchanged file keep{i} was rewritten during >= 50% full extraction",
            )

        plan_text = (self.state / "rollback/mutation.plan").read_text(encoding="utf-8")
        for action in ("KEEP", "ADD", "REPLACE", "INSTALL_BESIDE", "RETIRE", "RETIRE_AND_SAVE"):
            self.assertIn(f"\n{action}\t", plan_text)

        present, added = self.device.backup()
        for i in range(4):
            self.assertNotIn(f"usr/bin/keep{i}", present)
        self.assertIn("usr/bin/obsolete", present)
        self.assertIn("etc/udev/rules.d/99-custom.rules", present)
        self.assertIn("usr/bin/brand-new", added)
        self.assertIn("etc/default/gpsd.cz-new", added)
        self.assertTrue((self.root / "etc/udev/rules.d/99-custom.rules.cz-save").is_file())

        self.device.ok("rollback")
        self.assertEqual(self.device.snapshot(), before)

        dash_bundle = self.device.base / "dash-link.tar.gz"
        dash_file_body = b"real-target\n"
        dash_fh = (
            f"f\t0755\t{sha256(dash_file_body)}\tusr/bin/keep0\n"
            f"l\t-\t{sha256(b'keep0')}\tusr/bin/chg-link\n"
        ).encode()
        dash_fl = b"usr/bin/keep0\nusr/bin/chg-link\n"
        with tarfile.open(dash_bundle, "w:gz") as tf:
            for mname, mbody, mmode, mlink in (
                ("./FILEHASH.txt", dash_fh, 0o644, None),
                ("./FILELIST.txt", dash_fl, 0o644, None),
                ("./usr/bin/keep0", dash_file_body, 0o755, None),
                ("./usr/bin/chg-link", b"", 0o777, "keep0"),
            ):
                ti = tarfile.TarInfo(mname)
                ti.size, ti.mode = len(mbody), mmode
                if mlink is not None:
                    ti.type, ti.linkname = tarfile.SYMTYPE, mlink
                tf.addfile(ti, __import__("io").BytesIO(mbody))
        self.device.ok("install", str(dash_bundle), "--allow-unsigned")
        self.assertEqual(os.readlink(self.root / "usr/bin/chg-link"), "keep0")

    def test_same_size_timestamp_restored_edit_and_metadata_only_repair_with_rollback(self):
        files = {
            "usr/bin/tool0": (b"tool-00\n", 0o755),
            "usr/bin/tool1": (b"tool-01\n", 0o755),
            "etc/cz-release": b'CZ_VERSION="v1.0"\nCZ_BUILD_NUM="100"\n',
        }
        self.device.install(files)

        p0 = self.root / "usr/bin/tool0"
        st0 = p0.lstat()
        p0.write_bytes(b"TAMPER!\n")
        os.utime(p0, ns=(st0.st_atime_ns, st0.st_mtime_ns))
        self.assertEqual((p0.lstat().st_size, p0.lstat().st_mtime_ns), (st0.st_size, st0.st_mtime_ns))

        changed, _ = self.device.install(files)
        self.assertEqual(changed, 1)
        self.assertEqual(p0.read_bytes(), b"tool-00\n")
        self.assertEqual(self.device.backup(), (["usr/bin/tool0"], []))
        self.device.ok("rollback")
        self.assertEqual(p0.read_bytes(), b"TAMPER!\n")
        self.device.install(files)

        p1 = self.root / "usr/bin/tool1"
        st1 = p1.lstat()
        egid = os.getegid()
        alt_gids = [g for g in os.getgroups() if g != egid]
        drifted_gid = egid
        if alt_gids:
            try:
                os.chown(p1, -1, alt_gids[0])
                drifted_gid = alt_gids[0]
            except PermissionError:
                drifted_gid = egid
        p1.chmod(0o700)
        os.utime(p1, ns=(st1.st_atime_ns, st1.st_mtime_ns))

        changed, _ = self.device.install(files)
        self.assertEqual(changed, 1)
        self.assertEqual(self.device.backup(), ([], []))

        plan_text = (self.state / "rollback/mutation.plan").read_text(encoding="utf-8")
        self.assertIn("METADATA_ONLY\tRESTORE_METADATA\tusr/bin/tool1\t", plan_text)

        repaired = p1.lstat()
        self.assertEqual(repaired.st_ino, st1.st_ino, "METADATA_ONLY should not replace the inode")
        self.assertEqual(stat.S_IMODE(repaired.st_mode), 0o755)
        self.assertEqual(repaired.st_gid, egid)

        self.device.ok("rollback")
        rolled = p1.lstat()
        self.assertEqual(stat.S_IMODE(rolled.st_mode), 0o700)
        self.assertEqual(rolled.st_gid, drifted_gid)

    def test_a_program_becomes_a_link_and_a_rollback_brings_it_back(self):
        old = {
            "usr/bin/cz-deck": (b"deck 1\n", 0o755),
            "usr/bin/kali-usb-deck": (b"\x7fELF usb deck\n" * 5000, 0o755),
            "etc/cz-release": b'CZ_VERSION="v1.0"\nCZ_BUILD_NUM="100"\n',
        }
        new = {
            "usr/bin/cz-deck": (b"deck 2\n", 0o755),
            "etc/cz-release": b'CZ_VERSION="v1.1"\nCZ_BUILD_NUM="101"\n',
        }
        for full in (False, True):
            with self.subTest(full=full):
                self.device.install(old, full=full)
                before = self.device.snapshot()
                deck, usb = (self.root / "usr/bin" / name for name in ("cz-deck", "kali-usb-deck"))
                self.assertFalse(usb.is_symlink())

                self.device.install(new, {"usr/bin/kali-usb-deck": "cz-deck"}, full=full)
                self.assertEqual(os.readlink(usb), "cz-deck")
                self.assertEqual((deck.read_bytes(), usb.read_bytes()), (b"deck 2\n", b"deck 2\n"))
                self.assertFalse(deck.is_symlink())

                self.device.ok("rollback")
                self.assertEqual(self.device.snapshot(), before)
                self.assertTrue(stat.S_ISREG(usb.lstat().st_mode))
                self.assertEqual(stat.S_IMODE(usb.lstat().st_mode), 0o755)

    def test_nofollow_rejects_symlinked_parent_and_plan_to_commit_toctou_swap(self):
        files = {
            "usr/share/sub/data.txt": (b"safe-v1\n", 0o644),
            "usr/bin/tool": (b"v1\n", 0o755),
            "etc/cz-release": b'CZ_VERSION="v1"\nCZ_BUILD_NUM="100"\n',
        }
        self.device.install(files)

        outside = self.device.base / "outside"
        outside.mkdir()
        (outside / "data.txt").write_bytes(b"host-secret\n")
        sub = self.root / "usr/share/sub"
        (sub / "data.txt").unlink()
        sub.rmdir()
        sub.symlink_to(outside)

        bundle = self.device.bundle({**files, "usr/share/sub/data.txt": (b"clobber\n", 0o644)})
        done = self.device.run("install", str(bundle), "--allow-unsigned")
        self.assertEqual(done.returncode, 1)
        self.assertIn("Too many levels of symbolic links", done.stderr)
        self.assertEqual((outside / "data.txt").read_bytes(), b"host-secret\n")

        sub.unlink()
        sub.mkdir()
        (sub / "data.txt").write_bytes(b"safe-v1\n")
        self.device.install(files)
        before = self.device.snapshot()

        victim = self.root / "etc/victim"
        victim.write_bytes(b"keep-me\n")
        before = self.device.snapshot()

        self.device.program(
            "systemd-run",
            """for last; do :; done
if [ "$last" = "_commit-staged" ]; then
    rm -f "$CZ_OTA_ROOT/usr/bin/tool"
    ln -s ../../etc/victim "$CZ_OTA_ROOT/usr/bin/tool"
fi
exec "$CZ_OTA" "$last" """,
        )
        bundle2 = self.device.bundle({**files, "usr/bin/tool": (b"v2\n", 0o755)})
        done2 = self.device.run("install", str(bundle2), "--allow-unsigned")
        self.assertEqual(done2.returncode, 1)
        self.assertIn("destination changed between plan and commit; auto-rolling back!", done2.stderr)
        self.assertEqual(victim.read_bytes(), b"keep-me\n")
        self.assertEqual(self.device.snapshot(), before)

    def test_interrupted_backup_staging_and_v014_v015_legacy_rollback_layouts(self):
        v1 = {
            "usr/bin/app": (b"v1\n", 0o755),
            "etc/cz-release": b'CZ_VERSION="v0.15.0"\nCZ_BUILD_NUM="150"\nCZ_COMMIT="1501501"\n',
        }
        v2 = {
            "usr/bin/app": (b"v2\n", 0o755),
            "usr/bin/v2-only": (b"extra\n", 0o755),
            "etc/cz-release": b'CZ_VERSION="v0.16.0"\nCZ_BUILD_NUM="160"\nCZ_COMMIT="1601601"\n',
        }
        self.device.install(v1)
        v1_snap = self.device.snapshot()
        self.device.install(v2)

        stale_stage = self.state / "rollback.stage"
        stale_stage.mkdir(parents=True)
        (stale_stage / "prev.cz-release").write_text('CZ_VERSION="v-corrupt"\nCZ_BUILD_NUM="999"\n')

        bad_v3 = self.device.base / "broken-v3.tar.gz"
        good_v3 = self.device.bundle(
            {
                "usr/bin/app": (os.urandom(120_000), 0o755),
                "etc/cz-release": b'CZ_VERSION="v0.17.0"\nCZ_BUILD_NUM="170"\n',
            }
        )
        bad_v3.write_bytes(good_v3.read_bytes()[:60_000])
        self.assertEqual(self.device.run("install", str(bad_v3), "--allow-unsigned").returncode, 1)
        self.assertEqual(self.device.status()["rollback_version"], "v0.15.0")

        for sidecar in ("mutation.plan", "NEWLY_ADDED.list", "masked-units.list", "changed-paths.list"):
            (self.state / "rollback" / sidecar).unlink(missing_ok=True)
        self.device.ok("rollback")
        self.assertEqual(self.device.snapshot(), v1_snap)

        self.device.install(v2)
        rb_dir = self.state / "rollback"
        for name in ("prev.tar.gz", "prev.cz-release", "prev.installed.list"):
            src = rb_dir / name
            if src.is_file():
                src.rename(self.state / name)
        for p in list(rb_dir.iterdir()):
            if p.is_file():
                p.unlink()
        rb_dir.rmdir()

        self.assertEqual(self.device.status()["rollback_version"], "v0.15.0")
        self.device.ok("rollback")
        self.assertEqual(self.device.snapshot(), v1_snap)
        self.assertFalse((self.state / "prev.tar.gz").exists())

    def test_powerfail_suo_same_abi_rollback_v015_compat_compile_guard_and_cross_abi(self):
        kver = "6.18.39+rpt-rpi-v8"
        other_kver = "6.18.99+rpt-rpi-v8"
        pf_script = extract_powerfail_script()
        boot_lib = BOOT_LAYOUT.read_bytes()

        self.device.write("boot/firmware/kali-dualboot.state", b"DUALBOOT=1\n")
        self.device.write("boot/firmware/config.kali.txt", b"[all]\nos_prefix=kali/\n")
        self.device.write("boot/firmware/config.stock.txt", b"[all]\ndtparam=audio=on\n")
        self.device.write("boot/firmware/config.txt", b"[all]\ndtparam=audio=on\n")
        self.device.write("boot/firmware/overlays/README", b"stock overlays readme\n")
        self.device.write("boot/firmware/overlays/overlay_map.dtb", b"stock overlay map\n")
        self.device.write("boot/firmware/overlays/cardputerzero-v5-overlay.dtbo", b"STOCK_DTBO")
        self.device.write("boot/firmware/kali/overlays/cardputerzero-v5-overlay.dtbo", b"OLD_KALI_DTBO")

        self.device.program(
            "modinfo",
            """field="$2"; file="$3"
case "$field" in
  vermagic)
    abi="$(basename "$(dirname "$file")")"
    echo "$abi SMP preempt mod_unload aarch64" ;;
  version) echo "2" ;;
esac""",
        )

        old_src = b'MODULE_VERSION("1");\n/* old powerfail */\n'
        new_src = b'MODULE_VERSION("2");\n/* new powerfail */\n'
        old_dts = b"/dts-v1/;\n/ { debounce-ms = <500>; };\n"

        v1 = {
            "usr/lib/czctl/boot-layout.sh": (boot_lib, 0o644),
            "etc/cz-release": f'CZ_VERSION="v0.15.0"\nCZ_BUILD_NUM="150"\nCZ_KERNEL_ABI="{kver}"\n'.encode(),
            "usr/bin/app": (b"v1\n", 0o755),
        }
        self.device.install(v1, CZ_OTA_KERNEL_ABI=kver)
        self.device.write(f"usr/lib/modules/{kver}/extra/powerfail_suo.ko", b"OLD_KO")
        self.device.write("var/lib/cz-ota/powerfail_suo.sha256", f"{sha256(old_src)}:{kver}\n".encode())
        self.device.write(
            "usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/powerfail_suo.c", old_src
        )
        self.device.write(
            "usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/cardputerzero-v5-overlay.dts",
            old_dts,
        )
        v1_snap = self.device.snapshot()

        postinstall = (
            b"#!/usr/bin/env bash\nset -euo pipefail\n"
            b'"$CZ_OTA_ROOT/usr/share/czctl/ota-tools/update-powerfail-kmod.sh" --fast-or-bg\n'
        )
        v2_same_abi = {
            "usr/lib/czctl/boot-layout.sh": (boot_lib, 0o644),
            "etc/cz-release": f'CZ_VERSION="v0.16.0"\nCZ_BUILD_NUM="160"\nCZ_KERNEL_ABI="{kver}"\n'.encode(),
            "usr/bin/app": (b"v2\n", 0o755),
            "usr/share/czctl/ota-tools/powerfail_suo.c": (new_src, 0o644),
            f"usr/share/czctl/ota-tools/kmod/{kver}/powerfail_suo.ko": (b"NEW_KO", 0o644),
            "usr/share/czctl/ota-tools/kmod/cardputerzero-v5-overlay.dtbo": (b"NEW_KALI_DTBO", 0o644),
            "usr/share/czctl/ota-tools/update-powerfail-kmod.sh": (pf_script.encode(), 0o755),
            "usr/share/czctl/ota-tools/postinstall.sh": (postinstall, 0o755),
        }

        self.device.log()
        self.device.install(v2_same_abi, CZ_OTA_KERNEL_ABI=kver)
        install_log = self.device.log()

        self.assertEqual(self.device.read(f"usr/lib/modules/{kver}/extra/powerfail_suo.ko"), b"NEW_KO")
        self.assertEqual(
            self.device.read("boot/firmware/kali/overlays/cardputerzero-v5-overlay.dtbo"),
            b"NEW_KALI_DTBO",
        )
        self.assertTrue((self.root / "boot/firmware/kali/overlays/README").is_file())
        self.assertTrue((self.root / "boot/firmware/kali/overlays/overlay_map.dtb").is_file())
        self.assertEqual(
            self.device.read("boot/firmware/overlays/cardputerzero-v5-overlay.dtbo"),
            b"STOCK_DTBO",
        )
        self.assertIn(
            b"debounce-ms = <150>;",
            self.device.read(
                "usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/cardputerzero-v5-overlay.dts"
            ),
        )
        self.assertEqual(install_log.count(f"depmod -a {kver}"), 1, install_log)
        new_rel_sha = sha256(v2_same_abi["etc/cz-release"])
        new_src_sha = sha256(new_src)

        self.device.ok("rollback", CZ_OTA_KERNEL_ABI=kver)
        rb_log = self.device.log()
        self.assertIn(f"depmod -a {kver}", rb_log)
        self.assertEqual(self.device.read(f"usr/lib/modules/{kver}/extra/powerfail_suo.ko"), b"OLD_KO")
        self.assertEqual(
            self.device.read("boot/firmware/kali/overlays/cardputerzero-v5-overlay.dtbo"),
            b"OLD_KALI_DTBO",
        )
        self.assertEqual(
            self.device.read(
                "usr/src/m5stack-linux-dtoverlays/modules/CardputerZero/cardputerzero-v5-overlay.dts"
            ),
            old_dts,
        )
        for rel, val in v1_snap.items():
            if not rel.startswith("boot/firmware/kali/overlays/"):
                self.assertEqual(self.device.snapshot().get(rel), val, rel)

        (self.root / f"usr/lib/modules/{kver}/build").mkdir(parents=True, exist_ok=True)
        self.device.write("usr/share/czctl/ota-tools/powerfail_suo.c", new_src)
        self.device.write("usr/share/czctl/ota-tools/update-powerfail-kmod.sh", pf_script.encode(), 0o755)
        self.device.program(
            "make",
            """for arg; do
  case "$arg" in M=*) printf 'BG_CLOBBER' > "${arg#M=}/powerfail_suo.ko" ;; esac
done""",
        )
        bg = subprocess.run(
            [
                str(self.root / "usr/share/czctl/ota-tools/update-powerfail-kmod.sh"),
                "--compile",
                new_src_sha,
                new_rel_sha,
            ],
            env={**self.device.env, "CZ_OTA_KERNEL_ABI": kver},
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertEqual(bg.returncode, 0)
        self.assertEqual(self.device.read(f"usr/lib/modules/{kver}/extra/powerfail_suo.ko"), b"OLD_KO")

        self.device.program(
            "systemd-run",
            """for last; do :; done
if [ "$last" = "_commit-staged" ]; then
    rm -rf "$CZ_OTA_ROOT/var/lib/cz-ota/rollback/powerfail"
fi
exec "$CZ_OTA" "$last" """,
        )
        self.device.install(v2_same_abi, CZ_OTA_KERNEL_ABI=kver)
        self.assertTrue((self.state / "rollback/powerfail/manifest.tsv").is_file())
        self.assertEqual(self.device.read(f"usr/lib/modules/{kver}/extra/powerfail_suo.ko"), b"NEW_KO")
        self.device.ok("rollback", CZ_OTA_KERNEL_ABI=kver)
        self.assertEqual(self.device.read(f"usr/lib/modules/{kver}/extra/powerfail_suo.ko"), b"OLD_KO")

        (self.root / f"usr/lib/modules/{other_kver}/extra").mkdir(parents=True, exist_ok=True)
        v3_cross_abi = {
            "usr/lib/czctl/boot-layout.sh": (boot_lib, 0o644),
            "etc/cz-release": f'CZ_VERSION="v0.17.0"\nCZ_BUILD_NUM="170"\nCZ_KERNEL_ABI="{other_kver}"\n'.encode(),
            "usr/bin/app": (b"v3\n", 0o755),
            "usr/share/czctl/ota-tools/powerfail_suo.c": (new_src, 0o644),
            f"usr/share/czctl/ota-tools/kmod/{other_kver}/powerfail_suo.ko": (b"FUTURE_KO", 0o644),
            "usr/share/czctl/ota-tools/update-powerfail-kmod.sh": (pf_script.encode(), 0o755),
            "usr/share/czctl/ota-tools/postinstall.sh": (postinstall, 0o755),
        }
        self.device.install(v3_cross_abi, CZ_OTA_KERNEL_ABI=kver)
        self.assertEqual(self.device.read(f"usr/lib/modules/{kver}/extra/powerfail_suo.ko"), b"OLD_KO")
        self.assertEqual(
            self.device.read(f"usr/lib/modules/{other_kver}/extra/powerfail_suo.ko"),
            b"FUTURE_KO",
        )
        self.device.ok("rollback", CZ_OTA_KERNEL_ABI=kver)
        self.assertEqual(self.device.read(f"usr/lib/modules/{kver}/extra/powerfail_suo.ko"), b"OLD_KO")
        self.assertFalse((self.root / f"usr/lib/modules/{other_kver}/extra/powerfail_suo.ko").exists())

    def test_zero_full_archive_rescans_stage_timings_and_change_aware_single_reloads(self):
        ota_text = BUILD_OTA.read_text(encoding="utf-8")
        snippet = (
            "set -euo pipefail\n"
            + one_line(ota_text, "ROLLBACK_TAR=")
            + one_line(ota_text, "UPDATE_ADDED=")
            + ota_text[
                ota_text.index('if [[ -f "${ROLLBACK_TAR%/*}/changed-paths.list" ]]; then') : ota_text.index(
                    "\nrestore_masked_units\n"
                )
                + len("\nrestore_masked_units\n")
            ]
        )

        kver = "6.18.39+rpt-rpi-v8"
        (self.root / "etc/systemd/system").mkdir(parents=True, exist_ok=True)
        (self.root / "etc/systemd/system/masked.service").symlink_to("/dev/null")

        post = (
            "#!/usr/bin/env bash\n"
            + snippet
            + 'install -d -m 755 "$CZ_OTA_ROOT/var/lib/cz-ota"\n'
            + 'if (( UNITS_CHANGED )); then systemctl daemon-reload; echo DAEMON_RELOADED=1 >> "$CZ_OTA_ROOT/var/lib/cz-ota/postinstall.reloads"; fi\n'
            + 'if (( UDEV_CHANGED )); then echo UDEV_CHANGED=1 >> "$CZ_OTA_ROOT/var/lib/cz-ota/postinstall.reloads"; fi\n'
        )
        base = {
            "usr/bin/tool": (b"v1\n", 0o755),
            "usr/share/czctl/ota-tools/postinstall.sh": (post.encode(), 0o755),
            "etc/cz-release": b'CZ_VERSION="v1"\nCZ_BUILD_NUM="100"\n',
        }
        bundle1 = self.device.bundle(base)
        done1 = self.device.run("install", str(bundle1), "--allow-unsigned")
        self.assertEqual(done1.returncode, 0, done1.stderr)

        stages = re.findall(r"^\[timing\] (\w+) \d+ ms$", done1.stderr, re.M)
        self.assertEqual(
            stages,
            ["verify", "plan", "extract", "backup", "install", "postinstall", "reload", "health"],
        )
        self.assertNotIn("[timing]", done1.stdout)

        self.device.log()
        tar_calls = self.device.base / "tar.calls"
        real_tar = "/usr/bin/tar" if Path("/usr/bin/tar").exists() else "/bin/tar"
        post_counted = f'#!/usr/bin/env bash\ntar() {{ echo "tar $*" >> "{tar_calls}"; "{real_tar}" "$@"; }}\n' + post
        self.device.write("usr/share/czctl/ota-tools/postinstall.sh", post_counted.encode(), 0o755)
        self.device.install({**base, "usr/share/czctl/ota-tools/postinstall.sh": (post_counted.encode(), 0o755)})
        self.device.log()
        tar_calls.unlink(missing_ok=True)

        self.device.install(
            {
                **base,
                "usr/bin/tool": (b"v2-binary-only\n", 0o755),
                "usr/share/czctl/ota-tools/postinstall.sh": (post_counted.encode(), 0o755),
            }
        )
        log_bin_only = self.device.log()
        self.assertFalse(tar_calls.exists(), "postinstall should not call tar when plain sidecars exist")
        self.assertFalse([ln for ln in log_bin_only if ln.startswith("depmod")], log_bin_only)
        self.assertFalse([ln for ln in log_bin_only if ln.startswith("udevadm")], log_bin_only)
        self.assertNotIn("systemctl daemon-reload", log_bin_only)

        self.device.install(
            {
                **base,
                "usr/bin/tool": (b"v3\n", 0o755),
                "usr/share/czctl/ota-tools/postinstall.sh": (post_counted.encode(), 0o755),
                "etc/systemd/system/cz-extra.service": (b"[Service]\nExecStart=/bin/true\n", 0o644),
                "etc/udev/rules.d/80-test.rules": (b"# rule\n", 0o644),
                f"usr/lib/modules/{kver}/extra/test_mod.ko": (b"ko\n", 0o644),
            }
        )
        log_all = self.device.log()
        self.assertEqual(log_all.count("systemctl daemon-reload"), 1, log_all)
        self.assertEqual(log_all.count("udevadm control --reload-rules"), 1, log_all)
        self.assertEqual(log_all.count(f"depmod -a {kver}"), 1, log_all)
        self.assertFalse([ln for ln in log_all if "subsystem-match=usb" in ln], log_all)

        for sidecar in ("NEWLY_ADDED.list", "masked-units.list", "changed-paths.list"):
            (self.state / "rollback" / sidecar).unlink(missing_ok=True)
        rb_tar = self.state / "rollback/prev.tar.gz"
        big_blob = self.device.base / "big.bin"
        big_blob.write_bytes(os.urandom(512_000))
        with tarfile.open(rb_tar, "w:gz") as tf:
            for mname, body in (
                ("FILELIST.present", b"usr/bin/big.bin\n"),
                ("NEWLY_ADDED.list", b"usr/bin/newly-added\n"),
                ("ADDED.files", b""),
            ):
                ti = tarfile.TarInfo(mname)
                ti.size = len(body)
                tf.addfile(ti, __import__("io").BytesIO(body))
            tf.add(big_blob, "usr/bin/big.bin")
        raw_gz = bytearray(rb_tar.read_bytes())
        # Corrupt the tail of the archive so a full decompression would fail while --occurrence=1 succeeds.
        for idx in range(len(raw_gz) - 4096, len(raw_gz) - 16):
            raw_gz[idx] ^= 0xFF
        rb_tar.write_bytes(bytes(raw_gz))

        res = subprocess.run(
            ["bash", "-c", snippet + 'printf "ADDED=%s\\n" "$UPDATE_ADDED"'],
            env=self.device.env,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("ADDED=usr/bin/newly-added", res.stdout)
        self.assertEqual(os.readlink(self.root / "etc/systemd/system/masked.service"), "/dev/null")


if __name__ == "__main__":
    unittest.main()
