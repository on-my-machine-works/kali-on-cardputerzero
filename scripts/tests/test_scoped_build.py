"""Exercise the real build and deploy entry points without Cargo or a device."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parents[1]


def executable(path, body):
    path.write_text("#!/bin/bash\nset -eu\n" + body)
    path.chmod(0o755)


class ScopedBuild(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = self.root = Path(tmp.name)
        for directory in ("deck", "shell/ci", "scripts", "tools", "work/prebuilt-shell/bin"):
            (root / directory).mkdir(parents=True)
        shutil.copytree(SCRIPTS / "lib", root / "scripts/lib")
        for name in ("build-cz-shell.sh", "deploy-live.sh"):
            shutil.copy(SCRIPTS / name, root / "scripts")
        executable(root / "scripts/cz-shell-inputs.sh", "echo current")
        (root / "shell/ci/no-raw-colours.sh").touch()
        executable(root / "tools/uname", "echo aarch64")
        executable(root / "tools/cargo", """
echo "$@" >> "$ROOT/builds"
mkdir -p "target/$3"
for bin in cz-deck cz-sys; do
    echo "$bin $3" > "target/$3/$bin"
    chmod +x "target/$3/$bin"
done
""")
        executable(root / "tools/strip", "exit 0")
        executable(root / "tools/objdump", """
if [[ $1 == --version ]]; then echo version; else basename "$2" >> "$ROOT/audits"; fi
""")
        executable(root / "tools/ssh", """
case "$*" in
    -G*) echo 'controlpath mock' ;;
    *probe*) tar xzf - -C "$ROOT" manifest; echo /var/tmp/cz-live-sync.abc; echo files/usr/bin/cz-deck ;;
    *-xzf*) tar tzf - > "$ROOT/sent" ;;
    -t*) exit 0 ;;
    *) exit 1 ;;
esac
""")
        self.release = root / "work/prebuilt-shell"
        (self.release / "bin/cz-deck").write_text("release")
        (self.release / "bin/kali-usb-deck").write_text("a program")
        (self.release / "bin/cz-term").write_text("keep")
        (self.release / ".inputs.sha256").write_text("release stamp")
        self.env = dict(os.environ, ROOT=str(root), PREBUILT_SHELL_DIR=str(self.release),
                        PATH=f"{root}/tools:{os.environ['PATH']}")

    def invoke(self, *args, deploy=False, success=True):
        script = "deploy-live.sh" if deploy else "build-cz-shell.sh"
        result = subprocess.run([self.root / "scripts" / script, *args], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode == 0, success, result.stderr)

    def test_scope_keeps_other_programs_and_audit_passes(self):
        for name in ("cz-nfc", "cz-ota", "kali-usb-deck"):
            self.invoke("--fast", "--only", name)
        self.assertEqual((self.root / "audits").read_text().splitlines(), ["cz-deck", "cz-sys"])
        builds = (self.root / "builds").read_text().splitlines()
        self.assertEqual(builds, [f"build --profile dev-opt --locked -p {p}" for p in ("cz-deck", "cz-sys", "cz-deck")])
        fast = self.root / "work/prebuilt-shell-fast"
        self.assertEqual((fast / ".profile").read_text().strip(), "dev-opt")
        self.assertFalse((fast / ".inputs.sha256").exists())
        self.assertEqual((fast / "bin/cz-term").read_text(), "keep")
        self.assertEqual((fast / "bin/cz-deck").read_text().strip(), "cz-deck dev-opt")
        self.assertEqual(os.readlink(fast / "bin/kali-usb-deck"), "cz-deck")
        self.invoke("--only", "cz-deck")
        self.assertEqual((self.release / ".inputs.sha256").read_text(), "release stamp")
        self.assertEqual((self.release / "bin/cz-deck").read_text(), "release")
        self.assertEqual((self.release / "bin/kali-usb-deck").read_text(), "a program")

    def test_reject_unscoped_or_unsafe_input(self):
        for args in (("--only",), ("--only", "../czctl"), ("--only", "czctl", "--only", "cz-term")):
            self.invoke(*args, success=False)
        self.invoke("--only", "czctl", "--full", "mock", deploy=True, success=False)
        (self.root / "work/prebuilt-shell-fast").symlink_to(self.release)
        self.invoke("--fast", "--only", "cz-deck", success=False)
        self.assertFalse((self.root / "builds").exists())

    def test_deploy_only_the_selected_executable(self):
        self.invoke("mock", "--only", "kali-usb-deck", "--fast", deploy=True)
        self.assertEqual((self.root / "sent").read_text().splitlines(), ["_deploy_remote.sh", "files/usr/bin/cz-deck"])
        manifest = (self.root / "manifest").read_text()
        self.assertRegex(manifest, r"^f\t0755\t[a-f0-9]{64}\tusr/bin/cz-deck\nl\t-\tcz-deck\tusr/bin/kali-usb-deck\n$")

    def test_remote_restarts_only_for_changed_services(self):
        deploy = (SCRIPTS / "deploy-live.sh").read_text()
        remote = deploy.split("<<'SCOPED'\n")[1].split("\nSCOPED\n")[0]
        script = self.root / "remote"
        script.write_text(remote.replace("/run/cz-mtp-update.lock", "lock")
                          .replace("/sys/kernel/config/", "./config/")
                          .replace('  /$path"', '  $CZ_DEPLOY_ROOT/$path"'))
        executable(self.root / "tools/systemctl", """
