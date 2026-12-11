# Build, Deploy and Test

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Build, Deploy and Test

Building follows the [Kali custom Raspberry Pi image](https://www.kali.org/docs/development/custom-raspberry-pi-image/) layout on a Debian, Ubuntu, or Kali host (~15 GB free disk space). APT indices and M5Stack sources are checked against PGP `InRelease` metadata and [`upstream.lock.json`](../upstream.lock.json), and every Cortex-A53 binary is checked with `objdump -d` to reject unguarded ARMv8.1+ LSE instructions.

```bash
sudo apt update && sudo apt install -y \
  parted dosfstools e2fsprogs util-linux rsync xz-utils zstd binutils \
  dpkg curl git ca-certificates device-tree-compiler python3 mmdebstrap debootstrap \
  zerofree build-essential pkg-config ninja-build python3-venv cargo rustc \
  libglib2.0-dev libpixman-1-dev zlib1g-dev \
  libudev-dev libdrm-dev libgbm-dev libwayland-dev libxkbcommon-dev libfontconfig1-dev

# Only needed when cross-building on x86_64:
sudo apt install -y qemu-user-static binfmt-support arch-test \
  gcc-aarch64-linux-gnu g++-aarch64-linux-gnu binutils-aarch64-linux-gnu
rustup target add aarch64-unknown-linux-gnu   # if using rustup

# Build ext4 image (zerofree-compacted) -> output/kali-cardputerzero-arm64.img.xz:
sudo ./build.sh

# Optional: strict lockfile mode (skip auto-checking newer M5 packages):
sudo M5_UPDATE_MODE=locked ./build.sh
```

## Flash, Pre-Seed SSH Key, or Deploy Live Over SSH

```bash
# Flash directly with root-disk safety checks, and optionally pre-seed an SSH key:
sudo FLASH_DEV=/dev/sdX ./build.sh flash
sudo DEPLOY_SSH_DEV=/dev/sdX DEPLOY_SSH_PUBKEY=~/.ssh/id_ed25519.pub ./build.sh deploy-ssh

# Deploy czctl, Wayland apps, C utilities, OTG tools & camera fix live to a running unit:
./scripts/deploy-live.sh kali@<cardputer-ip>

# Shell: rustfmt, clippy, tests, a build without the device, colour tokens, and the OTA install plan:
sh shell/ci/cz-check.sh

# Deck apps, the Flipper Zero Unleashed host, C tools, and the installer:
CZ_FIXTURE_DIR="$PWD/deck/fixtures" CARGO_PROFILE_TEST_DEBUG=0 cargo test --manifest-path deck/Cargo.toml --workspace --locked
CARGO_PROFILE_TEST_DEBUG=0 cargo test --manifest-path emulation/cz-unleashed/Cargo.toml
./scripts/build-cz-shell.sh
make -C src && make -C src check
make -C installer check
```

## Test a Running Device

You can run [`scripts/test-live-device.py`](../scripts/test-live-device.py) from your computer over SSH or on the CardputerZero with `--local`. The script runs its checks in six stages. Stage 5 turns on the Web KVM in `USB` mode for the test (reachable only over `127.0.0.1` and the USB-C cable), and before exit the script restores the Web KVM and VNC settings. It does not change network interfaces, radio states, or files in `/boot/firmware`.

The six stages make sure that each layer of the OS works on hardware:

1. Boot and security: `/etc/cz-release` matches `uname -r`, mounts are read-write, `zram` and APT holds are active, system paths are `0:0`, and `visudo` passes.
2. Hardware drivers: display, `seat1` keypad, battery gauge, `powerfail_suo`, audio, RTC, IMU, IR, and camera nodes exist, and backlight and `M5IOE1` rails are writable.
3. Cortex-A53 binaries: `czctl`, `kali-usb-deck`, `cz-term`, `cz-qr-scan`, `ov`, and `tldr` run without `SIGILL`, `/usr/bin` FHS links match, and `/opt/rpi-libcamera` resolves.
4. Shell and themes: `czctl.service` stays within its memory limit, `flipctl.sock` answers `/status` and `czctl reload`, and seven screens render across three themes.
5. Live UI and Wayland: `:8899` loopback KVM requires PIN login, streams `320x170` frames, steps through menus with softkeys, and runs `System Monitor`.
6. Desktop and OTA: `cz-ota status` reads `/usr/share/czctl/ota-pub.pem`, and `cz-desktop.service` starts Sway, answers `swaymsg`, and stops.

Run the test suite from your host computer or on the CardputerZero:

```bash
./scripts/test-live-device.py kali@<cardputer-ip>          # Full suite over SSH
./scripts/test-live-device.py kali@<cardputer-ip> --fast   # Skip the Wayland app and Sway desktop stages
./scripts/test-live-device.py --local                      # Run on the CardputerZero
```

If the CardputerZero uses password login without SSH keys, set `CZ_SSH_PASSWORD=<password>` before you run the command.

## Repository Layout

- [`build.sh`](../build.sh): stage-resumable ARM64 `ext4` image builder, hardware and LSE verifier, SD flasher, and SSH key installer.
- [`installer/`](../installer/): CardputerZero Store app (`share_code: KALI`) that installs or dual-boots Kali Cyberdeck Edition from Stock OS with no PC.
- [`shell/`](../shell/): Rust and Slint workspace for `czctl` (launcher, `:8899` Web KVM, headless `sway` host, and `cz/` modules), `kali-usb-deck` (per-app Wayland deck), and `cz-term` (framebuffer terminal).
- [`deck/`](../deck/): handheld diagnostic and hardware GUI suite (`cz-lookglass`, `cz-jack`, `cz-netmap`, `cz-pktlens`, `cz-spiflash`) and shared `cz-kit`, `cz-hub`, and `cz-runner` crates installed under `/usr/share/czctl/apps/`.
- [`emulation/cz-unleashed/`](../emulation/cz-unleashed/): pure-Rust Wayland `wl_shm` host wrapper, GitHub Extra firmware installer, hardware bridges, and trimmed `STM32WB55` QEMU overlay for [`Flipper Zero Unleashed`](flipper-zero-unleashed.md).
- [`overlays/`](../overlays/): `/etc` rootfs drop-ins (`rootfs/`), boot configuration (`boot/`), sudoers (`etc/`), 15 `.fap.sh` launchers, Sway and GTK3 configuration files, payloads, and systemd units.
- [`src/`](../src/): `320x170` C and C++ tools (`cz-splash.c`, `cz-qr-scan.cpp`), `libcz_fb_lcd.c` framebuffer shim, and `powerfail_suo.c` power-switch cutoff driver.
- [`scripts/`](../scripts/): build, OTA, sync, lint, deploy, and live-test tools (`build-cz-shell.sh`, `build-ota-bundle.sh`, `lint-linux-policy.sh`, `sync-flipctl.py`, `deploy-live.sh`, `test-live-device.py`), plus `/usr/bin/cz-*` helpers.
