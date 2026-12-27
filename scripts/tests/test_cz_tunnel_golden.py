#!/usr/bin/env python3
"""Compares everything `cz-tunnel` writes and runs with recorded files in data/cz-tunnel.

`CZ_TUNNEL_BIN` names another program to test. `CZ_TUNNEL_WRITE_GOLDEN=1` records the files again:
read the difference before you commit it. The crate `cz-tunnel` reads the same files in its tests.
"""

from __future__ import annotations

import base64
from concurrent.futures import ThreadPoolExecutor
import importlib.machinery
import importlib.util
import itertools
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile
import time
import unittest

REPO_ROOT = Path(__file__).resolve().parents[2]
PROGRAM = Path(os.environ.get("CZ_TUNNEL_BIN") or REPO_ROOT / "scripts" / "cz-tunnel").resolve()
IS_SCRIPT = PROGRAM.read_bytes().startswith(b"#!")
COMMAND = [*(["python3"] if IS_SCRIPT else []), str(PROGRAM)]
GOLDEN = Path(__file__).parent / "data" / "cz-tunnel"
WRITE = os.environ.get("CZ_TUNNEL_WRITE_GOLDEN") == "1"

KEY_A, KEY_B, KEY_C = ("A" * 43 + "=", "B" * 43 + "=", "C" * 43 + "=")
SSH_KEY = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA=\n-----END OPENSSH PRIVATE KEY-----\n"
CA_CERT = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n"

WG = f"""\
[Interface]
PrivateKey = {KEY_A}
Address = 10.77.0.2/32
DNS = 1.1.1.1, 9.9.9.9
MTU = 1380
PostUp = touch /tmp/never # a hook
Table = off

[Peer]
PublicKey = {KEY_B}
Endpoint = 203.0.113.55:51820
AllowedIPs = 0.0.0.0/0
"""
WG_IPV6 = f"""\
[interface]
privatekey = {KEY_A}
Address = 10.77.0.2/24, fd77::2/64
DNS = fd77::1, 10.77.0.1, search.example
ListenPort = 51999
FwMark = 0x1

[Interface]
[peer]
[Peer]
PublicKey = {KEY_B}
PresharedKey = {KEY_C}
Endpoint = [2001:db8::55]:51820
AllowedIPs = 0.0.0.0/0, ::/0
PersistentKeepalive = 15
"""
WG_C2 = f"""\
[Interface]
PrivateKey = {KEY_A}
Address = 10.200.0.2/24
[Peer]
PublicKey = {KEY_B}
Endpoint = c2.example:51820
AllowedIPs = 10.200.0.0/255.255.255.0, 10.201.7.9/16, fd20::1/64, 0.0.0.0/0
[Peer]
PublicKey = {KEY_C}
AllowedIPs = 10.202.0.1
PersistentKeepalive = 5
"""
HEV_YAML = """\
tunnel:
  name: tun0
  mtu: 1500

socks5:
  address: "198.51.100.7"
  port: 1080
  username: 'bob'
  password: "p@ss word" # comment
"""
VLESS = (
    "vless://11111111-2222-3333-4444-555555555555@node.example:443?security=reality&sni=www.example"
    "&fp=chrome&pbk=PUB&sid=01ab&flow=xtls-rprx-vision&type=tcp#My%20Node"
)
SING_BOX_JSON = {
    "log": {"level": "info"},
    "outbounds": [
        {"type": "direct", "tag": "direct"},
        {
            "type": "VLESS",
            "tag": "x",
            "server": "node.example",
            "server_port": 443,
            "uuid": "u-1",
            "flow": "",
            "tls": {
                "server_name": "sni.example",
                "insecure": 0,
                "alpn": ["h2", "http/1.1"],
                "utls": {"enabled": True, "fingerprint": "firefox"},
            },
            # The order of the headers has to stay.
            "transport": {"type": "ws", "path": "/ü中", "headers": {"X-Zeta": "1", "Host": "h.example", "A": "🔒"}},
        },
    ],
}
WG_PARTS = {
    "name": "wg-parts",
    "engine": "wg",
    "scene": "dropbox",
    "wg_setconf": f"[Interface]\nPrivateKey = {KEY_A}\n[Peer]\nPublicKey = {KEY_B}\nAllowedIPs = 10.9.0.0/16\n",
}
SSH_FULL = {
    "name": "ssh-full",
    "engine": "ssh",
    "ssh": {"host": "192.0.2.9", "port": 2222, "user": "op", "remote_forwards": ["2222:127.0.0.1:22", " 1080 "]},
    "ssh_private_key": SSH_KEY,
    "ssh_known_hosts": "192.0.2.9 ssh-ed25519 AAAA\n",
}
LIGOLO = {
    "name": "lig",
    "engine": "ligolo",
    "ligolo": {"host": "2001:db8::9", "port": 11601, "insecure": True},
}
TAILSCALE = {
    "name": "ts",
    "engine": "tailscale",
    "tailscale": {
        "authkey": "tskey-auth-K1",
        "routes": "10.1.2.3/24,fd00::1/64",
        "login_server": "https://hs.example:8443/x",
        "hostname": "cz-1",
    },
}


