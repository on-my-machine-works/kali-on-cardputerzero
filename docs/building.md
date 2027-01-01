# Build, Deploy and Test

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Build, Deploy and Test

Building follows the [Kali custom Raspberry Pi image](https://www.kali.org/docs/development/custom-raspberry-pi-image/) layout. You need a Debian, Ubuntu, or Kali host with about 15 GB of free disk space. The build checks its sources against PGP metadata and [`upstream.lock.json`](../upstream.lock.json), and rejects binaries with instructions that the Cortex-A53 does not have.

```bash
sudo apt update && sudo apt install -y \
  parted dosfstools e2fsprogs util-linux rsync xz-utils zstd binutils lld \
  dpkg curl git ca-certificates device-tree-compiler python3 mmdebstrap debootstrap \
  zerofree build-essential pkg-config libzstd-dev ninja-build python3-venv cargo rustc \
  libglib2.0-dev libpixman-1-dev zlib1g-dev \
  libudev-dev libdrm-dev libgbm-dev libwayland-dev libxkbcommon-dev libfontconfig1-dev

# For an x86_64 cross-build, enable arm64 package sources first.
sudo dpkg --add-architecture arm64
sudo apt update && sudo apt install -y libzstd-dev:arm64
sudo apt install -y qemu-user-static binfmt-support arch-test \
  gcc-aarch64-linux-gnu g++-aarch64-linux-gnu binutils-aarch64-linux-gnu
rustup target add aarch64-unknown-linux-gnu   # if using rustup

# Build ext4 image (zerofree-compacted) -> output/kali-cardputerzero-arm64.img.xz:
sudo ./build.sh

# Optional: build from upstream.lock.json only, as the release workflow does, without looking for newer M5 packages:
sudo M5_UPDATE_MODE=locked ./build.sh
```

The AppImage reader in `czctl` uses the target system's `libzstd.so.1`.
The shell build checks this dependency with `readelf`. Cross builds look for
`libzstd.pc` in the ARM64 multiarch directory by default.

## Flash, Pre-Seed SSH Key, or Deploy Live Over SSH

```bash
# Flash directly with root-disk safety checks, and optionally pre-seed an SSH key:
sudo FLASH_DEV=/dev/sdX ./build.sh flash
sudo DEPLOY_SSH_DEV=/dev/sdX DEPLOY_SSH_PUBKEY=~/.ssh/id_ed25519.pub ./build.sh deploy-ssh
```

Live deployment stops if [MTP](usb-and-wireless.md#share-files-over-mtp) is active. Finish any copies, then run `sudo cz-usb-gadget net` on the device. If you use SSH over USB, reconnect at `10.55.0.1` after the switch.

```bash
# Run on the build host (preserves edited /etc configs, ~/.config/*, and config.txt clock tuning)
./scripts/deploy-live.sh kali@<cardputer-ip>

# Dedicated QA unit only: reset tracked /etc configs, boot tuning, and XDG desktop configs to defaults
./scripts/deploy-live.sh --reset-configs kali@<cardputer-ip>
```

The deployer sends only the files that are missing or different on the device, and restarts only what uses them. Add `--full` to send, install and restart everything.

The deployer rebuilds the shell if the staged build has no source fingerprint or if an input was added, changed, renamed or removed. Add `--rebuild` to force a fresh build.

## Edit a single program

Use the same target for the build and deploy commands. The deploy command runs the build for you.

```bash
./scripts/build-cz-shell.sh --fast --only cz-nfc
./scripts/deploy-live.sh --fast --only cz-nfc kali@<cardputer-ip>
```

- `--fast` uses the incremental `dev-opt` profile for Deck and Shell and stages under `work/prebuilt-shell-fast/`. A full build still uses the release emulator. Every new binary must pass the Cortex-A53 audit.
- `--only` selects one executable. Deck apps such as `cz-nfc` and `kali-usb-deck` share `cz-deck`. System tools such as `cz-ota` share `cz-sys`. Other targets include `czctl`, `cz-term`, `cz-cap`, `cz-wardrive-mon`, `cz-timesync`, `cz-mesh-pipe`, `cz-qr-scan` and `cz-camera-engine`. Without `--fast`, a scoped build uses the release profile in `work/prebuilt-shell-scoped/`.
- A scoped deploy leaves configs, drivers, packages and version metadata alone (except `--only czctl` / `flipctl`, which also syncs `/usr/share/czctl/assets/remote` for Web KVM). It restarts only active services that use a changed program. Reopen interactive apps to load the change. A `cz-deck` deploy also makes `/usr/bin/kali-usb-deck` a link to it. Use the full deploy for changes that need other new links, assets or units.

## Test OTA packaging

Images and OTA archives require a complete release build. The packagers verify the profile, source fingerprint and staged files. After a source edit, refresh them with the first command below. Keep the output for development tests separate from releases.

```bash
./scripts/build-cz-shell.sh
OTA_VERSION=dev-local OUT_DIR="$(mktemp -d)" ./scripts/build-ota-bundle.sh --fast-xz
```

`--fast-xz` (or `OTA_FAST_XZ=1`) uses parallel level 1 compression for unsigned development bundles. Release versions such as `v0.16.0` and signed bundles reject it. For a packaging-only test with an older release build, set `CZ_ALLOW_STALE_PREBUILT=1` and an explicit development version (`OTA_VERSION=dev-local` or `CZ_VERSION=dev-local` for an image). This permits stale source inputs only. Partial builds, development binaries and altered stages still fail verification.

## Check the Build

```bash
# Rustfmt, clippy across Shell, Deck and Unleashed (all CI features), shell tests, colour tokens, and the OTA install plan:
sh shell/ci/cz-check.sh

# All scripts, workflows, themes, and system files (about two minutes):
./scripts/ci/fast-checks.sh

# cz-term: its tests, and two public terminal test suites that the script downloads:
shell/bin/cz-term/scripts/run-conformance.sh

# License notices: make sure that they list every Rust crate in the binaries:
python3 scripts/ci/check_crate_notices.py

# CPU erratum 843419: make sure that no binary has code that the Cortex-A53 can run with a wrong address:
python3 scripts/ci/check_erratum_843419.py work/prebuilt-shell

# Check MTP and live deployment without connecting a device
python3 -m unittest scripts.tests.test_cz_flipper_gadget scripts.tests.test_deploy_live

# Deck apps, the Flipper Zero Unleashed host, C tools, and the installer:
CZ_FIXTURE_DIR="$PWD/deck/fixtures" CARGO_PROFILE_TEST_DEBUG=0 cargo test --manifest-path deck/Cargo.toml --workspace --locked
CARGO_PROFILE_TEST_DEBUG=0 cargo test --manifest-path emulation/cz-unleashed/Cargo.toml
./scripts/build-cz-shell.sh
make -C src
make -C installer check
```

If you change a Rust dependency, update the license notices. Install `cargo-about` one time, then run the generator:

```bash
cargo install cargo-about --features cli
sh shell/scripts/gen-third-party-licenses.sh
```

Opt-in tests check the size budgets of the tunnel, the vault, the camera, and `cz-sys`. They need ARM64 builds of older commits. See [`scripts/tests/footprint.py`](../scripts/tests/footprint.py) for the setup.

## Test a Running Device

[`scripts/test-live-device.py`](../scripts/test-live-device.py) checks boot and security, hardware, binaries, shell IPC, Web KVM and OTA status. It renders 10 screens and checks four themes. By default it leaves apps, network settings and services alone. If Web KVM is on, it checks that the loopback HTTP or HTTPS stream requires a login. It accepts a self-signed certificate only on loopback.

```bash
python3 scripts/test-live-device.py <device-a-ip>
python3 scripts/test-live-device.py --local
```

SSH uses `kali` unless you specify `user@host`. For password login, set `CZ_SSH_PASSWORD`.

### Dedicated test unit only

**Use `--destructive` only on an idle test unit with passwordless sudo.** Leave Web KVM off or in USB mode. The test restarts `czctl` with a detached `zmx` shell, drives the panel through Web KVM and starts and stops System Monitor and Sway. Add `--fast` to skip the app and desktop. Harden, Undo, lock settings, Stealth, proxy configuration and firewall tests run in private mount and network namespaces. They leave live credentials and firewall rules alone.

```bash
python3 scripts/test-live-device.py --destructive <device-b-ip>
python3 scripts/test-live-device.py --destructive --peer-host <device-a-ip> <device-b-ip>
```

For the second command, both devices need noninteractive SSH over Wi-Fi and passwordless `sudo`. Set both USB switches to `HOST` so both `lan0` ports are available. Connect them directly without a DHCP server. Leave Device B's port managed by NetworkManager with no assigned address. Automatic DHCP retries are fine.

Device A listens for four seconds while Jack Profiler is passive on Device B. Any transmission from B fails the test. Device A must then see DHCP requests from both Jack Profiler and NetworkManager without a hostname (option 12) or fully qualified domain name (option 81).

In `tcpdump`, `Hostname (12)` under `Parameter-Request (55)` is safe. The client is asking the server to supply a name.

## Repository Layout

- [`build.sh`](../build.sh): stage-resumable ARM64 `ext4` image builder, hardware and LSE verifier, SD flasher, and SSH key installer.
- [`installer/`](../installer/): CardputerZero Store app (`share_code: KALI`) that installs or dual-boots Kali Cyberdeck Edition from Stock OS with no PC.
- [`shell/`](../shell/): Rust and Slint workspace for `czctl` (launcher, `:8899` Web KVM, headless `sway` host, and `cz/` modules) and `cz-term` (framebuffer terminal).
- [`deck/`](../deck/): handheld diagnostic and hardware GUI suite (network, camera, probe, SDR, USB, and Cap apps in `apps/`), the shared `cz-kit`, `cz-hub`, `cz-runner`, and `cz-cap` crates, and `cz-sys`, the program behind the system tools (`cz-boot-config`, `cz-ota`, `cz-share`, `cz-stealth`, `cz-tunnel`, `cz-usb-gadget`, and `cz-vault`). All the apps are in one program, `/usr/bin/cz-deck`. The launchers in `/usr/share/czctl/apps/` start it with the name of the app. See the [developer guide](../deck/README.md#one-program-for-every-app).
- [`emulation/cz-unleashed/`](../emulation/cz-unleashed/): pure-Rust Wayland `wl_shm` host wrapper, GitHub Extra firmware installer, hardware bridges, and trimmed `STM32WB55` QEMU overlay for [`Flipper Zero Unleashed`](flipper-zero-unleashed.md).
- [`overlays/`](../overlays/): rootfs drop-ins and base configs under `/etc`, `/usr/lib`, and `/usr/share/czctl` (`rootfs/`), boot configuration (`boot/`), sudoers (`etc/`), 21 `.fap.sh` launchers, Sway and GTK3 configuration files, payloads, and systemd units.
- [`src/`](../src/): `320x170` C and C++ tools (`cz-splash.c`, `cz-qr-scan.cpp`, `cz-camera-engine.cpp`), `libcz_fb_lcd.c` framebuffer shim, `libcz_mtp_gate.c` MTP pause for the password lock, and `powerfail_suo.c` power-switch cutoff driver.
- [`scripts/`](../scripts/): build, OTA, sync, lint, deploy, and live-test tools (`build-cz-shell.sh`, `build-ota-bundle.sh`, `lint-linux-policy.sh`, `sync-flipctl.py`, `deploy-live.sh`, `test-live-device.py`), plus `/usr/bin/cz-*` helpers.
