"""The CPU speed follows the HDMI cable. Uses plain files in place of sysfs."""

import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


class CpuSpeed(unittest.TestCase):
    def test_full_speed_only_while_connected(self):
        helper = Path(__file__).resolve().parents[1] / "cz-hdmi-hotplug"
        functions, found, _ = helper.read_text().partition('\ncmd="${1:-status}"')
        self.assertTrue(found)
        with tempfile.TemporaryDirectory() as tmp:
            status, governor, held = (Path(tmp) / n for n in ("status", "governor", "held"))
            env = {**os.environ, "CZ_HDMI_DRM_GLOB": str(status), "CZ_HDMI_GOVERNOR": str(governor),
                   "CZ_HDMI_CPU_HELD": str(held)}
            script = functions + """
udevadm() { echo ondemand > "$CPU_GOVERNOR"; }
sync_cpu_speed
"""

            def sync(cable):
                status.write_text(cable + "\n")
                subprocess.run(["bash", "-c", script], env=env, check=True)
                return governor.read_text().strip()

            governor.write_text("ondemand\n")
            self.assertEqual(sync("disconnected"), "ondemand")
            self.assertEqual(sync("connected"), "performance")
            self.assertEqual(sync("connected"), "performance")
            self.assertEqual(sync("disconnected"), "ondemand")
            governor.write_text("performance\n")
            self.assertEqual(sync("connected"), "performance")
            self.assertEqual(sync("disconnected"), "performance")


class WebDesktop(unittest.TestCase):
    def test_browser_tabs_leave_native_clients_connected(self):
        helper = Path(__file__).resolve().parents[1] / "cz-hdmi-hotplug"
        functions, found, _ = helper.read_text().partition('\ncmd="${1:-status}"')
        self.assertTrue(found)
        with tempfile.TemporaryDirectory() as tmp:
            script = functions + """
require_root() { :; }
sync_cpu_speed() { :; }
map_hdmi_consoles() { :; }
hdmi_connected() { return 1; }
systemctl() {
    if [[ $1 == is-active ]]; then
        [[ $3 != lightdm.service ]]
    else
        echo "$@"
    fi
}
LOCK_FILE="$1/lock"
CONF_FILE="$1/conf"
VNC_MODE_FILE="$1/mode"
WEB_FLAG="$1/web"
echo lan > "$VNC_MODE_FILE"
touch "$WEB_FLAG"
do_sync
rm "$WEB_FLAG"
do_sync
"""
            result = subprocess.run(["bash", "-c", script, "test", tmp],
                                    text=True, capture_output=True, check=True)
            self.assertEqual(result.stdout.splitlines(), [
                "start cz-desktop-web.service", "stop cz-desktop-web.service",
            ])


class DesktopMemory(unittest.TestCase):
    def setUp(self):
        self.helper = Path(__file__).resolve().parents[1] / "cz-hdmi-hotplug"
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.proc = self.dir / "proc"

    def process(self, pid, comm, unit, pss=None, rss=None):
        folder = self.proc / str(pid)
        folder.mkdir(parents=True)
        (folder / "comm").write_text(comm + "\n")
        (folder / "cgroup").write_text(f"0::/system.slice/{unit}\n")
        if pss is not None:
            (folder / "smaps_rollup").write_text(
                f"5570000000-7ffff000 ---p 00000000 00:00 0    [rollup]\nRss:  9999999 kB\nPss:   {pss} kB\nPss_Anon:  7 kB\n")
        if rss is not None:
            (folder / "status").write_text(f"Name:\t{comm}\nVmHWM:\t 9999999 kB\nVmRSS:\t {rss} kB\nRssAnon:\t 7 kB\n")

    def memory(self, awk):
        """Runs with only this awk on the PATH, so nothing else can start."""
        tools = self.dir / f"bin-{Path(awk).name}"
        tools.mkdir()
        (tools / "awk").symlink_to(awk)
        function = re.search(r"^desktop_rss_mib\(\) \{\n.*?^\}\n", self.helper.read_text(), re.M | re.S)[0]
        done = subprocess.run([shutil.which("bash"), "-euo", "pipefail", "-c", function + "desktop_rss_mib"],
                              env={"PATH": str(tools), "CZ_HDMI_PROC": str(self.proc)}, capture_output=True, text=True)
        self.assertEqual((done.returncode, done.stderr), (0, ""), awk)
        return done.stdout

    def test_only_the_desktop_counts(self):
        desktop = "cz-desktop.service"
        self.process(10, "sway", desktop, pss=10240, rss=99999)
        self.process(11, "czctl", desktop, pss=2048)
        self.process(12, "swaybg", desktop, pss=0, rss=1024)
        self.process(13, "Xwayland", desktop, rss=3072)
        self.process(14, "wayvnc", "cz-desktop-vnc.service", pss=256)
        self.process(15, "wayvnc", "cz-desktop-web.service", pss=256)
        for pid, comm, unit in (
            (20, "sway", "czctl.service"),
            (21, "czctl", "czctl.service"),
            (22, "foot", desktop),
            (23, "python3", desktop),
            (24, "sway", "user.slice/user-1000.slice/session-2.scope"),
            (25, "swaybg", "my-cz-desktop.service"),
            (26, "swaybg", "cz-desktop-deps.service"),
        ):
            self.process(pid, comm, unit, pss=1_000_000, rss=1_000_000)
        # This one ends while the script reads it.
        (self.proc / "30").mkdir()
        (self.proc / "30/comm").write_text("swaybar\n")
        awks = [awk for name in ("mawk", "gawk") if (awk := shutil.which(name))]
        self.assertTrue(awks)
        for awk in awks:
            self.assertEqual(self.memory(awk), "16.5\n", awk)

    def test_no_desktop(self):
        self.process(21, "czctl", "czctl.service", pss=5000)
        self.assertEqual(self.memory(shutil.which("awk")), "0.0\n")


if __name__ == "__main__":
    unittest.main()
