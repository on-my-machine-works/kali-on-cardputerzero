#!/usr/bin/env python3
"""Read-only daily checks for CardputerZero, with opt-in test-unit exercises.

Use --destructive only on an idle, dedicated test unit. --peer-host adds
direct-cable lan0 checks, with the second device observing passively.
"""

from __future__ import annotations

import argparse
import os
import pty
import select
import shlex
import subprocess
import sys
from pathlib import Path

REMOTE_SUITE = Path(__file__).resolve().with_name("lib").joinpath("live_remote_suite.py").read_text(encoding="utf-8")


# Both SSH sessions originate on the host. The peer never changes link state,
# serves DHCP or receives the test unit's credentials.
PEER_OBSERVER = r'''
import select
import socket
import sys
from pathlib import Path


def dhcp_options(packet):
    # Ethernet + IPv4 + UDP + BOOTP. Only client requests on the test cable.
    if packet[12:14] != b"\x08\x00" or packet[23:24] != b"\x11":
        return None
    udp = 14 + 4 * (packet[14] & 15)
    if packet[udp:udp+4] != b"\x00D\x00C":
        return None
    boot = packet[udp+8:udp+int.from_bytes(packet[udp+4:udp+6], "big")]
    if boot[236:240] != b"\x63\x82\x53\x63":
        raise ValueError("Missing DHCP cookie")
    pos = 240
    options = set()
    while pos < len(boot):
        tag = boot[pos]
        pos += 1
        if tag == 255:
            if 53 not in options or 52 in options:
                raise ValueError("Missing DHCP message type or overloaded options")
            return options
        if tag != 0:
            options.add(tag)
            pos += boot[pos] + 1
    raise ValueError("Truncated DHCP request")


def observe():
    with socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(3)) as sock:
        sock.bind(("lan0", 0))
        if Path("/sys/class/net/lan0/carrier").read_text().strip() != "1":
            sys.exit("No peer cable")
        print("ready", flush=True)
        for phase in ("passive", "jack", "nm"):
            # Wait for the host's barrier, then measure only this phase.
            if input() != phase:
                sys.exit("Observer phase mismatch")
            # Exclude frames queued before this measurement window.
            while select.select([sock], [], [], 0)[0]:
                sock.recv(65535)
            count = 0
            print("ready", flush=True)
            while True:
                ready, _, _ = select.select([sock, sys.stdin], [], [], 40)
                if not ready:
                    sys.exit("Observer timeout")
                if sock in ready:
                    frame, address = sock.recvfrom(65535)
                    if address[2] != socket.PACKET_OUTGOING:
                        if phase == "passive":
                            sys.exit("Unexpected transmission during Jack passive mode")
                        options = dhcp_options(frame)
                        if options is not None:
                            if options & {12, 81}:
                                sys.exit(phase + " sent DHCP hostname or FQDN")
                            count += 1
                if sys.stdin in ready:
                    if input() != "done" or (phase != "passive" and not count):
                        sys.exit(phase + " missing DHCP evidence")
                    print(phase, count, flush=True)
                    break


if __name__ == "__main__":
    try:
        observe()
    except EOFError:
        sys.exit("Peer check cancelled")
'''

