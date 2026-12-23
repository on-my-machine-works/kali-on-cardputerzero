"""Verify VPU static carveout reclamation in config.txt and bench-cma-stress.sh."""

import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
BOOT_CONFIG = ROOT / "overlays/boot/config.txt"
BENCH_SCRIPT = ROOT / "scripts/bench-cma-stress.sh"

HEALTHY_MEMINFO_BEFORE = """\
MemTotal:         456704 kB
MemFree:          182400 kB
MemAvailable:     310272 kB
Buffers:           12288 kB
Cached:           131072 kB
CmaTotal:          65536 kB
CmaFree:           51200 kB
"""

HEALTHY_MEMINFO_AFTER = """\
MemTotal:         456704 kB
MemFree:          180352 kB
MemAvailable:     308224 kB
Buffers:           12288 kB
Cached:           131072 kB
CmaTotal:          65536 kB
CmaFree:           50176 kB
"""

HEALTHY_DMESG = """\
[    0.000000] Reserved memory: created CMA memory pool at 0x0000000017c00000, size 64 MiB
[    0.000000] OF: reserved mem: initialized node linux,cma, compatible id shared-dma-pool
[    0.000000] Memory: 382120K/458752K available (13312K kernel code, 65536K cma-reserved)
[    2.141592] vc4-drm soc:gpu: bound 3f400000.hvs (ops vc4_hvs_ops [vc4])
[    2.150112] [drm] Initialized vc4 0.0.0 for soc:gpu on minor 1
[    2.310044] unicam 3f801000.csi: video0 registered
"""


class BootConfigCmaTests(unittest.TestCase):
    def test_vpu_carveout_reclaims_memory_without_cutdown_firmware(self):
        raw = BOOT_CONFIG.read_text(encoding="utf-8")
        lines = [ln.strip() for ln in raw.splitlines()]

        self.assertIn("dtoverlay=vc4-kms-v3d,cma-64", lines)
        self.assertIn("gpu_mem=48", lines)

        cm4_idx = lines.index("[cm4]")
        gpu_idx = lines.index("gpu_mem=48")
        self.assertLess(gpu_idx, cm4_idx, "gpu_mem=48 must apply to the base CM0 section")

        self.assertIn("start_cd.elf", raw)

    def test_existing_devices_get_the_same_gpu_mem(self):
        for script in ("build-ota-bundle.sh", "deploy-live.sh"):
            text = (ROOT / "scripts" / script).read_text(encoding="utf-8")
            self.assertEqual(re.findall(r"a (gpu_mem=\d+)'", text), ["gpu_mem=48"], script)


class BenchCmaStressScriptTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.mkdtemp(prefix="cz-cma-bench-test-")
        self.addCleanup(lambda: shutil.rmtree(self._tmp, ignore_errors=True))
        self.root = Path(self._tmp)
        self.mem_before = self.root / "meminfo.before"
        self.mem_after = self.root / "meminfo.after"
        self.dmesg = self.root / "dmesg.log"
        self.drm = self.root / "drm"
        self.v4l = self.root / "v4l"
        self.work_tmp = self.root / "tmpfs"
        for d in (self.drm, self.v4l, self.work_tmp):
            d.mkdir(mode=0o700, parents=True, exist_ok=True)

        self.mem_before.write_text(HEALTHY_MEMINFO_BEFORE, encoding="utf-8")
        self.mem_after.write_text(HEALTHY_MEMINFO_AFTER, encoding="utf-8")
        self.dmesg.write_text(HEALTHY_DMESG, encoding="utf-8")

        spi = self.drm / "card0-SPI-1"
        spi.mkdir()
        (spi / "status").write_text("connected\n", encoding="utf-8")
        (spi / "enabled").write_text("enabled\n", encoding="utf-8")
        (spi / "modes").write_text("320x170\n", encoding="utf-8")

        hdmi = self.drm / "card1-HDMI-A-1"
        hdmi.mkdir()
        (hdmi / "status").write_text("connected\n", encoding="utf-8")
        (hdmi / "enabled").write_text("enabled\n", encoding="utf-8")
        (hdmi / "modes").write_text("1920x1080\n1280x720\n", encoding="utf-8")

        vid0 = self.v4l / "video0"
        vid0.mkdir()
        (vid0 / "name").write_text("unicam-image (imx219)\n", encoding="utf-8")

    def base_env(self, **overrides):
        env = {
            **os.environ,
            "CZ_BENCH_MEMINFO": str(self.mem_before),
            "CZ_BENCH_MEMINFO_AFTER": str(self.mem_after),
            "CZ_BENCH_DRM_DIR": str(self.drm),
            "CZ_BENCH_V4L_DIR": str(self.v4l),
            "CZ_BENCH_DMESG_FILE": str(self.dmesg),
            "CZ_BENCH_TMPDIR": str(self.work_tmp),
            "CZ_BENCH_SWAY_STATE": "active(mock)",
            "CZ_BENCH_CAMERA_CMD": "printf 'P5\\n3280 2464\\n255\\n' > \"$CZ_BENCH_TMP_WORK/mock.pgm\"",
            "CZ_BENCH_CODEC_CMD": "true",
        }
        env.update(overrides)
        return env

    def run_bench(self, *args, **env_overrides):
        return subprocess.run(
            ["bash", str(BENCH_SCRIPT), *args],
            capture_output=True,
            text=True,
            env=self.base_env(**env_overrides),
            check=False,
        )

    def test_script_is_executable(self):
        self.assertTrue(os.access(BENCH_SCRIPT, os.X_OK))

    def test_healthy_dual_display_and_camera_pass(self):
        res = self.run_bench("--burst", "3", "--require-camera", "--require-panel", "--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("card0-SPI-1:connected(enabled=enabled,mode=320x170)", res.stdout)
        self.assertIn("card1-HDMI-A-1:connected(enabled=enabled,mode=1920x1080) sway=active(mock)", res.stdout)
        json_line = [ln for ln in res.stdout.splitlines() if ln.startswith("{")][-1]
        summary = json.loads(json_line)
        self.assertEqual(summary["status"], "pass")
        self.assertEqual(summary["cma_total_kb"], 65536)
        self.assertEqual(summary["cma_free_after_kb"], 50176)
        self.assertEqual(summary["codec"], "ok(custom)")
        self.assertEqual(summary["dmesg_failures"], 0)
        self.assertEqual(list(self.work_tmp.iterdir()), [])

    def test_rejects_var_tmp_transient_dir(self):
        res = self.run_bench(CZ_BENCH_TMPDIR="/var/tmp/cz-cma")
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("/var/tmp is forbidden", res.stderr)

    RETRIED = (
        "[   19.112003] cma: __cma_alloc: linux,cma: alloc failed, req-size: 2484 pages, ret: -16\n"
        "[   19.112010] unicam 3f801000.csi: dma alloc of size 10174464 failed\n"
        "[   19.112020] bcm2835-codec bcm2835-codec: dma alloc of size 3133440 failed\n"
    )

    def test_a_retried_allocation_is_not_a_failure(self):
        self.dmesg.write_text(HEALTHY_DMESG + self.RETRIED, encoding="utf-8")
        res = self.run_bench()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("3 failed allocation(s), all retried", res.stdout)

        res = self.run_bench(CZ_BENCH_CAMERA_CMD="exit 1")
        self.assertEqual(res.returncode, 1)
        self.assertIn("3 CMA/VC4/Unicam allocation failure(s)", res.stderr)

    def test_a_display_allocation_failure_counts_unless_it_is_older_than_the_run(self):
        line = "[   22.004512] vc4-drm soc:gpu: [drm] *ERROR* Failed to allocate CMA GEM BO (-12)\n"
        self.dmesg.write_text(HEALTHY_DMESG + line, encoding="utf-8")
        res = self.run_bench()
        self.assertEqual(res.returncode, 1)
        self.assertIn("allocation failure", res.stderr.lower())

        res = self.run_bench(CZ_BENCH_DMESG_SINCE="22.004512")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("(0 CMA/VC4/Unicam allocation failures)", res.stdout)

    def test_cma_lent_to_the_page_cache_is_not_a_failure(self):
        for path in (self.mem_before, self.mem_after):
            path.write_text(re.sub(r"(CmaFree: +)\d+", r"\g<1>56", path.read_text()), encoding="utf-8")
        res = self.run_bench()
        self.assertEqual(res.returncode, 0, res.stderr)

    def test_fails_on_camera_or_codec_error(self):
        cam_fail = self.run_bench(CZ_BENCH_CAMERA_CMD="echo 'ENOMEM in vidbuf_cached' >&2; exit 1")
        self.assertEqual(cam_fail.returncode, 1)
        self.assertIn("Camera stress command failed", cam_fail.stderr)

        codec_fail = self.run_bench(CZ_BENCH_CODEC_CMD="echo 'STREAMON failed' >&2; exit 1")
        self.assertEqual(codec_fail.returncode, 1)
        self.assertIn("STREAMON failed", codec_fail.stderr)

        hung = self.run_bench(CZ_BENCH_CODEC_CMD="exit 124")
        self.assertEqual(hung.returncode, 1)
        self.assertIn("restart the device", hung.stderr)


if __name__ == "__main__":
    unittest.main()
