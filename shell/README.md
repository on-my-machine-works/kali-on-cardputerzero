# Kali Cyberdeck Shell (`czctl`)

Rust and Slint UI workspace for **Kali Linux Cyberdeck Edition on M5Stack CardputerZero (`arm64`)**. It drives the `320×170` RGB565 `ST7789v3` SPI screen via DRM/KMS, reads the 46-key `TCA8418` keypad (`1:1` softkeys over physical keys `4` to `8`), runs `320×170` Wayland apps in an isolated headless `sway` compositor, connects to the Flipper One App Store (`flipperdevices/flipctl-apps`), and serves the `:8899` browser Web KVM.

## Workspace Layout

| Path | Description |
| :--- | :--- |
| `crates/flipper-ui/tokens.toml` | Single source of truth for colours, layout metrics, timings, and panel dimensions (`320×170` Kali Dark RGB565 + runtime themes). |
| `crates/flipper-tokens/` | Build-time Rust and Slint theme code generator driven by `tokens.toml`. |
| `crates/flipper-ui/` | Shared UI library: DRM/KMS sink, `TCA8418` + `/dev/uinput` input, `:8899` Web KVM, headless `sway` Wayland host, Wi-Fi/Bluetooth/USB/sysinfo backends, `.fap.sh` / AppImage / M5 `.desktop` discovery, `14×14` icon cache, and Flipper App Store client. |
| `crates/flipctl-app/` | Shared framework for hosted `320×170` Wayland apps (`app!`, `pages!`, `run`). |
| `bin/flipctl/` | Primary `czctl` shell binary (`/usr/bin/czctl`). `czctl desktop-bar` prints the status bar of the Sway desktop. |
| `bin/kali-usb-deck/` | Unified Wayland deck binary (`/usr/bin/kali-usb-deck`) powering the 5 built-in apps `USB Arsenal`, `BT/USB HID Pad`, `Bluetooth & BLE`, `IR Arsenal`, and `System Monitor`. `--badusb` runs DuckyScript payloads. The network, tool, and radio apps are in [`deck/`](../deck/README.md). |
| `bin/cz-term/` | Framebuffer terminal (`/usr/bin/cz-term`, with the `cz-flipper-term` symlink): sessions, scrollback, `DECK` mode, pictures, and the `ov` overlay. See [Terminal, Sessions and Web Browser](../docs/terminal.md). |
| `ci/no-raw-colours.sh` | Checks that no raw hex colours or hardcoded panel dimensions exist outside `tokens.toml`. |

## Commands Without a Window

Two small scripts in `/usr/bin` start these commands:

| Command | Script | What it does |
| :--- | :--- | :--- |
| `czctl desktop-bar` | `cz-desktop-bar` | Writes the desktop status bar to standard output in the i3bar protocol, and reads the clicks from standard input. `swaybar` starts it from `overlays/desktop/sway-config`. |
| `kali-usb-deck --badusb [--dry-run] <payload.duck>` | `cz-badusb` | Types a DuckyScript payload through `/dev/hidg0`. `--dry-run` reads the payload and types nothing. |
| `kali-usb-deck --badusb --menu` | `cz-badusb --menu` | Opens the text menu for payloads, disk images, and USB modes. |

## Build & Test

From the repository root:

```bash
sh shell/ci/no-raw-colours.sh
CARGO_PROFILE_TEST_DEBUG=0 cargo test --manifest-path shell/Cargo.toml --workspace --features flipctl/device,flipctl/slint,flipctl/remote,flipctl/wayland
./scripts/build-cz-shell.sh
```

`scripts/build-cz-shell.sh` enforces `-C target-cpu=cortex-a53` and `-march=armv8-a+crc` and checks every binary with `objdump -d` so zero unguarded ARMv8.1+ LSE atomic instructions can reach the Raspberry Pi CM0 (`BCM2837` / `RP3A0`).

## Licensing

- Source code in this workspace is licensed under the [MIT License](LICENSE) (adapted from [`flipctl`](https://github.com/flipperdevices/flipctl), Copyright 2026 Flipper Devices). Our own additions have the root [`LICENSE`](../LICENSE).
- Distributed binaries statically link [Slint](https://github.com/slint-ui/slint) under the **GPL-3.0-only** arm of Slint's license (`LICENSES/GPL-3.0-only.txt`); third-party crate notices are recorded in `THIRD-PARTY-LICENSES.md`.
- Pixel fonts under `third_party/flipctl-fonts/` carry their respective licenses (`MIT` for Busy9px, `CC-BY-SA-3.0` for HaxrCorp 4090, and `Unlicense` for Born2bSportyV2), documented in `REUSE.toml`.
