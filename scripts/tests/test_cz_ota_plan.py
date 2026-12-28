#!/usr/bin/env python3
"""Tests for cz-ota's incremental install: plan_staged_update decides which files an
update writes, and record_installed_files keeps what the next update compares against.
A file wrongly judged unchanged is a file left old on the device, so every way a file
can change is checked to be written.

The two functions are read out of scripts/cz-ota and run by bash against a scratch
tree, through CZ_OTA_ROOT. Run: python3 -m unittest discover -s scripts/tests
"""

import hashlib
import os
import re
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

CZ_OTA = Path(__file__).resolve().parent.parent / "cz-ota"


def function(name: str) -> str:
    """The bash source of one top-level function of cz-ota."""
    text = CZ_OTA.read_text(encoding="utf-8")
    m = re.search(rf"^{name}\(\) {{\n.*?^}}\n", text, re.M | re.S)
    assert m, f"{name} not found in {CZ_OTA}"
    return m.group(0)


FUNCTIONS = (
    function("conffile_policy_py")
    + function("list_preserved_cz_new")
    + function("prune_obsolete_files")
    + function("atomic_install_tree")
    + function("plan_staged_update")
    + function("record_installed_files")
)


class Plan(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        base = Path(self.tmp.name)
        self.root = base / "root"
        self.staging = base / "staging"
        self.state = base / "state"
        for d in (self.root, self.staging, self.state):
            d.mkdir()
        self.bundle: dict[str, tuple[str, bytes | str, int]] = {}

    def tearDown(self):
        self.tmp.cleanup()

    # A bundle: rel -> ("f", contents, mode) or ("l", target, 0). Written to staging as
    # FILELIST.txt and FILEHASH.txt the way build-ota-bundle.sh writes them.
    def stage(self, bundle=None, with_hashes=True):
        bundle = self.bundle if bundle is None else bundle
        rels = sorted(bundle, key=lambda rel: (bundle[rel][0] == "l", rel))
        (self.staging / "FILELIST.txt").write_text("".join(r + "\n" for r in rels))
        hashes = self.staging / "FILEHASH.txt"
        if not with_hashes:
            hashes.unlink(missing_ok=True)
            return
        lines = []
        for rel in rels:
            kind, body, mode = bundle[rel]
            if kind == "l":
                lines.append(f"l\t-\t{hashlib.sha256(body.encode()).hexdigest()}\t{rel}\n")
            else:
                lines.append(f"f\t{mode:04o}\t{hashlib.sha256(body).hexdigest()}\t{rel}\n")
        hashes.write_text("".join(lines))

    # Put the bundle's files on the device tree, as an install does.
    def install(self, bundle=None):
        bundle = self.bundle if bundle is None else bundle
        for rel, (kind, body, mode) in bundle.items():
            p = self.root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            if p.is_symlink() or p.exists():
                p.unlink()
            if kind == "l":
                p.symlink_to(body)
            else:
                p.write_bytes(body)
                p.chmod(mode)
        (self.state / "installed.list").write_text("".join(r + "\n" for r in sorted(bundle)))

    def run_bash(self, call: str, full: bool = False) -> str:
        env = dict(os.environ, CZ_OTA_ROOT=str(self.root), CZ_OTA_FULL="1" if full else "0")
        script = (
            "set -euo pipefail\n"
            f'STAGING_DIR="{self.staging}"\nSTATE_DIR="{self.state}"\n'
            f'PLAN_DIR="{self.state}/plan"\nINSTALLED_FILES="{self.state}/installed.files"\n'
            f'SAVED_LIST="{self.state}/saved-configs.list"\n'
            + FUNCTIONS
            + call
            + "\n"
        )
        return subprocess.run(
            ["bash", "-c", script], env=env, check=True, capture_output=True, text=True
        ).stdout

    def plan(self, full=False):
        """(files to write, files in bundle, extract list, present list, added list)"""
        out = self.run_bash("plan_staged_update", full=full).split()
        plan_dir = self.state / "plan"
        read = lambda n: (plan_dir / n).read_text().split()
        return int(out[0]), int(out[1]), read("extract.list"), read("present.list"), read(
            "added.list"
        )

    def record(self):
        self.run_bash("record_installed_files")

    def a_release(self, n=6):
        self.bundle = {f"usr/bin/tool{i}": ("f", f"tool {i}\n".encode(), 0o755) for i in range(n)}
        self.bundle["etc/cz-release"] = ("f", b"CZ_VERSION=1\n", 0o644)
        self.bundle["etc/link"] = ("l", "/usr/bin/tool0", 0)

    def installed_and_recorded(self):
        self.a_release()
        self.stage()
        self.install()
        self.record()

    def test_without_a_record_every_file_is_written(self):
        self.a_release()
        self.stage()
        writing, total, extract, _, added = self.plan()
        self.assertEqual(writing, total)
        self.assertEqual(extract, [], "past half the files, the whole bundle is extracted")
        self.assertEqual(len(added), total, "nothing is on the tree yet")

    def test_the_same_release_again_writes_nothing(self):
        self.installed_and_recorded()
        writing, total, extract, present, added = self.plan()
        self.assertEqual((writing, total), (0, len(self.bundle)))
        self.assertEqual(extract, ["./FILELIST.txt", "./FILEHASH.txt"])
        self.assertEqual((present, added), ([], []))

    def test_a_changed_file_is_written(self):
        self.installed_and_recorded()
        self.bundle["usr/bin/tool3"] = ("f", b"tool 3, newer\n", 0o755)
        self.stage()
        writing, _, extract, present, added = self.plan()
        self.assertEqual(writing, 1)
        self.assertIn("./usr/bin/tool3", extract)
        self.assertEqual(present, ["usr/bin/tool3"], "backed up before it is replaced")
        self.assertEqual(added, [])

    def test_a_file_changed_on_the_device_is_written_again(self):
        self.installed_and_recorded()
        p = self.root / "usr/bin/tool2"
        p.write_bytes(b"edited by hand, same length\n"[: len(b"tool 2\n")])
        os.utime(p, ns=(p.stat().st_atime_ns, p.stat().st_mtime_ns + 1_000_000_000))
        self.stage()
        writing, _, extract, _, _ = self.plan()
        self.assertEqual(writing, 1)
        self.assertIn("./usr/bin/tool2", extract)

    def test_a_file_whose_size_changed_on_the_device_is_written_again(self):
        self.installed_and_recorded()
        p = self.root / "usr/bin/tool1"
        st = p.stat()
        p.write_bytes(b"longer than it was\n")
        os.utime(p, ns=(st.st_atime_ns, st.st_mtime_ns))
        self.stage()
        self.assertEqual(self.plan()[0], 1)

    def test_a_mode_change_is_written(self):
        self.installed_and_recorded()
        kind, body, _ = self.bundle["usr/bin/tool4"]
        self.bundle["usr/bin/tool4"] = (kind, body, 0o700)
        self.stage()
        self.assertEqual(self.plan()[0], 1)
        # And a mode changed on the device, with the bundle the same.
        self.stage(dict(self.bundle, **{"usr/bin/tool4": (kind, body, 0o755)}))
        (self.root / "usr/bin/tool5").chmod(0o700)
        self.assertGreaterEqual(self.plan()[0], 1)

    def test_a_new_symlink_target_is_written(self):
        self.installed_and_recorded()
        self.bundle["etc/link"] = ("l", "/usr/bin/tool1", 0)
        self.stage()
        writing, _, extract, _, _ = self.plan()
        self.assertEqual(writing, 1)
        self.assertIn("./etc/link", extract)

    def test_a_new_file_is_added_and_a_dropped_one_backed_up(self):
        self.installed_and_recorded()
        del self.bundle["usr/bin/tool5"]
        self.bundle["usr/bin/newtool"] = ("f", b"new\n", 0o755)
        self.stage()
        writing, _, extract, present, added = self.plan()
        self.assertEqual(writing, 1)
        self.assertIn("./usr/bin/newtool", extract)
        self.assertEqual(added, ["usr/bin/newtool"])
        self.assertEqual(present, ["usr/bin/tool5"], "pruned: backed up for a rollback")

    def test_drivers_for_another_kernel_are_never_pruned(self):
        self.a_release()
        self.bundle["usr/lib/modules/6.18.39/extra/keypad.ko"] = ("f", b"old kernel\n", 0o644)
        self.stage()
        self.install()
        self.record()
        del self.bundle["usr/lib/modules/6.18.39/extra/keypad.ko"]
        self.bundle["usr/lib/modules/6.18.65/extra/keypad.ko"] = ("f", b"new kernel\n", 0o644)
        self.stage()
        _, _, _, present, added = self.plan()
        self.assertEqual(added, ["usr/lib/modules/6.18.65/extra/keypad.ko"])
        self.assertEqual(present, [])

        self.run_bash(
            f'prune_obsolete_files "{self.state}/installed.list" "{self.staging}/FILELIST.txt"'
        )
        self.assertTrue((self.root / "usr/lib/modules/6.18.39/extra/keypad.ko").exists())

    def test_the_links_of_a_bundle_come_after_its_files(self):
        script = (CZ_OTA.parent / "build-ota-bundle.sh").read_text()
        body = re.search(r"^list_payload\(\) \{\n.*?^\}\n", script, re.M | re.S)
        for rel in ("usr/bin/cz-sys", "etc/z", "FILEHASH.txt"):
            (self.staging / rel).parent.mkdir(parents=True, exist_ok=True)
            (self.staging / rel).write_text("x")
        for name in ("cz-boot-config", "cz-tunnel"):
            (self.staging / "usr/bin" / name).symlink_to("cz-sys")
        out = self.run_bash(f'{body[0]}\nlist_payload "{self.staging}" > "{self.staging}/FILELIST.txt"')
        listed = (self.staging / "FILELIST.txt").read_text().split()
        self.assertEqual(listed, ["etc/z", "usr/bin/cz-sys", "usr/bin/cz-boot-config", "usr/bin/cz-tunnel"], out)

    def test_a_full_update_writes_every_file(self):
        self.installed_and_recorded()
        self.stage()
        writing, total, *_ = self.plan(full=True)
        self.assertEqual(writing, total)

    def test_a_bundle_without_hashes_writes_every_file(self):
        self.installed_and_recorded()
        self.stage(with_hashes=False)
        writing, total, *_ = self.plan()
        self.assertEqual(writing, total)

    def test_the_record_holds_what_is_on_disk(self):
        self.installed_and_recorded()
        lines = (self.state / "installed.files").read_text().splitlines()
        self.assertEqual(len(lines), len(self.bundle))
        rec = {l.split("\t")[5]: l.split("\t") for l in lines}
        st = (self.root / "usr/bin/tool0").lstat()
        self.assertEqual(rec["usr/bin/tool0"][3:5], [str(st.st_size), str(st.st_mtime_ns)])
        self.assertEqual(rec["usr/bin/tool0"][1], f"{stat.S_IMODE(st.st_mode):04o}")
        # Without FILEHASH.txt there is nothing to record, and no stale record is kept.
        self.stage(with_hashes=False)
        self.record()
        self.assertFalse((self.state / "installed.files").exists())



class GpuMem(unittest.TestCase):
    """A gpu_mem changed in config.txt waits for a restart."""

    def pending(self, config: str | None, running: str) -> bool:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            boot = root / "boot/firmware"
            boot.mkdir(parents=True)
            if config is not None:
                (boot / "config.txt").write_text(config)
            tool = root / "vcgencmd"
            tool.write_text(f"#!/bin/sh\n{running}\n")
            tool.chmod(0o755)
            env = {**os.environ, "CZ_OTA_ROOT": tmp, "PATH": f"{tmp}:{os.environ['PATH']}"}
            script = "set -euo pipefail\n" + function("gpu_mem_pending") + "if gpu_mem_pending; then exit 0; fi; exit 9"
            code = subprocess.run(["bash", "-c", script], env=env, check=False).returncode
            self.assertIn(code, (0, 9))
            return code == 0

    def test_only_a_different_value_needs_a_restart(self):
        config = "[all]\ngpu_mem=48\n[cm4]\ngpu_mem=128\n[all]\ndtoverlay=dwc2\n"
        self.assertTrue(self.pending(config, "echo gpu=64M"))
        self.assertFalse(self.pending(config, "echo gpu=48M"))

    def test_what_cannot_be_read_asks_for_nothing(self):
        self.assertFalse(self.pending("arm_64bit=1\n", "echo gpu=64M"))
        self.assertFalse(self.pending(None, "echo gpu=64M"))
        self.assertFalse(self.pending("gpu_mem=48\n", "exit 1"))


if __name__ == "__main__":
    unittest.main()
