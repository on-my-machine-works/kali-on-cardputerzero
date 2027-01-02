"""Draft Release staging and preflight checks in .github/workflows/build.yml."""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

try:
    import yaml
except ImportError:
    yaml = None

REPO_ROOT = Path(__file__).resolve().parents[2]
WORKFLOW_PATH = REPO_ROOT / ".github/workflows/build.yml"

MOCK_GH = r"""#!/usr/bin/env python3
import json
import os
import subprocess
import sys
from pathlib import Path

state_path = Path(os.environ["MOCK_GH_STATE"])
state = json.loads(state_path.read_text())
args = sys.argv[1:]

if args[:1] == ["api"]:
    method = "GET"
    idx = 1
    while idx < len(args) and args[idx].startswith("-"):
        if args[idx] in ("-X", "--method"):
            method = args[idx + 1]
            idx += 2
        else:
            idx += 1
    endpoint = args[idx]
    repo_prefix = f"repos/{os.environ['GITHUB_REPOSITORY']}/"
    assert endpoint.startswith(repo_prefix), endpoint
    rel = endpoint[len(repo_prefix):]

    if method == "GET" and rel.startswith("git/matching-refs/tags/"):
        prefix = "refs/tags/" + rel.split("git/matching-refs/tags/", 1)[1]
        print(json.dumps([{"ref": t} for t in state.get("tags", []) if t.startswith(prefix)]))
        sys.exit(0)

    if method == "GET" and rel.startswith("releases?"):
        print(json.dumps(state.get("releases", [])))
        sys.exit(0)

    if method == "GET" and rel.startswith("releases/"):
        rid = int(rel.split("/", 1)[1])
        if state.get("flip_to_published_on_get") == rid:
            for item in state.get("releases", []):
                if item["id"] == rid:
                    item["draft"] = False
            state_path.write_text(json.dumps(state))
        for item in state.get("releases", []):
            if item["id"] == rid:
                print(json.dumps(item))
                sys.exit(0)
        sys.exit(1)

    if method == "DELETE" and rel.startswith("releases/"):
        rid = int(rel.split("/", 1)[1])
        before = len(state.get("releases", []))
        for item in state.get("releases", []):
            if item["id"] == rid and not item.get("draft", False):
                sys.exit(99)
        state["releases"] = [r for r in state.get("releases", []) if r["id"] != rid]
        assert len(state["releases"]) == before - 1
        state.setdefault("deleted_ids", []).append(rid)
        state_path.write_text(json.dumps(state))
        sys.exit(0)

    sys.exit(2)

if args[:2] == ["release", "create"]:
    state.setdefault("created", []).append(args[2:])
    state_path.write_text(json.dumps(state))
    sys.exit(0)

if args[:2] == ["release", "list"]:
    jq_expr = args[args.index("--jq") + 1]
    items = [
        {
            "tagName": r["tag_name"],
            "createdAt": r.get("created_at", "2027-01-01T00:00:00Z"),
            "isDraft": bool(r.get("draft", False)),
        }
        for r in state.get("releases", [])
    ]
    sys.stdout.write(subprocess.check_output(["jq", "-r", jq_expr], input=json.dumps(items), text=True))
    sys.exit(0)

if args[:2] == ["release", "delete"]:
    state.setdefault("deleted_tags", []).append(args[2])
    state_path.write_text(json.dumps(state))
    sys.exit(0)

sys.exit(2)
"""