def b64(text: str) -> str:
    return base64.urlsafe_b64encode(text.encode()).decode().rstrip("=")


URIS = [
    "socks5://192.0.2.20:1080",
    "socks5://bob:s3%2Fcr3t@[2001:db8::20]:1080",
    "http://10.55.0.2:8080",
    "https://bob@198.51.100.88:8443",
    "HTTP://Proxy.Example:3128/ignored?x=1",
    "ssh://op@198.51.100.25",
    "op@jump.example:2222",
    "ssh://c2.example?rfwd=2222:127.0.0.1:22&rfwd=1080",
    f"ss://{b64('2022-blake3-aes-128-gcm:sspass')}@ss.example:8388#SS-Node",
    f"ss://{b64('aes-256-gcm:p@ss@192.0.2.8:8388')}",
    "ss://aes-256-gcm:p%2Fss@[2001:db8::8]:8388/?plugin=v2ray-plugin%3Bmode%3Dwebsocket",
    VLESS,
    "vless://id@192.0.2.8:443?type=grpc&serviceName=svc+name&security=tls&alpn=h2,http/1.1&allowInsecure=1",
    "trojan://tr%20pass@tr.example:443?type=ws&path=%2Fws%3Fed%3D2048&host=cdn.example#TR+Node",
    "trojan://a:b@tr.example:443?security=none&type=http&host=a.example&path=/x",
    "trojan://pw@tr.example:443?type=httpupgrade",
    "hy2://hypass@hy.example:8443?sni=s.example&insecure=1&obfs=salamander&obfs-password=ob%2Bpw#HY2",
    "hysteria2://pw@hy.example:443",
    "ligolo://c2.example:11601?fingerprint=AABBCCDDEEFF00112233&insecure=true",
    "ligolo://[2001:db8::9]",
    "tailscale://tskey-auth-MixedCase?routes=10.0.0.7/255.255.255.0,fd00::1/64&login-server=http://hs.example&hostname=cz",
    "tskey-auth-Short",
]