PAIR_CLIENT = r'''
set -euo pipefail
export LC_ALL=C
trap 'echo "lan0 check stopped on line $LINENO" >&2' ERR
test -f /etc/cz-release
test ! -e /run/cz-jack-guard/lan0
if pgrep -x 'dhclient|dhcpcd' >/dev/null; then
    echo "A DHCP client is already running" >&2
    exit 1
fi
test "$(cat /sys/class/net/lan0/carrier)" = 1
test -z "$(ip -o addr show dev lan0 scope global)"
initial=$(nmcli -g GENERAL.STATE device show lan0 | cut -d' ' -f1)
# A directly connected link cycles between disconnected and DHCP retries.
case "$initial" in
    30|70) ;;
    *) echo "Expected a disconnected or unaddressed DHCP test port" >&2; exit 1 ;;
esac
autoconnect=$(nmcli -g GENERAL.AUTOCONNECT device show lan0)
[[ "$autoconnect" = yes || "$autoconnect" = no ]]
! grep -qs '^IFACE=lan0$' /run/cz-share/state || exit 1
uuid=$(cat /proc/sys/kernel/random/uuid)
guard=0
profile=0
cleanup() {
    local rc=$?
    trap - EXIT
    if (( guard )); then cz-jack-guard off lan0 >/dev/null || rc=1; fi
    if (( profile )); then nmcli connection delete uuid "$uuid" >/dev/null || rc=1; fi
    nmcli device set lan0 managed yes autoconnect "$autoconnect" || rc=1
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP
barrier() {
    echo "$1"
    read -r -t 10 response
    test "$response" = go
}
nmcli device set lan0 autoconnect no
test -z "$(ip -o addr show dev lan0 scope global)"
if [[ "$initial" = 70 ]]; then
    nmcli -w 5 device disconnect lan0 >/dev/null || test "$(nmcli -g GENERAL.STATE device show lan0 | cut -d' ' -f1)" = 30
fi
guard=1
cz-jack-guard on lan0 >/dev/null
barrier passive
before=$(cat /sys/class/net/lan0/statistics/tx_packets)
sleep 4
test "$before" = "$(cat /sys/class/net/lan0/statistics/tx_packets)"
barrier done
barrier jack
# No DHCP server on the isolated cable. A timeout is expected. Keep the
# lease process and any descendants inside a temporary PID namespace.
# Hide stale leases and daemon PID files without touching other clients.
timeout 28 unshare --mount --propagation private --pid --fork --kill-child --mount-proc sh -ec '
    for dir in /run /var/lib/dhcp /var/lib/dhcpcd; do
        if test -d "$dir"; then mount -t tmpfs tmpfs "$dir"; fi
    done
    exec cz-jack-guard lease lan0
' >/dev/null 2>&1 || true
barrier done
cz-jack-guard off lan0 >/dev/null
guard=0
nmcli device set lan0 managed yes autoconnect no
for i in {1..20}; do
    state=$(nmcli -g GENERAL.STATE device show lan0 | cut -d' ' -f1)
    if [[ "$state" = 30 ]]; then break; fi
    sleep .2
done
test "$state" = 30
nmcli connection add save no type ethernet ifname lan0 con-name "qa-$uuid" connection.uuid "$uuid" \
    connection.autoconnect no ipv4.method auto ipv4.never-default yes ipv4.ignore-auto-dns yes ipv6.method disabled >/dev/null
profile=1
barrier nm
nmcli -w 8 connection up uuid "$uuid" >/dev/null 2>&1 || test "$?" = 3
barrier done
'''


def run_pair(target, peer):
    def remote(device, interpreter, script):
        cmd = "sudo -n timeout 90 " + interpreter + " -c " + shlex.quote(script)
        return subprocess.Popen(["ssh", "-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8",
                                 "--", device, cmd], text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE)

    def exchange(proc, message=None):
        if message:
            print(message, file=proc.stdin, flush=True)
        if not select.select([proc.stdout], [], [], 45)[0]:
            raise TimeoutError("Timed out waiting for the direct-cable check")
        line = proc.stdout.readline().strip()
        if not line:
            raise RuntimeError("Direct-cable check failed. Check both lan0 links and SSH keys")
        return line

    with remote(peer, "python3 -u", PEER_OBSERVER) as observer:
        if exchange(observer) != "ready":
            raise RuntimeError("Peer not ready")
        with remote(target, "bash", PAIR_CLIENT) as client:
            for phase in ("passive", "jack", "nm"):
                if exchange(client, None if phase == "passive" else "go") != phase:
                    raise RuntimeError("Unexpected test phase")
                if exchange(observer, phase) != "ready" or exchange(client, "go") != "done":
                    raise RuntimeError("Direct-cable measurement failed")
                summary = exchange(observer, "done")
                print(f"  [PASS] {summary} " + ("TX packets" if phase == "passive" else
                                               "DHCP requests without options 12/81"))
            print("go", file=client.stdin, flush=True)
            return client.wait() or observer.wait()


