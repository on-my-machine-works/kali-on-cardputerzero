# Licenses and Attribution

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Licenses and Attribution

Each component in this repository and in the built system image ships under its upstream open-source license. Full license files install on the root filesystem under `/usr/share/doc/czctl/` and `/usr/share/doc/cz-unleashed/`. Review the list below for the license of each part:

- Repository source code (`MIT`): scripts, C tools, `shell/`, `overlays/`, and [`emulation/cz-unleashed/`](../emulation/cz-unleashed/) use MIT ([`LICENSE`](../LICENSE), [`shell/LICENSE`](../shell/LICENSE), and [`emulation/cz-unleashed/LICENSE`](../emulation/cz-unleashed/LICENSE)). Portions adapt [`flipctl`](https://github.com/flipperdevices/flipctl) (`MIT`).
- Compiled `czctl`, `kali-usb-deck`, and `cz-deck` binaries (`GPL-3.0-only`): prebuilt shell and Deck binaries link Slint statically under the `GPL-3.0-only` license ([`shell/LICENSES/GPL-3.0-only.txt`](../shell/LICENSES/GPL-3.0-only.txt) and [`shell/THIRD-PARTY-LICENSES.md`](../shell/THIRD-PARTY-LICENSES.md)). The `cz-term` binary does not link Slint and stays `MIT`. Its crates are in the same `THIRD-PARTY-LICENSES.md`.
- `Flipper Zero Unleashed` host wrapper (`/usr/lib/cz-unleashed/panel`, `MIT`): runs as a separate pure-Rust executable (`libc` and `libgcc_s` only) over pipes and Unix sockets. Crate and font notices live in [`emulation/cz-unleashed/THIRD-PARTY-LICENSES.md`](../emulation/cz-unleashed/THIRD-PARTY-LICENSES.md).
- `Flipper Zero Unleashed` virtual machine (`/usr/lib/cz-unleashed/qemu-system-arm`, `GPL-2.0`): built from [QEMU 11.1.3](https://www.qemu.org/) (`GPL-2.0` and `LGPL-2.1`) and `libfdt` (`BSD-2-Clause`). It integrates `STM32WB55` board sources from [`KaraZajac/FlipperZeroEmu`](https://github.com/KaraZajac/FlipperZeroEmu) (`BSD-3-Clause`, [`FlipperZeroEmu.LICENSE`](../emulation/cz-unleashed/qemu-flipper/FlipperZeroEmu.LICENSE)), built by [`build-qemu.sh`](../emulation/cz-unleashed/tools/build-qemu.sh). Each GitHub Release hosts the exact `GPL-2.0` corresponding source archives alongside the binary assets.
- Guest Flipper firmware (`GPL-3.0`, not bundled): no Flipper or Unleashed firmware or third-party Sub-GHz keystore ships in this repository, `.img.xz` images, or `cz-ota` bundles. Users download Unleashed directly from [`DarkFlippers/unleashed-firmware`](https://github.com/DarkFlippers/unleashed-firmware) on first launch.
- Pixel and terminal fonts:
  - `HaxrCorp 4090 (FlipCTL)`: `CC-BY-SA-3.0`, adapted from [HaxrCorp 4089](https://fontstruct.com/fontstructions/show/192981/haxrcorp_4089) by `sahwar` and Flipper Devices ([license](../shell/third_party/flipctl-fonts/HaxrCorp4090-FlipCTL/LICENSE)).
  - `Busy9px` and `ProFont`: `MIT` ([`LICENSE-ProFont.txt`](../shell/bin/cz-term/fonts/LICENSE-ProFont.txt)).
  - `Born2bSportyV2`: `Unlicense`.
  - `helvb08`: `X11 / Adobe-DEC` ([license](../shell/third_party/flipctl-fonts/helvb08-FlipCTL/LICENSE)).
- Shell menu and status-bar icons ([`NOTICE.md`](../shell/crates/flipper-ui/assets/icons/NOTICE.md)):
  - Core and app icons: `MIT`, from [`flipctl`](https://github.com/flipperdevices/flipctl).
  - `auto_off.png` (adapted from `assets/desktop/desktop_auto_off_icon.png`) and `power_button.png` (`assets/ui/popup_menu_power_icon.png`): [`CC-BY-SA-4.0`](../shell/LICENSES/CC-BY-SA-4.0.txt), from [`flipperone-mcu-firmware`](https://github.com/flipperdevices/flipperone-mcu-firmware) (Copyright 2024-2026 Flipper FZCO).
  - `key.png`, `ssh_key.png`, `undo.png`, and `update.png`: [`GPL-3.0-only`](../shell/LICENSES/GPL-3.0-only.txt), adapted as 14x14 alpha masks from [`flipperzero-firmware`](https://github.com/flipperdevices/flipperzero-firmware) (Copyright Flipper Devices Inc.).
  - `mesh_grid.png`, `pivot_branch.png`, `portal_login.png`, `proxy_box.png`, `qr_code.png`, `sliders.png`, `tor_privacy.png`, `tunnel_link.png`, and `uplink.png`: `MIT`, adapted as 14x14 alpha masks from [`pixelarticons`](https://github.com/halfmage/pixelarticons) (Copyright 2019 Gerrit Halfmann).
  - First-party icons in the same directory: `MIT`.
- `QR Ferry`: writes the code format of [qrs](https://github.com/qifi-dev/qrs) (`MIT`, not bundled). No qrs code ships in this repository, `.img.xz` images, or `cz-ota` bundles.
- Web KVM desktop client: the `Desktop` tab uses the core of [noVNC 1.6.0](https://github.com/novnc/noVNC/releases/tag/v1.6.0) (`MPL-2.0`) and its bundled [pako](https://github.com/nodeca/pako) (`MIT`), unmodified. They install under `/usr/share/czctl/assets/remote/novnc-1.6.0/` with their license files ([`LICENSE.txt`](../shell/crates/flipper-ui/src/remote/novnc-1.6.0/LICENSE.txt) and [`vendor/pako/LICENSE`](../shell/crates/flipper-ui/src/remote/novnc-1.6.0/vendor/pako/LICENSE)).
- `Catppuccin Mocha` theme colours: the `Catppuccin Mocha` UI, terminal and Flipper Zero Unleashed LCD palettes use the official [Catppuccin](https://github.com/catppuccin/catppuccin) Mocha colours (`MIT`, Copyright 2021 Catppuccin).
- Bundled tools and boot emblem:
  - [`ov`](https://github.com/noborus/ov): `MIT` ([copyright](../overlays/rootfs/usr/share/doc/ov/copyright)).
  - [`hev-socks5-tunnel`](https://github.com/heiher/hev-socks5-tunnel): `MIT` ([copyright](../overlays/rootfs/usr/share/doc/hev-socks5-tunnel/copyright)).
  - [`zmx`](https://github.com/neurosnap/zmx) and the `libghostty-vt` library in it: `MIT` ([copyright](../overlays/rootfs/usr/share/doc/zmx/copyright)).
  - Kali Dragon boot emblem (`emblem-kali.png`, from `kali-themes`): `GPL-3.0+`.
- System image packages and hardware firmware: built microSD images include packages, kernel modules, and radio firmware from Kali Linux, Debian, Raspberry Pi, and M5Stack. Each package remains under its upstream open-source or vendor redistribution license.
