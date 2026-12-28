"""Check the CZ grant in isolation. Never execute an allowed command."""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

if __package__:
    from .sys_program import tool
else:
    from sys_program import tool

ROOT = Path(__file__).resolve().parents[2]
POLICY = ROOT / "overlays/etc/sudoers.d/czctl-helpers"
INSTALLER = ROOT / "installer/libexec/kali-cz-engine.sh"
BOOT_RULE = next(line for line in INSTALLER.read_text().splitlines(True) if line.startswith("%sudo "))
CONVERTER = shutil.which("cvtsudoers.ws") or shutil.which("cvtsudoers")

# Also used for sudo -ll checks on the device. Each command represents a real
# caller. The keyboard layout also accepts an optional variant.
ALLOWED = [
    "cz-stealth on", "cz-stealth off", "cz-stealth stealth", "cz-stealth passive", "cz-share hotspot", "cz-share lan",
    "cz-share off", "cz-share psk", "cz-share set-uplink direct",
    "cz-share set-uplink hotel_wg.1", "cz-tunnel up --scene sidekick",
    "cz-tunnel up --scene shield --profile office_wg.1 --storage persistent",
    "cz-tunnel down", "cz-tunnel down --keep-killswitch",
    "cz-tunnel portal-grace", "cz-tunnel portal-grace --seconds 120",
    "cz-tunnel verify", "cz-tunnel verify --json",
    "cz-tunnel import --from host-auto",
    "cz-tunnel import --from qr --name field-wg --storage ephemeral",
    "cz-tunnel import --from stdin --name kvm_vless.1 --storage ephemeral --json",
    "cz-tunnel list-profiles --json",
    "cz-tunnel _reconcile",
    "cz-jack-guard on eth0", "cz-jack-guard off lan0", "cz-jack-guard restore eth0",
    "cz-jack-guard lease enp2s0.10",
    "cz-jack-guard clone lan0 00:50:56:aa:30:07",
    "cz-jack-guard clone enp2s0.10 B8:27:EB:11:22:33",
    "systemctl start bluetooth", "/usr/sbin/iw dev wlan0 scan",
    "/usr/sbin/iw dev wlan0 scan passive",
    "cz-wardrive-mon start wlan1 20261222-010203", "cz-wardrive-mon stop wlan1",
    "systemctl start meshtasticd.service", "systemctl stop meshtasticd.service",
    "systemctl stop gpsd.service",
    "czctl sim-sel", "cz-usb-gadget iso /home/kali/isos/kali-2026.1.iso",
    "cz-usb-gadget loot /home/kali/isos/kali-loot-64m.img", "cz-flipper-gadget iso /home/kali/isos/boot+1.img",
    "cz-flipper-gadget loot /home/kali/isos/loot_1.img", "cz-usb-gadget create-loot 64",
    "cz-flipper-gadget create-loot 64",
    "cz-cap-uart on", "cz-cap-uart off", "cz-keyboard-layout set us",
    "cz-keyboard-layout set us intl", "dtoverlay spi0-spidev2-gpio22-overlay",
    "dtoverlay -r spi0-spidev2-gpio22-overlay",
    "czctl sd-modes", "czctl release-hardware usb/1-1.2",
    "czctl release-hardware usbip-share/2-1", "czctl release-hardware usbip-attach/192.0.2.1/1-2",
    "cz-desktop-deps", "cz-ui-mode czctl", "cz-ui-mode applaunch", "cz-ui-mode sanitize",
    "systemctl --no-block start cz-desktop-deps.service", "systemctl --no-block stop fb_load.service",
    "systemctl reboot", "systemctl poweroff", "cz-ota --progress --from-ui 1797174000",
    "cz-ota --progress --from-ui --force 123", "cz-ota --rollback --from-ui",
    "cz-vault open", "cz-vault unlock", "cz-vault lock", "cz-vault lock --force",
    "cz-timesync --apply-utc 1797848100",
    "timedatectl set-ntp true", "timedatectl set-ntp false", "timedatectl set-timezone Etc/UTC",
    "timedatectl set-timezone America/Argentina/Buenos_Aires", "timedatectl set-timezone America/Port-au-Prince",
    "timedatectl set-time 2026-12-26 17:05:00",
    *(f"czctl release-hardware {r}" for r in ("mt7921", "wifi-monitor", "udc", "uac2", "hid", "bt-hid", "bt-le")),
    *(f"cz-hdmi-hotplug {m}" for m in ("auto", "always", "off", "sync")),
    *(f"systemctl {m} cz-desktop-vnc.service" for m in ("start", "stop", "restart")),
    *(f"{tool} {m}" for tool in ("cz-usb-gadget", "cz-flipper-gadget")
      for m in ("net", "router-lan", "hid", "combo", "mtp", "off")),
]
RESTRICTED = [
    "cz-vault", "cz-vault init --size-mb 256", "cz-vault passwd", "cz-vault reset --delete-data",
    "cz-vault status", "cz-vault lock --forced",
    # All these names start cz-sys, and each keeps its own arguments.
    "cz-sys", "cz-sys vault open", "cz-sys tunnel down", "cz-sys stealth off", "cz-sys usb-gadget off",
    "cz-vault down", "cz-vault tunnel down", "cz-vault off", "cz-tunnel lock", "cz-tunnel vault open", "cz-tunnel off",
    "cz-stealth", "cz-stealth hotspot", "cz-stealth apply", "cz-stealth toggle", "cz-share on", "cz-share net",
    "cz-share _refresh", "cz-share new-psk", "cz-usb-gadget psk", "cz-flipper-gadget lock", "cz-boot-config off",
    "cz-boot-config /boot/firmware/config.txt uart on",
    "cz-timesync", "cz-timesync --apply-utc -1", "cz-timesync --apply-utc 123",
    "cz-timesync --apply-utc 17978481000",
    "timedatectl", "timedatectl set-timezone ../../etc/shadow", "timedatectl set-timezone -H root@192.0.2.1",
    "timedatectl set-time now", "timedatectl set-local-rtc 1", "timedatectl -H root@192.0.2.1 set-ntp true",
    "cz-ota", "cz-ota --progress --from-ui --allow-unsigned 123", "cz-ota _commit-staged",
    "cz-ota _rollback-now", "cz-ota install /tmp/bundle.tar.xz", "cz-ota --progress --from-ui -1",
    "cz-flipper-gadget iso /tmp/disk.img", "cz-usb-gadget loot /tmp/file",
    "cz-flipper-gadget create-loot 64 /tmp/file", "cz-share _watch", "cz-share set-psk test",
    "cz-share set-uplink ../bad",
    "cz-tunnel import --from file /etc/shadow", "cz-tunnel import --from uri socks5://127.0.0.1:1080",
    "cz-tunnel import --from stdin --file /etc/shadow", "cz-tunnel list-profiles",
    "cz-tunnel _usb-event remove usb0", "cz-tunnel up --scene sidekick --profile ../bad",
    "cz-tunnel up --scene unknown", "cz-tunnel portal-grace --seconds -5",
    "cz-keyboard-layout set ../us", "cz-jack-guard on ../eth0", "cz-jack-guard off -a",
    "cz-jack-guard restore", "cz-jack-guard restore ../eth0",
    "cz-jack-guard clone lan0", "cz-jack-guard clone ../lan0 00:50:56:aa:30:07",
    "cz-jack-guard clone lan0 01:80:c2:00:00:0e", "cz-jack-guard clone lan0 ff:ff:ff:ff:ff:ff",
    "cz-jack-guard clone lan0 00-50-56-aa-30-07", "cz-jack-guard clone lan0 00:50:56:aa:30:0g",
    "cz-wardrive-mon", "cz-wardrive-mon start ../wlan1 20261222-010203",
    "cz-wardrive-mon start wlan1 ../evil", "cz-wardrive-mon stop -a",
    "cz-cap setup meshtastic", "cz-cap lora-power-on",
    "systemctl restart meshtasticd.service", "systemctl stop meshtasticd",
    "systemctl stop gpsd.socket", "systemctl stop gpsd",
    "systemctl start gpsd.service", "systemctl restart gpsd.service",
    "czctl --panel", "czctl release-hardware usb/../1-1", "czctl release-hardware unknown",
    "systemctl start ssh", "systemd-run true", "sh -c true", "apt-get update",
    "cz-usb-gadget iso /home/kali/isos/sub/disk.iso", "cz-usb-gadget iso /home/kali/isos/..",
    "cz-usb-gadget iso /home/kali/isos/-x", "cz-flipper-gadget loot /home/kali/.ssh/id_ed25519",
    "cz-usb-gadget iso /root/isos/disk.iso", "cz-flipper-gadget create-loot 4096",
    "/usr/sbin/iw dev wlan0 set type monitor", "/usr/sbin/iw dev ../wlan0 scan", "czctl sim-sel esim",
    *(f"{cmd} extra" for cmd in ALLOWED if cmd != "cz-keyboard-layout set us"),
]