def verify_deploy_config_preservation(target: str) -> int:
    deploy_sh = Path(__file__).resolve().with_name("deploy-live.sh")
    if not deploy_sh.is_file():
        print(f"  [FAIL] Missing {deploy_sh}", flush=True)
        return 1

    print("\n=== [0/6 Deploy Respect] Live deploy-live.sh Preserve vs --reset-configs ===", flush=True)
    gpsd_mark = "# cz-qa-gpsd-preserve-marker"
    foot_mark = "# cz-qa-foot-preserve-marker"
    ssh_base = ["ssh", "-o", "StrictHostKeyChecking=accept-new", "--", target]

    # Up to 3 more tries after a SIGSEGV, as in stage_binaries.
    sway_check = "n=0; until sway -C; do [ $? -eq 139 ] && [ $((n+=1)) -le 3 ] || exit 1; done"

    def remote_sh(script: str) -> subprocess.CompletedProcess:
        return subprocess.run([*ssh_base, script], text=True, capture_output=True, timeout=60)

    need_reset = True
    try:
        prep = remote_sh(
            f"set -euo pipefail; "
            f"grep -qxF '{gpsd_mark}' /etc/default/gpsd || printf '\\n{gpsd_mark}\\n' | sudo -n tee -a /etc/default/gpsd >/dev/null; "
            f"mkdir -p ~/.config/foot; "
            f"test -f ~/.config/foot/foot.ini || cp /etc/skel/.config/foot/foot.ini ~/.config/foot/foot.ini; "
            f"grep -qxF '{foot_mark}' ~/.config/foot/foot.ini || printf '\\n[main]\\npad=10x8\\n{foot_mark}\\n' >> ~/.config/foot/foot.ini; "
            f"foot --check-config"
        )
        if prep.returncode != 0:
            print(f"  [FAIL] Failed to stage QA config edits on {target}: {prep.stderr.strip()}", flush=True)
            return 1

        d1 = subprocess.run([str(deploy_sh), "--skip-apt", target], text=True, capture_output=True, timeout=300)
        if d1.returncode != 0:
            print(f"  [FAIL] Default deploy-live.sh failed (rc={d1.returncode}): {d1.stderr[-400:]}", flush=True)
            return 1

        chk1 = remote_sh(
            f"set -euo pipefail; "
            f"grep -qxF '{gpsd_mark}' /etc/default/gpsd; "
            f"grep -qxF '{foot_mark}' ~/.config/foot/foot.ini; "
            f"grep -qxF 'include=/usr/share/czctl/desktop/foot.ini' ~/.config/foot/foot.ini; "
            f"foot --check-config; {sway_check}"
        )
        if chk1.returncode != 0:
            print(f"  [FAIL] Default deploy-live.sh did not preserve /etc/default/gpsd or ~/.config/foot/foot.ini: {chk1.stderr.strip()}", flush=True)
            return 1
        print("  [PASS] Default deploy-live.sh preserved /etc/default/gpsd and ~/.config/foot/foot.ini edits", flush=True)

        d2 = subprocess.run([str(deploy_sh), "--reset-configs", "--skip-apt", target], text=True, capture_output=True, timeout=300)
        if d2.returncode != 0:
            print(f"  [FAIL] deploy-live.sh --reset-configs failed (rc={d2.returncode}): {d2.stderr[-400:]}", flush=True)
            return 1
        need_reset = False

        chk2 = remote_sh(
            f"set -euo pipefail; "
            f"! grep -qF '{gpsd_mark}' /etc/default/gpsd; "
            f"! test -e /etc/default/gpsd.cz-new; "
            f"! grep -qF '{foot_mark}' ~/.config/foot/foot.ini; "
            f"cmp -s /etc/skel/.config/foot/foot.ini ~/.config/foot/foot.ini; "
            f"test -f ~/.hushlogin; "
            f"foot --check-config; {sway_check}; "
            f"for _ in $(seq 1 40); do systemctl is-active --quiet czctl.service && test -S /run/user/1000/flipctl.sock && exit 0; sleep 0.25; done; exit 1"
        )
        if chk2.returncode != 0:
            print(f"  [FAIL] deploy-live.sh --reset-configs did not restore clean baseline: {chk2.stderr.strip()}", flush=True)
            return 1
        print("  [PASS] deploy-live.sh --reset-configs restored factory /etc/default/gpsd, XDG ~/.config, and czctl readiness", flush=True)
        return 0
    finally:
        if need_reset:
            subprocess.run([str(deploy_sh), "--reset-configs", "--skip-apt", target], text=True, capture_output=True, timeout=300)