BAD_PROFILES = [
    "",
    "plain text",
    "ftp://h:1",
    "socks5://h",
    "socks5://h:0",
    "socks5://h:65536",
    "socks5://h:8o",
    "socks9://h:1",
    "socks5://u:p@[::1",
    "http://h:1/;rm",
    "ssh://",
    "ssh://bad_host:22",
    "ssh://-oProxyCommand=x@h",
    "ssh://h?key=/etc/shadow",
    "ssh://h?rfwd=22:0.0.0.0:22",
    "ssh://h?rfwd=70000",
    "ssh://a%20b@h",
    "ss://!!!",
    "ss://bm8tYXQ",
    "ss://m:p@h",
    "ss://nocolon@h:1",
    "vless://h:443",
    "vless://id@h:0",
    "vless://id@h:443?security=reality&sni=x",
    "vless://id@h:443?type=kcp",
    "hy2://p@h:1?obfs=salamander",
    "trojan://p@bad_host!:1",
    "ligolo://",
    "ligolo://h:0",
    "ligolo://h?fp=zz",
    "tailscale://",
    "tailscale://k%20k",
    "tailscale://k?routes=10.0.0.300/24",
    "tailscale://k?login_server=ftp://x",
    "tailscale://k?hostname=-x",
    "[Interface]\n[Peer]\n",
    WG.replace("PrivateKey", "PrivKey"),
    WG.replace(KEY_A, "AAAA"),
    WG.replace(KEY_A, "A%A="),
    WG.replace("1380", "99"),
    WG.replace("10.77.0.2/32", "10.77.0.2/33"),
    WG.replace(":51820", ""),
    WG.replace("0.0.0.0/0", "nonsense"),
    WG.replace("[Peer]", "[Peer]\nExec = x"),
    WG + "[Other]\nA = b\n",
    "tunnel:\nsocks5:\n  address: x\n",
    "{",
    "{}",
    '{"engine": "nope", "name": "x"}',
    '{"engine": "hev", "name": "x"}',
    '{"engine": "hev", "name": "x", "upstream": "http://h:1"}',
    '{"engine": "none", "name": "x", "scene": "shield", "upstream": "http://h:1"}',
    '{"engine": "redsocks", "name": "x", "scene": "shield", "upstream": "http://h:1"}',
    '{"engine": "hev", "name": "x", "scene": "moon", "upstream": "socks5://h:1"}',
    '{"engine": "hev", "name": "x", "evil": 1, "also": 2}',
    '{"engine": "hev", "name": "x", "switches": {"nope": "1"}, "upstream": "socks5://h:1"}',
    '{"engine": "hev", "name": "x", "switches": {"dns": 5}, "upstream": "socks5://h:1"}',
    '{"engine": "hev", "name": "x", "scene": "shield", "switches": {"dns": "leaky"}, "upstream": "socks5://h:1"}',
    '{"engine": "ssh", "name": "x", "ssh": {"host": "h", "port": "22"}}',
    '{"engine": "ssh", "name": "x", "ssh": {"host": "h", "identity_file": "/x"}}',
    '{"engine": "ssh", "name": "x", "ssh": {"host": "h"}, "ssh_private_key": "nope"}',
    '{"engine": "wg", "name": "x"}',
    '{"engine": "tailscale", "name": "x"}',
    '{"engine": "ligolo", "name": "x", "ligolo": {"host": "h", "port": true}}',
    '{"outbounds": []}',
    '{"outbounds": [{"type": "direct"}]}',
    '{"outbounds": [{"type": "tuic", "server": "h", "server_port": 1}]}',
    '{"outbounds": [{"type": "trojan", "server": "h", "server_port": 0}]}',
    '{"outbounds": [{"type": "trojan", "server": "h", "server_port": 1, "detour": "x", "bind": "y"}]}',
    '{"outbounds": [{"type": "trojan", "server": "h", "server_port": 1, "tls": {"certificate_path": "/x"}}]}',
    '{"outbounds": [{"type": "vless", "server": "h", "server_port": 1, "transport": {"type": "quic"}}]}',
    '{"outbounds": [{"type": "vless", "server": "h", "server_port": 1,'
    ' "transport": {"type": "ws", "headers": {"A": "x\\ny"}}}]}',
]


def imported(name: str | None, text: str | dict, *more: str) -> dict:
    named = ["--name", name] if name else []
    text = text if isinstance(text, str) else json.dumps(text)
    return {"args": ["import", "--from", "stdin", *named, *more], "stdin": text}


def run(*args: str) -> dict:
    return {"args": list(args)}


def up(scene: str, *more: str) -> dict:
    return run("up", "--scene", scene, *more)