def parse_cvtsudoers_json(raw):
    # sudo 1.9.15 (Ubuntu 24.04) omits braces around "runcwd" in JSON Options (upstream #369).
    fixed = re.sub(
        r'^(\s*)("runcwd":\s*"(?:[^"\\]|\\.)*")(,?)$',
        r"\1{ \2 }\3",
        raw,
        flags=re.MULTILINE,
    )
    return json.loads(fixed)


def commands(policy):
    result = subprocess.run([CONVERTER, "-e", "-f", "json", "-"], input=policy,
                            text=True, check=True, stdout=subprocess.PIPE)
    user, = parse_cvtsudoers_json(result.stdout)["User_Specs"]
    spec, = user["Cmnd_Specs"]
    if spec["runasusers"] != [{"username": "root"}] or spec["Options"] != [
        {"runcwd": "/"}, {"authenticate": False}, {"setenv": False}
    ]:
        raise AssertionError("Expected root-only NOPASSWD and NOSETENV")
    return [entry["command"] for entry in spec["Commands"]]


@unittest.skipUnless(CONVERTER, "requires upstream sudo's cvtsudoers")
class Sudoers(unittest.TestCase):
    def test_capabilities(self):
        rules = commands(POLICY.read_text())
        # The image installs legacy symlinks. Keep both paths equally restricted.
        prefix = "/usr/local/bin/"
        local = {r.replace(prefix, "/usr/bin/") for r in rules if r.startswith(prefix)}
        rules = [r for r in rules if not r.startswith(prefix)]
        self.assertEqual(local, {r for r in rules if r.startswith("/usr/bin/cz-")})
        matched = set()
        for request in ALLOWED + RESTRICTED:
            path = request if request.startswith("/") else "/usr/bin/" + request
            command, _, args = path.partition(" ")
            matches = set()
            for rule in rules:
                path, _, pattern = rule.partition(" ")
                self.assertTrue(pattern, rule)
                if pattern.startswith("^"):
                    self.assertTrue(pattern.endswith("$"), rule)
                    ok = re.fullmatch(pattern, args)
                else:
                    self.assertNotRegex(pattern, r"[*?\[]")
                    ok = args == ("" if pattern == '""' else pattern)
                if path == command and ok:
                    matches.add(rule)
            self.assertEqual(bool(matches), request in ALLOWED, request)
            matched.update(matches)
        self.assertEqual(matched, set(rules), "add a positive case for each new rule")

    def test_standalone_rules(self):
        self.assertEqual(commands(BOOT_RULE), [f'{d}/cz-boot-stock ""' for d in ("/usr/bin", "/usr/local/bin")])


