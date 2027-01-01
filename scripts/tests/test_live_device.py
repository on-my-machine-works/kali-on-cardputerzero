"""Exercise the exact scripts sent to the board, without requiring hardware."""

import contextlib
from functools import partial
import http.server
import io
import json
import os
from pathlib import Path
import runpy
import shutil
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch

LIVE = runpy.run_path(str(Path(__file__).resolve().parents[1] / "test-live-device.py"))


def load(program):
    scope = {"__name__": "fixture"}
    exec(LIVE[program], scope)
    return scope


class LiveChecks(unittest.TestCase):
    def test_embedded_bash_parses(self):
        for script in (LIVE["PAIR_CLIENT"], load("REMOTE_SUITE")["ISOLATED_CHECKS"]):
            subprocess.run(["bash", "-n"], input=script, text=True, check=True)

    def test_the_device_runs_the_suite_from_its_file(self):
        suite = (Path(__file__).resolve().parents[1] / "lib/live_remote_suite.py").read_text()
        for argv, command in ((["--fast", "b"], ["ssh", "kali@b", "python3 - --fast"]), (["--local"], [sys.executable, "-"])):
            with patch.object(sys, "argv", ["test-live-device.py", *argv]), patch.dict("os.environ"), \
                    patch.object(LIVE["subprocess"], "run", return_value=Mock(returncode=0)) as run:
                LIVE["os"].environ.pop("CZ_SSH_PASSWORD", None)
                self.assertEqual(LIVE["main"](), 0)
            sent, = run.call_args_list
            self.assertEqual(sent.kwargs["input"], suite)
            self.assertLessEqual(set(command), set(sent.args[0]))

    def test_cli_requires_explicit_opt_in(self):
        for argv in (["b", "--peer-host", "a"], ["--local", "--peer-host", "a", "--destructive"],
                     ["b", "--peer-host", "kali@b", "--destructive"]):
            with patch.object(sys, "argv", ["test-live-device.py", *argv]), \
                    contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as exc:
                LIVE["main"]()
            self.assertEqual(exc.exception.code, 2)

    def test_daily_mode_leaves_inputs_and_services_alone(self):
        for mode, probe in (("off", ConnectionRefusedError()), ("usb", 401)):
            remote = load("REMOTE_SUITE")
            remote.update(DESTRUCTIVE=False, FAST_MODE=False, pref=lambda _: mode,
                          kvm_probe=Mock(side_effect=probe) if mode == "off" else Mock(return_value=probe),
                          kvm_post=Mock(), sh=Mock(), sudo_sh=Mock())
            with contextlib.redirect_stdout(io.StringIO()), patch.object(remote["os"].path, "isfile", return_value=True):
                remote["sh"].return_value.returncode = 0
                remote["stage_live_ui_and_wayland"]()
                remote["stage_desktop_and_ota"]()
            remote["kvm_post"].assert_not_called()
            remote["sudo_sh"].assert_not_called()
            remote["sh"].assert_called_once_with("/usr/bin/cz-ota status")
            self.assertEqual(remote["FAILURES"], [])

    def test_the_boot_record_is_checked(self):
        problem = load("REMOTE_SUITE")["boot_record_problem"]
        good = ("boot_utc=2026-12-28T05:00:00Z last_saved_utc=2026-12-28T04:59:40Z clock_gap_s=20 rsts=0x1020 "
                "throttled=0x0 ext4_recovery=0 batt_pct=95 batt_mv=4122 persist=0 prev_stop=na\n")
        with patch("os.stat", return_value=Mock(st_uid=0, st_gid=0, st_mode=0o100600)):
            self.assertEqual(problem(good), "")
            self.assertEqual(problem(good.replace("persist=0 prev_stop=na", "persist=1 prev_stop=unclean")), "")
            for old, new in (("persist=0", "boot_id=1 persist=0"), ("=20 ", "=x "), ("0x1020", "na"), ("=na\n", "=clean\n"),
                             ("4122", "5f3e3d60950e"), (" throttled=0x0", ""), (good, "")):
                self.assertNotEqual(problem(good.replace(old, new)), "", new)
        for change in ({"st_mode": 0o100644}, {"st_uid": 1000}):
            info = {"st_uid": 0, "st_gid": 0, "st_mode": 0o100600, **change}
            with patch("os.stat", return_value=Mock(**info)):
                self.assertNotEqual(problem(good), "", change)

    def test_restores_pref_and_its_timestamp(self):
        saved = load("REMOTE_SUITE")["SavedPref"]
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "mode"
            absent = saved(path)
            path.write_text("off")
            before = path.stat()
            previous = saved(path)
            path.write_text("usb")
            previous.restore()
            self.assertEqual(path.read_text(), "off")
            self.assertEqual(path.stat().st_mtime_ns, before.st_mtime_ns)
            absent.restore()
            self.assertFalse(path.exists())

    def test_the_vault_test_keeps_the_captures_of_a_used_device(self):
        used = load("REMOTE_SUITE")["used_device"]
        with tempfile.TemporaryDirectory() as temp:
            captures, history, aside = (Path(temp, name) for name in ("captures", "cz-deck", "aside"))
            for name in ("cz-nfc", "photos/2026", "notes", "netmap", "linked"):
                (captures / name).mkdir(parents=True)
            (captures / "cz-nfc").chmod(0o700)
            (captures / "notes/a.log").write_text("mine")
            (captures / "linked/x").symlink_to("/nowhere")
            (captures / "b.pcap").write_text("mine too")
            history.mkdir()
            (history / "old.json").write_text("scans")

            def state():
                return {str(p.relative_to(temp)): (p.lstat().st_mode, p.read_text() if p.is_file() else "")
                        for p in Path(temp).rglob("*")}

            before = state()
            with used(str(captures), str(history), str(aside)) as folders:
                self.assertEqual(sorted(folders), ["cz-nfc", "netmap", "photos", "photos/2026"])
                self.assertEqual(sorted(p.name for p in captures.iterdir()), ["cz-nfc", "netmap", "photos"])
                self.assertFalse(history.exists())
                for left in captures.iterdir():
                    shutil.rmtree(left)  # (the vault is deleted with all that is in it)
            self.assertEqual(state(), before)

            aside.mkdir()  # an earlier run was killed: its captures are not mixed with these
            with self.assertRaises(FileExistsError), used(str(captures), str(history), str(aside)):
                self.fail("ran")
            aside.rmdir()
            self.assertEqual(state(), before)

            with self.assertRaises(ZeroDivisionError), used(str(captures), str(history), str(aside)):
                (captures / "b.pcap").write_text("made by the test")
                raise ZeroDivisionError
            self.assertEqual((captures / "b.pcap").read_text(), "made by the test")
            self.assertEqual([p.read_text() for p in aside.iterdir()], ["mine too"])

    def test_each_web_asset_is_necessary(self):
        problems = load("REMOTE_SUITE")["web_asset_problems"]
        source = Path(__file__).resolve().parents[2] / "shell/crates/flipper-ui/src/remote"
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp) / "remote"
            shutil.copytree(source, root, ignore=shutil.ignore_patterns("*.rs"))
            for path in (root, *root.rglob("*")):
                path.chmod(0o755 if path.is_dir() else 0o644)
            check = partial(problems, root, os.getuid())
            self.assertEqual(check(), [])
            # Only another module names the last two.
            for name in ("page.html", "xterm/xterm.css", "novnc-1.6.0/core/decoders/zrle.js",
                         "novnc-1.6.0/vendor/pako/lib/zlib/inflate.js"):
                path = root / name
                data = path.read_bytes()
                path.unlink()
                self.assertEqual(check(), [f"{name} is missing or empty"])
                path.write_bytes(data)
                path.chmod(0o600)
                self.assertEqual(len(check()), 1, name)
                path.chmod(0o644)
            (root / "xterm").chmod(0o775)
            self.assertEqual(check(), [f"xterm has owner {os.getuid()} and mode 775"])
            self.assertEqual(len(problems(Path(temp) / "nothing")), len(load("REMOTE_SUITE")["WEB_ASSETS"]))

    def test_a_net_map_history_is_private_and_whole(self):
        scans = load("REMOTE_SUITE")["net_map_scans"]
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "netmap.json"
            self.assertIn("FileNotFoundError", scans(path))
            history = [{"meta": {"id": n, "cidr": "192.0.2.0/24", "command": f"scan {n}", "hosts_up": 0}, "hosts": []}
                       for n in (2, 1)]
            path.write_text(json.dumps(history))
            info = Mock(st_uid=1000, st_mode=0o100600)
            with patch.object(Path, "lstat", return_value=info):
                self.assertEqual(scans(path), [("192.0.2.0/24", "scan 1"), ("192.0.2.0/24", "scan 2")])
                info.st_mode = 0o100644
                self.assertIn("mode 100644", scans(path))
                info.st_mode = 0o100600
                for text in ("{", "{}x", '[{"meta": {}}]', "[1]"):
                    path.write_text(text)
                    self.assertIsInstance(scans(path), str, text)

    def test_destructive_option_propagates_and_peer_waits_for_success(self):
        argv = ["test-live-device.py", "--destructive", "--peer-host", "a", "b"]
        for result in (1, 0):
            main = LIVE["main"]
            unit = Mock(return_value=result)
            pair = Mock(return_value=0)
            with patch.object(sys, "argv", argv), patch.dict(main.__globals__, run_remote=unit, run_pair=pair):
                self.assertEqual(main(), result)
            self.assertEqual(unit.call_args.args[:2], ("kali@b", ["--destructive"]))
            if result:
                pair.assert_not_called()
            else:
                pair.assert_called_once_with("kali@b", "kali@a")

    def test_dhcp_options_check_tags_not_parameter_requests(self):
        parse = load("PEER_OBSERVER")["dhcp_options"]

        def frame(options):
            dhcp = bytes(236) + b"\x63\x82\x53\x63" + options
            udp = struct.pack(">HHHH", 68, 67, len(dhcp) + 8, 0)
            ipv4 = b"\x45" + bytes(8) + b"\x11" + bytes(10)
            return bytes(12) + b"\x08\x00" + ipv4 + udp + dhcp

        prefix = bytes((0, 53, 1, 1, 55, 2, 12, 81))
        self.assertEqual(parse(frame(prefix + bytes([255]))), {53, 55})
        for leak in (12, 81):
            self.assertIn(leak, parse(frame(prefix + bytes([leak, 1, 1, 255]))))
        for suffix in ([52, 1, 1, 255], [81, 10, 1], []):
            with self.assertRaises(ValueError):
                parse(frame(prefix + bytes(suffix)))

    @unittest.skipUnless(shutil.which("openssl"), "needs openssl for a self-signed test certificate")
    def test_http_and_self_signed_https_origin_cookie_and_stream(self):
        with tempfile.TemporaryDirectory() as temp:
            cert = str(Path(temp) / "cert.pem")
            key = str(Path(temp) / "key.pem")
            subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
                            "-nodes", "-subj", "/CN=localhost", "-days", "1", "-keyout", key, "-out", cert],
                           capture_output=True, check=True)
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            ctx.load_cert_chain(cert, key)
        for tls in (False, True):
            with self.subTest(tls=tls):
                self.exercise_kvm(ctx if tls else None)

    def exercise_kvm(self, ctx):
        remote = load("REMOTE_SUITE")
        cookie = ("__Host-" if ctx else "") + "cz_kvm=fixture"
        pixels = b"\x01\x02" * (320 * 170)

        class Listener(http.server.HTTPServer):
            def get_request(self):
                client, addr = super().get_request()
                if ctx and client.recv(1, socket.MSG_PEEK) == b"\x16":
                    client = ctx.wrap_socket(client, server_side=True)
                return client, addr

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                if ctx and not isinstance(self.connection, ssl.SSLSocket):
                    self.send_response(403)
                    self.end_headers()
                elif self.headers.get("Cookie") != cookie:
                    self.send_response(401)
                    self.end_headers()
                else:
                    self.send_response(200)
                    self.send_header("Transfer-Encoding", "chunked")
                    self.end_headers()
                    frame = struct.pack("<4H", 0, 0, 320, 170) + pixels
                    self.wfile.write(f"{len(frame):x}\r\n".encode() + frame + b"\r\n0\r\n\r\n")

            def do_POST(self):
                self.rfile.read(int(self.headers["Content-Length"]))
                origin = ("https://" if ctx else "http://") + self.headers["Host"]
                self.send_response(200 if origin == self.headers["Origin"] else 403)
                self.send_header("Set-Cookie", cookie + "; HttpOnly" + ("; Secure" if ctx else ""))
                self.end_headers()

        with Listener(("127.0.0.1", 0), Handler) as server:
            remote["KVM_PORT"] = server.server_port
            worker = threading.Thread(target=server.serve_forever, args=(0.03,), daemon=True)
            worker.start()
            try:
                self.assertEqual(remote["kvm_probe"](), 401)
                self.assertEqual(remote["KVM_TLS"], bool(ctx))
                status, headers, _ = remote["kvm_post"]("/login", {"pin": "fixture"})
                self.assertEqual(status, 200)
                self.assertEqual(headers["set-cookie"].split(";")[0], cookie)
                with contextlib.closing(remote["KvmStreamReader"](cookie)) as reader:
                    self.assertEqual(reader.next_frame(), pixels)
            finally:
                server.shutdown()
                worker.join()


    def test_deploy_config_preservation_helper_runs_default_then_reset(self):
        helper = LIVE["verify_deploy_config_preservation"]
        calls = []

        def fake_run(argv, **kwargs):
            calls.append(list(argv))
            return subprocess.CompletedProcess(argv, 0, "", "")

        with contextlib.redirect_stdout(io.StringIO()), patch.object(LIVE["subprocess"], "run", side_effect=fake_run):
            self.assertEqual(helper("kali@198.51.100.10"), 0)
        deploy_calls = [c for c in calls if Path(c[0]).name == "deploy-live.sh"]
        self.assertEqual(len(deploy_calls), 2)
        self.assertNotIn("--reset-configs", deploy_calls[0])
        self.assertIn("--reset-configs", deploy_calls[1])


if __name__ == "__main__":
    unittest.main()