@unittest.skipIf(yaml is None, "PyYAML not installed")
class ReleaseWorkflowDraftTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.raw = WORKFLOW_PATH.read_text(encoding="utf-8")
        cls.wf = yaml.safe_load(cls.raw)

    def _triggers(self) -> dict:
        return self.wf.get("on") or self.wf.get(True)

    def _step_script(self, job_name: str, step_name: str) -> str:
        for step in self.wf["jobs"][job_name]["steps"]:
            if step.get("name") == step_name:
                return step["run"]
        raise AssertionError(f"Missing step {step_name!r} in job {job_name!r}")

    def test_draft_input_schema_and_copy_hygiene(self):
        self.assertNotIn("\u2014", self.raw)
        self.assertNotIn("\u2013", self.raw)
        self.assertNotIn("On Stock OS,", self.raw)
        for expected in ("Original OS", "factory M5 firmware", "non-initramfs host systems", "0.1.18+"):
            self.assertIn(expected, self.raw)

        draft = self._triggers()["workflow_dispatch"]["inputs"]["draft"]
        self.assertEqual(draft.get("type"), "boolean")
        self.assertIs(draft.get("default"), False)
        self.assertIs(draft.get("required"), False)
        self.assertIn("Draft Release", draft.get("description", ""))

    def test_job_graph_and_identical_build_signing_contract(self):
        jobs = self.wf["jobs"]
        for downstream in ("verify-fast", "verify-shell", "verify-deck", "compile-release", "assemble-and-release"):
            needs = jobs[downstream].get("needs", [])
            self.assertIn("preflight", [needs] if isinstance(needs, str) else needs)

        assemble = jobs["assemble-and-release"]
        self.assertIn("DRAFT_RELEASE", assemble["env"])

        unpack = next(s for s in assemble["steps"] if s.get("name") == "Unpack & verify release shell provenance")
        self.assertEqual(unpack["env"]["RELEASE_TAG"], "${{ steps.meta.outputs.tag }}")
        self.assertIn('verify_release_shell "$PWD/work/prebuilt-shell" "$PWD/scripts" "$RELEASE_TAG"', unpack["run"])

        ota = next(s for s in assemble["steps"] if s.get("id") == "ota")
        self.assertEqual(ota["env"]["RELEASE_TAG"], "${{ steps.meta.outputs.tag }}")
        self.assertEqual(ota["env"]["OTA_SIGNING_KEY"], "${{ secrets.OTA_SIGNING_PRIVATE_KEY }}")
        self.assertIn('OTA_VERSION="$RELEASE_TAG"', ota["run"])

        retention = next(s for s in assemble["steps"] if s.get("name") == "Apply release retention policy")
        self.assertIn("env.DRAFT_RELEASE != 'true'", retention.get("if", ""))

    def test_every_run_block_passes_bash_and_shellcheck(self):
        shellcheck = shutil.which("shellcheck")
        for job_name, job in self.wf["jobs"].items():
            for idx, step in enumerate(job.get("steps", [])):
                script = step.get("run")
                if not script:
                    continue
                label = f"{job_name}[{idx}] ({step.get('name', 'unnamed')})"
                self.assertNotIn("${{", script, label)
                proc = subprocess.run(["bash", "-n"], input=script, text=True, capture_output=True)
                self.assertEqual(proc.returncode, 0, f"{label}:\n{proc.stderr}")
                if shellcheck:
                    sc = subprocess.run(
                        [shellcheck, "-S", "error", "-s", "bash", "-"],
                        input=script,
                        text=True,
                        capture_output=True,
                    )
                    self.assertEqual(sc.returncode, 0, f"{label}:\n{sc.stdout}\n{sc.stderr}")

    def _make_harness(self, state: dict) -> tuple[Path, dict[str, str]]:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        bin_dir = root / "bin"
        bin_dir.mkdir()
        gh_bin = bin_dir / "gh"
        gh_bin.write_text(MOCK_GH)
        gh_bin.chmod(0o755)
        state_file = root / "gh_state.json"
        state_file.write_text(json.dumps(state))
        out_file = root / "github_output.txt"
        out_file.write_text("")
        env = {
            **os.environ,
            "PATH": f"{bin_dir}:{os.environ['PATH']}",
            "MOCK_GH_STATE": str(state_file),
            "GITHUB_OUTPUT": str(out_file),
            "GITHUB_REPOSITORY": "on-my-machine-works/kali-on-cardputerzero",
            "GITHUB_SERVER_URL": "https://github.com",
            "GITHUB_SHA": "e81cb7de62106aaa7bd14c72f004e53ad2349c42",
            "GITHUB_EVENT_NAME": "workflow_dispatch",
            "GH_TOKEN": "mock-token",
        }
        return root, env

    def _run_bash(self, script: str, cwd: Path, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", script],
            cwd=cwd,
            env=env,
            text=True,
            capture_output=True,
        )

    def test_preflight_blocks_bad_tags_existing_tags_and_published_releases(self):
        preflight = self._step_script("preflight", "Check release_tag format and existing releases or git tags")

        for bad in ("../v0.16.0", "-v0.16.0", "v0.16..0", "v0.16.0/rc1", "v0.16.0.lock", "v0.16.0.", "v0.16 0"):
            root, env = self._make_harness({"tags": [], "releases": []})
            res = self._run_bash(preflight, root, {**env, "CUSTOM_TAG": bad, "DRAFT_RELEASE": "true"})
            self.assertNotEqual(res.returncode, 0, bad)
            self.assertIn("Invalid release_tag", res.stderr)

        root, env = self._make_harness({"tags": ["refs/tags/v0.16.0-rc1"], "releases": []})
        ok = self._run_bash(preflight, root, {**env, "CUSTOM_TAG": "v0.16.0", "DRAFT_RELEASE": "true"})
        self.assertEqual(ok.returncode, 0, ok.stderr)

        root, env = self._make_harness({"tags": ["refs/tags/v0.16.0"], "releases": []})
        blocked_tag = self._run_bash(preflight, root, {**env, "CUSTOM_TAG": "v0.16.0", "DRAFT_RELEASE": "true"})
        self.assertNotEqual(blocked_tag.returncode, 0)
        self.assertIn("refs/tags/v0.16.0", blocked_tag.stderr)

        root, env = self._make_harness({
            "tags": [],
            "releases": [{"id": 10, "tag_name": "v0.16.0", "draft": False}],
        })
        blocked_pub = self._run_bash(preflight, root, {**env, "CUSTOM_TAG": "v0.16.0", "DRAFT_RELEASE": "true"})
        self.assertNotEqual(blocked_pub.returncode, 0)
        self.assertIn("published GitHub Release", blocked_pub.stderr)

    def test_preflight_allows_draft_rerun_only_when_draft_is_true(self):
        preflight = self._step_script("preflight", "Check release_tag format and existing releases or git tags")
        initial = {"tags": [], "releases": [{"id": 42, "tag_name": "v0.16.0", "draft": True}]}

        root, env = self._make_harness(initial)
        rerun_draft = self._run_bash(preflight, root, {**env, "CUSTOM_TAG": "v0.16.0", "DRAFT_RELEASE": "true"})
        self.assertEqual(rerun_draft.returncode, 0, rerun_draft.stderr)
        after = json.loads((root / "gh_state.json").read_text())
        self.assertEqual([r["id"] for r in after["releases"]], [42])

        root2, env2 = self._make_harness(initial)
        non_draft = self._run_bash(preflight, root2, {**env2, "CUSTOM_TAG": "v0.16.0", "DRAFT_RELEASE": "false"})
        self.assertNotEqual(non_draft.returncode, 0)
        self.assertIn("gh release edit v0.16.0 --draft=false --latest", non_draft.stderr)

    def test_resolve_tag_preserves_custom_tag_and_increments_rolling_collisions(self):
        resolve = self._step_script("assemble-and-release", "Resolve release tag & monotonic build number")

        root, env = self._make_harness({
            "tags": [],
            "releases": [{"id": 42, "tag_name": "v0.16.0", "draft": True}],
        })
        res = self._run_bash(resolve, root, {**env, "CUSTOM_TAG": "v0.16.0"})
        self.assertEqual(res.returncode, 0, res.stderr)
        outputs = dict(line.split("=", 1) for line in (root / "github_output.txt").read_text().splitlines())
        self.assertEqual(outputs["tag"], "v0.16.0")

        slug = outputs["date_slug"]
        root2, env2 = self._make_harness({"tags": [f"refs/tags/v{slug}"], "releases": []})
        res2 = self._run_bash(resolve, root2, {**env2, "CUSTOM_TAG": ""})
        self.assertEqual(res2.returncode, 0, res2.stderr)
        outputs2 = dict(line.split("=", 1) for line in (root2 / "github_output.txt").read_text().splitlines())
        self.assertEqual(outputs2["tag"], f"v{slug}-2")

    def test_lockfile_step_never_commits_or_pushes_during_draft(self):
        lock_step = self._step_script("assemble-and-release", "Update upstream lockfile")
        root, env = self._make_harness({"tags": [], "releases": []})
        subprocess.run(["git", "init", "-q", "-b", "main"], cwd=root, check=True)
        subprocess.run(["git", "config", "user.name", "Test"], cwd=root, check=True)
        subprocess.run(["git", "config", "user.email", "test@example.com"], cwd=root, check=True)
        subprocess.run(["git", "config", "commit.gpgsign", "false"], cwd=root, check=True)
        (root / "upstream.lock.json").write_text('{"v": 1}\n')
        subprocess.run(["git", "add", "upstream.lock.json"], cwd=root, check=True)
        subprocess.run(["git", "commit", "-q", "-m", "init"], cwd=root, check=True)
        head_before = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
        (root / "upstream.lock.json").write_text('{"v": 2}\n')

        res = self._run_bash(
            lock_step,
            root,
            {
                **env,
                "DRAFT_RELEASE": "true",
                "GITHUB_REF": "refs/heads/main",
                "M5_UPDATE_MODE": "auto",
                "GITHUB_SHA": head_before,
            },
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        head_after = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
        self.assertEqual(head_after, head_before)
        outputs = dict(line.split("=", 1) for line in (root / "github_output.txt").read_text().splitlines())
        self.assertEqual(outputs["target_sha"], head_before)

    def _stage_fake_release_outputs(self, root: Path, tag: str) -> None:
        for rel in (
            f"output/ota/kali-cz-ota-{tag}-arm64.tar.xz",
            "output/ota/ota-manifest.json",
            "output/ota/ota-manifest.json.sig",
            "output/kali-cardputerzero-arm64.img",
            "output/kali-cardputerzero-arm64.img.xz",
            "installer/dist/kali-cyberdeck-installer-arm64.deb",
            "cache/unleashed/src/qemu-11.1.3.tar.xz",
            "cache/unleashed/src/dtc-1.8.1.tar.xz",
            "cache/src/m5stack-linux-dtoverlays-deadbeef.tar.gz",
            "emulation/cz-unleashed/README.md",
        ):
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(b"payload")
        (root / "work/prebuilt-kmod").mkdir(parents=True, exist_ok=True)
        (root / "work/prebuilt-kmod/source-commit").write_text("deadbeef\n")
        for sha_target in (
            f"output/ota/kali-cz-ota-{tag}-arm64.tar.xz",
            "output/kali-cardputerzero-arm64.img.xz",
            "output/kali-cardputerzero-arm64.img",
            "installer/dist/kali-cyberdeck-installer-arm64.deb",
        ):
            (root / f"{sha_target}.sha256").write_text(f"{'a' * 64}  {Path(sha_target).name}\n")

    def test_create_release_draft_replaces_only_old_draft_skips_latest_and_guards_toctou(self):
        create_step = self._step_script("assemble-and-release", "Create GitHub Release")

        root, env = self._make_harness({
            "tags": ["refs/tags/v0.15.0"],
            "releases": [
                {"id": 7, "tag_name": "v0.15.0", "draft": False},
                {"id": 42, "tag_name": "v0.16.0", "draft": True},
            ],
        })
        self._stage_fake_release_outputs(root, "v0.16.0")
        res = self._run_bash(
            create_step,
            root,
            {
                **env,
                "DRAFT_RELEASE": "true",
                "RELEASE_TAG": "v0.16.0",
                "DATE_SLUG": "2027.01.02",
                "TARGET_SHA": "1" * 40,
                "RELEASE_SUMMARY": "Highlights",
            },
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        state = json.loads((root / "gh_state.json").read_text())
        self.assertEqual(state.get("deleted_ids"), [42])
        self.assertEqual([r["id"] for r in state["releases"]], [7])
        created_args = state["created"][0]
        self.assertEqual(created_args[0], "v0.16.0")
        self.assertIn("--draft", created_args)
        self.assertNotIn("--latest", created_args)
        self.assertEqual(created_args[created_args.index("--target") + 1], env["GITHUB_SHA"])

        root2, env2 = self._make_harness({
            "tags": [],
            "releases": [{"id": 42, "tag_name": "v0.16.0", "draft": True}],
            "flip_to_published_on_get": 42,
        })
        self._stage_fake_release_outputs(root2, "v0.16.0")
        race = self._run_bash(
            create_step,
            root2,
            {
                **env2,
                "DRAFT_RELEASE": "true",
                "RELEASE_TAG": "v0.16.0",
                "DATE_SLUG": "2027.01.02",
                "TARGET_SHA": env2["GITHUB_SHA"],
                "RELEASE_SUMMARY": "",
            },
        )
        self.assertNotEqual(race.returncode, 0)
        state2 = json.loads((root2 / "gh_state.json").read_text())
        self.assertEqual(state2.get("deleted_ids", []), [])
        self.assertEqual(state2.get("created", []), [])

        root3, env3 = self._make_harness({"tags": [], "releases": []})
        self._stage_fake_release_outputs(root3, "v0.16.0")
        pub = self._run_bash(
            create_step,
            root3,
            {
                **env3,
                "DRAFT_RELEASE": "false",
                "RELEASE_TAG": "v0.16.0",
                "DATE_SLUG": "2027.01.02",
                "TARGET_SHA": "2" * 40,
                "RELEASE_SUMMARY": "",
            },
        )
        self.assertEqual(pub.returncode, 0, pub.stderr)
        pub_args = json.loads((root3 / "gh_state.json").read_text())["created"][0]
        self.assertIn("--latest", pub_args)
        self.assertNotIn("--draft", pub_args)
        self.assertEqual(pub_args[pub_args.index("--target") + 1], "2" * 40)

    def test_retention_policy_skips_during_draft_and_never_prunes_drafts(self):
        retention = self._step_script("assemble-and-release", "Apply release retention policy")
        releases = [
            {"id": 1, "tag_name": "weekly-2027.01.02", "created_at": "2027-01-02T03:00:00Z", "draft": True},
            {"id": 2, "tag_name": "weekly-2026.12.26", "created_at": "2026-12-26T03:00:00Z", "draft": False},
            {"id": 3, "tag_name": "weekly-2026.12.19", "created_at": "2026-12-19T03:00:00Z", "draft": False},
        ]

        root, env = self._make_harness({"tags": [], "releases": releases})
        res_draft = self._run_bash(retention, root, {**env, "DRAFT_RELEASE": "true", "KEEP_ROLLING_RELEASES": "1"})
        self.assertEqual(res_draft.returncode, 0, res_draft.stderr)
        self.assertEqual(json.loads((root / "gh_state.json").read_text()).get("deleted_tags", []), [])

        root2, env2 = self._make_harness({"tags": [], "releases": releases})
        res_pub = self._run_bash(retention, root2, {**env2, "DRAFT_RELEASE": "false", "KEEP_ROLLING_RELEASES": "1"})
        self.assertEqual(res_pub.returncode, 0, res_pub.stderr)
        self.assertEqual(json.loads((root2 / "gh_state.json").read_text()).get("deleted_tags"), ["weekly-2026.12.19"])


if __name__ == "__main__":
    unittest.main()