@unittest.skipIf(os.geteuid() == 0, "a tool with the right arguments would start its work")
class OneProgram(unittest.TestCase):
    """sudo-rs follows the links, so there a rule for one name could count for each name of cz-sys."""

    # Two of the names are the same tool.
    TOOLS = {"cz-flipper-gadget": "cz-usb-gadget", **{name: name for name in (
        "cz-boot-config", "cz-share", "cz-stealth", "cz-tunnel", "cz-usb-gadget", "cz-vault")}}
    ASKS_FOR_ROOT = ("cz-share", "cz-stealth", "cz-usb-gadget")

    def test_a_tool_refuses_what_only_another_tool_may_do(self):
        requests = [request.partition(" ") for request in ALLOWED]
        allowed = {(self.TOOLS[name], args) for name, _, args in requests if name in self.TOOLS}
        for name, same in self.TOOLS.items():
            for args in sorted({args for _, args in allowed}):
                with self.subTest(name, args=args):
                    done = subprocess.run([tool(name), *args.split()], env={"PATH": "/nonexistent"},
                                          stdin=subprocess.DEVNULL, capture_output=True, text=True)
                    said = done.stderr or done.stdout
                    is_refused = done.returncode != 0 and (
                        said.startswith(("Usage: ", f"{same} - ")) or "Unknown command" in said)
                    self.assertEqual(is_refused, (same, args) not in allowed, said)
                    if not is_refused and same in self.ASKS_FOR_ROOT:
                        # The path in sudoers, not the one that started it.
                        self.assertIn(f"Run it as root: sudo /usr/bin/{same} ", said)


