"""Tests for XDG desktop/CLI config seeding, legacy migration, and M5 launcher sync."""

from __future__ import annotations

import contextlib
import hashlib
import importlib.util
import io
import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS_DIR = REPO_ROOT / "scripts"
CTL_SCRIPT = SCRIPTS_DIR / "cz-desktop-ctl"
SESSION_SCRIPT = SCRIPTS_DIR / "cz-desktop-session"
BROWSER_SCRIPT = SCRIPTS_DIR / "cz-browser"
OV_SCRIPT = SCRIPTS_DIR / "cz-ov"
LAUNCHER_SCRIPT = SCRIPTS_DIR / "configure-kali-launcher.py"


def load_launcher_module():
    spec = importlib.util.spec_from_file_location("configure_kali_launcher", LAUNCHER_SCRIPT)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class LauncherConfigSyncTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.mod = load_launcher_module()
        self.return_key = self.mod.desktop_config_key(self.mod.RETURN_DESKTOP)

    def test_seeds_return_key_preserves_user_zero_and_resets_with_flag(self):
        subprocess.run(
            ["python3", str(LAUNCHER_SCRIPT), str(self.root)],
            check=True,
            capture_output=True,
            text=True,
        )
        kali_cfg = self.root / "home/kali/.config/cardputerzero/config.json"
        skel_cfg = self.root / "etc/skel/.config/cardputerzero/config.json"
        self.assertEqual(json.loads(kali_cfg.read_text())[self.return_key], 1)
        self.assertEqual(json.loads(skel_cfg.read_text())[self.return_key], 1)

        kali_cfg.write_text(
            json.dumps({self.return_key: 0, "dark_time": 300, "volume": 55}, indent=2) + "\n",
            encoding="utf-8",
        )
        subprocess.run(
            ["python3", str(LAUNCHER_SCRIPT), str(self.root)],
            check=True,
            capture_output=True,
            text=True,
        )
        after_sync = json.loads(kali_cfg.read_text())
        self.assertEqual(after_sync[self.return_key], 0)
        self.assertEqual(after_sync["dark_time"], 300)
        self.assertEqual(after_sync["volume"], 55)

        subprocess.run(
            ["python3", str(LAUNCHER_SCRIPT), str(self.root), "--reset"],
            check=True,
            capture_output=True,
            text=True,
        )
        after_reset = json.loads(kali_cfg.read_text())
        self.assertEqual(after_reset[self.return_key], 1)
        self.assertEqual(after_reset["dark_time"], 300)
        self.assertEqual(after_reset["volume"], 55)

    def test_renames_the_dual_boot_card(self):
        card = self.root / "usr/share/APPLaunch/applications/kali-boot-stock.desktop"
        card.parent.mkdir(parents=True)
        card.write_text(
            "[Desktop Entry]\nName=Stock CP0 OS\nComment=Reboot into Stock CardputerZero OS\n"
            "Exec=/usr/bin/cz-boot-stock\nIcon=share/images/kali_menu_100.png\n"
        )
        subprocess.run(["python3", str(LAUNCHER_SCRIPT), str(self.root)], check=True, capture_output=True)
        self.assertEqual(
            card.read_text(),
            "[Desktop Entry]\nName=Original OS\nComment=Reboot into the OS installed before Kali\n"
            f"Exec=/usr/bin/cz-boot-stock\nIcon=share/images/{self.mod.RETURN_ICON}\n",
        )

    def test_targeted_ownership_never_chowns_existing_config_or_skel(self):
        etc_dir = self.root / "etc"
        etc_dir.mkdir(parents=True)
        (etc_dir / "passwd").write_text(
            "root:x:0:0:root:/root:/bin/bash\n"
            "kali:x:1042:1043:Kali:/home/kali:/usr/bin/zsh\n",
            encoding="utf-8",
        )
        existing_cfg = self.root / "home/kali/.config"
        sibling = existing_cfg / "other-tool"
        sibling.mkdir(parents=True)
        (sibling / "settings.conf").write_text("keep=1\n", encoding="utf-8")

        chowned: list[tuple[Path, int, int]] = []

        def fake_chown(p, uid, gid):
            chowned.append((Path(p), uid, gid))

        with contextlib.redirect_stdout(io.StringIO()):
            self.mod.configure_launcher(
                self.root,
                reset=False,
                chown_fn=fake_chown,
                is_root=True,
            )
        chowned_dirs = [p for p, _, _ in chowned if p.is_dir()]
        self.assertEqual(
            chowned_dirs,
            [(self.root / "home/kali/.config/cardputerzero").resolve()],
        )
        for p, uid, gid in chowned:
            self.assertEqual((uid, gid), (1042, 1043))
            self.assertNotIn("etc/skel", p.as_posix())
            self.assertNotEqual(p, existing_cfg.resolve())
            self.assertNotEqual(p, sibling.resolve())


class DesktopXdgEnsureTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        shutil.copytree(
            REPO_ROOT / "overlays/rootfs/etc/skel",
            self.root / "etc/skel",
            dirs_exist_ok=True,
        )
        shutil.copytree(
            REPO_ROOT / "overlays/rootfs/usr/share/czctl",
            self.root / "usr/share/czctl",
            dirs_exist_ok=True,
        )
        desktop_share = self.root / "usr/share/czctl/desktop"
        desktop_share.mkdir(parents=True, exist_ok=True)
        for name in ("sway-config", "foot.ini", "fuzzel.ini"):
            shutil.copy2(REPO_ROOT / "overlays/desktop" / name, desktop_share / name)

    def run_ensure(self, *extra_args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["bash", str(CTL_SCRIPT), "ensure-xdg", "--root", str(self.root), *extra_args],
            check=True,
            capture_output=True,
            text=True,
        )

    def test_seeds_xdg_configs_with_includes_when_missing(self):
        self.run_ensure()
        cfg = self.root / "home/kali/.config"

        sway_txt = (cfg / "sway/config").read_text(encoding="utf-8")
        self.assertIn("include /usr/share/czctl/desktop/sway-config", sway_txt)
        self.assertIn("include ~/.config/sway/config.d/*.conf", sway_txt)

        foot_txt = (cfg / "foot/foot.ini").read_text(encoding="utf-8")
        self.assertIn("\ninclude=/usr/share/czctl/desktop/foot.ini\n", "\n" + foot_txt)

        fuzzel_txt = (cfg / "fuzzel/fuzzel.ini").read_text(encoding="utf-8")
        self.assertIn("\ninclude=/usr/share/czctl/desktop/fuzzel.ini\n", "\n" + fuzzel_txt)

        chawan_txt = (cfg / "chawan/config.toml").read_text(encoding="utf-8")
        base_txt = (REPO_ROOT / "overlays/rootfs/usr/share/czctl/chawan/base.toml").read_text(
            encoding="utf-8"
        )
        self.assertEqual(chawan_txt, base_txt)

    def test_migrates_user_modified_legacy_etc_and_retires_stock_etc(self):
        etc_desktop = self.root / "etc/czctl/desktop"
        etc_desktop.mkdir(parents=True, exist_ok=True)
        (self.root / "etc/czctl/chawan").mkdir(parents=True, exist_ok=True)
        (self.root / "etc/czctl/tealdeer").mkdir(parents=True, exist_ok=True)

        custom_foot = "[main]\nfont=JetBrains Mono:size=13\npad=12x10\n"
        (etc_desktop / "foot.ini").write_text(custom_foot, encoding="utf-8")

        custom_fuzzel = (
            "[main]\nlines=18\nterminal=/usr/bin/foot -c /etc/czctl/desktop/foot.ini -e\n"
        )
        (etc_desktop / "fuzzel.ini").write_text(custom_fuzzel, encoding="utf-8")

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
        self.assertEqual(
            hashlib.sha256(stock_sway).hexdigest(),
            "9d46edd545637699bee3360e493336a2b0737d2bb9037f8cb4a9b7f0508192b9",
        )
        (etc_desktop / "sway-config").write_bytes(stock_sway)

        stock_chawan = (
            (REPO_ROOT / "overlays/rootfs/usr/share/czctl/chawan/base.toml")
            .read_text(encoding="utf-8")
            .replace("/usr/share/czctl/chawan/base.toml", "/etc/czctl/chawan/config.toml", 1)
            .replace("handheld UI", "\x46lipper UI", 1)
            .encode("utf-8")
        )
        self.assertEqual(
            hashlib.sha256(stock_chawan).hexdigest(),
            "8b359723b5716eb3c7fdd65937db583a1b95ac3a4a5dede774e45bf033b67b71",
        )
        user_chawan = self.root / "home/kali/.config/chawan/config.toml"
        user_chawan.parent.mkdir(parents=True, exist_ok=True)
        user_chawan.write_bytes(stock_chawan)

        (self.root / "etc/czctl/chawan/config.toml").write_bytes(stock_chawan)
        (self.root / "etc/czctl/ov-config.yaml").write_text("QuitSmall: true\n", encoding="utf-8")
        (self.root / "etc/czctl/tealdeer/config.toml").write_text("[display]\n", encoding="utf-8")

        self.run_ensure()

        cfg = self.root / "home/kali/.config"
        self.assertEqual((cfg / "foot/foot.ini").read_text(encoding="utf-8"), custom_foot)
        migrated_fuzzel = (cfg / "fuzzel/fuzzel.ini").read_text(encoding="utf-8")
        self.assertIn("lines=18", migrated_fuzzel)
        self.assertIn("terminal=/usr/bin/foot -e", migrated_fuzzel)
        self.assertNotIn("/etc/czctl/desktop/foot.ini", migrated_fuzzel)
        self.assertIn(
            "include /usr/share/czctl/desktop/sway-config",
            (cfg / "sway/config").read_text(encoding="utf-8"),
        )
        self.assertIn(
            "/usr/share/czctl/chawan/base.toml",
            user_chawan.read_text(encoding="utf-8"),
        )
        self.assertFalse((self.root / "etc/czctl/desktop").exists())
        self.assertFalse((self.root / "etc/czctl/chawan").exists())
        self.assertEqual((self.root / "etc/czctl/ov-config.yaml").read_text(encoding="utf-8"), "QuitSmall: true\n")
        self.assertTrue((self.root / "etc/czctl/tealdeer/config.toml").exists(), "edited, and nothing else holds it")

    def test_an_edit_in_etc_goes_only_when_the_user_config_has_it(self):
        legacy = self.root / "etc/czctl/desktop/foot.ini"
        legacy.parent.mkdir(parents=True)
        legacy.write_text("[main]\nfont=mine\n", encoding="utf-8")
        own = self.root / "home/kali/.config/foot/foot.ini"
        own.parent.mkdir(parents=True)
        own.write_text("[main]\nfont=other\n", encoding="utf-8")
        self.run_ensure()
        self.assertEqual(legacy.read_text(encoding="utf-8"), "[main]\nfont=mine\n")
        self.assertEqual(own.read_text(encoding="utf-8"), "[main]\nfont=other\n")
        own.write_text("[main]\nfont=mine\n", encoding="utf-8")
        self.run_ensure()
        self.assertFalse(legacy.exists())

    def test_never_overwrites_user_xdg_edits_unless_reset_is_passed(self):
        self.run_ensure()
        cfg = self.root / "home/kali/.config"

        foot_file = cfg / "foot/foot.ini"
        chawan_file = cfg / "chawan/config.toml"
        user_foot = "include=/usr/share/czctl/desktop/foot.ini\n\n[main]\nfont=monospace:size=14\n"
        user_chawan = "[buffer]\nimages = false\nscripting = true\n"
        foot_file.write_text(user_foot, encoding="utf-8")
        chawan_file.write_text(user_chawan, encoding="utf-8")

        self.run_ensure()
        self.assertEqual(foot_file.read_text(encoding="utf-8"), user_foot)
        self.assertEqual(chawan_file.read_text(encoding="utf-8"), user_chawan)

        self.run_ensure("--reset")
        self.assertEqual(
            foot_file.read_text(encoding="utf-8"),
            (self.root / "etc/skel/.config/foot/foot.ini").read_text(encoding="utf-8"),
        )
        self.assertEqual(
            chawan_file.read_text(encoding="utf-8"),
            (self.root / "etc/skel/.config/chawan/config.toml").read_text(encoding="utf-8"),
        )


class RuntimeCallersTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)

    def test_cz_ov_resolves_usr_share_config_and_respects_user_override(self):
        sys_root = self.tmp / "sys"
        home = self.tmp / "home"
        bin_dir = self.tmp / "bin"
        (sys_root / "usr/share/czctl/ov").mkdir(parents=True)
        share_cfg = sys_root / "usr/share/czctl/ov/config.yaml"
        share_cfg.write_text("QuitSmall: true\n", encoding="utf-8")
        home.mkdir()
        bin_dir.mkdir()

        fake_ov = bin_dir / "ov"
        fake_ov.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\n', encoding="utf-8")
        fake_ov.chmod(0o755)

        env = {
            **os.environ,
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "CZ_OV_BIN": str(fake_ov),
            "CZ_OV_ROOT": str(sys_root),
        }
        out = subprocess.check_output(
            ["bash", str(OV_SCRIPT), "--cli", "sample.txt"],
            env=env,
            text=True,
        ).splitlines()
        self.assertEqual(out, ["--config", str(share_cfg), "-m", "cli", "sample.txt"])

        edited = sys_root / "etc/czctl/ov-config.yaml"
        edited.parent.mkdir(parents=True)
        edited.write_text("QuitSmall: false\n", encoding="utf-8")
        out = subprocess.check_output(["bash", str(OV_SCRIPT), "--cli", "sample.txt"], env=env, text=True).splitlines()
        self.assertEqual(out[:2], ["--config", str(edited)])
        edited.unlink()

        user_ov = home / ".config/ov/config.yaml"
        user_ov.parent.mkdir(parents=True)
        user_ov.write_text("QuitSmall: false\n", encoding="utf-8")
        out_user = subprocess.check_output(
            ["bash", str(OV_SCRIPT), "--cli", "sample.txt"],
            env=env,
            text=True,
        ).splitlines()
        self.assertEqual(out_user, ["-m", "cli", "sample.txt"])

    def test_cz_browser_seeds_from_usr_share_without_clobbering_user_edits(self):
        sys_root = self.tmp / "sys"
        home = self.tmp / "home"
        bin_dir = self.tmp / "bin"
        base_dir = sys_root / "usr/share/czctl/chawan"
        base_dir.mkdir(parents=True)
        base_toml = base_dir / "base.toml"
        shutil.copy2(
            REPO_ROOT / "overlays/rootfs/usr/share/czctl/chawan/base.toml",
            base_toml,
        )
        home.mkdir()
        bin_dir.mkdir()

        fake_cha = bin_dir / "cha"
        fake_cha.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\n', encoding="utf-8")
        fake_cha.chmod(0o755)

        env = {
            **os.environ,
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "XDG_DATA_HOME": str(home / ".local/share"),
            "CZ_CHAWAN_ROOT": str(sys_root),
            "PATH": f"{bin_dir}:{os.environ['PATH']}",
        }
        out = subprocess.check_output(
            ["sh", str(BROWSER_SCRIPT), "https://kali.org"],
            env=env,
            text=True,
        ).splitlines()
        self.assertEqual(out, ["https://kali.org"])

        seeded = home / ".config/chawan/config.toml"
        self.assertTrue(seeded.is_file())
        self.assertEqual(seeded.read_text(encoding="utf-8"), base_toml.read_text(encoding="utf-8"))
        self.assertTrue((home / ".local/share/chawan/bookmark.md").is_file())

        custom = "[buffer]\nimages = false\n"
        seeded.write_text(custom, encoding="utf-8")
        subprocess.run(
            ["sh", str(BROWSER_SCRIPT), "https://kali.org"],
            env=env,
            check=True,
            capture_output=True,
            text=True,
        )
        self.assertEqual(seeded.read_text(encoding="utf-8"), custom)

    def test_a_dismissed_guide_starts_no_python_with_the_desktop(self):
        config = (REPO_ROOT / "overlays/desktop/sway-config").read_text(encoding="utf-8")
        starts = re.findall(r"^\s*(.*\S)\s+/usr/bin/cz-tiling-tutorial(.*)$", config, re.M)
        self.assertEqual([args for start, args in starts if start.startswith("bindsym ")], [""] * 5)
        command, = re.findall(r"^exec (.*/usr/bin/cz-tiling-tutorial .*)$", config, re.M)
        guide = self.tmp / "guide"
        guide.write_text('#!/bin/sh\necho "guide $*"\n')
        guide.chmod(0o755)
        home = self.tmp / "home of kali"
        tutorial = (REPO_ROOT / "scripts/cz-tiling-tutorial").read_text(encoding="utf-8")
        marker = home / re.search(r'^DISMISS_FILE = os.path.expanduser\("~/(.+)"\)$', tutorial, re.M)[1]
        marker.parent.mkdir(parents=True)

        def start():
            # sway gives the text after "exec" to sh.
            cmd = ["sh", "-c", command.replace("/usr/bin/cz-tiling-tutorial", str(guide))]
            done = subprocess.run(cmd, env={"PATH": "/usr/bin:/bin", "HOME": str(home)}, capture_output=True, text=True)
            return done.returncode, done.stdout + done.stderr

        self.assertEqual(start(), (0, "guide --autostart\n"))
        marker.write_text("1\n")
        self.assertEqual(start(), (0, ""))
        marker.unlink()
        self.assertEqual(start(), (0, "guide --autostart\n"))

    def test_desktop_base_configs_and_session_runtime_dropin(self):
        sway_base = (REPO_ROOT / "overlays/desktop/sway-config").read_text(encoding="utf-8")
        self.assertIn("bar bar-0 {", sway_base)
        self.assertIn("include /run/user/*/cz-sway-runtime-*.conf", sway_base)
        self.assertNotIn("/etc/czctl/desktop/", sway_base)

        fuzzel_base = (REPO_ROOT / "overlays/desktop/fuzzel.ini").read_text(encoding="utf-8")
        self.assertIn("terminal=/usr/bin/foot -e", fuzzel_base)
        self.assertNotIn("/etc/czctl/desktop/", fuzzel_base)

        ctl_txt = CTL_SCRIPT.read_text(encoding="utf-8")
        self.assertNotIn("-c /etc/czctl/desktop/foot.ini", ctl_txt)
        self.assertNotIn("--config=/etc/czctl/desktop/fuzzel.ini", ctl_txt)

        home = self.tmp / "session-home"
        run_dir = self.tmp / "runtime"
        bin_dir = self.tmp / "session-bin"
        home.mkdir()
        run_dir.mkdir()
        bin_dir.mkdir()

        fake_sway = bin_dir / "sway"
        fake_sway.write_text('#!/bin/sh\nprintf "ARGS:%s\\n" "$*"\n', encoding="utf-8")
        fake_sway.chmod(0o755)

        env = {
            **os.environ,
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "XDG_RUNTIME_DIR": str(run_dir),
            "CZ_DESKTOP_CTL_BIN": str(CTL_SCRIPT),
            "CZ_SWAY_RUNTIME_DIR": str(run_dir),
            "CZ_SWAY_BIN": str(fake_sway),
            "CZ_XWAYLAND_BIN": str(bin_dir / "missing-Xwayland"),
        }
        res = subprocess.run(
            ["bash", str(SESSION_SCRIPT)],
            env=env,
            check=True,
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.stdout.strip(), "ARGS:")
        self.assertTrue((home / ".config/sway/config").is_file())
        self.assertTrue((home / ".config/foot/foot.ini").is_file())
        self.assertTrue((home / ".config/fuzzel/fuzzel.ini").is_file())
        rt_conf = run_dir / f"cz-sway-runtime-{os.getuid()}.conf"
        self.assertEqual(rt_conf.read_text(encoding="utf-8").strip(), "xwayland disable")

        fake_xw = bin_dir / "Xwayland"
        fake_xw.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        fake_xw.chmod(0o755)
        env["CZ_XWAYLAND_BIN"] = str(fake_xw)
        subprocess.run(
            ["bash", str(SESSION_SCRIPT)],
            env=env,
            check=True,
            capture_output=True,
            text=True,
        )
        self.assertEqual(rt_conf.read_text(encoding="utf-8").strip(), "# Xwayland available")

    def test_on_ready_runs_once_with_and_without_the_base_config(self):
        for base_config in (True, False):
            with self.subTest(base_config=base_config):
                run_dir = self.tmp / f"run-{base_config}"
                run_dir.mkdir()
                calls = run_dir / "calls"
                fake_sway = run_dir / "sway"
                # The real sway names its socket after its pid, which the session script hands over.
                fake_sway.write_text(
                    "#!/usr/bin/python3\nimport os, socket, time\n"
                    f"s = socket.socket(socket.AF_UNIX); s.bind(f'{run_dir}/sway-ipc.{{os.getuid()}}.{{os.getpid()}}.sock')\n"
                    + (f"os.symlink(s.getsockname(), '{run_dir}/cz-desktop-sway.sock')\n" if base_config else "")
                    + f"end = time.time() + {1 if base_config else 8}\n"
                    f"while time.time() < end and not os.path.exists('{calls}'): time.sleep(0.05)\n",
                    encoding="utf-8",
                )
                fake_msg = run_dir / "swaymsg"
                fake_msg.write_text(f'#!/bin/sh\necho "$*" >> "{calls}"\n', encoding="utf-8")
                for f in (fake_sway, fake_msg):
                    f.chmod(0o755)
                home = run_dir / "home"
                (home / ".config/sway").mkdir(parents=True)
                config = home / ".config/sway/config"
                config.write_text("# my own\n", encoding="utf-8")
                subprocess.run(
                    ["bash", str(SESSION_SCRIPT)],
                    env={
                        **os.environ, "HOME": str(home), "XDG_CONFIG_HOME": str(home / ".config"),
                        "XDG_RUNTIME_DIR": str(run_dir), "CZ_SWAY_RUNTIME_DIR": str(run_dir),
                        "CZ_DESKTOP_CTL_BIN": str(CTL_SCRIPT), "CZ_SWAY_BIN": str(fake_sway), "CZ_SWAYMSG_BIN": str(fake_msg),
                    },
                    check=True, capture_output=True,
                )
                self.assertEqual(config.read_text(encoding="utf-8"), "# my own\n")
                if base_config:
                    self.assertFalse(calls.exists())
                else:
                    self.assertRegex(calls.read_text(encoding="utf-8"), r"^-s \S+/sway-ipc\.\d+\.\d+\.sock exec \S+cz-desktop-ctl on-ready\n$")


if __name__ == "__main__":
    unittest.main()