RAM = ("--storage", "ephemeral")
GRACE = run("portal-grace", "--seconds", "300")
HOLD = run("down", "--keep-killswitch")
OWN_DNS = {
    "files": {"resolv.conf": "nameserver 192.168.1.1\n"},
    "env": {"CZ_TUNNEL_RESOLV_CONF": "@BASE@/resolv.conf"},
}
SHARE_ENV = {"CZ_SHARE_STATE_FILE": "@BASE@/share-state"}
HOTSPOT = {"files": {"share-state": "MODE=hotspot\nIFACE=wlan0\nADDR=10.42.0.1/24\n"}, "env": SHARE_ENV}
SHARED_LAN = {"files": {"share-state": "MODE=lan\nIFACE=lan0\nADDR=10.43.0.1/255.255.255.0\n"}, "env": SHARE_ENV}
TOR_USER = {"CZ_TUNNEL_TOR_UID": "107"}
LAN0 = {"net": ["lan0"]}

# The steps of one scenario run in one folder. Only the files and the commands of the last step are recorded.
SCENARIOS: dict[str, dict] = {
    "sidekick-http": {"run": [up("sidekick", "--upstream", "http://10.55.0.2:7890"), run("status")]},
    "sidekick-login": {"run": [up("sidekick", "--upstream", "socks5://bob:p%40ss@10.55.0.2:1080")]},
    "sidekick-tun": {
        "run": [
            up("sidekick", "--scope", "global-tun", "--upstream", "socks5://10.55.0.2:1080", "--killswitch", "strict")
        ]
    },
    "shield-wg": {**OWN_DNS, "run": [imported("wg", WG), up("shield", "--profile", "wg")]},
    "shield-wg-ipv6": {"run": [imported("wg6", WG_IPV6), up("shield", "--profile", "wg6", *RAM)]},
    "shield-wg-lan-bypass": {"run": [imported("wg", WG), up("shield", "--profile", "wg", "--lan-bypass", "on", *RAM)]},
    "shield-wg-open": {
        "run": [
            imported("wg", WG),
            up("shield", "--profile", "wg", "--killswitch", "off", "--dns", "untouched", "--stealth-couple", "off"),
        ]
    },
    "shield-hev": {"run": [up("shield", "--upstream", "socks5://bob:it%27s@198.51.100.7:1080", *RAM)]},
    "shield-hev-yaml": {"run": [imported("hv", HEV_YAML), up("shield", "--profile", "hv", *RAM)]},
    "shield-sing-box": {"run": [imported("node", VLESS), up("shield", "--profile", "node", *RAM)]},
    "shield-sing-box-1.11": {
        "env": {"CZ_TUNNEL_SINGBOX_VERSION": "1.11.4"},
        "run": [up("shield", "--upstream", "hy2://pw@node.example:8443?obfs=salamander&obfs-password=ob", *RAM)],
    },
    "shield-tor": {"env": TOR_USER, "run": [up("shield", "--engine", "tor", *RAM)]},
    "shield-portal": {"run": [imported("wg", WG), up("shield", "--profile", "wg", "--dns", "portal-grace=600", *RAM)]},
    "shield-portal-later": {"run": [imported("wg", WG), up("shield", "--profile", "wg", *RAM), GRACE]},
    "shield-portal-ended": {
        **OWN_DNS,
        "run": [
            imported("wg", WG),
            up("shield", "--profile", "wg"),
            GRACE,
            {"expire_grace": True},
            run("_portal-grace-watch"),
        ],
    },
    "shield-hold": {"run": [imported("wg", WG), up("shield", "--profile", "wg", *RAM), HOLD]},
    "shield-down": {**OWN_DNS, "run": [imported("wg", WG), up("shield", "--profile", "wg"), run("down")]},
    "travel-router-hotspot": {
        **HOTSPOT,
        "run": [imported("wg", WG), up("travel-router", "--profile", "wg", *RAM)],
    },
    "travel-router-lan": {
        **SHARED_LAN,
        **LAN0,
        "run": [
            imported("wg6", WG_IPV6),
            up("travel-router", "--profile", "wg6", "--killswitch", "off", "--lan-bypass", "on", *RAM),
        ],
    },
    "travel-router-wait-lan": {
        **SHARED_LAN,
        "run": [imported("wg", WG), up("travel-router", "--profile", "wg", *RAM)],
    },
    "travel-router-alone": {"run": [up("travel-router", "--upstream", "socks5h://proxy.example:1080", *RAM)]},
    "travel-router-tor": {
        "files": HOTSPOT["files"],
        "env": {**SHARE_ENV, **TOR_USER},
        "run": [up("travel-router", "--engine", "tor", *RAM)],
    },
    "travel-router-portal": {
        **HOTSPOT,
        "run": [imported("wg", WG), up("travel-router", "--profile", "wg", *RAM), GRACE],
    },
    "travel-router-refresh": {
        **SHARED_LAN,
        **LAN0,
        "run": [
            imported("wg", WG),
            up("travel-router", "--profile", "wg", *RAM),
            {"write": HOTSPOT["files"]},
            run("_refresh-share"),
        ],
    },
    "travel-router-hold": {
        **HOTSPOT,
        "run": [imported("wg", WG), up("travel-router", "--profile", "wg", *RAM), HOLD],
    },
    "dropbox-wg": {**LAN0, "run": [imported("c2", WG_C2), up("dropbox", "--profile", "c2")]},
    "dropbox-ssh": {**LAN0, "run": [up("dropbox", "--upstream", "ssh://op@198.51.100.88:22")]},
    "dropbox-ssh-own-keys": {
        **LAN0,
        "files": {
            "home/.ssh/id_ed25519": SSH_KEY,
            "home/.ssh/id_rsa": SSH_KEY,
            "home/.ssh/known_hosts": "a ssh-ed25519 AAAA\n\na ssh-ed25519 AAAA\nb ssh-rsa BBBB\n",
        },
        "run": [up("dropbox", "--upstream", "op@[2001:db8::88]:2200")],
    },
    "dropbox-ssh-pinned": {**LAN0, "run": [imported(None, SSH_FULL), up("dropbox", "--profile", "ssh-full")]},
    "dropbox-ligolo": {
        **LAN0,
        "run": [up("dropbox", "--upstream", "ligolo://c2.example?fp=aa:bb:cc:dd:ee:ff:00:11:22:33")],
    },
    "dropbox-ligolo-insecure": {**LAN0, "run": [imported(None, LIGOLO), up("dropbox", "--profile", "lig")]},
    "dropbox-tailscale": {
        **LAN0,
        "run": [up("dropbox", "--upstream", "tailscale://tskey-auth-kMixedCase99?routes=auto")],
    },
    "dropbox-tailscale-routes": {
        **LAN0,
        "run": [imported(None, TAILSCALE), up("dropbox", "--profile", "ts", "--storage", "persistent")],
    },
    "dropbox-wait-lan": {"run": [imported("c2", WG_C2), up("dropbox", "--profile", "c2")]},
    "dropbox-resumed": {
        "run": [
            imported("c2", WG_C2),
            up("dropbox", "--profile", "c2"),
            LAN0,
            run("_usb-event", "add", "lan0"),
        ]
    },
    "surgical-ssh": {"run": [up("surgical", "--upstream", "ssh://op@198.51.100.25:2222")]},
    "surgical-http-login": {"run": [up("surgical", "--upstream", "https://bob:p%40ss@198.51.100.88:8443")]},
    "surgical-socks4": {"run": [up("surgical", "--upstream", "socks4://127.0.0.1:9999")]},
    "surgical-hev": {"run": [imported("hv", HEV_YAML), up("surgical", "--profile", "hv", "--engine", "hev")]},
    "surgical-sing-box": {"run": [imported("node", VLESS), up("surgical", "--profile", "node")]},
    "surgical-tor": {"env": {"CZ_TUNNEL_TOR_PORT": "1"}, "run": [up("surgical", "--engine", "tor")]},
    "surgical-stealth": {
        "run": [up("surgical", "--upstream", "socks5://192.0.2.1:1080", "--stealth-couple", "on"), run("status")]
    },
    "iot-tap-hev": {
        **LAN0,
        "files": {"mitm.crt": CA_CERT},
        "run": [up("iot-tap", "--upstream", "socks5://192.168.1.50:1080", "--ca-cert", "@BASE@/mitm.crt")],
    },
    "iot-tap-redsocks-login": {**LAN0, "run": [up("iot-tap", "--upstream", "http://bob:p%22w@proxy.example:8080")]},
    "iot-tap-socks4": {
        **LAN0,
        "run": [up("iot-tap", "--upstream", "socks4://192.168.1.50:1080", "--stealth-couple", "off")],
    },
    "iot-tap-wait-lan": {"run": [up("iot-tap", "--upstream", "http://192.168.1.50:8080")]},
    "iot-tap-resumed": {
        "files": {"mitm.crt": CA_CERT},
        "run": [
            up("iot-tap", "--upstream", "socks5://192.168.1.50:1080", "--ca-cert", "@BASE@/mitm.crt"),
            LAN0,
            run("_usb-event", "add", "lan0"),
        ],
    },
    "iot-tap-lost": {
        **LAN0,
        "run": [
            up("iot-tap", "--upstream", "socks5://192.168.1.50:1080"),
            {"net": []},
            run("_usb-event", "remove", "lan0"),
        ],
    },
    "status": {
        "run": [
            run("status"),
            run("status", "--json"),
            run("status", "--badge"),
            run("verify"),
            run("verify", "--json"),
            run("list-profiles"),
            run("list-profiles", "--json"),
            imported("wg", WG),
            up("shield", "--profile", "wg", *RAM),
            run("status"),
            run("status", "--json"),
            run("status", "--badge"),
            HOLD,
            run("status"),
            run("verify"),
            run("verify", "--json"),
            run("down"),
        ]
    },
    "profiles-from-uris": {
        "keep_profiles": True,
        "run": [
            *(imported(f"p{i:02}", uri, "--json") if i % 2 else imported(None, uri) for i, uri in enumerate(URIS)),
            run("list-profiles"),
            run("list-profiles", "--json"),
        ],
    },
    "profiles-from-files": {
        "keep_profiles": True,
        "files": {"hotel.conf": WG, "Kafé node!.json": json.dumps(SING_BOX_JSON, ensure_ascii=False)},
        "run": [
            run("import", "--from", "file", "@BASE@/hotel.conf", "--storage", "persistent"),
            run("import", "--from", "file", "@BASE@/Kafé node!.json", "--json"),
            imported("w6", WG_IPV6),
            imported("c2", WG_C2),
            imported("hv", HEV_YAML),
            imported(None, WG_PARTS),
            imported(None, SSH_FULL),
            imported(None, LIGOLO),
            imported(None, TAILSCALE),
            imported(
                "own",
                {
                    "engine": "hev",
                    "scene": "shield",
                    "upstream": "socks5://bob:p%40ss@198.51.100.7:1080",
                    "switches": {"lan_bypass": "on", "storage": "ephemeral"},
                },
            ),
            imported(
                "node",
                {"engine": "sing-box", "raw_uri": "vless://id@node.example:443", "switches": {"lan_bypass": "on"}},
            ),
            imported("onion", {"engine": "tor"}),
            imported("redirect", {"engine": "redsocks", "upstream": "http://192.0.2.9:3128"}),
            run("list-profiles", "--json"),
        ],
    },
    "import-errors": {
        "run": [
            *(imported("bad", text) for text in BAD_PROFILES),
            imported("no way", "socks5://192.0.2.1:1080"),
            run("import", "--from", "file"),
            run("import", "--from", "file", "@BASE@/none"),
        ]
    },
    "up-errors": {
        "files": {"notes": "hello\n", "empty": "\n"},
        "run": [
            run("up"),
            up("shield"),
            up("shield", "--profile", "none"),
            up("shield", "--upstream", "socks5://h.example"),
            up("shield", "--engine", "hev"),
            up("shield", "--engine", "sing-box"),
            up("travel-router", "--engine", "hev", "--upstream", "socks4://h.example:1"),
            up("iot-tap"),
            up("iot-tap", "--upstream", "socks5://h.example:1", "--ca-cert", "@BASE@/none"),
            up("surgical"),
            up("surgical", "--engine", "none"),
            up("surgical", "--upstream", "ssh://h.example", "--ssh-key", "@BASE@/none"),
            up("surgical", "--upstream", "ssh://h.example", "--ssh-key", "@BASE@/notes"),
            up("surgical", "--upstream", "ssh://h.example", "--ssh-known-hosts", "@BASE@/empty"),
            up("dropbox"),
            up("dropbox", "--engine", "ssh"),
            up("dropbox", "--engine", "ligolo"),
            up("dropbox", "--engine", "tailscale"),
            up("dropbox", "--upstream", "ssh://h.example:0"),
            run("portal-grace"),
            run("portal-grace", "--seconds", "4"),
            up("sidekick", "--upstream", "http://10.55.0.2:7890"),
            run("portal-grace"),
        ],
    },
}