def run_remote(target: str, flags: list[str], password: str | None) -> int:
    if "--destructive" in flags and "--fast" not in flags and not password:
        rc = verify_deploy_config_preservation(target)
        if rc != 0:
            return rc
    remote_cmd = shlex.join(["python3", "-", *flags])
    ssh_argv = ["ssh", "-o", "StrictHostKeyChecking=accept-new", "--", target, remote_cmd]

    if not password:
        proc = subprocess.run(ssh_argv, input=REMOTE_SUITE, text=True)
        return proc.returncode

    # PTY wrapper when CZ_SSH_PASSWORD is provided for password-authenticated test units
    import base64
    b64 = base64.b64encode(REMOTE_SUITE.encode("utf-8")).decode("ascii")
    code = f"import base64; exec(base64.b64decode('{b64}'))"
    exec_cmd = shlex.join(["python3", "-c", code, *flags])
    pid, fd = pty.fork()
    if pid == 0:
        os.execvp("ssh", ["ssh", "-o", "StrictHostKeyChecking=accept-new", "--", target, exec_cmd])
    sent_pw = False
    buf = b""
    while True:
        r, _, _ = select.select([fd], [], [], 120)
        if not r:
            break
        try:
            chunk = os.read(fd, 4096)
        except OSError:
            break
        if not chunk:
            break
        buf += chunk
        if not sent_pw and b"password:" in buf.lower():
            os.write(fd, (password + "\n").encode("utf-8"))
            sent_pw = True
            buf = b""
            continue
        if not sent_pw and b"=== [" in buf:
            sent_pw = True
            idx = buf.index(b"=== [")
            sys.stdout.buffer.write(buf[idx:])
            sys.stdout.buffer.flush()
            buf = b""
            continue
        if sent_pw:
            sys.stdout.buffer.write(chunk)
            sys.stdout.buffer.flush()
    _, status = os.waitpid(pid, 0)
    return os.waitstatus_to_exitcode(status)


def main() -> int:
    ap = argparse.ArgumentParser(description="Automated live OS verifier for Kali Cyberdeck Edition on CardputerZero")
    ap.add_argument("target", nargs="?", help="SSH target, e.g. kali@<cardputer-ip> (omit with --local)")
    ap.add_argument("--local", action="store_true", help="Run directly on the CardputerZero")
    ap.add_argument("--fast", action="store_true", help="Skip Wayland app and Sway desktop lifecycle stages")
    ap.add_argument("--destructive", action="store_true",
                    help="Dedicated idle test unit only. Restart czctl, exercise helpers and drive UI")
    ap.add_argument("--peer-host", help="Passive SSH observer directly cabled to test unit lan0")
    args = ap.parse_args()
    if bool(args.target) == args.local:
        ap.error("Specify one SSH target or --local")
    if args.peer_host and (not args.destructive or args.local):
        ap.error("--peer-host requires --destructive and a remote target")

    flags = (["--fast"] if args.fast else []) + (["--destructive"] if args.destructive else [])
    if args.local:
        return subprocess.run([sys.executable, "-", *flags], input=REMOTE_SUITE, text=True).returncode

    def destination(name):
        return name if "@" in name else "kali@" + name

    target = destination(args.target)
    if args.peer_host and destination(args.peer_host) == target:
        ap.error("The observer and the test unit must differ")
    result = run_remote(target, flags, os.environ.get("CZ_SSH_PASSWORD"))
    if result or not args.peer_host:
        return result
    try:
        return run_pair(target, destination(args.peer_host))
    except (OSError, RuntimeError) as exc:
        print(f"Peer check failed. {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