if [[ $1 == is-active ]]; then exit 3; fi
echo "$@" >> "$ROOT/restarts"
""")
        executable(self.root / "tools/pgrep", "exit 1")
        shutil.copy(SCRIPTS / "lib/live_files.py", self.root)
        env = dict(self.env, CZ_DEPLOY_ROOT=str(self.root / "device"))
        files = self.root / "files"
        (files / "usr/bin").mkdir(parents=True)
        old = self.root / "device/usr/bin/kali-usb-deck"
        old.parent.mkdir(parents=True)
        executable(old, "exit 1")
        link = files / "usr/bin/kali-usb-deck"
        link.symlink_to("cz-deck")
        for name in ("cz-deck", "czctl", "cz-mesh-pipe"):
            program = files / "usr/bin" / name
            executable(program, "exit 0")
            if name != "cz-deck":
                link.unlink(missing_ok=True)
            manifest = subprocess.check_output(["python3", "-I", self.root / "live_files.py", "list", files])
            (self.root / "manifest").write_bytes(manifest)
            subprocess.run(["bash", script], check=True, env=env, capture_output=True)
            self.assertEqual((self.root / "device/usr/bin" / name).read_bytes(), program.read_bytes())
            program.unlink()
            subprocess.run(["bash", script], check=True, env=env, capture_output=True)
        self.assertEqual(os.readlink(old), "cz-deck")
        self.assertEqual(old.read_bytes(), (old.parent / "cz-deck").read_bytes())
        self.assertEqual((self.root / "restarts").read_text().splitlines(),
                         ["try-restart czctl.service", "try-restart cz-mesh-listen.service"])

    def test_scoped_flipctl_syncs_remote_assets_and_licenses(self):
        remote_src = self.root / "shell/crates/flipper-ui/src/remote"
        (remote_src / "xterm").mkdir(parents=True)
        (remote_src / "novnc-1.6.0").mkdir(parents=True)
        (remote_src / "mod.rs").write_text("// rust source excluded\n")
        (remote_src / "page.html").write_text("<html>page</html>\n")
        (remote_src / "xterm/xterm.js").write_text("console.log('xterm');\n")
        (remote_src / "xterm/LICENSE-xterm").write_text("MIT\n")
        (remote_src / "novnc-1.6.0/LICENSE.txt").write_text("MPL-2.0\n")

        executable(self.root / "tools/cargo", """
echo "$@" >> "$ROOT/builds"
mkdir -p "target/$3"
echo "flipctl $3" > "target/$3/flipctl"
chmod +x "target/$3/flipctl"
""")
        executable(self.root / "tools/ssh", """
case "$*" in
    -G*) echo 'controlpath mock' ;;
    *probe*)
        tar xzf - -C "$ROOT" manifest
        echo /var/tmp/cz-live-sync.abc
        echo files/usr/bin/czctl
        echo files/usr/share/czctl/assets/remote/page.html
        echo files/usr/share/czctl/assets/remote/xterm/LICENSE-xterm
        ;;
    *-xzf*) tar tzf - > "$ROOT/sent" ;;
    -t*) exit 0 ;;
    *) exit 1 ;;
esac
""")
        executable(self.root / "tools/readelf", "echo 'Shared library: [libc.so.6]'")
        self.invoke("--only", "flipctl", "--fast", success=False)
        self.assertFalse((self.root / "work/prebuilt-shell-fast/bin/czctl").exists())
        executable(self.root / "tools/readelf", "echo 'Shared library: [libzstd.so.1]'")
        self.invoke("mock", "--only", "flipctl", "--fast", deploy=True)
        fast_remote = self.root / "work/prebuilt-shell-fast/share/czctl/assets/remote"
        self.assertFalse((fast_remote / "mod.rs").exists())
        self.assertTrue((fast_remote / "xterm/LICENSE-xterm").is_file())
        self.assertTrue((fast_remote / "novnc-1.6.0/LICENSE.txt").is_file())
        manifest = (self.root / "manifest").read_text()
        self.assertIn("usr/bin/czctl\n", manifest)
        self.assertIn("usr/share/czctl/assets/remote/xterm/LICENSE-xterm\n", manifest)
        self.assertIn("d\t-\t-\tusr/share/czctl/assets/remote\n", manifest)
        sent = (self.root / "sent").read_text().splitlines()
        self.assertIn("files/usr/bin/czctl", sent)
        self.assertIn("files/usr/share/czctl/assets/remote/xterm/LICENSE-xterm", sent)
