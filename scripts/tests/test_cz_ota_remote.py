#!/usr/bin/env python3
"""cz-ota with a GitHub that is a folder, and with real signatures."""

import json
import re
import subprocess
import unittest
from pathlib import Path

if __package__:
    from .ota_device import Device, sha256
else:
    from ota_device import Device, sha256

API = "https://api.github.com/repos/on-my-machine-works/kali-on-cardputerzero/releases?per_page=10"
LATEST = "https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest/download/ota-manifest.json"
# Serves files by their address, writes a log, and fails like curl for an address that is not there.
CURL = r"""#!/usr/bin/python3 -I
import os, sys, urllib.parse
args, jobs, to, code = sys.argv[1:], [], None, 0
while args:
    arg = args.pop(0)
    if arg == "--output":
        to = args.pop(0)
    elif arg == "--url":
        jobs.append((args.pop(0), to))
        to = None
for url, to in jobs:
    with open(os.environ["LOG"], "a") as log:
        log.write(f"get {url}\n")
    try:
        data = open(f"{os.environ['DEVICE']}/server/{urllib.parse.quote(url, '')}", "rb").read()
    except OSError:
        print("curl: (22) The requested URL returned error: 404", file=sys.stderr)
        code = 22
        continue
    if to:
        open(to, "wb").write(data)
    else:
        sys.stdout.buffer.write(data)
sys.exit(code)
"""