class Sandbox:
    def __init__(self, base: Path, scenario: dict) -> None:
        self.base = base
        self.scenario = scenario
        for name in ("net", "udc", "home", "bin"):
            (base / name).mkdir()
        self.set_links(scenario.get("net", []))
        self.write(scenario.get("files", {}))
        self.env = {
            **os.environ,
            "CZ_TUNNEL_RUN_DIR": str(base / "run"),
            "CZ_TUNNEL_ETC_DIR": str(base / "etc"),
            "CZ_TUNNEL_VAR_LIB_DIR": str(base / "var"),
            "CZ_TUNNEL_SYS_NET": str(base / "net"),
            "CZ_TUNNEL_SYS_UDC": str(base / "udc"),
            "CZ_TUNNEL_SSH_SEARCH_HOMES": str(base / "home"),
            "CZ_TUNNEL_FAKE_SYSTEMD": "1",
        }
        self.env.pop("CZ_TUNNEL_BIN", None)
        for engine in ("HEV", "SING_BOX", "LIGOLO", "TAILSCALE", "TAILSCALED", "TOR"):
            program = base / "bin" / engine.lower()
            program.write_text("#!/bin/false\n", encoding="utf-8")
            program.chmod(0o755)
            self.env[f"CZ_TUNNEL_BIN_{engine}"] = str(program)
        self.env.update({k: self.here(v) for k, v in scenario.get("env", {}).items()})

    def here(self, text: str) -> str:
        return text.replace("@BASE@", str(self.base))

    def set_links(self, names: list[str]) -> None:
        for link in (self.base / "net").iterdir():
            link.rmdir()
        for name in names:
            (self.base / "net" / name).mkdir()

    def write(self, files: dict[str, str]) -> None:
        for name, text in files.items():
            path = self.base / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")

    def step(self, step: dict) -> list[str]:
        """One step, as text: `$` the command, `<` its input, `!` its errors, and then the exit code."""
        if "net" in step:
            self.set_links(step["net"])
        elif "write" in step:
            self.write(step["write"])
        elif "expire_grace" in step:
            path = self.base / "run" / "state.json"
            state = json.loads(path.read_text(encoding="utf-8"))
            state["portal_grace_until"] = int(time.time()) - 1
            path.write_text(json.dumps(state), encoding="utf-8")
        else:
            (self.base / "run" / ".net_ops.jsonl").unlink(missing_ok=True)
            r = subprocess.run(
                [*COMMAND, *(self.here(a) for a in step["args"])],
                env=self.env,
                input=step.get("stdin", ""),
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=30,
                check=False,
            )
            lines = [f"$ {json.dumps(step['args'], ensure_ascii=False)}"]
            if "stdin" in step:
                lines += [f"< {line}" for line in step["stdin"].splitlines()]
            lines += r.stdout.splitlines()
            lines += [f"! {line}" for line in r.stderr.splitlines()]
            return [*lines, f"exit {r.returncode}"] if r.returncode else lines
        return [f"% {json.dumps(step, ensure_ascii=False)}"]

    def files(self) -> list[str]:
        lines = []
        for path in sorted(p for name in ("run", "etc", "var", "resolv.conf") for p in self.tree(name)):
            name = str(path.relative_to(self.base))
            if name in ("run/.lock", "run/.net_ops.jsonl"):
                continue
            if name.startswith("run/profiles/") and not self.scenario.get("keep_profiles"):
                continue
            mode = stat.S_IMODE(path.lstat().st_mode)
            lines += [f"=== {name} {mode:04o}", *path.read_text(encoding="utf-8").split("\n")[:-1]]
        return lines

    def tree(self, name: str) -> list[Path]:
        root = self.base / name
        return [root] if root.is_file() else [p for p in root.rglob("*") if p.is_file()]

    def network(self) -> list[str]:
        log = self.base / "run" / ".net_ops.jsonl"
        ops = log.read_text(encoding="utf-8").splitlines() if log.is_file() else []
        return ["=== commands", *(" ".join(json.loads(op)["argv"]) for op in ops)] if ops else []


