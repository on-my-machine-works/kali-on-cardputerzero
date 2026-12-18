# Kali Linux Cyberdeck Edition for M5Stack CardputerZero (`arm64`)

[![Latest Release](https://img.shields.io/github/v/release/on-my-machine-works/kali-on-cardputerzero?label=release)](https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest)
[![Image Release](https://github.com/on-my-machine-works/kali-on-cardputerzero/actions/workflows/build.yml/badge.svg)](https://github.com/on-my-machine-works/kali-on-cardputerzero/actions/workflows/build.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

> The code and docs on `main` may include unreleased features. On your CardputerZero, check **Settings → System Info → About** (or **Settings → System Info → System info → Cyberdeck**) for your version. To read its docs, open the `main` dropdown on [GitHub](https://github.com/on-my-machine-works/kali-on-cardputerzero), choose **Tags**, and select your version.

Cyberdeck Edition is an opinionated [Kali Linux](https://www.kali.org/) remix built for the [M5Stack CardputerZero](https://docs.m5stack.com/en/CardputerZero) handheld (Cardputer Zero; `RP3A0`, 512 MB RAM). Most ARM images put a desktop OS onto a small board. This remix builds a text-first pocket cyberdeck OS around the 1.9" display, 46-key keyboard, and onboard I/Os.

My CardputerZero arrived after a long wait from its Kickstarter campaign. Once I held it, I saw that the hardware fit this kind of system well. While also waiting for [Flipper One](https://docs.flipper.net/one), I combined its handheld UI ([`flipctl-slint`](https://github.com/flipperdevices/flipctl-slint)), `arm64` Kali tools, and M5Stack drivers.

At boot, the LCD wakes in under 10 seconds and the `320x170` handheld shell (`czctl`) is ready in about 13 seconds from flipping the power switch, using about 110 MiB of RAM at idle. You get pixel terminals (`cz-term`), hardware switches, and Kali, M5, and [Flipper App Store](https://github.com/flipperdevices/flipctl-apps) apps. To use the stock M5 carousel, open [`APPLaunch`](https://github.com/CardputerZero/launcher) from `Menu -> M5 Launcher`. When you connect an HDMI monitor or VNC client, a tiling Kali Desktop starts on demand.

<p align="center">
  <img src="docs/media/czctl-demo.gif" width="662" alt="Animated walkthrough of Kali Linux Cyberdeck Edition on CardputerZero" />
</p>

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/media/hardware-lora-cap.jpg" alt="Running on CardputerZero Transparent Black Version with LoRa and GNSS Cap" /><br />
      <sub><b>Running on my CardputerZero (Transparent Black Version)</b> with the LoRa/GNSS Cap</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/media/cardputer-angle.png" alt="CardputerZero showing the live Tab App Switcher across running Kali apps" /><br />
      <sub><b>Live <code>Tab</code> App Switcher</b>: jump between running Wayland and terminal tools</sub>
    </td>
  </tr>
</table>

## Three Ways to Use It

<table>
  <tr>
    <td width="33%" align="center" valign="top">
      <img src="docs/media/screen-profont-term.png" width="100%" alt="cz-term pixel terminal on the CardputerZero screen" /><br />
      <b>Cyberdeck</b><br />
      <sub>The <code>320x170</code> handheld shell and pixel terminal. About 110 MiB of RAM at idle, and 9.5 to 11.5 hours on battery.</sub>
    </td>
    <td width="33%" align="center" valign="top">
      <img src="docs/media/desktop-sway-tiling.png" width="100%" alt="Kali Sway tiling desktop" /><br />
      <b>Desktop</b><br />
      <sub>The Kali tiling desktop over HDMI or VNC, with the built-in keyboard or a USB keyboard and mouse. It runs only while you use it.</sub>
    </td>
    <td width="33%" align="center" valign="top">
      <img src="docs/media/web-kvm-phone-upright.png" width="100%" alt="Web KVM in a phone browser" /><br />
      <b>Remote</b><br />
      <sub>The Web KVM, VNC, and SSH, over Wi-Fi, Ethernet, or one USB-C cable.</sub>
    </td>
  </tr>
</table>

| Remote access | Port | What you get |
| :--- | :--- | :--- |
| [Web KVM](docs/web-kvm.md) | `:8899` | The device screen, the Kali desktop, and the App Deck in a browser on a computer or phone. Off by default, and protected by a PIN. |
| [VNC](docs/desktop.md) | `:5900` | The Kali desktop in any VNC viewer. Off by default. |
| SSH | `:22` | A shell, as on any Kali system. |

All three work over Wi-Fi or Ethernet. Over [one USB-C cable](docs/usb-and-wireless.md), the device is also a USB network adapter at `10.55.0.1`, so they work with no network at all.

## Who It Is For

Cyberdeck Edition is opinionated, and a bit geeky. I made it for how I like to use a pocket computer: with the keyboard, in the terminal. It runs on the CardputerZero only, and it expects you to work mostly with text:

- You drive the handheld shell with the keyboard, through menus sized for the `320x170` screen.
- Most work happens in a terminal. The web browser, Chawan, shows pages as text with simple images, and JavaScript is off.
- Help is text too: `tldr` examples and `man` pages, from `Settings -> Apps & Updates -> Extra Packages`.
- The system keeps only what the device needs. You add tools such as `git`, compilers, and Python tools from `Extra Packages`, or with `apt`, when you want them.
- A graphical desktop starts only when you connect HDMI or VNC. It is a tiling desktop (Sway) that you drive from the keyboard, with the NetSurf web browser.

It still fits in with what the device already has:

- The hardware works in Kali: the screen, keyboard, audio, camera, Wi-Fi, Bluetooth, infrared, battery gauge, motion sensors, clock, and the Grove and 14-pin Cap ports. Menus control most of them. [Hardware Support](docs/hardware.md) lists each part with its chip and driver.
- M5 apps run too. `Menu -> Apps` lists them next to the Kali tools, and `Menu -> M5 Launcher` opens the stock M5 carousel.
- Kali can share the SD card with Stock CardputerZero OS. With Dual-Boot, the installer keeps Stock OS, its files and apps, and your Wi-Fi settings. To switch, open `Menu -> Apps -> System -> Boot Stock OS` in Kali, or press `[7] BOOT` in the `Kali Cyberdeck` app on Stock OS. The same app can remove Kali later and give the space back.

If you want a more graphical general-purpose system, where you seldom need a terminal, [Gh0st OS](https://github.com/therezor/CardPuterZeroOS) and Stock CardputerZero OS are both good choices.

## Built Around the Pocket Screen and I/Os

Every part of the system fits the handheld screen, thumb keyboard, and hardware ports:

- The `czctl` `320x170` shell maps keys `4` through `8` to on-screen buttons, shows a loading spinner during app handoff, and includes a `Tab` app switcher (`Opt+Tab` in the terminal and the browser).
- The [ProFont](https://tobiasjung.name/profont/) terminal (`cz-term`) switches between four font sizes, tracks command history with `OSC 133`, and includes the [`ov`](https://github.com/noborus/ov) pager. `Settings -> Apps & Updates -> Extra Packages` installs more tools when you want them, such as [`tldr`](https://github.com/tealdeer-rs/tealdeer) pages, `man`, and `git`.
- `cz-term` shows pictures (kitty graphics and sixel) and Chinese, Japanese, and Korean text. `Menu -> Web Browser` installs and opens [Chawan](https://chawan.net/), a text web browser that shows page layouts and images, with `BACK`, `URL`, `LINKS`, and `SEARCH` keys on the bottom bar.
- `Menu -> QR Scanner` reads text, Wi-Fi, WireGuard, and SSH key codes with the camera. `Fn + V` pastes recent values in the terminal, `Looking Glass`, and `Net Map`.
- Built-in menus control Wi-Fi (with QR scan and share), Bluetooth, infrared, audio, the 8 MP camera, 5V Grove/EXT rails, and 14-pin Caps.
- One USB-C cable runs private Ethernet (`10.55.0.1`) alongside BadUSB keystrokes (`cz-badusb`), [MTP](https://github.com/Viveris/uMTP-Responder) files, `.iso` images, or FAT32 drives.
- `Net Sharing` turns the device into a pocket travel router: it shares Ethernet as a WPA2 Wi-Fi hotspot, or shares Wi-Fi with a wired device on the Ethernet port.
- `Tunnel / VPN` (`cz-tunnel`) runs six zero-idle-RAM proxy and VPN scenes: borrow a laptop proxy over USB-C, lock down Wi-Fi or the hotspot with WireGuard and `nftables`, wrap single commands with `px`, call home as a headless dropbox, or isolate an IoT target on `lan0`, with camera QR and Web KVM profile import.
- `Stealth mode` randomizes your MAC address, hides your hostname, and drops incoming Wi-Fi, Ethernet, and modem traffic while keeping your tools and USB-C link active.
- The `:8899` browser Web KVM stays off by default. When you enable it, a PIN protects the live screen, the remote keyboard, and the Kali desktop in a browser tab.
- `Menu -> Apps` groups Kali, M5, and [Flipper App Store](https://github.com/flipperdevices/flipctl-apps) apps by category, and `Settings -> Apps & Updates -> App Manager` installs or removes packages from both stores.
- No desktop runs in handheld mode. When you plug in HDMI, enable `:5900` VNC, or open the Web KVM `Desktop` page, the Kali tiling desktop starts and takes CardputerZero keyboard and mouse input. While a monitor is connected, the idle screen also shows the workspace and the CPU, RAM, and ZRAM use.
- When you flip the physical power switch off, the kernel blanks the LCD, flushes writes, and remounts `/` and `/boot/firmware` read-only before cutoff.

## Boot Time, Memory, Disk, and Battery Life

The CardputerZero pairs a quad-core Cortex-A53 processor with 512 MB of LPDDR2 RAM and a 64 MiB video carveout. Linux gets about 414 MiB of that RAM. The system adds about 310 MiB of ZRAM (compressed swap that lives in RAM) and stops unused desktop and server services at boot. The numbers below are rounded from measurements on a CardputerZero. They change a little from release to release:

| Metric | Approximate Value | Notes |
| :--- | :--- | :--- |
| Cold power-switch boot | ~10 s to backlight and splash, ~13 s to the live `czctl` UI | About 5 s of VideoCore firmware, then about 8 s of Linux to the first frame |
| Idle handheld RAM | ~110 MiB used, ~300 MiB available | `czctl` itself holds about 10 MiB |
| Active Sway desktop RAM | ~150 MiB used | Starts on HDMI connect or VNC start, then stops on disconnect |
| Installed system (`/`) | 3 to 4 GiB, about 900 packages | Fits 16 GB cards |
| Boot partition (`/boot/firmware`) | ~110 MiB used of 512 MiB | Kali files sit under `os_prefix=kali/` on Dual-Boot cards |
| Battery life (1,750 mAh) | ~9.5 h idle with the screen on, ~11.5 h with it off, ~2.5 h with all four cores busy | Measured with the battery gauge, default settings, Wi-Fi connected. HDMI, USB devices, and busy radios shorten it. See [Battery Life](docs/hardware.md#battery-life) |
| Download sizes | ~800 MiB image (`.img.xz`), ~25 MiB update (`cz-ota`) | Sparse `ext4` image, Ed25519-signed update bundle |

---

## Quick Start

### Install on Stock CardputerZero OS (No PC Needed)

If your device runs Stock CardputerZero OS, you can install **Kali Cyberdeck** over Wi-Fi with no computer or SD card reader. You can **keep Stock OS and Dual-Boot** (32 GB+ microSD recommended) or **replace Stock OS completely** (16 GB+ microSD):

1. From the [CardputerZero AppStore](https://cardputer.cc/#/apps/KALI): Open `STORE`, press `5` (`Share Code`), enter `KALI`, and press `Enter`.
2. **Or from the built-in `CLI` app**:
   ```bash
   curl -fsSLO https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest/download/kali-cyberdeck-installer-arm64.deb
   sudo apt install ./kali-cyberdeck-installer-arm64.deb
   ```
3. Open **`Kali Cyberdeck`** from the launcher and pick **Dual-Boot** or **Full Replace**.

### Flash the Image from a PC

Download `kali-cardputerzero-arm64.img.xz` from the [latest release](https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest) and write it to a 16 GB+ microSD card. [Install and First Boot](docs/install.md) gives the steps for Raspberry Pi Imager, BalenaEtcher, and `dd`.

### Default Access

- **Login**: `kali` / `kali` (passwordless `sudo` enabled)
- **SSH**: `ssh kali@<cardputer-ip>` (or `ssh kali@10.55.0.1` over USB-C OTG). `Settings -> Security -> Login & Access -> SSH` can accept [keys only](docs/security.md#let-only-your-keys-log-in-over-ssh).
- **Web KVM (`:8899`)**: **Off by default**. See [Security: Device Lock, Stealth Mode and Web KVM](docs/security.md).
- **Device lock**: hold `Tab` to lock. By default, `Tab` or `Enter` unlocks. `Settings -> Security -> Device Lock` can ask for your login password instead. **`Hardening -> Harden`** in `Settings -> Security` also makes `sudo` ask for the password and SSH take keys only. See [Lock the Device](docs/security.md#lock-the-device).

> [!IMPORTANT]
> Like upstream Kali ARM images, SSH and passwordless `sudo` ship with `kali` / `kali`. Change the password on first login (`Settings -> Security -> Login & Access -> Login Password`, or `passwd` in a terminal). Before you leave the device somewhere, use `Settings -> Security -> Hardening -> Harden`. Turn on **Stealth Mode** before connecting to untrusted networks.

---

## `320x170` Shell & App Tour

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/media/screen-idle-stealth.png" width="380" alt="Idle Home Dashboard in Stealth Mode" /><br />
      <sub><b>Idle Dashboard (<code>[STEALTH]</code>)</b>: battery, SoC thermal, power draw, and live link IPs</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/media/screen-kali-arsenal.png" width="380" alt="Kali Arsenal Menu" /><br />
      <sub><b>Kali Arsenal (<code>[8]</code>)</b>: five offensive categories and Flipper Zero Unleashed on one screen</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/media/screen-profont-term.png" width="380" alt="cz-term Command Deck" /><br />
      <sub><b><code>cz-term</code> Command Deck</b>: <code>OSC 133</code> marks let you jump between commands and their output</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/media/screen-web-browser.png" width="380" alt="Chawan showing xkcd.com in cz-term" /><br />
      <sub><b>Web Browser (Chawan)</b>: page layouts, colors, and pictures in the terminal, with JavaScript off (<a href="https://xkcd.com/">xkcd</a>)</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/media/screen-wifi-recon.png" width="380" alt="Wi-Fi Recon Hosted App" /><br />
      <sub><b>Wi-Fi Recon</b>: RSSI/channel/security scanner + one-key USB monitor mode</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/media/screen-app-switcher.png" width="380" alt="Live Tab App Switcher" /><br />
      <sub><b><code>Tab</code> App Switcher</b>: live Wayland card deck with instant focus and kill</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/media/screen-usb-arsenal.png" width="380" alt="Composite USB-C OTG Arsenal" /><br />
      <sub><b>USB Arsenal</b>: composite <code>usb0</code> + BadUSB HID, MTP, bootable ISOs, and FAT32 loot</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/media/screen-network-security.png" width="380" alt="Stealth Mode and PIN-Protected Web KVM" /><br />
      <sub><b>Network Security</b>: one-toggle Stealth Mode + PIN-protected Web KVM (<code>:8899</code>)</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/media/screen-extra-packages.png" width="380" alt="Extra Packages Menu" /><br />
      <sub><b>Extra Packages</b>: get the browser, man and <code>tldr</code> pages, Git, and build tools when you want them</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/media/screen-ota-update.png" width="380" alt="Signed On-Device OTA Updater" /><br />
      <sub><b>Update Kali CZ (<code>cz-ota</code>)</b>: Ed25519-signed GitHub Release updates + rollback</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/media/screen-settings.png" width="380" alt="Six-category Settings menu on the 1.9-inch screen" /><br />
      <sub><b><code>Settings</code> Hub</b>: six categories on one screen, with Dual-Boot disk info, browser help, and build notices</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/media/screen-security.png" width="380" alt="Security menu showing Device Lock, Login and Access, Network and USB, and Hardening" /><br />
      <sub><b><code>Security</code> &amp; Hardening</b>: password lock, SSH keys only, password-gated <code>sudo</code>, and one-step drop-box hardening</sub>
    </td>
  </tr>
</table>

The physical keymap, every menu, and the two app stores are in [Controls, Menus and App Stores](docs/controls.md).

## Flipper Zero Unleashed (Experimental)

<p align="center">
  <img src="docs/media/screen-flipper-unleashed.png" width="380" alt="Flipper Zero Unleashed running on CardputerZero" /><br />
  <sub><b>Flipper Zero Unleashed</b>: the Flipper desktop with the <code>CC1101 + NFC</code> Cap on the <code>SUB</code> and <code>NFC</code> rails</sub>
</p>

`Flipper Zero Unleashed` builds on [`zero2zero`](https://github.com/on-my-machine-works/zero2zero). It emulates the Flipper Zero system on the CardputerZero and maps its virtual peripherals to real hardware: Bluetooth LE, infrared, BadUSB, audio, and battery telemetry. This brings the existing Flipper software library to CardputerZero. With the `CC1101 + NFC` Cap, Sub-GHz and NFC work in part. No Flipper firmware ships in the image: the app downloads [Unleashed](https://github.com/DarkFlippers/unleashed-firmware) from GitHub on first launch. Read [Flipper Zero Unleashed](docs/flipper-zero-unleashed.md) for the controls, bridges, and CLI.

## Hardware Support

Board support combines [Raspberry Pi Linux](https://github.com/raspberrypi/linux) (`6.18.39+rpt-rpi-v8`), drivers and Device Tree overlays from [`m5stack-linux-dtoverlays`](https://github.com/m5stack/m5stack-linux-dtoverlays), and configuration from [`CardputerZero/pi-gen`](https://github.com/CardputerZero/pi-gen). Supported parts include the Raspberry Pi CM0 (`RP3A0`), `ST7789v3` 1.9" LCD, `TCA8418` 46-key keypad, `ES8389` audio, `BCM43439` Wi-Fi and Bluetooth 5.0, the built-in USB Ethernet port (`lan0`), Sony `IMX219` camera, `BQ27220` battery gauge, `BMI270` + `BMM150` IMU, `RX8130CE` RTC, IR TX/RX, USB-C OTG, Grove, and the 14-pin Cap header (LoRa/GNSS and `CC1101` + NFC Caps). The [Hardware Support](docs/hardware.md) page lists the driver and tools for each one.

## Documentation

| Page | What it covers |
| :--- | :--- |
| [Install and First Boot](docs/install.md) | Dual-Boot or Full Replace from Stock OS, flashing from a PC, default access |
| [Controls, Menus and App Stores](docs/controls.md) | Physical keymap, built-in menus, QR Scanner, M5 Launcher, `App Manager` for M5 and Flipper apps |
| [`cz-term` and `ov`](docs/terminal.md) | Scrollback, `OSC 133` command marks, `DECK` mode, recent values (`Fn + V`), the `ov` pager, `tldr`, pictures, the Chawan web browser |
| [Web KVM in a Browser](docs/web-kvm.md) | The device, the Kali desktop, and the App Deck from a browser on a computer or phone, live capture with Wireshark |
| [Security](docs/security.md) | Lock the device with your password, change or generate the password, let only your keys log in over SSH, replace the SSH host keys, make `sudo` ask for the password, harden the device in one step, lock down incoming access, choose and protect the Web KVM PIN, see what the device leaves open |
| [OTA Updates](docs/updates.md) | Ed25519-signed `cz-ota` updates, offline install, rollback |
| [USB-C OTG, BadUSB and Wireless](docs/usb-and-wireless.md) | `usb0` Ethernet, BadUSB, MTP, bootable ISOs, monitor mode, Kali metapackages |
| [Hotspot and Network Sharing](docs/sharing.md) | Ethernet to a Wi-Fi hotspot, or Wi-Fi to a wired device on `lan0` |
| [Proxy, Tunnel and VPN](docs/tunnel.md) | Six `cz-tunnel` proxy and VPN scenes, `px` per-command wrapper, camera QR and Web KVM import, 0 MiB idle RAM |
| [Kali Desktop over HDMI or VNC](docs/desktop.md) | On-demand Sway desktop over HDMI, VNC, or a browser tab |
| [Hardware Support](docs/hardware.md) | Every subsystem with its chip, driver, and tools, plus port notes |
| [Flipper Zero Unleashed](docs/flipper-zero-unleashed.md) | The experimental Flipper Zero emulator and its hardware bridges |
| [Build, Deploy and Test](docs/building.md) | Build the image, deploy live, run the checks, repository layout |
| [Licenses and Attribution](docs/licenses.md) | The license of each component |

---

## Shout-Out

This remix builds on open-source work from several hardware, firmware, and Linux projects. Thank you to the maintainers and contributors behind each project below:

- [Flipper One](https://docs.flipper.net/one) at Flipper Devices ([`flipctl-slint`](https://github.com/flipperdevices/flipctl-slint) and [`flipctl-apps`](https://github.com/flipperdevices/flipctl-apps)): handheld Linux UI tokens, `:8899` Web KVM design, Wayland app hosting model, AppImage catalog, and pixel fonts.
- [Unleashed Firmware](https://github.com/DarkFlippers/unleashed-firmware) and [Flipper Zero Firmware](https://github.com/flipperdevices/flipperzero-firmware): open-source `STM32WB55` firmware and Extra application packages that users download and run inside [`Flipper Zero Unleashed`](docs/flipper-zero-unleashed.md).
- [FlipperZeroEmu](https://github.com/KaraZajac/FlipperZeroEmu) by Kara Zajac and [QEMU](https://www.qemu.org/): `STM32WB55RG` `flipper-zero` machine model, radio and enclave peripherals, and ARM Cortex-M translation engine.
- [M5Stack](https://github.com/m5stack/m5stack-linux-dtoverlays) and the [CardputerZero](https://github.com/CardputerZero) community ([`APPLaunch`](https://github.com/CardputerZero/launcher) and [`pi-gen`](https://github.com/CardputerZero/pi-gen)): board Device Tree overlays, kernel modules, audio configuration, and stock launcher integration.
- [Kali Linux](https://www.kali.org/), [Raspberry Pi](https://github.com/raspberrypi/linux), and [Sway / wlroots](https://swaywm.org/): rolling `arm64` security packages, `BCM2710` Linux kernel, and low-memory Wayland compositor.

## License and Attribution

Repository source code is MIT ([`LICENSE`](LICENSE)). The prebuilt `czctl`, `kali-usb-deck`, and `cz-deck` binaries link Slint statically and ship under `GPL-3.0-only`. The `Flipper Zero Unleashed` virtual machine is built from QEMU (`GPL-2.0`), and no Flipper firmware ships in the repository, images, or updates. Fonts, the boot emblem, and system packages keep their upstream licenses. [Licenses and Attribution](docs/licenses.md) lists each component.

### Trademark Notice

This repository is an independent open-source community project. It is not an official release of OffSec Services Limited, Flipper Devices Inc., M5Stack, or Raspberry Pi Ltd. None of those organizations endorse or sponsor this project.

- `Kali Linux` and `OffSec` are trademarks of OffSec Services Limited.
- `Flipper Zero` and `Flipper One` are trademarks of Flipper Devices Inc.
- `M5Stack`, `Cardputer`, and `CardputerZero` are trademarks of M5Stack (Shenzhen MingZhan Information Technology Co., Ltd.).
- `Raspberry Pi` is a trademark of Raspberry Pi Ltd.
- `Bluetooth` is a registered trademark of Bluetooth SIG, Inc.
- All other product names identify compatible hardware or software and belong to their respective owners.
