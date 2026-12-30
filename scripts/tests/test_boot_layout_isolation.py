#!/usr/bin/env python3
"""Unified standalone vs dual-boot /boot/firmware layout resolution and Stock OS isolation tests."""

import gzip
import hashlib
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

if __package__:
    from .sys_program import tool
else:
    from sys_program import tool

REPO_ROOT = Path(__file__).resolve().parents[2]
BOOT_LAYOUT_SH = REPO_ROOT / "overlays/rootfs/usr/lib/czctl/boot-layout.sh"
CZ_BOARD = REPO_ROOT / "scripts/cz-board"
CZ_CAP_UART = REPO_ROOT / "scripts/cz-cap-uart"
BUILD_OTA = REPO_ROOT / "scripts/build-ota-bundle.sh"
DEPLOY_LIVE = REPO_ROOT / "scripts/deploy-live.sh"
KERNEL_HOOK = REPO_ROOT / "overlays/rootfs/etc/kernel/postinst.d/zz-cz-firmware-sync"
INITRAMFS_HOOK = REPO_ROOT / "overlays/rootfs/etc/initramfs/post-update.d/zz-cz-firmware-sync"
STOCK_KALI_CFG = (REPO_ROOT / "overlays/boot/config.txt").read_text(encoding="utf-8")


def extract_function(text: str, name: str) -> str:
    match = re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", text, re.M | re.S)
    assert match, f"{name} not found"
    return match.group(0)


def extract_powerfail_script() -> str:
    text = BUILD_OTA.read_text(encoding="utf-8")
    match = re.search(
        r"cat > \"\$PAYLOAD/usr/share/czctl/ota-tools/update-powerfail-kmod\.sh\" <<'PFSCRIPT'\n(.*?)\nPFSCRIPT",
        text,
        re.S,
    )
    assert match, "update-powerfail-kmod.sh heredoc not found"
    return match.group(1) + "\n"


def tree_digests(base: Path, rel_paths: list[str]) -> dict[str, str]:
    out = {}
    for rel in rel_paths:
        p = base / rel
        if p.is_symlink():
            out[rel] = f"link:{os.readlink(p)}"
        elif p.is_file():
            out[rel] = hashlib.sha256(p.read_bytes()).hexdigest()
        else:
            out[rel] = "missing"
    return out


class BootLayoutIsolationTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.cz_boot_config = tool("cz-boot-config")

    def write(self, rel: str, data: bytes | str, mode: int = 0o644) -> Path:
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(data, str):
            data = data.encode("utf-8")
        path.write_bytes(data)
        path.chmod(mode)
        return path

    def seed_runtime_tools(self):
        self.write("usr/lib/czctl/boot-layout.sh", BOOT_LAYOUT_SH.read_bytes(), 0o644)
        for name in ("cz-v3-keys", "cz-v3-board", "cz-v3-headphones"):
            self.write(f"usr/share/czctl/board/{name}.dtbo", f"dtbo-{name}".encode(), 0o644)
        self.write("proc/cardputerzero_hw_id", "0x06\n")
        (self.root / "sys/firmware/devicetree/base/soc/i2c@7e804000/tca8418@34").mkdir(parents=True, exist_ok=True)
        (self.root / "sys/firmware/devicetree/base/soc/i2c@7e804000/bq27220@55").mkdir(parents=True, exist_ok=True)
        (self.root / "sys/firmware/devicetree/base/sound").mkdir(parents=True, exist_ok=True)
        self.write("sys/firmware/devicetree/base/sound/simple-audio-card,routing", b"Headphones\x00HPOL\x00")
        self.write(
            "sys/firmware/devicetree/base/soc/i2c@7e804000/tca8418@34/linux,keymap1",
            (0x01020046).to_bytes(4, "big"),
        )
        (self.root / "sys/bus/i2c/drivers/tca8418_keypad/1-0034").mkdir(parents=True, exist_ok=True)

    def seed_dualboot(self, active_os: str) -> list[str]:
        self.seed_runtime_tools()
        stock_cfg = (
            "# Stock M5Stack OS config\n"
            "arm_64bit=1\n"
            "dtparam=audio=on\n"
            "enable_uart=1\n"
            "dtoverlay=vc4-kms-v3d\n"
            "dtoverlay=cardputerzero-v5-overlay\n"
        )
        kali_cfg = (
            "[all]\n"
            "os_prefix=kali/\n"
            "disable_overscan=1\n"
            "dtoverlay=vc4-kms-v3d,cma-64\n"
            "initial_turbo=15\n"
            "auto_initramfs=1\n"
            "enable_uart=0\n"
            "dtoverlay=cardputerzero-v5-overlay\n"
        )
        self.write("boot/firmware/kali-dualboot.state", 'DUALBOOT=1\nINSTALL_VERSION="1.0"\n')
        self.write("boot/firmware/config.stock.txt", stock_cfg)
        self.write("boot/firmware/config.kali.txt", kali_cfg)
        self.write("boot/firmware/config.txt", kali_cfg if active_os == "kali" else stock_cfg)

        self.write("boot/firmware/cmdline.txt", "console=serial0,115200 root=PARTUUID=deadbeef-02 rootwait quiet\n")
        self.write("boot/firmware/cmdline.stock.txt", "console=serial0,115200 root=PARTUUID=deadbeef-02 rootwait quiet\n")
        self.write("boot/firmware/splash.bmp", b"STOCK_SPLASH_BMP")
        self.write("boot/firmware/kernel8.img", gzip.compress(b"STOCK_KERNEL8"))
        self.write("boot/firmware/kernel_2712.img", b"STOCK_PI5_KERNEL")
        self.write("boot/firmware/initramfs8", b"STOCK_INITRAMFS8")
        self.write("boot/firmware/initramfs_2712", b"STOCK_INITRAMFS_2712")
        self.write("boot/firmware/overlays/README", b"Stock Raspberry Pi overlays README\n")
        self.write("boot/firmware/overlays/overlay_map.dtb", b"STOCK_OVERLAY_MAP_DTB")
        self.write("boot/firmware/overlays/cardputerzero-v5-overlay.dtbo", b"STOCK_V5_DTBO")

        self.write("boot/firmware/kali/cmdline.txt", "console=tty1 root=LABEL=KALI_ROOT rw rootwait\n")
        self.write("boot/firmware/kali/splash.bmp", b"OLD_KALI_SPLASH")
        self.write("boot/firmware/kali/kernel8.img", gzip.compress(b"OLD_KALI_GZ_KERNEL"))
        self.write("boot/firmware/kali/kernel_2712.img", b"OLD_KALI_2712")
        self.write("boot/firmware/kali/initramfs8", b"OLD_KALI_INITRAMFS8")
        self.write("boot/firmware/kali/initramfs_2712", b"OLD_KALI_INITRAMFS_2712")
        self.write("boot/firmware/kali/overlays/cardputerzero-v5-overlay.dtbo", b"OLD_KALI_V5_DTBO")

        stock_protected = [
            "boot/firmware/config.stock.txt",
            "boot/firmware/cmdline.txt",
            "boot/firmware/cmdline.stock.txt",
            "boot/firmware/splash.bmp",
            "boot/firmware/kernel8.img",
            "boot/firmware/kernel_2712.img",
            "boot/firmware/initramfs8",
            "boot/firmware/initramfs_2712",
            "boot/firmware/overlays/README",
            "boot/firmware/overlays/overlay_map.dtb",
            "boot/firmware/overlays/cardputerzero-v5-overlay.dtbo",
        ]
        if active_os == "stock":
            stock_protected.append("boot/firmware/config.txt")
        return stock_protected

    def resolve_rust(self) -> subprocess.CompletedProcess:
        return subprocess.run(
            [self.cz_boot_config, "--resolve", str(self.root)],
            capture_output=True,
            text=True,
        )

    def resolve_shell(self) -> subprocess.CompletedProcess:
        script = (
            "set -euo pipefail\n"
            f'source "{BOOT_LAYOUT_SH}"\n'
            f'cz_resolve_boot_layout "{self.root}"\n'
            'printf "mode\\t%s\\nactive_os\\t%s\\nboot_dir\\t%s\\nprimary_config\\t%s\\ncmdline\\t%s\\noverlays_dir\\t%s\\n" '
            '"$CZ_BOOT_MODE" "$CZ_BOOT_ACTIVE_OS" "$CZ_BOOT_DIR" "$CZ_BOOT_PRIMARY_CONFIG" "$CZ_BOOT_CMDLINE" "$CZ_BOOT_OVERLAYS_DIR"\n'
            'for c in "${CZ_BOOT_SYNC_CONFIGS[@]}"; do printf "sync_config\\t%s\\n" "$c"; done\n'
        )
        return subprocess.run(
            ["bash", "-c", script],
            env={**os.environ, "CZ_BOOT_PURE_SHELL": "1"},
            capture_output=True,
            text=True,
        )

    def exercise_all_consumers(self, kver: str = "6.18.39+rpt-rpi-v8"):
        env = {
            **os.environ,
            "CZ_BOOT_CONFIG": self.cz_boot_config,
            "CZ_BOARD_ROOT": str(self.root),
            "CZ_CAP_UART_ROOT": str(self.root),
            "CZ_OTA_ROOT": str(self.root),
            "CZ_OTA_KERNEL_ABI": kver,
            "CZ_FIRMWARE_SYNC_ROOT": str(self.root),
        }

        subprocess.run(["bash", str(CZ_BOARD), "v3"], env=env, check=True, capture_output=True)
        subprocess.run(["bash", str(CZ_CAP_UART), "on"], env=env, check=True, capture_output=True)

        pf_path = self.write(
            "usr/share/czctl/ota-tools/update-powerfail-kmod.sh", extract_powerfail_script(), 0o755
        )
        self.write("usr/share/czctl/ota-tools/powerfail_suo.c", 'MODULE_VERSION("2");\n')
        self.write("usr/share/czctl/ota-tools/kmod/cardputerzero-v5-overlay.dtbo", b"NEW_KALI_V5_DTBO")
        self.write("etc/cz-release", f'CZ_VERSION="v0.16.0"\nCZ_KERNEL_ABI="{kver}"\n')
        subprocess.run(
            [str(pf_path), "--fast-or-bg"],
            env=env,
            stdin=subprocess.DEVNULL,
            check=True,
            capture_output=True,
        )

        ota_text = BUILD_OTA.read_text(encoding="utf-8")
        ota_boot_fns = (
            extract_function(ota_text, "sync_ota_boot_config_file")
            + extract_function(ota_text, "patch_ota_cmdline")
        )
        ota_run = (
            "set -euo pipefail\n"
            f'source "{BOOT_LAYOUT_SH}"\n'
            + ota_boot_fns
            + 'if cz_resolve_boot_layout "$CZ_OTA_ROOT"; then\n'
            + '  [[ "$CZ_BOOT_MODE" == "dualboot" ]] && cz_ensure_kali_overlay_metadata "$CZ_OTA_ROOT" "$CZ_OTA_KERNEL_ABI"\n'
            + '  rm -f "$CZ_BOOT_DIR/kernel_2712.img" "$CZ_BOOT_DIR/initramfs_2712"\n'
            + '  for c in "${CZ_BOOT_SYNC_CONFIGS[@]}"; do sync_ota_boot_config_file "$c"; done\n'
            + '  patch_ota_cmdline "$CZ_BOOT_CMDLINE"\n'
            + '  if [[ -f "$CZ_BOOT_DIR/kernel8.img" ]] && gzip -t "$CZ_BOOT_DIR/kernel8.img" 2>/dev/null; then\n'
            + '    gzip -dc "$CZ_BOOT_DIR/kernel8.img" > "$CZ_BOOT_DIR/kernel8.img.raw" && mv -f "$CZ_BOOT_DIR/kernel8.img.raw" "$CZ_BOOT_DIR/kernel8.img"\n'
            + "  fi\n"
            + "fi\n"
        )
        subprocess.run(["bash", "-c", ota_run], env=env, check=True)

        deploy_text = DEPLOY_LIVE.read_text(encoding="utf-8")
        deploy_fns = (
            extract_function(deploy_text, "sync_boot_config_file")
            + extract_function(deploy_text, "patch_deploy_cmdline")
        )
        self.write("usr/share/czctl/assets/splash.bmp", b"NEW_KALI_SPLASH_BMP")
        deploy_run = (
            "set -euo pipefail\n"
            f'source "{BOOT_LAYOUT_SH}"\n'
            + deploy_fns
            + 'if cz_resolve_boot_layout "$CZ_OTA_ROOT"; then\n'
            + '  cp -f "$CZ_OTA_ROOT/usr/share/czctl/assets/splash.bmp" "$CZ_BOOT_DIR/splash.bmp"\n'
            + '  for c in "${CZ_BOOT_SYNC_CONFIGS[@]}"; do sync_boot_config_file "$c"; done\n'
            + '  patch_deploy_cmdline "$CZ_BOOT_CMDLINE"\n'
            + "fi\n"
        )
        subprocess.run(["bash", "-c", deploy_run], env=env, check=True)

        vmlinuz = self.write(f"boot/vmlinuz-{kver}", gzip.compress(b"SYNCED_KALI_KERNEL8"))
        initrd = self.write(f"boot/initrd.img-{kver}", b"SYNCED_KALI_INITRAMFS8")
        subprocess.run(["sh", str(KERNEL_HOOK), kver, str(vmlinuz)], env=env, check=True)
        subprocess.run(["sh", str(INITRAMFS_HOOK), kver, str(initrd)], env=env, check=True)

    def test_dualboot_stock_active_keeps_every_stock_file_byte_identical(self):
        protected = self.seed_dualboot(active_os="stock")
        before_stock = tree_digests(self.root, protected)

        r_rust = self.resolve_rust()
        r_sh = self.resolve_shell()
        self.assertEqual((r_rust.returncode, r_sh.returncode), (0, 0))
        self.assertEqual(r_rust.stdout, r_sh.stdout)
        self.assertIn("mode\tdualboot\nactive_os\tstock\n", r_rust.stdout)

        self.exercise_all_consumers()

        after_stock = tree_digests(self.root, protected)
        self.assertEqual(after_stock, before_stock, "Stock OS files or active Stock config.txt were mutated!")

        kali_cfg = (self.root / "boot/firmware/config.kali.txt").read_text(encoding="utf-8")
        self.assertIn("os_prefix=kali/", kali_cfg)
        self.assertIn("gpu_mem=48", kali_cfg)
        self.assertIn("initial_turbo=20", kali_cfg)
        self.assertIn("auto_initramfs=0", kali_cfg)
        self.assertIn("dtoverlay=cz-v3-keys", kali_cfg)
        self.assertIn("enable_uart=1", kali_cfg)
        self.assertTrue((self.root / "boot/firmware/kali/overlays/cz-v3-keys.dtbo").is_file())
        self.assertFalse((self.root / "boot/firmware/overlays/cz-v3-keys.dtbo").exists())
        self.assertEqual(
            (self.root / "boot/firmware/kali/overlays/cardputerzero-v5-overlay.dtbo").read_bytes(),
            b"NEW_KALI_V5_DTBO",
        )
        self.assertTrue((self.root / "boot/firmware/kali/overlays/README").is_file())
        self.assertTrue((self.root / "boot/firmware/kali/overlays/overlay_map.dtb").is_file())
        self.assertEqual((self.root / "boot/firmware/kali/splash.bmp").read_bytes(), b"NEW_KALI_SPLASH_BMP")
        self.assertEqual((self.root / "boot/firmware/kali/kernel8.img").read_bytes(), b"SYNCED_KALI_KERNEL8")
        self.assertEqual((self.root / "boot/firmware/kali/initramfs8").read_bytes(), b"SYNCED_KALI_INITRAMFS8")
        self.assertFalse((self.root / "boot/firmware/kali/kernel_2712.img").exists())
        self.assertIn(
            "logo.nologo",
            (self.root / "boot/firmware/kali/cmdline.txt").read_text(encoding="utf-8"),
        )

    def test_dualboot_kali_active_syncs_active_selector_and_isolates_stock_files(self):
        protected = self.seed_dualboot(active_os="kali")
        before_stock = tree_digests(self.root, protected)

        r_rust = self.resolve_rust()
        r_sh = self.resolve_shell()
        self.assertEqual((r_rust.returncode, r_sh.returncode), (0, 0))
        self.assertEqual(r_rust.stdout, r_sh.stdout)
        self.assertIn("mode\tdualboot\nactive_os\tkali\n", r_rust.stdout)

        self.exercise_all_consumers()

        self.assertEqual(tree_digests(self.root, protected), before_stock)
        cfg_kali = (self.root / "boot/firmware/config.kali.txt").read_text(encoding="utf-8")
        cfg_active = (self.root / "boot/firmware/config.txt").read_text(encoding="utf-8")
        self.assertEqual(cfg_active, cfg_kali)
        self.assertIn("dtoverlay=cz-v3-keys", cfg_active)
        self.assertIn("enable_uart=1", cfg_active)

    def test_standalone_updates_root_firmware_cleanly(self):
        self.seed_runtime_tools()
        self.write("boot/firmware/config.txt", STOCK_KALI_CFG)
        self.write("boot/firmware/cmdline.txt", "console=tty1 root=LABEL=KALI_ROOT rw rootwait\n")
        self.write("boot/firmware/overlays/README", b"README\n")
        self.write("boot/firmware/overlays/overlay_map.dtb", b"MAP\n")
        self.write("boot/firmware/kernel8.img", gzip.compress(b"STANDALONE_GZ"))
        self.write("boot/firmware/kernel_2712.img", b"PI5")

        r_rust = self.resolve_rust()
        r_sh = self.resolve_shell()
        self.assertEqual((r_rust.returncode, r_sh.returncode), (0, 0))
        self.assertEqual(r_rust.stdout, r_sh.stdout)
        self.assertIn("mode\tstandalone\nactive_os\tkali\n", r_rust.stdout)

        self.exercise_all_consumers()
        cfg = (self.root / "boot/firmware/config.txt").read_text(encoding="utf-8")
        self.assertIn("dtoverlay=cz-v3-keys", cfg)
        self.assertIn("enable_uart=1", cfg)
        self.assertEqual(
            (self.root / "boot/firmware/overlays/cardputerzero-v5-overlay.dtbo").read_bytes(),
            b"NEW_KALI_V5_DTBO",
        )
        self.assertEqual((self.root / "boot/firmware/kernel8.img").read_bytes(), b"SYNCED_KALI_KERNEL8")
        self.assertEqual((self.root / "boot/firmware/initramfs8").read_bytes(), b"SYNCED_KALI_INITRAMFS8")
        self.assertFalse((self.root / "boot/firmware/kernel_2712.img").exists())

    def test_ambiguous_or_corrupt_dualboot_markers_fail_closed_without_writes(self):
        cases = []

        def add_case(name, setup_fn):
            cases.append((name, setup_fn))

        add_case(
            "state_without_kali_dir",
            lambda: (
                self.write("boot/firmware/kali-dualboot.state", "DUALBOOT=1\n"),
                self.write("boot/firmware/config.txt", STOCK_KALI_CFG),
            ),
        )
        add_case(
            "kali_dir_without_config_kali",
            lambda: (
                (self.root / "boot/firmware/kali/overlays").mkdir(parents=True, exist_ok=True),
                self.write("boot/firmware/config.txt", STOCK_KALI_CFG),
            ),
        )
        add_case(
            "config_kali_missing_os_prefix",
            lambda: (
                (self.root / "boot/firmware/kali/overlays").mkdir(parents=True, exist_ok=True),
                self.write("boot/firmware/kali-dualboot.state", "DUALBOOT=1\n"),
                self.write("boot/firmware/config.kali.txt", "[all]\ngpu_mem=48\n"),
                self.write("boot/firmware/config.txt", "[all]\ngpu_mem=48\n"),
            ),
        )
        add_case(
            "config_stock_poisoned_with_kali_prefix",
            lambda: (
                (self.root / "boot/firmware/kali/overlays").mkdir(parents=True, exist_ok=True),
                self.write("boot/firmware/kali-dualboot.state", "DUALBOOT=1\n"),
                self.write("boot/firmware/config.kali.txt", "[all]\nos_prefix=kali/\n"),
                self.write("boot/firmware/config.stock.txt", "[all]\nos_prefix=kali/\n"),
                self.write("boot/firmware/config.txt", "[all]\nos_prefix=kali/\n"),
            ),
        )
        add_case(
            "state_dualboot_zero",
            lambda: (
                (self.root / "boot/firmware/kali/overlays").mkdir(parents=True, exist_ok=True),
                self.write("boot/firmware/kali-dualboot.state", "DUALBOOT=0\n"),
                self.write("boot/firmware/config.kali.txt", "[all]\nos_prefix=kali/\n"),
                self.write("boot/firmware/config.txt", "[all]\nos_prefix=kali/\n"),
            ),
        )
        add_case(
            "symlinked_config_txt",
            lambda: (
                self.write("boot/firmware/real.txt", STOCK_KALI_CFG),
                (self.root / "boot/firmware/config.txt").symlink_to("real.txt"),
            ),
        )

        for name, setup_fn in cases:
            with self.subTest(name=name):
                for child in list(self.root.iterdir()):
                    if child.is_symlink() or child.is_file():
                        child.unlink()
                    else:
                        __import__("shutil").rmtree(child)
                self.seed_runtime_tools()
                setup_fn()
                tracked = [
                    str(p.relative_to(self.root))
                    for p in sorted((self.root / "boot").rglob("*"))
                    if p.is_file() or p.is_symlink()
                ]
                before = tree_digests(self.root, tracked)

                r_rust = self.resolve_rust()
                r_sh = self.resolve_shell()
                self.assertNotEqual(r_rust.returncode, 0, f"{name}: rust unexpectedly succeeded")
                self.assertNotEqual(r_sh.returncode, 0, f"{name}: shell unexpectedly succeeded")

                env = {
                    **os.environ,
                    "CZ_BOOT_CONFIG": self.cz_boot_config,
                    "CZ_BOARD_ROOT": str(self.root),
                    "CZ_CAP_UART_ROOT": str(self.root),
                    "CZ_FIRMWARE_SYNC_ROOT": str(self.root),
                }
                self.assertNotEqual(
                    subprocess.run(["bash", str(CZ_BOARD), "v3"], env=env, capture_output=True).returncode,
                    0,
                )
                self.assertNotEqual(
                    subprocess.run(["bash", str(CZ_CAP_UART), "on"], env=env, capture_output=True).returncode,
                    0,
                )
                kver = "6.18.39+rpt-rpi-v8"
                vmlinuz = self.write(f"boot/vmlinuz-{kver}", gzip.compress(b"K"))
                initrd = self.write(f"boot/initrd.img-{kver}", b"I")
                self.assertNotEqual(
                    subprocess.run(
                        ["sh", str(KERNEL_HOOK), kver, str(vmlinuz)], env=env, capture_output=True
                    ).returncode,
                    0,
                )
                self.assertNotEqual(
                    subprocess.run(
                        ["sh", str(INITRAMFS_HOOK), kver, str(initrd)], env=env, capture_output=True
                    ).returncode,
                    0,
                )
                self.assertEqual(tree_digests(self.root, tracked), before)


if __name__ == "__main__":
    unittest.main()