def record(name: str) -> str:
    scenario = SCENARIOS[name]
    with tempfile.TemporaryDirectory() as tmp:
        box = Sandbox(Path(tmp).resolve(), scenario)
        given = {k: v for k, v in scenario.items() if k in ("net", "files", "env")}
        lines = [f"% {json.dumps(given, ensure_ascii=False)}"] if given else []
        for step in scenario["run"]:
            lines += box.step(step)
        text = "\n".join([*lines, *box.network(), *box.files()]) + "\n"
        text = text.replace(str(box.base), "@BASE@")
    # After these words comes the reason from Python's own library.
    text = re.sub(r"(Invalid (?:JSON profile|base64 encoding in proxy URI)): .*", r"\1", text)
    return re.sub(r'("(?:since|updated_at|portal_grace_until)": )[0-9]+', r"\g<1>1700000000", text)


@unittest.skipIf(os.geteuid() == 0, "root gets other owners and a tor user")
class GoldenTests(unittest.TestCase):
    maxDiff = None

    def test_every_scenario_gives_the_recorded_files(self) -> None:
        with ThreadPoolExecutor(max_workers=4) as pool:
            results = dict(zip(SCENARIOS, pool.map(record, SCENARIOS)))
        for name, text in results.items():
            path = GOLDEN / f"{name}.txt"
            if WRITE:
                path.parent.mkdir(exist_ok=True)
                path.write_text(text, encoding="utf-8")
            with self.subTest(scenario=name):
                self.assertEqual(text, path.read_text(encoding="utf-8"))
        recorded = {p.stem for p in GOLDEN.glob("*.txt")} - {"switches"}
        self.assertEqual(recorded, set(SCENARIOS), "a file without a scenario")

    @unittest.skipUnless(IS_SCRIPT, "the crate checks this file itself")
    def test_switch_combinations(self) -> None:
        loader = importlib.machinery.SourceFileLoader("cz_tunnel_switches", str(PROGRAM))
        spec = importlib.util.spec_from_loader("cz_tunnel_switches", loader)
        script = importlib.util.module_from_spec(spec)
        loader.exec_module(script)

        def verdict(scene: str, change: dict[str, str]) -> str:
            try:
                got = script.validate_switches(scene, {**script.SCENE_PRESETS[scene], **change})
            except script.TunnelError as exc:
                return f"no: {exc}"
            return "ok: " + " ".join([*got.values(), *script.compute_badge(scene, got)])

        changes = [
            *({"scope": s, "engine": e} for s, e in itertools.product(script.SCOPES, script.ENGINES)),
            *({"dns": d} for d in ("untouched", "tunnel-strict", "portal-grace", "portal-grace=5", "portal-grace=4", "x")),
            *({"killswitch": k} for k in ("off", "strict", "x")),
            *({key: v} for key in ("lan_bypass", "stealth_couple") for v in ("on", "off", "x")),
            *({"storage": v} for v in ("ephemeral", "persistent", "x")),
            *({"on_usb_flip": v} for v in ("auto-teardown", "pause-wait", "ignore", "x")),
        ]
        text = "".join(
            f"{scene} {' '.join(f'{k}={v}' for k, v in change.items())} -> {verdict(scene, change)}\n"
            for scene in script.SCENES
            for change in [{}, *changes]
        )
        path = GOLDEN / "switches.txt"
        if WRITE:
            path.write_text(text, encoding="utf-8")
        self.assertEqual(text, path.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