class Remote(unittest.TestCase):
    def setUp(self):
        self.device = Device(self)
        self.server = self.device.base / "server"
        self.server.mkdir()
        self.device.program("curl", "")
        (self.device.bin / "curl").write_text(CURL)
        self.key = self.make_key("key")
        self.device.write("usr/share/czctl/ota-pub.pem", (self.device.base / "key.pub").read_bytes())
        self.releases, self.uploads = [], 0

    def make_key(self, name: str) -> Path:
        path = self.device.base / name
        subprocess.run(["openssl", "genpkey", "-algorithm", "ed25519", "-out", path], check=True, capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", path, "-pubout", "-out", f"{path}.pub"], check=True)
        return path

    def put(self, url: str, data: bytes):
        (self.server / re.sub(r"[^A-Za-z0-9._~-]", lambda m: f"%{ord(m[0]):02X}", url)).write_bytes(data)

    def sign(self, data: bytes, key: Path) -> bytes:
        path = self.device.base / "to-sign"
        path.write_bytes(data)
        return subprocess.run(["openssl", "pkeyutl", "-sign", "-inkey", key, "-rawin", "-in", path],
                              capture_output=True, check=True).stdout

    def release(self, build: int, key: Path | None = None, sign: bool = True, archive: bytes = b"", **manifest) -> dict:
        """Uploads a release, or uploads it again."""
        base = f"https://github.com/dl/{build}"
        manifest = {
            "version": f"v{build}", "build_num": build, "commit": f"{build}abcdefabc", "channel": "release",
            "branch": "release", "min_image_epoch": 1, "archive": f"update-{build}.tar.gz", "size_bytes": len(archive),
            "sha256": sha256(archive), "download_url": f"{base}/update.tar.gz", "notes": [f"Note [{build}](https://x/{build})"],
            **manifest,
        }
        data = json.dumps(manifest, indent=2).encode()
        files = {"ota-manifest.json": data, "update.tar.gz": archive}
        if sign:
            files["ota-manifest.json.sig"] = self.sign(data, key or self.key)
        assets = []
        for name, content in files.items():
            self.uploads += 1
            self.put(f"{base}/{name}", content)
            assets.append({"name": name, "id": self.uploads, "updated_at": "2026-12-28T00:00:00Z",
                           "browser_download_url": f"{base}/{name}"})
        self.releases = [release for release in self.releases if release["build"] != build]
        self.releases.append({"build": build, "draft": False, "assets": assets})
        self.publish()
        return manifest

    def publish(self):
        self.put(API, json.dumps(self.releases).encode())

    def offers(self, *args: str, **env: str) -> list[int]:
        out = self.device.ok("--list", "--every", "--all", *args, **env)
        return [int(line.split()[1]) for line in out.splitlines() if line.startswith("build ")]

    def requests(self) -> int:
        return sum(line.startswith("get ") for line in self.device.log())

    def test_the_list_for_the_panel(self):
        self.release(90)
        self.release(300, channel="nightly", branch="", commit="", size_bytes=19845120,
                     notes=["**Lock down** the `KVM`", "é", "x" * 5, *["more"] * 12])
        self.assertEqual(self.device.ok("--list", "--every").splitlines(), [
            "profile @Kali Kali 100 booted v1 (aaaaaaa)",
            "booted @Kali",
            "build 300 dev 19845120 Kali v300",
            "note 300 Lock down the KVM",
            "note 300 xxxxx",
            *["note 300 more"] * 9,
        ])
        self.assertEqual(self.offers(), [300, 90])
        self.device.program("vcgencmd", "echo gpu=64M")
        self.device.write("boot/firmware/config.txt", b"gpu_mem=48\n")
        self.device.write("var/lib/cz-ota/rollback/prev.cz-release", b'CZ_VERSION="v0"\nCZ_BUILD_NUM="50"\nCZ_COMMIT="bbbbbbbbbb"\n')
        self.device.write("var/lib/cz-ota/rollback/prev.tar.gz", b"")
        self.assertEqual(self.device.ok("--list").splitlines()[:3], [
            "profile @Kali Kali 100 booted v1 (aaaaaaa), restart to finish", "booted @Kali", "kept 50 v0 (bbbbbbb)"])

    def test_each_file_is_fetched_once(self):
        cache = self.device.root / "var/cache/cz-ota/manifests"
        for build in (200, 300, 400):
            self.release(build)
        self.assertEqual(self.offers(), [400, 300, 200])
        self.assertEqual(self.requests(), 7)
        self.assertEqual(self.offers(), [400, 300, 200])
        self.assertEqual(self.requests(), 1, "only the list")
        # A file that is uploaded again has another number.
        self.release(300, version="v300-again")
        self.assertIn("Kali v300-again ", self.device.ok("--list"))
        self.assertEqual(self.requests(), 3)
        del self.releases[0]
        self.publish()
        self.assertEqual(self.offers(), [400, 300])
        names = {path.name for path in cache.iterdir()}
        self.assertEqual(names, {"assets.json", "300.json", "300.json.sig", "400.json", "400.json.sig"})
        # What is in the cache is checked again, and fetched again when it is broken.
        self.device.log()
        (cache / "400.json").write_text((cache / "400.json").read_text().replace("v400", "v666"))
        self.assertIn("build 400 release 0 Kali v400 ", self.device.ok("--list"))
        self.assertEqual(self.requests(), 3)

    def test_the_cache_of_the_older_updater_is_used(self):
        self.release(200)
        self.offers()
        index = self.device.root / "var/cache/cz-ota/manifests/assets.json"
        self.assertEqual(json.loads(index.read_text()), {"1@2026-12-28T00:00:00Z-3@2026-12-28T00:00:00Z": "200.json"})

    def test_only_our_signature_counts(self):
        self.release(200)
        self.release(300, key=self.make_key("other"))
        self.release(400, sign=False)
        self.releases.append({"draft": True, "assets": self.releases[0]["assets"]})
        self.releases.append({"draft": False, "assets": []})
        self.publish()
        self.assertEqual(self.offers(), [200])
        self.device.write("etc/default/cz-ota", b"CZ_OTA_ALLOW_UNSIGNED=1\n")
        self.assertEqual(self.offers(), [400, 200])
        self.assertEqual(self.offers("--from-ui"), [200], "never from the panel")
        (self.device.root / "usr/share/czctl/ota-pub.pem").unlink()
        self.assertEqual(self.offers("--from-ui"), [])

    def test_the_latest_release_without_a_list(self):
        self.release(200)
        self.offers()
        for name in ("ota-manifest.json", "ota-manifest.json.sig"):
            asset = next(a for a in self.releases[0]["assets"] if a["name"] == name)
            data = (self.server / re.sub(r"[:/]", lambda m: f"%{ord(m[0]):02X}", asset["browser_download_url"])).read_bytes()
            self.put(LATEST + name.removeprefix("ota-manifest.json"), data)
        self.put(API, b'{"message": "API rate limit exceeded"}')
        self.assertEqual(self.offers(), [200])
        for path in self.server.iterdir():
            path.unlink()
        self.assertEqual(self.offers(), [], "without a network")

    def test_other_servers(self):
        self.release(200)
        self.release(300)
        base = "https://github.com/dl/{}/ota-manifest.json"
        self.device.write("etc/default/cz-ota", f'CZ_OTA_MANIFEST_URL="{base.format(200)}, {base.format(300)}"\n'.encode())
        self.assertEqual(self.offers(), [300, 200])
        self.device.write("etc/default/cz-ota", b'CZ_OTA_MANIFEST_URL="https://github.com/none"\n')
        done = self.device.run("--list")
        self.assertEqual(done.returncode, 1)
        self.assertEqual(done.stderr, "Failed to query update server: curl: (22) The requested URL returned error: 404\n")

    def test_check(self):
        self.assertIn("Status    : Up to date (no newer signed release found)", self.device.ok("check"))
        self.release(200, channel="nightly", branch="dev", size_bytes=26 << 20)
        self.release(150, notes=["See [this](https://x), **now**"], size_bytes=1572864)
        out = self.device.ok("check").splitlines()
        self.assertEqual(out[:3], ["Installed : v1 (aaaaaaa, build 100)", "Available : v200 (200abcd, build 200, 26.0 MB)",
                                   "  - Note 200 (https://x/200)"])
        self.assertTrue(out[3].startswith("Run 'sudo cz-ota update'"))
        for channel in ("release", "nightly", "dev"):
            wanted = "v150 (150abcd, build 150, 1.5 MB)" if channel == "release" else "v200"
            self.assertIn(f"Available : {wanted}", self.device.ok("check", "--channel", channel))
        self.assertIn("  - See this (https://x), now", self.device.ok("check", "--channel", "release"))

    def update_file(self, build: int) -> bytes:
        release = f'CZ_VERSION="v{build}"\nCZ_BUILD_NUM="{build}"\nCZ_COMMIT="cccccccccc"\n'.encode()
        return self.device.bundle({"etc/cz-release": release, "usr/bin/tool": f"#!{build}\n".encode()}).read_bytes()

    def test_an_update_from_the_panel_and_the_way_back(self):
        self.release(200, archive=self.update_file(200))
        before = self.device.snapshot()
        lines = self.device.ok("--progress", "--from-ui", "200").splitlines()
        steps = [line for line in lines if not line.startswith("@progress 65")]
        self.assertEqual(steps, [
            "@steps Download|Verify|Unpack|Back up|Install", "@step 1", "@progress 5", "@step 2", "@progress 68 ",
            "@step 3", "@progress 76 ", "@progress 80 2 of 2 files", "@step 4", "@progress 86 ", "@step 5",
            "@progress 95 2 files", "@progress 100"])
        units = [line for line in self.device.log() if line.startswith("systemd-run")]
        self.assertEqual(units, ["systemd-run --no-block --collect --unit=cz-ota-commit "
                                 "--setenv=CZ_OTA_NO_RESTART=0 /usr/bin/cz-ota _commit-staged"])
        self.assertEqual(self.device.read("usr/bin/tool"), b"#!200\n")
        self.assertEqual((self.device.status()["build_num"], self.device.status()["rollback_build_num"]), (200, 100))
        self.assertEqual(list((self.device.root / "var/cache/cz-ota").glob("*.tar*")), [])

        done = self.device.run("--progress", "--from-ui", "200")
        self.assertEqual((done.returncode, done.stderr), (1, "Already at v200\n"))
        self.device.ok("--progress", "--from-ui", "--force", "200")
        self.assertEqual(self.device.ok("--rollback", "--from-ui"), "Kali is back at v200 (200)\n")
        done = self.device.run("--rollback", "--from-ui")
        self.assertEqual((done.returncode, done.stderr), (1, "No earlier version is saved for rollback\n"))

        self.device.ok("update", "200", "--force")
        self.device.write("etc/cz-release", before["etc/cz-release"])
        self.device.ok("update", "v200", "--yes")
        self.assertIn("[OK] Rolled back to v1", self.device.ok("rollback"))

    def test_what_a_terminal_shows(self):
        self.release(200, archive=self.update_file(200))
        out = self.device.ok("update").splitlines()
        self.assertEqual(out[0], "[*] Querying signed OTA releases from on-my-machine-works/kali-on-cardputerzero ...")
        self.assertEqual(out[1:], [
            "[68%] Verifying Ed25519 signature & SHA-256", "[76%] Extracting & checking binary ABI", "[i] 2 of 2 files changed",
            "[86%] Saving rollback backup", "[95%] Installing & restarting shell", "[OK] Updated Kali Cyberdeck Edition: v1 -> v200"])
        self.assertEqual(self.device.ok("update").splitlines()[1],
                         "Already up to date (v200, build 200). Pass --force to reinstall.")
        for wanted, why in (("v7", "No matching signed OTA release found for 'v7'."), ("", "No matching signed OTA release found.")):
            if not wanted:
                self.releases = []
                self.publish()
            done = self.device.run("update", *filter(None, [wanted]))
            self.assertEqual((done.returncode, done.stderr), (1, f"{why}\n"))

    def test_a_bad_update_changes_nothing(self):
        good = self.update_file(200)
        before = self.device.snapshot()
        for manifest, why in (({"sha256": "0" * 64}, "SHA-256 mismatch"), ({"min_image_epoch": 2}, "requires image epoch >= 2 (current: 1)"),
                              ({"download_url": "https://github.com/none"}, "Download failed from https://github.com/none")):
            with self.subTest(why):
                self.release(200, **{"archive": good, **manifest})
                done = self.device.run("--progress", "--from-ui", "200")
                self.assertEqual(done.returncode, 1)
                self.assertIn(why, done.stderr.splitlines()[-1])
                self.assertEqual(self.device.snapshot(), before)

    def test_a_file_needs_its_manifest_and_signature(self):
        folder = self.device.base / "download"
        folder.mkdir()
        archive, manifest = folder / "update.tar.gz", folder / "ota-manifest.json"
        archive.write_bytes(self.update_file(200))
        run = lambda *args: self.device.run("install", str(archive), *args)

        self.assertIn("Refusing unsigned bundle without manifest/.sig", run().stderr)
        data = json.dumps({"sha256": sha256(archive.read_bytes()).upper()}).encode()
        manifest.write_bytes(data)
        self.assertIn(f"Missing Ed25519 signature (.sig) for {manifest}", run().stderr)
        signature = folder / "ota-manifest.json.sig"
        signature.write_bytes(self.sign(data + b" ", self.key))
        self.assertIn(f"Ed25519 signature verification FAILED for {manifest}", run().stderr)
        self.assertIn("verification FAILED", run("--allow-unsigned").stderr, "a wrong one is never fine")
        self.assertNotIn("usr/bin/tool", self.device.snapshot())
        good = folder / "good.sig"
        good.write_bytes(self.sign(data, self.key))
        self.assertEqual(run("--sig", str(good)).returncode, 0)
        good.rename(signature)
        self.assertEqual(run("--manifest", str(manifest)).returncode, 0)
        key = self.device.root / "usr/share/czctl/ota-pub.pem"
        key.unlink()
        self.assertIn(f"OTA public key missing at {key}", run().stderr)
        self.assertEqual(self.device.read("usr/bin/tool"), b"#!200\n")

    def test_the_proxy_of_the_tunnel_needs_root_as_its_owner(self):
        self.device.program("curl", 'echo "proxy=$https_proxy" >> "$LOG"')
        self.device.write("run/cz-tunnel/proxy.env", b'export https_proxy="http://10.55.0.2:7890"\n')
        self.device.run("--list")
        self.assertIn("proxy=", self.device.log(), "this file is ours, not the one of root")


class Arguments(unittest.TestCase):
    def setUp(self):
        self.device = Device(self)

    def test_wrong_arguments_do_nothing(self):
        for args in ("off", "--no-such-option", "status extra", "update v1 v2", "install", "install a b", "--list 7", "--progress 1 2",
                     "--rollback 1", "--list --progress", "--progress -1", "_commit-staged now", "check --channel", "lock --force"):
            with self.subTest(args):
                done = self.device.run(*args.split())
                self.assertEqual((done.returncode, done.stdout), (2, ""))
                self.assertTrue(done.stderr.startswith("Usage: cz-ota status "))
        self.assertEqual(self.device.log(), [])
        self.assertIn("Usage: cz-ota status ", self.device.ok("--help"))

    def test_the_panel_cannot_ask_for_an_unsigned_update(self):
        for args in (["--progress", "--from-ui", "--allow-unsigned", "123"], ["--rollback", "--allow-unsigned", "--from-ui"]):
            done = self.device.run(*args)
            self.assertEqual((done.returncode, done.stderr), (2, "Unsigned updates are unavailable from the panel.\n"))

    def test_one_change_at_a_time(self):
        import fcntl
        with open(self.device.root / "run/cz-ota.lock", "w") as lock:
            # Even a shared lock is in the way of the one that an update needs.
            fcntl.flock(lock, fcntl.LOCK_SH)
            for args in (["update"], ["--rollback"], ["install", __file__]):
                done = self.device.run(*args)
                self.assertEqual((done.returncode, done.stderr), (1, "Another update or rollback is running\n"))
            self.device.ok("status")

    def test_status(self):
        (self.device.root / "etc/cz-release").unlink()
        self.device.write("etc/os-release", b'NAME="Kali"\nBUILD_ID="v0.9"\n')
        self.device.write("var/lib/cz-ota/postinstall.failed", b"line 7: false\n")
        lines = self.device.ok("status").splitlines()
        kernel = Path("/proc/sys/kernel/osrelease").read_text().strip()
        self.assertEqual(lines, [
            "Installed Version : v0.9 (commit unknown, build 1)", "Channel           : release", f"Kernel ABI        : {kernel}",
            "Rollback Backup   : none", "Last Update       : setup did not finish (line 7: false)", "OTA Public Key    : missing"])
        self.assertEqual(self.device.ok("status", "--json"), (
            '{"version": "v0.9", "build_num": 1, "commit": "unknown", "channel": "release", '
            f'"kernel_abi": "{kernel}", "rollback_version": null, "rollback_build_num": null, "rollback_commit": null, '
            '"restart_pending": false, "preserved_cz_new_count": 0, "preserved_cz_new": [], "retired_cz_save": [], "setup_failed": true}\n'))


if __name__ == "__main__":
    unittest.main()
