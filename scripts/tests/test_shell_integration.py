"""Subprocess and PTY integration tests for /etc/czctl and /etc/profile.d shell hooks."""

from __future__ import annotations

import os
import pty
import select
import shutil
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
OVERLAY_ROOTFS = REPO_ROOT / "overlays" / "rootfs"
SHELL_INTEGRATION_SH = OVERLAY_ROOTFS / "etc" / "czctl" / "shell-integration.sh"
COMPLETION_ZSH = OVERLAY_ROOTFS / "etc" / "czctl" / "completion.zsh"
PROFILE_CLI_QOL_SH = OVERLAY_ROOTFS / "etc" / "profile.d" / "cz-cli-qol.sh"
PROFILE_EDITOR_SH = OVERLAY_ROOTFS / "etc" / "profile.d" / "cz-editor.sh"
PROFILE_TUNNEL_SH = OVERLAY_ROOTFS / "etc" / "profile.d" / "cz-tunnel.sh"
ZCOMPDUMP_SERVICE = REPO_ROOT / "overlays" / "systemd" / "cz-zcompdump.service"
ZCOMPDUMP_REFRESH = OVERLAY_ROOTFS / "usr" / "lib" / "czctl" / "zcompdump-refresh"


def _find_zsh() -> tuple[str | None, Path | None]:
    env_zsh = os.environ.get("CZ_TEST_ZSH")
    if env_zsh and os.access(env_zsh, os.X_OK):
        return env_zsh, None
    sys_zsh = shutil.which("zsh")
    if sys_zsh:
        return sys_zsh, None
    try:
        common = subprocess.check_output(
            ["git", "rev-parse", "--git-common-dir"],
            cwd=REPO_ROOT,
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
        rootfs = (REPO_ROOT / common).resolve().parent / "work" / "rootfs"
        cand = rootfs / "usr" / "bin" / "zsh"
        if cand.is_file() and os.access(cand, os.X_OK):
            return str(cand), rootfs
    except Exception:
        pass
    return None, None


ZSH_BIN, ZSH_ROOTFS = _find_zsh()
BASH_BIN = shutil.which("bash") or "/bin/bash"


class PtySession:
    """Minimal deterministic PTY harness for interactive zsh and bash prompt tests."""

    def __init__(self, argv: list[str], env: dict[str, str]) -> None:
        master, slave = pty.openpty()
        self.master: int | None = master
        try:
            self.proc = subprocess.Popen(
                argv,
                stdin=slave,
                stdout=slave,
                stderr=slave,
                env=env,
                close_fds=True,
                start_new_session=True,
            )
        finally:
            os.close(slave)
        self.buf = b""

    def read_until(self, needle: bytes, timeout: float = 5.0) -> bytes:
        assert self.master is not None
        deadline = time.monotonic() + timeout
        start = len(self.buf)
        while time.monotonic() < deadline:
            idx = self.buf.find(needle, start)
            if idx != -1:
                end = idx + len(needle)
                chunk = self.buf[start:end]
                self.buf = self.buf[end:]
                return chunk
            rem = max(0.01, min(0.1, deadline - time.monotonic()))
            rlist, _, _ = select.select([self.master], [], [], rem)
            if not rlist:
                continue
            try:
                data = os.read(self.master, 4096)
            except OSError:
                break
            if not data:
                break
            self.buf += data
        raise AssertionError(
            f"Timed out waiting for {needle!r}; tail={self.buf[start:][-600:]!r}"
        )

    def send(self, data: bytes) -> None:
        assert self.master is not None
        os.write(self.master, data)

    def close(self) -> None:
        if self.master is not None:
            try:
                os.write(self.master, b"\x15exit\r")
            except OSError:
                pass
        try:
            self.proc.wait(timeout=2.0)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait(timeout=2.0)
        if self.master is not None:
            try:
                os.close(self.master)
            except OSError:
                pass
            self.master = None


class ShellIntegrationTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="cz-shell-int-")
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.home = self.tmp / "home"
        self.home.mkdir()
        self.run_dir = self.tmp / "run-tunnel"
        self.run_dir.mkdir()
        self.rootfs = self._make_fake_rootfs()

    def _make_fake_rootfs(self) -> Path:
        root = self.tmp / "rootfs"
        (root / "etc" / "czctl" / "tealdeer").mkdir(parents=True)
        (root / "etc" / "profile.d").mkdir(parents=True)
        (root / "usr" / "bin").mkdir(parents=True)

        shutil.copy2(SHELL_INTEGRATION_SH, root / "etc" / "czctl" / "shell-integration.sh")
        shutil.copy2(COMPLETION_ZSH, root / "etc" / "czctl" / "completion.zsh")
        shutil.copy2(
            OVERLAY_ROOTFS / "usr" / "share" / "czctl" / "tealdeer" / "config.toml",
            root / "etc" / "czctl" / "tealdeer" / "config.toml",
        )
        shutil.copy2(PROFILE_CLI_QOL_SH, root / "etc" / "profile.d" / "cz-cli-qol.sh")
        shutil.copy2(PROFILE_EDITOR_SH, root / "etc" / "profile.d" / "cz-editor.sh")
        shutil.copy2(PROFILE_TUNNEL_SH, root / "etc" / "profile.d" / "cz-tunnel.sh")

        for tool in ("cz-ov", "ov"):
            p = root / "usr" / "bin" / tool
            p.write_text("#!/bin/sh\nexec cat \"$@\"\n", encoding="utf-8")
            p.chmod(0o755)
        return root

    def _base_env(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(self.home),
            "TERM": "xterm-256color",
            "CZ_ROOTFS": str(self.rootfs),
            "CZ_TUNNEL_RUN_DIR": str(self.run_dir),
        }
        if extra:
            env.update(extra)
        return env

    def _write_tunnel_active(self, tag: str = "[px:test]") -> None:
        (self.run_dir / "proxy.env").write_text(
            "export ALL_PROXY='socks5h://127.0.0.1:1080'\n"
            "export HTTP_PROXY='http://127.0.0.1:8080'\n",
            encoding="utf-8",
        )
        (self.run_dir / "prompt.tag").write_text(f"{tag}\n", encoding="utf-8")

    def _clear_tunnel(self) -> None:
        for name in ("proxy.env", "prompt.tag"):
            p = self.run_dir / name
            if p.exists():
                p.unlink()

    def _prepare_zdotdir(self, zshrc_body: str, *, kali_stock_styles: bool = False) -> Path:
        zdot = self.tmp / "zdot"
        zdot.mkdir(exist_ok=True)
        zshenv_lines: list[str] = []
        if ZSH_ROOTFS is not None:
            mod_dirs = sorted((ZSH_ROOTFS / "usr" / "lib").glob("*/zsh/*"))
            if mod_dirs:
                zshenv_lines.append(f"module_path=('{mod_dirs[0]}')")
            vcomp = ZSH_ROOTFS / "usr" / "share" / "zsh" / "vendor-completions"
            funcs = ZSH_ROOTFS / "usr" / "share" / "zsh" / "functions"
            zshenv_lines.append(
                f"fpath=('{vcomp}' '{funcs}'/**/*(/))"
            )
        (zdot / ".zshenv").write_text("\n".join(zshenv_lines) + "\n", encoding="utf-8")

        stock_comp = ""
        if kali_stock_styles:
            stock_comp = (
                "alias ip='ip --color=auto'\n"
                "autoload -Uz compinit\n"
                f"compinit -u -d '{zdot}/zcompdump'\n"
                "zstyle ':completion:*:*:*:*:*' menu select\n"
                "zstyle ':completion:*' format 'Completing %d'\n"
                "zstyle ':completion:*' select-prompt '%SScrolling active: current selection at %p%s'\n"
                "zstyle ':completion:*' completer _expand _complete\n"
            )

        # Simulate /etc/zsh/zshrc setting READNULLCMD and sourcing shell-integration.sh
        # before the user's ~/.zshrc runs.
        full_zshrc = (
            "READNULLCMD=${PAGER:-/usr/bin/pager}\n"
            "PROMPT='stock-zsh> '\n"
            f". '{self.rootfs}/etc/czctl/shell-integration.sh'\n"
            f"{stock_comp}"
            f"{zshrc_body}\n"
        )
        (zdot / ".zshrc").write_text(full_zshrc, encoding="utf-8")
        return zdot

    def _prepare_bashrc(self, bashrc_body: str) -> Path:
        rc = self.tmp / "bashrc"
        full_rc = (
            "PS1='stock-bash$ '\n"
            f". '{self.rootfs}/etc/czctl/shell-integration.sh'\n"
            f"{bashrc_body}\n"
        )
        rc.write_text(full_rc, encoding="utf-8")
        return rc

    def _require_zsh(self) -> str:
        if ZSH_BIN is None:
            self.skipTest("zsh binary not available")
        return ZSH_BIN

    def test_any_prompt_command_of_the_user_keeps_working_bash(self) -> None:
        self._write_tunnel_active("[px:test]")
        for tail in ("", ";", " ; ", " &", "\n", " # note"):
            for when in ("before", "after"):
                with self.subTest(tail=tail, when=when):
                    log = self.tmp / "pc.log"
                    log.unlink(missing_ok=True)
                    old = "$PROMPT_COMMAND; " if when == "after" else ""
                    user = f'mine() {{ echo x >> {log}; }}\nPROMPT_COMMAND="{old}mine{tail}"\n'
                    rc = self._prepare_bashrc(user if when == "after" else "")
                    if when == "before":
                        rc.write_text(user + rc.read_text(encoding="utf-8"), encoding="utf-8")
                    pty_sess = PtySession([BASH_BIN, "--noprofile", "--rcfile", str(rc), "-i"], self._base_env())
                    try:
                        out = b""
                        for cmd in (b"true\r", b"(exit 7)\r", b"echo done\r"):
                            out += pty_sess.read_until(b"\x1b]133;B\x07")
                            pty_sess.send(cmd)
                        out += pty_sess.read_until(b"\x1b]133;B\x07")
                    finally:
                        pty_sess.close()
                    self.assertNotIn(b"syntax error", out)
                    self.assertIn(b"\x1b]133;D;7\x07", out)
                    self.assertIn(b"[px:test]", out)
                    deadline = time.monotonic() + 3
                    while time.monotonic() < deadline and log.read_text().count("x") < 4:
                        time.sleep(0.02)
                    self.assertEqual(log.read_text().count("x"), 4)

    def test_starship_precmd_retains_osc133_and_px_across_prompts_bash(self) -> None:
        self._write_tunnel_active("[px:test]")
        rc = self._prepare_bashrc(
            'starship_precmd() { PS1="STAR_BASH> "; }\n'
            'PROMPT_COMMAND="${PROMPT_COMMAND:+$PROMPT_COMMAND; }starship_precmd"\n'
        )
        pty_sess = PtySession([BASH_BIN, "--noprofile", "--rcfile", str(rc), "-i"], self._base_env())
        self.addCleanup(pty_sess.close)

        p1 = pty_sess.read_until(b"\x1b]133;B\x07")
        self.assertIn(b"\x1b]133;A\x07", p1)
        self.assertIn(b"[px:test]", p1)
        self.assertIn(b"STAR_BASH> ", p1)
        self.assertEqual(p1.count(b"[px:test]"), 1)
        self.assertEqual(p1.count(b"\x1b]133;B\x07"), 1)

        pty_sess.send(b"printf 'P1=%s\\n' \"$PS1\"\r")
        p2 = pty_sess.read_until(b"\x1b]133;B\x07")
        self.assertIn(b"\x1b]133;C\x07", p2)
        self.assertIn(b"\x1b]133;D;0\x07", p2)
        self.assertEqual(p2.count(b"STAR_BASH> \x1b]133;B\x07"), 1)
        prompt_tail = p2.split(b"\x1b]133;A\x07", 1)[1]
        self.assertEqual(prompt_tail.count(b"[px:test]"), 1)
        self.assertEqual(prompt_tail.count(b"\x1b]133;B\x07"), 1)

        pty_sess.send(b"(exit 23)\r")
        p3 = pty_sess.read_until(b"\x1b]133;B\x07")
        self.assertIn(b"\x1b]133;D;23\x07", p3)
        prompt3_tail = p3.split(b"\x1b]133;A\x07", 1)[1]
        self.assertEqual(prompt3_tail.count(b"[px:test]"), 1)
        self.assertEqual(prompt3_tail.count(b"\x1b]133;B\x07"), 1)

        rc_arr = self._prepare_bashrc(
            'starship_precmd() { PS1="STAR_ARR> "; return 0; }\n'
            "PROMPT_COMMAND+=(starship_precmd)\n"
        )
        pty_arr = PtySession([BASH_BIN, "--noprofile", "--rcfile", str(rc_arr), "-i"], self._base_env())
        self.addCleanup(pty_arr.close)
        a1 = pty_arr.read_until(b"\x1b]133;B\x07")
        self.assertIn(b"[px:test]", a1)
        self.assertIn(b"STAR_ARR> ", a1)
        pty_arr.send(b"(exit 37)\r")
        a2 = pty_arr.read_until(b"\x1b]133;B\x07")
        self.assertIn(b"\x1b]133;D;37\x07", a2)
        a2_tail = a2.split(b"\x1b]133;A\x07", 1)[1]
        self.assertEqual(a2_tail.count(b"[px:test]"), 1)
        self.assertEqual(a2_tail.count(b"\x1b]133;B\x07"), 1)

    def test_starship_precmd_retains_osc133_and_px_across_prompts_zsh(self) -> None:
        zsh = self._require_zsh()
        self._write_tunnel_active("[px:test]")
        zdot = self._prepare_zdotdir(
            'starship_precmd() { PROMPT="STAR_ZSH> "; }\n'
            "precmd_functions+=(starship_precmd)\n"
        )
        env = self._base_env({"ZDOTDIR": str(zdot)})
        pty_sess = PtySession([zsh, "--no-globalrcs", "-i"], env)
        self.addCleanup(pty_sess.close)

        p1 = pty_sess.read_until(b"\x1b]133;B\x07")
        self.assertIn(b"\x1b]133;A\x07", p1)
        self.assertIn(b"[px:test]", p1)
        self.assertIn(b"STAR_ZSH> ", p1)
        self.assertEqual(p1.count(b"[px:test]"), 1)
        self.assertEqual(p1.count(b"\x1b]133;B\x07"), 1)

        pty_sess.send(b"(exit 19)\r")
        p2 = pty_sess.read_until(b"\x1b]133;B\x07")
        self.assertIn(b"\x1b]133;C\x07", p2)
        self.assertIn(b"\x1b]133;D;19\x07", p2)
        prompt2_tail = p2.split(b"\x1b]133;A\x07", 1)[1]
        self.assertIn(b"STAR_ZSH> ", prompt2_tail)
        self.assertEqual(prompt2_tail.count(b"[px:test]"), 1)
        self.assertEqual(prompt2_tail.count(b"\x1b]133;B\x07"), 1)

        pty_sess.send(b"true\r")
        p3 = pty_sess.read_until(b"\x1b]133;B\x07")
        prompt3_tail = p3.split(b"\x1b]133;A\x07", 1)[1]
        self.assertEqual(prompt3_tail.count(b"[px:test]"), 1)
        self.assertEqual(prompt3_tail.count(b"\x1b]133;B\x07"), 1)

    def test_login_zsh_keeps_sh_mode_out_of_the_plugins_of_the_user(self) -> None:
        zsh = self._require_zsh()
        self._write_tunnel_active("[px:test]")
        zdot = self._prepare_zdotdir(
            "plugin_start() {\n"
            "  eval 'plugin_key() {\n"
            "    local text=abc\n"
            "    print -r -- \"MODE=$(emulate) LEN=$(( $#text ))\"\n"
            "  }'\n"
            "}\n"
            "precmd_functions+=(plugin_start)\n"
        )
        (zdot / ".zprofile").write_text(
            f"""emulate sh -c 'for f in "{self.rootfs}"/etc/profile.d/*.sh; do . "$f"; done'\n""",
            encoding="utf-8",
        )
        env = self._base_env({"ZDOTDIR": str(zdot)})
        pty_sess = PtySession([zsh, "--no-globalrcs", "-l", "-i"], env)
        self.addCleanup(pty_sess.close)

        prompt = pty_sess.read_until(b"\x1b]133;B\x07")
        for _ in range(2):
            self.assertEqual(prompt.count(b"\x1b]133;A\x07"), 1)
            self.assertEqual(prompt.count(b"[px:test]"), 1)
            pty_sess.send(b"plugin_key\r")
            prompt = pty_sess.read_until(b"\x1b]133;B\x07")
            self.assertIn(b"MODE=zsh LEN=3", prompt)

    def test_interactive_dash_reads_the_file_without_a_syntax_error(self) -> None:
        dash = shutil.which("dash")
        if dash is None:
            self.skipTest("dash not available")
        done = subprocess.run(
            [dash, "-ic", '. "$CZ_ROOTFS/etc/czctl/shell-integration.sh"; alias ovs; echo went-on'],
            env=self._base_env(),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertNotIn("Syntax error", done.stderr)
        self.assertEqual(done.stdout.split("\n")[:2], ["ovs='cz-ov --cli'", "went-on"])

    def test_static_prompt_no_duplication_and_proxy_removal_strips_tag_bash_and_zsh(self) -> None:
        self._write_tunnel_active("[px:test]")
        rc = self._prepare_bashrc("PS1='STATIC_B$ '\n")
        pty_b = PtySession([BASH_BIN, "--noprofile", "--rcfile", str(rc), "-i"], self._base_env())
        self.addCleanup(pty_b.close)

        b1 = pty_b.read_until(b"\x1b]133;B\x07")
        self.assertEqual(b1.count(b"[px:test]"), 1)
        pty_b.send(b"true\r")
        b2 = pty_b.read_until(b"\x1b]133;B\x07").split(b"\x1b]133;A\x07", 1)[1]
        self.assertEqual(b2.count(b"[px:test]"), 1)
        self.assertEqual(b2.count(b"\x1b]133;B\x07"), 1)

        self._clear_tunnel()
        pty_b.send(b'printf "PROXY=%s\\n" "${ALL_PROXY:-NONE}"\r')
        b3_full = pty_b.read_until(b"\x1b]133;B\x07")
        b3_prompt = b3_full.split(b"\x1b]133;A\x07", 1)[1]
        self.assertNotIn(b"[px:test]", b3_prompt)
        self.assertIn(b"STATIC_B$ ", b3_prompt)
        self.assertEqual(b3_prompt.count(b"\x1b]133;B\x07"), 1)
        pty_b.send(b'printf "AFTER_PROXY=%s\\n" "${ALL_PROXY:-NONE}"\r')
        b4_full = pty_b.read_until(b"\x1b]133;B\x07")
        self.assertIn(b"AFTER_PROXY=NONE", b4_full)

        if ZSH_BIN is not None:
            self._write_tunnel_active("[px:test]")
            zdot = self._prepare_zdotdir("PROMPT='STATIC_Z%% '\n")
            pty_z = PtySession([ZSH_BIN, "--no-globalrcs", "-i"], self._base_env({"ZDOTDIR": str(zdot)}))
            self.addCleanup(pty_z.close)

            z1 = pty_z.read_until(b"\x1b]133;B\x07")
            self.assertEqual(z1.count(b"[px:test]"), 1)
            pty_z.send(b"true\r")
            z2 = pty_z.read_until(b"\x1b]133;B\x07").split(b"\x1b]133;A\x07", 1)[1]
            self.assertEqual(z2.count(b"[px:test]"), 1)
            self.assertEqual(z2.count(b"\x1b]133;B\x07"), 1)

            self._clear_tunnel()
            pty_z.send(b"true\r")
            z3 = pty_z.read_until(b"\x1b]133;B\x07").split(b"\x1b]133;A\x07", 1)[1]
            self.assertNotIn(b"[px:test]", z3)
            self.assertIn(b"STATIC_Z% ", z3)
            self.assertEqual(z3.count(b"\x1b]133;B\x07"), 1)

    def test_bash_nonzero_exit_code_survives_into_trailing_prompt_command_hooks(self) -> None:
        self._write_tunnel_active("[px:test]")
        rc = self._prepare_bashrc(
            "SEEN_EC=unset\n"
            "my_atuin_hook() { local ec=$?; SEEN_EC=$ec; return $ec; }\n"
            'PROMPT_COMMAND="${PROMPT_COMMAND}; my_atuin_hook"\n'
        )
        pty_b = PtySession([BASH_BIN, "--noprofile", "--rcfile", str(rc), "-i"], self._base_env())
        self.addCleanup(pty_b.close)

        pty_b.read_until(b"\x1b]133;B\x07")
        pty_b.send(b"(exit 42)\r")
        after_42 = pty_b.read_until(b"\x1b]133;B\x07")
        self.assertIn(b"\x1b]133;D;42\x07", after_42)

        pty_b.send(b'printf "CAPTURED_EC=%s\\n" "$SEEN_EC"\r')
        out = pty_b.read_until(b"\x1b]133;B\x07")
        self.assertIn(b"CAPTURED_EC=42", out)

        direct = subprocess.run(
            [
                BASH_BIN,
                "--noprofile",
                "--norc",
                "-i",
                "-c",
                f'. "{self.rootfs}/etc/czctl/shell-integration.sh"; '
                "trail() { printf 'TRAIL_EC=%d\\n' \"$?\"; }; "
                "(exit 42); _cz_tunnel_precmd; _cz_osc133_precmd >/dev/null; trail",
            ],
            env=self._base_env(),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("TRAIL_EC=42", direct.stdout)

    def test_p10k_and_preexisting_osc133_yield_injection(self) -> None:
        rc_p10k = self._prepare_bashrc(
            "POWERLEVEL9K_TERM_SHELL_INTEGRATION=true\n"
            "PS1='P10K_BASH> '\n"
        )
        pty_b1 = PtySession([BASH_BIN, "--noprofile", "--rcfile", str(rc_p10k), "-i"], self._base_env())
        self.addCleanup(pty_b1.close)
        out_b1 = pty_b1.read_until(b"P10K_BASH> ")
        self.assertNotIn(b"133;A", out_b1)
        pty_b1.send(b'printf "PS1_VAL=%s|PS0_VAL=%s\\n" "$PS1" "${PS0:-}"\r')
        val_b1 = pty_b1.read_until(b"P10K_BASH> ")
        self.assertNotIn(b"133;B", val_b1)
        self.assertNotIn(b"133;C", val_b1)

        rc_ext = self._prepare_bashrc(r"PS1='\[\e]133;P\a\]EXT_BASH> '" + "\n")
        pty_b2 = PtySession([BASH_BIN, "--noprofile", "--rcfile", str(rc_ext), "-i"], self._base_env())
        self.addCleanup(pty_b2.close)
        out_b2 = pty_b2.read_until(b"EXT_BASH> ")
        self.assertNotIn(b"133;A", out_b2)
        pty_b2.send(b'printf "B_COUNT=%s\\n" "$PS1"\r')
        val_b2 = pty_b2.read_until(b"EXT_BASH> ")
        self.assertNotIn(b"133;B", val_b2)

        if ZSH_BIN is not None:
            zdot_p10k = self._prepare_zdotdir(
                "POWERLEVEL9K_TERM_SHELL_INTEGRATION=true\n"
                "PROMPT='P10K_ZSH> '\n"
            )
            pty_z1 = PtySession(
                [ZSH_BIN, "--no-globalrcs", "-i"], self._base_env({"ZDOTDIR": str(zdot_p10k)})
            )
            self.addCleanup(pty_z1.close)
            out_z1 = pty_z1.read_until(b"P10K_ZSH> ")
            self.assertNotIn(b"133;A", out_z1)
            pty_z1.send(b'print -r -- "ZP=$PROMPT"\r')
            val_z1 = pty_z1.read_until(b"P10K_ZSH> ")
            self.assertNotIn(b"133;B", val_z1)

            zdot_ext = self._prepare_zdotdir("PROMPT=$'%{\\e]133;P\\a%}EXT_ZSH> '\n")
            pty_z2 = PtySession(
                [ZSH_BIN, "--no-globalrcs", "-i"], self._base_env({"ZDOTDIR": str(zdot_ext)})
            )
            self.addCleanup(pty_z2.close)
            out_z2 = pty_z2.read_until(b"EXT_ZSH> ")
            self.assertNotIn(b"133;A", out_z2)
            pty_z2.send(b'print -r -- "ZP2=$PROMPT"\r')
            val_z2 = pty_z2.read_until(b"EXT_ZSH> ")
            self.assertNotIn(b"133;B", val_z2)

    def test_zsh_vi_mode_binds_ignore_key_across_vicmd_viins_and_emacs(self) -> None:
        zsh = self._require_zsh()
        zdot = self._prepare_zdotdir(
            "export ZSH=/fake-omz\n"
            "bindkey -v\n"
            "PROMPT='VI_READY> '\n"
        )
        pty_z = PtySession([zsh, "--no-globalrcs", "-i"], self._base_env({"ZDOTDIR": str(zdot)}))
        self.addCleanup(pty_z.close)
        pty_z.read_until(b"\x1b]133;B\x07")

        cmd = (
            "for km in vicmd viins emacs; do "
            "print -r -- \"$km:990=$(bindkey -M $km '\\e[990~')|991=$(bindkey -M $km '\\e[991~')\"; "
            "done\r"
        )
        pty_z.send(cmd.encode("utf-8"))
        out = pty_z.read_until(b"\x1b]133;B\x07").decode("utf-8", "replace")
        for km in ("vicmd", "viins", "emacs"):
            self.assertIn(f'{km}:990="^[[990~" _cz_ignore_key|991="^[[991~" _cz_ignore_key', out)

    def test_zsh_framework_and_custom_tab_yield_vs_stock_completion(self) -> None:
        zsh = self._require_zsh()

        def inspect_zsh_completion(extra_zshrc: str) -> str:
            zdot = self._prepare_zdotdir(
                extra_zshrc + "\nPROMPT='COMP_CHECK> '\n",
                kali_stock_styles=True,
            )
            pty_z = PtySession([zsh, "--no-globalrcs", "-i"], self._base_env({"ZDOTDIR": str(zdot)}))
            try:
                pty_z.read_until(b"\x1b]133;B\x07")
                pty_z.send(
                    b"zstyle -g m ':completion:*:*:*:*:*' menu; "
                    b"zstyle -g c ':completion:*' completer; "
                    b"print -r -- \"MENU=${m[*]}|COMP=${c[*]}|TAB=$(bindkey '^I')\"\r"
                )
                return pty_z.read_until(b"\x1b]133;B\x07").decode("utf-8", "replace")
            finally:
                pty_z.close()

        stock_out = inspect_zsh_completion("")
        self.assertIn("MENU=yes=long-list select=long-list select interactive|", stock_out)
        self.assertIn("COMP=_cz_completing _expand _complete|", stock_out)

        for snippet, expected_tab in (
            ("ZSH=/home/user/.oh-my-zsh", '"^I" expand-or-complete'),
            ("ZIM_HOME=/home/user/.zim", '"^I" expand-or-complete'),
            ("enable-fzf-tab() { :; }", '"^I" expand-or-complete'),
            ("_autocomplete() { :; }", '"^I" expand-or-complete'),
            ("my_tab() { :; }; zle -N my_tab; bindkey '^I' my_tab", '"^I" my_tab'),
        ):
            yielded = inspect_zsh_completion(snippet)
            self.assertIn("MENU=select|", yielded, f"did not yield menu for: {snippet}")
            self.assertIn("COMP=_expand _complete|", yielded, f"did not yield completer for: {snippet}")
            self.assertIn(f"TAB={expected_tab}", yielded)

    def test_zsh_systemctl_first_and_second_tab_preserve_fast_unit_helper(self) -> None:
        zsh = self._require_zsh()
        comp_override = self.tmp / "unguarded-comp"
        comp_override.mkdir()
        src_candidates: list[Path] = []
        if ZSH_ROOTFS is not None:
            src_candidates.append(
                ZSH_ROOTFS / "usr" / "share" / "zsh" / "vendor-completions" / "_systemctl"
            )
        src_candidates.extend(
            [
                Path("/usr/share/zsh/vendor-completions/_systemctl"),
                Path("/usr/share/zsh/functions/Completion/Linux/_systemctl"),
                Path("/usr/share/zsh/functions/Completion/Unix/_systemctl"),
            ]
        )
        real_systemctl = next((p for p in src_candidates if p.is_file()), None)
        if real_systemctl is None:
            self.skipTest("_systemctl completion definition not found")

        # Strip (( $+functions[...] )) || guards to reproduce upstream Completion/Linux/_systemctl clobbering
        raw_src = real_systemctl.read_text(encoding="utf-8")
        unguarded_src = (
            raw_src.replace("(( $+functions[_systemctl_really_all_units] )) ||\n", "")
            .replace("(( $+functions[_systemctl_restartable_units] )) ||\n", "")
            .replace("(( $+functions[_systemctl_startable_units] )) ||\n", "")
        )
        (comp_override / "_systemctl").write_text(unguarded_src, encoding="utf-8")

        fake_bin = self.tmp / "fake-bin"
        fake_units = self.tmp / "fake-units"
        fake_bin.mkdir()
        fake_units.mkdir()
        for unit in ("cz-fast-alpha.service", "cz-fast-beta.service"):
            (fake_units / unit).write_text("[Unit]\n", encoding="utf-8")

        systemd_path = fake_bin / "systemd-path"
        systemd_path.write_text(f"#!/bin/sh\necho '{fake_units}'\n", encoding="utf-8")
        systemd_path.chmod(0o755)

        systemctl_bin = fake_bin / "systemctl"
        systemctl_bin.write_text(
            "#!/bin/sh\n"
            'case "$*" in\n'
            "  *list-unit-files*) echo 'cz-slow-clobbered.service enabled' ;;\n"
            "esac\n",
            encoding="utf-8",
        )
        systemctl_bin.chmod(0o755)

        zdot = self._prepare_zdotdir(
            f"fpath=('{comp_override}' $fpath)\n"
            "autoload -Uz compinit\n"
            f"compinit -u -d '{self.tmp}/zcd-sys'\n"
            "PROMPT='SYS_READY> '\n"
        )
        env = self._base_env(
            {
                "ZDOTDIR": str(zdot),
                "PATH": f"{fake_bin}:{os.environ.get('PATH', '/usr/bin:/bin')}",
            }
        )
        pty_z = PtySession([zsh, "--no-globalrcs", "-i"], env)
        self.addCleanup(pty_z.close)
        pty_z.read_until(b"\x1b]133;B\x07")

        pty_z.send(b"systemctl status cz-fast-\t")
        first_tab = pty_z.read_until(b"cz-fast-beta.service")
        self.assertIn(b"cz-fast-alpha.service", first_tab)
        self.assertNotIn(b"clobbered", first_tab)

        pty_z.send(b"\x15\r")
        pty_z.read_until(b"\x1b]133;B\x07")
        pty_z.send(b"systemctl status cz-fast-\t")
        second_tab = pty_z.read_until(b"cz-fast-beta.service")
        self.assertIn(b"cz-fast-alpha.service", second_tab)
        self.assertNotIn(b"clobbered", second_tab)

        zdot_custom = self._prepare_zdotdir(
            "autoload -Uz compinit\n"
            f"compinit -u -d '{self.tmp}/zcd-custom'\n"
            "_systemctl() { compadd custom-user-unit.service; }\n"
            "compdef _systemctl systemctl\n"
            "PROMPT='CUSTOM_SYS> '\n"
        )
        pty_custom = PtySession(
            [zsh, "--no-globalrcs", "-i"],
            self._base_env({"ZDOTDIR": str(zdot_custom)}),
        )
        self.addCleanup(pty_custom.close)
        pty_custom.read_until(b"\x1b]133;B\x07")
        pty_custom.send(b"systemctl custom-user-\t")
        custom_out = pty_custom.read_until(b"custom-user-unit.service")
        self.assertIn(b"custom-user-unit.service", custom_out)

    def test_non_login_editor_visual_and_zsh_readnullcmd_and_tealdeer(self) -> None:
        (self.home / ".selected_editor").write_text(
            'SELECTED_EDITOR="/usr/bin/micro"\n', encoding="utf-8"
        )

        reloc_td = self.rootfs / "usr" / "share" / "czctl" / "tealdeer"
        reloc_td.mkdir(parents=True)
        shutil.copy2(
            self.rootfs / "etc" / "czctl" / "tealdeer" / "config.toml",
            reloc_td / "config.toml",
        )

        rc = self._prepare_bashrc("")
        res_b = subprocess.run(
            [
                BASH_BIN,
                "--noprofile",
                "--rcfile",
                str(rc),
                "-i",
                "-c",
                'printf "ED=%s|VIS=%s|PG=%s|TD=%s\\n" "$EDITOR" "$VISUAL" "$PAGER" "$TEALDEER_CONFIG_DIR"',
            ],
            env=self._base_env(),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn(
            f"ED=/usr/bin/micro|VIS=/usr/bin/micro|PG=cz-ov|TD={self.rootfs}/etc/czctl/tealdeer",
            res_b.stdout,
            "a copy in /etc is the user's edit",
        )

        res_b_custom = subprocess.run(
            [
                BASH_BIN,
                "--noprofile",
                "--rcfile",
                str(rc),
                "-i",
                "-c",
                'printf "ED=%s|VIS=%s\\n" "${EDITOR:-}" "${VISUAL:-UNSET}"',
            ],
            env=self._base_env({"EDITOR": "/usr/bin/nvim"}),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("ED=/usr/bin/nvim|VIS=UNSET", res_b_custom.stdout)

        (self.rootfs / "etc/czctl/tealdeer/config.toml").unlink()
        res_td_fallback = subprocess.run(
            [
                BASH_BIN,
                "--noprofile",
                "--rcfile",
                str(rc),
                "-i",
                "-c",
                'printf "TD=%s\\n" "$TEALDEER_CONFIG_DIR"',
            ],
            env=self._base_env(),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn(f"TD={reloc_td}", res_td_fallback.stdout)

        if ZSH_BIN is not None:
            zdot = self._prepare_zdotdir("")
            res_z = subprocess.run(
                [
                    ZSH_BIN,
                    "--no-globalrcs",
                    "-i",
                    "-c",
                    'print -r -- "ED=$EDITOR|VIS=$VISUAL|PG=$PAGER|RNC=$READNULLCMD"',
                ],
                env=self._base_env({"ZDOTDIR": str(zdot)}),
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertIn("ED=/usr/bin/micro|VIS=/usr/bin/micro|PG=cz-ov|RNC=cz-ov", res_z.stdout)

    def test_opt_out_toggles_env_and_config_files(self) -> None:
        self._write_tunnel_active("[px:test]")
        rc = self._prepare_bashrc("")

        def check_bash(extra_env: dict[str, str] | None = None) -> str:
            r = subprocess.run(
                [
                    BASH_BIN,
                    "--noprofile",
                    "--rcfile",
                    str(rc),
                    "-i",
                    "-c",
                    'printf "OSC=%s|TUN=%s|PG=%s|TD=%s|OVS=%s\\n" '
                    '"${CZ_OSC133_LOADED:-0}" "${_CZ_TUNNEL_HOOK_LOADED:-0}" '
                    '"${PAGER:-NONE}" "${TEALDEER_CONFIG_DIR:-NONE}" "$(alias ovs 2>/dev/null || echo NONE)"',
                ],
                env=self._base_env(extra_env),
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                check=True,
            )
            return r.stdout

        self.assertIn(
            "OSC=0|TUN=0|PG=NONE|TD=NONE|OVS=NONE",
            check_bash({"CZ_SHELL_INTEGRATION": "0"}),
        )

        cfg_dir = self.home / ".config" / "czctl"
        cfg_dir.mkdir(parents=True, exist_ok=True)
        no_int = cfg_dir / "no-shell-integration"
        no_int.write_text("", encoding="utf-8")
        self.assertIn("OSC=0|TUN=0|PG=NONE|TD=NONE|OVS=NONE", check_bash())
        no_int.unlink()

        self.assertIn(
            "OSC=1|TUN=1|PG=NONE|TD=NONE|OVS=NONE",
            check_bash({"CZ_SHELL_TUNING": "0"}),
        )
        pty_b = PtySession(
            [BASH_BIN, "--noprofile", "--rcfile", str(rc), "-i"],
            self._base_env({"CZ_SHELL_TUNING": "0"}),
        )
        try:
            p = pty_b.read_until(b"\x1b]133;B\x07")
            self.assertIn(b"\x1b]133;A\x07", p)
            self.assertIn(b"[px:test]", p)
        finally:
            pty_b.close()

        no_tune = cfg_dir / "no-shell-tuning"
        no_tune.write_text("", encoding="utf-8")
        self.assertIn("OSC=1|TUN=1|PG=NONE|TD=NONE|OVS=NONE", check_bash())

        if ZSH_BIN is not None:
            zdot = self._prepare_zdotdir("")
            rz = subprocess.run(
                [
                    ZSH_BIN,
                    "--no-globalrcs",
                    "-i",
                    "-c",
                    'print -r -- "OSC=${CZ_OSC133_LOADED:-0}|TUN=${_CZ_TUNNEL_HOOK_LOADED:-0}'
                    '|COMP=${+functions[_cz_completion_setup]}|PG=${PAGER:-NONE}"',
                ],
                env=self._base_env({"ZDOTDIR": str(zdot)}),
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertIn("OSC=1|TUN=1|COMP=0|PG=NONE", rz.stdout)
        no_tune.unlink()

    def test_cz_zcompdump_service_respects_chsh_custom_zshrc_and_opt_outs(self) -> None:
        unit_txt = ZCOMPDUMP_SERVICE.read_text(encoding="utf-8")
        exec_lines = [ln for ln in unit_txt.splitlines() if ln.startswith("ExecStart=")]
        self.assertEqual(exec_lines, [f"ExecStart=/{ZCOMPDUMP_REFRESH.relative_to(OVERLAY_ROOTFS)}"])

        fake_bin = self.tmp / "zcd-bin"
        fake_bin.mkdir()
        state_shell = self.tmp / "pw-shell"
        fake_getent = fake_bin / "getent"
        fake_getent.write_text(
            "#!/bin/sh\n"
            f'sh_val=$(cat "{state_shell}")\n'
            'printf "kali:x:1000:1000:Kali:/home/kali:%s\\n" "$sh_val"\n',
            encoding="utf-8",
        )
        fake_getent.chmod(0o755)

        ran_marker = self.tmp / "compinit-ran"
        fake_zsh = fake_bin / "fake-zsh"
        fake_zsh.write_text(
            f'#!/bin/sh\nprintf "RAN\\n" >> "{ran_marker}"\n',
            encoding="utf-8",
        )
        fake_zsh.chmod(0o755)

        def run_unit(pw_shell: str, zshrc: str) -> bool:
            if ran_marker.exists():
                ran_marker.unlink()
            state_shell.write_text(pw_shell, encoding="utf-8")
            (self.home / ".zshrc").write_text(zshrc, encoding="utf-8")
            env = {
                "PATH": f"{fake_bin}:{os.environ.get('PATH', '/usr/bin:/bin')}",
                "HOME": str(self.home),
                "CZ_ZSH_BIN": str(fake_zsh),
            }
            r = subprocess.run([str(ZCOMPDUMP_REFRESH)], env=env, capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            return ran_marker.exists()

        for our_rc in (
            "autoload -Uz compinit\ncompinit -d ~/.cache/zcompdump\n",
            'compinit -u -d "$HOME/.cache/zcompdump"; bindkey -e\n',
            "compinit -d ${HOME}/.cache/zcompdump\n",
            "# export ZSH=$HOME/.oh-my-zsh\nalias ll='ls -l'\n",
        ):
            self.assertTrue(run_unit("/usr/bin/zsh", our_rc), our_rc)

        for non_zsh in ("/bin/bash", "/usr/bin/fish", "/usr/bin/nu"):
            self.assertFalse(run_unit(non_zsh, "compinit -d ~/.cache/zcompdump\n"))

        for custom_rc in (
            "fpath=(~/.zfunc $fpath)\n",
            "export ZSH=$HOME/.oh-my-zsh\n",
            "ZIM_HOME=~/.zim\n",
            "source ~/.local/share/zinit/zinit.git/zinit.zsh\n",
            "source ~/.antidote/antidote.zsh\n",
            "compinit -d ~/.zcompdump-custom\n",
        ):
            self.assertFalse(run_unit("/usr/bin/zsh", custom_rc), f"failed to skip for: {custom_rc}")

        cfg_dir = self.home / ".config" / "czctl"
        cfg_dir.mkdir(parents=True, exist_ok=True)
        for marker_name in ("no-shell-integration", "no-shell-tuning"):
            m = cfg_dir / marker_name
            m.write_text("", encoding="utf-8")
            self.assertFalse(run_unit("/usr/bin/zsh", "compinit -d ~/.cache/zcompdump\n"))
            m.unlink()


if __name__ == "__main__":
    unittest.main()