class Updates(unittest.TestCase):
    @unittest.skipUnless(shutil.which("visudo"), "requires visudo")
    def test_only_migrate_stock_dual_boot_grant(self):
        hook = (ROOT / "scripts/migrate-boot-stock-sudoers.sh").read_text()
        self.assertEqual(hook.count("/etc/sudoers.d/"), 1)
        with tempfile.TemporaryDirectory() as directory:
            rule = Path(directory) / "cz-boot-stock"

            def migrate():
                subprocess.run(["bash", "-c", hook.replace("/etc/sudoers.d/", "./")],
                               cwd=directory, check=True)

            migrate()
            self.assertFalse(rule.exists())
            legacy = f"%sudo ALL=(root) NOPASSWD: /usr/bin/{rule.name}, /usr/local/bin/{rule.name}\n"
            rule.write_text(legacy + "# local\n")
            migrate()
            self.assertEqual(rule.read_text(), legacy + "# local\n")
            rule.write_text(legacy)
            migrate()
            self.assertEqual(rule.read_text(), BOOT_RULE)
            self.assertEqual(rule.stat().st_mode & 0o777, 0o440)
            migrate()
            self.assertEqual(rule.read_text(), BOOT_RULE)

    def test_migrate_ext4_noinit_itable_preserves_custom_and_existing_mounts(self):
        hook = ROOT / "scripts/migrate-ext4-noinit-itable.sh"
        with tempfile.TemporaryDirectory() as directory:
            fstab = Path(directory) / "fstab"
            orig = (
                "# CardputerZero fstab\n"
                "proc            /proc           proc    defaults          0       0\n"
                "PARTUUID=abcd-01  /boot/firmware  vfat    defaults          0       2\n"
                "PARTUUID=abcd-03  /               ext4    defaults,noatime  0       1\n"
            )
            fstab.write_text(orig)
            env = {**os.environ, "CZ_FSTAB_PATH": str(fstab)}
            subprocess.run(["bash", str(hook)], env=env, check=True)
            updated = fstab.read_text()
            self.assertIn("defaults,noatime,noinit_itable", updated)
            self.assertIn("/boot/firmware  vfat    defaults", updated)
            self.assertEqual(fstab.stat().st_mode & 0o777, 0o644)

            # Idempotent second run does not duplicate noinit_itable
            subprocess.run(["bash", str(hook)], env=env, check=True)
            self.assertEqual(fstab.read_text(), updated)

            # Respects explicit user init_itable=N tuning
            custom = orig.replace("defaults,noatime", "defaults,noatime,init_itable=100")
            fstab.write_text(custom)
            subprocess.run(["bash", str(hook)], env=env, check=True)
            self.assertEqual(fstab.read_text(), custom)

    def test_panel_requires_signed_ota(self):
        # Exercise the real flag parser with a development default, stopping
        # before any downloads, privilege checks or writes.
        source = (ROOT / "scripts/cz-ota").read_text()
        parser = source[source.index('if [[ "${1:-}" == --* ]]'):source.index('subcmd="${1:-status}"')]
        stub = 'CZ_OTA_ALLOW_UNSIGNED=1\nrun_remote_update() { echo "$3 $CZ_OTA_ALLOW_UNSIGNED"; }\n'

        def progress(*args):
            return subprocess.run(["bash", "-eu", "-c", stub + parser, "cz-ota", "--progress", *args, "123"],
                                  text=True, capture_output=True)

        self.assertEqual(progress("--from-ui", "--allow-unsigned").returncode, 2)
        self.assertEqual(progress("--from-ui", "--force").stdout, "0 0\n")
        self.assertEqual(progress("--allow-unsigned").stdout, "1 1\n")

    def test_parse_cvtsudoers_json_repairs_sudo_1_9_15_runcwd(self):
        malformed = (
            '{\n'
            '    "User_Specs": [\n'
            '        {\n'
            '            "Cmnd_Specs": [\n'
            '                {\n'
            '                    "Options": [\n'
            '                        "runcwd": "/",\n'
            '                        { "authenticate": false },\n'
            '                        { "setenv": false }\n'
            '                    ]\n'
            '                }\n'
            '            ]\n'
            '        }\n'
            '    ]\n'
            '}\n'
        )
        parsed = parse_cvtsudoers_json(malformed)
        options = parsed["User_Specs"][0]["Cmnd_Specs"][0]["Options"]
        self.assertEqual(
            options,
            [{"runcwd": "/"}, {"authenticate": False}, {"setenv": False}],
        )


if __name__ == "__main__":
    unittest.main()
