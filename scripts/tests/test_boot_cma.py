"""Verify VPU static carveout reclamation in config.txt."""

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
BOOT_CONFIG = ROOT / "overlays/boot/config.txt"


class BootConfigCmaTests(unittest.TestCase):
    def test_vpu_carveout_reclaims_memory_without_cutdown_firmware(self):
        raw = BOOT_CONFIG.read_text(encoding="utf-8")
        lines = [ln.strip() for ln in raw.splitlines()]

        self.assertIn("dtoverlay=vc4-kms-v3d,cma-64", lines)
        self.assertIn("gpu_mem=32", lines)
        self.assertNotIn("gpu_mem=16", lines)

        cm4_idx = lines.index("[cm4]")
        gpu_idx = lines.index("gpu_mem=32")
        self.assertLess(gpu_idx, cm4_idx, "gpu_mem=32 must apply to the base CM0 section")

        self.assertIn("gpu_mem=24", raw)
        self.assertIn("start_cd.elf", raw)
        self.assertRegex(raw.lower(), r"camera|csi")


if __name__ == "__main__":
    unittest.main()
