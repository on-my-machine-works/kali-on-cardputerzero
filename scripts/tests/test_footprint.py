"""Fast checks for the opt-in release comparisons. No ARM64 build required."""

import contextlib
import io
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import footprint as fp
else:
    import footprint as fp


class FootprintTests(unittest.TestCase):
    def test_candidate_selection_is_independent_of_checkout(self):
        with patch.dict(os.environ, {}, clear=True):
            self.assertEqual(fp.revisions("tunnel"), [("6829c3d", "872e706")])
            self.assertEqual(fp.revisions("vault"), [("9c63b86", "c03ca3d")])
            with patch.dict(os.environ, CZ_VAULT_CANDIDATE="HEAD"), patch.object(fp, "output", return_value="123456789"):
                self.assertEqual(fp.revisions("vault"), [("9c63b86", "1234567")])
                self.assertEqual(fp.revisions("tunnel"), [("6829c3d", "872e706")])

    def test_release_window_is_independent_of_historical_budgets(self):
        self.assertEqual(set(fp.REVISIONS), {"tunnel", "vault", "camera", "sys"})
        self.assertEqual(set(fp.LIMITS), {"tunnel", "vault", "camera", "sys"})
        tags = "\n".join(["weekly-2026.12.28", "v2026.11.25", "v0.15.0", "v0.14.0", "v0.9.0", "checkpoint/stage2"])
        answers = {
            "HEAD^{commit}": "abcdef01234",
            "--sort=-version:refname": tags,
            "v0.15.0^{commit}": "15151510000",
            "v0.13.0^{commit}": "13131310000",
            "custom^{commit}": "99999990000",
        }
        with patch.dict(os.environ, {}, clear=True), \
                patch.object(fp, "output", side_effect=lambda *args: answers[args[-1]]):
            self.assertEqual(fp.release_revisions(), ("1515151", "abcdef0", "v0.15.0", "HEAD"))
        with patch.dict(os.environ, {"CZ_RELEASE_BASE": "v0.13.0", "CZ_RELEASE_CANDIDATE": "custom"}, clear=True), \
                patch.object(fp, "output", side_effect=lambda *args: answers[args[-1]]):
            self.assertEqual(fp.release_revisions(), ("1313131", "9999999", "v0.13.0", "custom"))
        answers["--sort=-version:refname"] = "weekly-2026.12.28\nv2026.11.25"
        with patch.dict(os.environ, {}, clear=True), \
                patch.object(fp, "output", side_effect=lambda *args: answers[args[-1]]), \
                contextlib.redirect_stdout(io.StringIO()) as said, self.assertRaises(unittest.SkipTest):
            fp.release_revisions()
        self.assertIn("git fetch --tags", said.getvalue())

    def test_every_clone_has_the_pinned_commits(self):
        if fp.output("git", "-C", fp.ROOT, "rev-parse", "--is-shallow-repository") == "true":
            self.skipTest("Shallow clone")
        for rev in {rev for feature in fp.REVISIONS for pair in fp.revisions(feature) for rev in pair}:
            with self.subTest(rev=rev):
                fp.output("git", "-C", fp.ROOT, "merge-base", "--is-ancestor", rev, "HEAD")

    def test_file_allocation_counts_hard_links_once_and_symlinks_inline(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "data").write_bytes(bytes(4097))
            os.link(root / "data", root / "copy")
            (root / "alias").symlink_to("data")
            (root / "long").symlink_to("a" * 60)
            self.assertEqual(fp.installed_size(root), (4097 + 4 + 60, 3 * 4096))

    def test_limits_are_independent_and_apply_to_growth(self):
        with contextlib.redirect_stdout(io.StringIO()):
            for feature, limits in fp.LIMITS.items():
                growth = {metric: int(limit * fp.MIB) - 1 for metric, limit in limits.items()}
                fp.check_budget(feature, growth)
                for metric in growth:
                    with self.subTest(feature=feature, metric=metric), self.assertRaisesRegex(AssertionError, metric):
                        fp.check_budget(feature, {**growth, metric: growth[metric] + 1})

    def test_the_growth_of_every_pair_counts(self):
        half = int(fp.LIMITS["sys"]["OTA"] * fp.MIB / 2)
        for sizes, fits in (((half, half - 1), True), ((half, half), False)):
            parts = {("a", "b"): sizes[0], ("c", "d"): sizes[1]}
            growth = lambda feature, *pair: dict.fromkeys(fp.LIMITS[feature], parts[pair])  # noqa: E731
            with patch.object(fp, "revisions", return_value=list(parts)), patch.object(fp, "growth", growth), \
                    patch.object(fp, "output", return_value="false"), contextlib.redirect_stdout(io.StringIO()), \
                    (contextlib.nullcontext() if fits else self.assertRaisesRegex(AssertionError, "growth 262,144")):
                fp.check_feature("sys")

    def test_a_build_must_have_the_source_fingerprint(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(fp, "WORK", Path(tmp)), \
                patch.object(fp, "output", return_value="current"):
            src = Path(tmp) / "candidate"
            (src / "scripts").mkdir(parents=True)
            (src / "scripts/cz-shell-inputs.sh").touch()
            self.assertIsNone(fp.prebuilt(src))
            latest, own = Path(tmp) / "prebuilt-shell", Path(tmp) / "baseline-candidate-prebuilt-shell"
            latest.mkdir()
            (latest / ".inputs.sha256").write_text("old")
            self.assertIsNone(fp.prebuilt(src))
            (latest / ".inputs.sha256").write_text("current\n")
            self.assertEqual(fp.prebuilt(src), latest)
            own.mkdir()
            (own / ".inputs.sha256").write_text("old")
            with self.assertRaisesRegex(AssertionError, "Stale shell build for candidate"):
                fp.prebuilt(src)

    def test_a_fresh_clone_skips_and_says_what_is_missing(self):
        answers = {"--is-shallow-repository": "false"}
        with tempfile.TemporaryDirectory() as tmp, patch.object(fp, "WORK", Path(tmp) / "work"), \
                patch.object(fp, "FIXTURES", Path(tmp) / "work/footprint"), \
                patch.object(fp, "CACHE", Path(tmp) / "cache"), \
                patch.object(fp, "output", side_effect=lambda *args: answers.get(args[-1], "wanted")), \
                patch.object(fp, "revisions", return_value=[("1111111", "2222222")]), \
                patch.object(fp, "snapshot", side_effect=lambda rev, folder: folder / rev):
            for feature, limits in fp.LIMITS.items():
                with self.subTest(feature=feature), contextlib.redirect_stdout(io.StringIO()) as said:
                    with self.assertRaises(unittest.SkipTest):
                        fp.check_feature(feature)
                    for rev in ("1111111", "2222222"):
                        self.assertIn(f"archive {rev} | tar -x", said.getvalue())
                        self.assertIn(f"{tmp}/work/baseline-{rev}-prebuilt-shell", said.getvalue())
                        self.assertEqual(f"{rev}.ko" in said.getvalue(), "OTA" in limits)
                    self.assertIn(f"{tmp}/cache/indices", said.getvalue())
            answers["--is-shallow-repository"] = "true"
            with contextlib.redirect_stdout(io.StringIO()) as said, self.assertRaises(unittest.SkipTest):
                fp.check_feature("sys")
            self.assertIn("git fetch --unshallow", said.getvalue())
            answers["--is-shallow-repository"] = "false"
            with patch.object(fp, "release_revisions", return_value=("106a94d", "2222222", "v0.14.0", "HEAD")), \
                    contextlib.redirect_stdout(io.StringIO()) as said, self.assertRaises(unittest.SkipTest):
                fp.check_release()
            self.assertIn("baseline-106a94d-prebuilt-shell", said.getvalue())
            self.assertIn("106a94d.ko", said.getvalue())

    @unittest.skipUnless(os.environ.get("CZ_TEST_TUNNEL_FOOTPRINT") == "1", "See footprint.py for ARM64 fixtures")
    def test_tunnel_footprint(self):
        fp.check_feature("tunnel")

    @unittest.skipUnless(os.environ.get("CZ_TEST_VAULT_FOOTPRINT") == "1", "See footprint.py for ARM64 fixtures")
    def test_vault_footprint(self):
        fp.check_feature("vault")

    @unittest.skipUnless(os.environ.get("CZ_TEST_CAMERA_FOOTPRINT") == "1", "See footprint.py for ARM64 fixtures")
    def test_camera_footprint(self):
        fp.check_feature("camera")

    @unittest.skipUnless(os.environ.get("CZ_TEST_SYS_FOOTPRINT") == "1", "See footprint.py for ARM64 fixtures")
    def test_sys_footprint(self):
        fp.check_feature("sys")

    @unittest.skipUnless(os.environ.get("CZ_TEST_RELEASE_FOOTPRINT") == "1", "See footprint.py for ARM64 fixtures")
    def test_release_footprint(self):
        fp.check_release()

    def test_unexpected_transitive_package_fails(self):
        packages = {"libnftables1": {}, "cryptsetup-bin": {"Depends": "libcryptsetup12, extra"},
                    "libcryptsetup12": {}, "extra": {}}
        with patch.object(fp, "package_index", return_value=({"libnftables1"}, packages, {})):
            with self.assertRaisesRegex(AssertionError, "extra"):
                fp.incremental_debs("vault", ["", "apt-get install -y cryptsetup-bin"])

    def test_missing_dependency_metadata_fails(self):
        with self.assertRaisesRegex(AssertionError, "unknown-lib"):
            fp.closure({"app"}, {"app": {"Depends": "unknown-lib"}}, {}, set())
