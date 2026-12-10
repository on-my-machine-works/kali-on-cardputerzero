# Kali Linux Cyberdeck Edition for M5Stack CardputerZero (`arm64`)

[![Latest Release](https://img.shields.io/github/v/release/on-my-machine-works/kali-on-cardputerzero?label=release)](https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest)
[![Image Release](https://github.com/on-my-machine-works/kali-on-cardputerzero/actions/workflows/build.yml/badge.svg)](https://github.com/on-my-machine-works/kali-on-cardputerzero/actions/workflows/build.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Cyberdeck Edition is an opinionated [Kali Linux](https://www.kali.org/) remix built for the [M5Stack CardputerZero](https://docs.m5stack.com/en/CardputerZero) handheld (`RP3A0`, 512 MB RAM). Most ARM images put a desktop OS onto a small board. This remix builds a pocket cyberdeck OS around the 1.9" display, 46-key keyboard, and onboard I/Os.

My CardputerZero arrived after a long wait from its Kickstarter campaign. Once I held it, I saw that the hardware fit this kind of system well. While also waiting for [Flipper One](https://docs.flipper.net/one), I combined its handheld UI ([`flipctl-slint`](https://github.com/flipperdevices/flipctl-slint)), `arm64` Kali tools, and M5Stack drivers.

At boot, the LCD wakes in under 10 seconds and the `320x170` handheld shell (`czctl`) is ready in about 13 seconds from flipping the power switch, using about 105 MiB of RAM at idle. You get pixel terminals (`cz-term`), hardware switches, and Kali, M5, and [Flipper App Store](https://github.com/flipperdevices/flipctl-apps) apps. To use the stock M5 carousel, open [`APPLaunch`](https://github.com/CardputerZero/launcher) from `Menu -> M5 Launcher`. When you connect an HDMI monitor or VNC client, a tiling Kali Desktop starts on demand.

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

## Built Around the Pocket Screen and I/Os

Every part of the system fits the handheld screen, thumb keyboard, and hardware ports:

- The `czctl` `320x170` shell maps keys `4` through `8` to on-screen buttons, shows a loading spinner during app handoff, and includes a `Tab` app switcher.
- The [ProFont](https://tobiasjung.name/profont/) terminal (`cz-term`) switches between four font sizes, tracks command history with `OSC 133`, and includes [`ov`](https://github.com/noborus/ov) and offline [`tldr`](https://github.com/tealdeer-rs/tealdeer) pages.
- Built-in menus control Wi-Fi (with QR scan and share), Bluetooth, infrared, audio, the 8 MP camera, 5V Grove/EXT rails, and 14-pin Caps.
- One USB-C cable runs private Ethernet (`10.55.0.1`) alongside BadUSB keystrokes (`cz-badusb`), [MTP](https://github.com/Viveris/uMTP-Responder) files, `.iso` images, or FAT32 drives.
- `Stealth mode` randomizes your MAC address, hides your hostname, and drops incoming Wi-Fi and Ethernet traffic while keeping your tools and USB-C link active.
- The `:8899` browser Web KVM stays off by default. When you enable it, a 6-digit PIN protects the live screen stream and remote keyboard.
- `Menu -> Apps` groups Kali, M5, and [Flipper App Store](https://github.com/flipperdevices/flipctl-apps) apps by category, and `Settings -> App Manager` installs or removes packages from both stores.
- No desktop runs in handheld mode. When you plug in HDMI or enable `:5900` VNC, the Kali tiling desktop starts and takes CardputerZero keyboard and mouse input.
- When you flip the physical power switch off, the kernel blanks the LCD, flushes writes, and remounts `/` and `/boot/firmware` read-only before cutoff.

## Boot Time, Memory, and Disk Footprint

The CardputerZero pairs a quad-core Cortex-A53 processor with 512 MB of LPDDR2 RAM and a 64 MiB video carveout. Linux starts with 414 MiB of usable RAM on this board. ZRAM is a compressed swap block that lives in RAM. The system enables 311 MiB of ZRAM and stops unused desktop and server services at boot. RSS is the physical memory that a running process holds. The table below lists measured timings and sizes on a CardputerZero running Linux `6.18.39+rpt-rpi-v8`:

| Metric | Measured Value | Notes |
| :--- | :--- | :--- |
| Cold power-switch boot | ~9.6 s backlight and splash / ~13.0 s to live `czctl` UI | `4.7 s` VideoCore firmware + `8.3 s` Linux to Frame 1 (`systemd-analyze`: `2.6 s` kernel + `10.5 s` userspace) |
| Idle handheld RAM | ~105 MiB used (~308 MiB available) | `czctl` holds ~10 to 12 MiB RSS (`seatd` 1.6 MiB, `earlyoom` 1.6 MiB, `sshd` 3.0 MiB) |
| Active Sway desktop RAM | ~120 to 150 MiB used (~270 to 298 MiB available) | Starts on HDMI connect or VNC start, then stops on disconnect |
| Installed rootfs (`/`) | ~3.1 GiB (`871` packages) | Fits 16 GB cards and leaves ~15 GiB free on a 20 GiB Dual-Boot partition |
| Boot partition (`/boot/firmware`) | ~106 MiB used (`512 MiB` FAT32) | Leaves ~399 MiB free and isolates Kali files under `os_prefix=kali/` on Dual-Boot cards |
| Flashable image and OTA bundle | ~0.95 GiB `.img.xz` / ~27 MiB `cz-ota` `.tar.xz` | `zerofree` sparse `ext4` image and Ed25519-signed incremental update archive |

---

## Quick Start

### Option A — Install Right on Stock CardputerZero OS (No PC Needed)

If your device is already running Stock CardputerZero OS, you can install **Kali Cyberdeck** over Wi-Fi with no computer or SD card reader. You can **keep Stock OS and Dual-Boot** (32 GB+ microSD recommended, with one-button OS switching and easy removal later) or **replace Stock OS completely** (16 GB+ microSD):

1. From the [CardputerZero AppStore](https://cardputer.cc/#/apps/KALI): Open `STORE`, press `5` (`Share Code`), enter `KALI`, and press `Enter`.
2. **Or from the built-in `CLI` app**:
   ```bash
   curl -fsSLO https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest/download/kali-cyberdeck-installer-arm64.deb
   sudo apt install ./kali-cyberdeck-installer-arm64.deb
   ```
3. Open **`Kali Cyberdeck`** from the launcher and pick **Dual-Boot** or **Full Replace** (downloads resume automatically if Wi-Fi drops, and offline `.img.xz` files also work — see [`installer/README.md`](installer/README.md)).

### Option B — Flash Prebuilt Image from a PC

1. Download `kali-cardputerzero-arm64.img.xz` (~0.95 GiB) and `kali-cardputerzero-arm64.img.xz.sha256` from the latest GitHub Release (linked in the `release` badge above).
2. Write the image to a 16 GB+ microSD card:
   - **Raspberry Pi Imager / BalenaEtcher**: select *Use custom* and skip OS customization so `config.txt` and `cmdline.txt` are not overwritten.
   - **Linux / macOS CLI**:
     ```bash
     sha256sum -c kali-cardputerzero-arm64.img.xz.sha256
     xzcat kali-cardputerzero-arm64.img.xz | sudo dd of=/dev/sdX bs=4M status=progress conv=fsync
     sync
     ```
3. Boot the CardputerZero. On first boot, `cz-firstboot-resize` expands the `ext4` root filesystem online to fill the card and `czctl` starts on the `320x170` LCD.

### Default Access

- **Login**: `kali` / `kali` (passwordless `sudo` enabled)
- **SSH**: `ssh kali@<cardputer-ip>` (or `ssh kali@10.55.0.1` over USB-C OTG)
- **Web KVM (`:8899`)**: **Off by default**. Enable `USB` or `LAN` in `Network -> Web KVM (:8899)` on the device and unlock in your browser with the 6-digit PIN shown on that menu line.

> [!IMPORTANT]
> Like upstream Kali ARM images, SSH and passwordless `sudo` ship with `kali` / `kali`. Run `passwd` on first login to set your own password, and turn on **Stealth Mode** before connecting to untrusted networks.

### Stealth Mode & Web KVM Security

Because a cyberdeck is often plugged into unknown or hostile Wi-Fi and Ethernet networks, you can lock down incoming access in seconds:

- **Turn on Stealth Mode**:
  - **On the screen**: open `Menu -> Network -> Stealth mode` (or `Settings -> Stealth mode`) and switch it to **`ON`**. The home screen will show **`[STEALTH]`** at the top.
  - **In a terminal**: run `sudo cz-stealth on` (use `sudo cz-stealth off` to turn it off, or `cz-stealth status` to check).
- **What Stealth Mode does**:
  - **Blocks incoming connections on Wi-Fi and Ethernet**: other people on the network cannot scan your open ports, connect to SSH, or ping your device.
  - **Keeps your own tools working**: all outgoing scans, web requests, and recon tools still work normally, and your USB-C cable (`10.55.0.1`) stays open so you never lock yourself out.
  - **Hides your identity**: uses a new random MAC address each time you join a Wi-Fi or Ethernet network, randomizes Wi-Fi scan probes, and never sends the `kali-cardputerzero` device name to DHCP routers.
  - **Turns off LAN Web KVM**: if Web KVM was set to `LAN`, Stealth Mode shuts it off automatically until Stealth Mode is turned back off (`USB` Web KVM over the cable still works).
- **Using Web KVM (`:8899`) safely**:
  - Web KVM is **off by default** so nothing listens on port `8899` until you ask for it.
  - Open `Menu -> Network -> Web KVM (:8899)` and press Left/Right to pick **`USB`** (reachable only over `10.55.0.1` USB-C and `127.0.0.1`) or **`LAN`** (reachable on Wi-Fi/Ethernet when Stealth Mode is off).
  - Read the **6-digit PIN** shown right on that menu line (for example, `USB: 482910`), open `http://10.55.0.1:8899/` in your browser, and enter the PIN to unlock. Switch it back to **`Off`** when you are done, and port `8899` closes right away.

### Over-The-Air (OTA) & Offline Updates (`cz-ota`)

You do not need to clone this repository or re-flash your microSD card to update the Cyberdeck shell, apps, or scripts:

- Update from the screen: Open `Menu -> Settings -> Update Kali CZ` and press `Update`. The updater downloads the latest Ed25519-signed bundle (~27 MiB) from GitHub Releases and saves a rollback backup. It updates the shell, Sway runtime, CLI tools, and board drivers (`powerfail_suo.ko`) and keeps `/home/kali` and your installed Kali tools intact. If the new shell fails its 8-second startup test, `cz-ota` restores the backup automatically.
- **Update or roll back from a terminal**:
  ```bash
  cz-ota status                                       # Show installed version and rollback backup
  cz-ota check                                        # Check GitHub Releases for signed updates
  sudo cz-ota update                                  # Download, verify, back up, and install
  sudo cz-ota rollback                                # Revert to the previous backed-up version
  sudo cz-ota install ~/kali-cz-ota-v*.tar.xz         # Offline install (with ota-manifest.json + .sig)
  ```

---

## Controls, Shell & App Deck

### `320x170` Shell & App Tour

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/media/screen-idle-stealth.png" width="380" alt="Idle Home Dashboard in Stealth Mode" /><br />
      <sub><b>Idle Dashboard (<code>[STEALTH]</code>)</b>: battery, SoC thermal, power draw, and live link IPs</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/media/screen-kali-arsenal.png" width="380" alt="Kali Arsenal Menu" /><br />
      <sub><b>Kali Arsenal (<code>[8]</code>)</b>: hosted Wayland offensive apps, BadUSB, and terminals</sub>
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
      <sub><b>Network Security</b>: one-toggle Stealth Mode + 6-digit PIN Web KVM (<code>:8899</code>)</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/media/screen-ota-update.png" width="380" alt="Signed On-Device OTA Updater" /><br />
      <sub><b>Update Kali CZ (<code>cz-ota</code>)</b>: Ed25519-signed GitHub Release updates + rollback</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/media/screen-profont-term.png" width="380" alt="ProFont Terminal and Kali QuickMenu" /><br />
      <sub><b><code>cz-term</code> (ProFont)</b>: crisp bitmap terminal with live <code>Ctrl/Opt+F6</code> font zoom &amp; <code>OSC 133</code> command deck</sub>
    </td>
  </tr>
</table>

### Physical Keymap & Gestures

| Keys / Gesture | In `czctl` & Hosted Apps | In Text Inputs & Terminals |
| :--- | :--- | :--- |
| **`4` `5` `6` `7` `8`** | **1:1 bezel-aligned softkeys** (`WiFi`, `Menu`, `Term`, `SysMon`, `Kali` on Idle) | Digits `'4'`-`'8'` (`Fn` + `Ctrl`/`Opt` + `4..8` = `F4..F8` bezel bar, `1`-tap `4..8` in `DECK` and `?HLP`) |
| `F / Z / X / C` (or `W / A / S / D`, `H / J / K / L`, `, / / / ; / .`) | Thumb D-Pad (`Up` / `Left` / `Down` / `Right`) with hold repeat | Literal characters (`DECK` mode: scroll and 2D pan) |
| `Enter / Space` and `Esc / Backspace / Q` | Confirm (`OK`) and step back (`Back`) | `Enter` / `Space` / `Escape` / `Backspace` / `'q'` |
| `Shift` / `Sym` / `Fn` | Full 46-key and 32-symbol `TCA8418` hardware layers | Full punctuation, symbols, `Fn + H` (`?HLP`), and `F1`-`F12` |
| Tap `Tab` | Open live App Switcher across running Wayland apps (`[4] Kill` closes an app) | `Tab` completion |
| `Ctrl+K` (or Flipper on-screen keyboard) | Flipper text prompts accept physical typing automatically, and `Ctrl+K` toggles `KBD` mode (`Esc` exits) | N/A |
| Hold `Tab` (`1.2s`) | Lock keypad and turn off LCD PWM backlight | N/A |
| Hold `Esc` (`2.8s`) | Force-close a hung `/dev/fb_lcd` app (`M5 Launcher`, `M5 Store`, `Camera`) and reclaim the LCD | Hold `Esc` `1.2s` or `Ctrl/Opt+F10` closes `ov` overlay or exits `cz-term` |

### Built-In Menus, Terminals & App Stores

- **Kali Arsenal (`[8]` from Idle)**:
  - Hosted Wayland Deck (`cz-deck`, `kali-usb-deck`, and `cz-unleashed`): `Looking Glass`, `Jack Profiler`, `Net Map`, `Packet Lens`, `SPI Flash`, `USB Arsenal`, `Wi-Fi Recon`, `Bluetooth & BLE`, `IR Arsenal`, `Net Matrix`, `LAN Recon`, `Packet Capture`, `System Monitor`, and [`Flipper Zero Unleashed`](docs/flipper-zero-unleashed.md). `Menu -> Apps -> USB` also includes `BT/USB HID Pad`.
  - **Terminals & TUIs**: `Terminal (Zsh)` (`cz-term` ProFont `53x14`, `45x11`, `53x15`, and `80x24` from [`u8g2`](https://github.com/olikraus/u8g2) BDF glyphs), [`ov`](https://github.com/noborus/ov) (`cz-ov`), [`tealdeer`](https://github.com/tealdeer-rs/tealdeer) (`tldr` offline CLI cheatsheets), `Kali QuickMenu` (`cz-kali-menu`), `BadUSB & ISOs` (`cz-badusb --menu`), and `Kali Packages` (`cz-kali-pkgs`).
- **Kali Desktop (`Menu -> Kali Desktop`)**:
  - Control your HDMI or VNC desktop right from the 1.9" screen: enter **`Input (Kbd + Mouse)`** to type and move the desktop mouse with the Cardputer keyboard, check **`Desktop info`**, switch workspaces/layouts/resolution, toggle **`Speaker <-> HDMI`** audio, launch apps, or enable **`Remote VNC (:5900)`** (`USB` or `LAN`).
- **Unified `Apps` (`Menu -> Apps`) & `App Manager` (`Settings -> App Manager`)**:
  - **`Menu -> Apps`**: sorts built-in Kali Wayland apps, official and Store-installed [CardputerZero](https://github.com/CardputerZero) M5 apps (`Camera`, `Recorder`, `Files`, `Calculator`, `Compass`, `ZClaw`, `IR Remote`, `IR Chat`, `LoRa`, `GPS`, `NFC`, `SubG Chat`), and Flipper apps into shared category folders (`Media`, `Network`, `System`, `Tools`, `USB`, `Wireless`, `Games`).
  - **`Settings -> App Manager`**: single place to check app sizes, uninstall apps you added, open **`[6] M5 Store`**, or browse **`[7] Flipper`** apps.
- **Cardputer HW (`Menu -> Cardputer HW`)**:
  - Dedicated strictly to hardware controls and power rails: `Audio Volume`, `LCD Backlight`, `LCD Timeout` (synced with `~/.config/cardputerzero/config.json`), `USB OTG Gadget`, `HDMI Desktop`, `EXT 5V Rail`, `Grove 5V Out`, `Grove Pin Mode`, `USB-C OTG Mux`, and `14P Cap UART` (`cz-cap-uart on|off|status` to switch `/dev/ttyS0` between 14-pin serial Cap mode and 150 MHz idle battery-save mode).
- Settings (`Menu -> Settings`):
  - Cycle `UI Theme` (`Kali Dark`, `OG Flipper`, `Flipper Mono`) and `App Scaling` (`Reflow`, `Fit`, `Center` for `256x144` Flipper apps). You can also open `Update Kali CZ`, `App Manager`, system/battery/disk pages, `Lock Screen`, `Reboot`, and `Shutdown`.
- Try M5 Apps with the Stock M5 Launcher (`Menu -> M5 Launcher`):
  - Opens the unmodified M5 `APPLaunch` carousel (`STORE`, `ZClaw`, built-in M5 apps, and community `.deb` apps) only when you ask for it, so it uses zero CPU or battery while you are in Kali.
  - Pick the **`Kali Cyberdeck`** card inside M5 Launcher (or hold **`Esc`** for `2.8s`) to close it and jump right back to Kali:
  ```bash
  sudo cz-ui-mode czctl       # Return to Kali Cyberdeck Shell (always the default boot screen)
  sudo cz-ui-mode applaunch   # Open a temporary M5 Launcher session from SSH or terminal
  cz-ui-mode status           # Show which screen is active, Stealth Mode, and Web KVM status
  ```

### Reading Long CLI Output in `cz-term` and `ov`

`cz-term` keeps a 2,048-line scrollback buffer so long command outputs remain readable on the `320x170` screen. `OSC 133` is a protocol that marks command boundaries. Interactive Zsh and Bash sessions send `OSC 133` marks by default. `cz-term` draws a thin color bar next to each command (green for exit `0` and red for errors).

In live typing mode, keys `4` through `8` always type digits `4` through `8`. `Fn` is a sticky layer key on the keypad. To run a bottom bar action, tap `Fn`, hold `Ctrl` or `Opt`, and press `4` through `8`:

- Open help and configuration: Press `Fn + H` (`[HELP]`), `Ctrl + F8`, or `Opt + F8` to open `?HLP`.
- Jump to the previous command: Press `Fn + W`, `Ctrl + F4`, or `Opt + F4` (`<CMD`).
- Open the last output in `ov`: Press `Fn + E`, `Ctrl + F5`, or `Opt + F5` (`->OV`).
- Change the font size: Press `Ctrl + F6` or `Opt + F6` (`F9` for `80x24`, `F11` for `PF12`, `F12` for `PF15`). From a shell script, `cz-term80` also opens `cz-term --80`.
- Change the bar layout: Press `Ctrl + F2` or `Opt + F2` to cycle `Bottom HUD`, `Top+Bottom`, and `Fullscreen`.
- Change the color theme: Press `Ctrl + F3` or `Opt + F3` to cycle themes.
- Pause and review history: Press `Fn + Q`, `Ctrl + F7`, or `Opt + F7` to enter `DECK` mode.

`DECK` mode is a pause mode for command history. In `DECK` mode, keys `4` through `8` work with one tap:

1. Press `4` (`<CMD`) or `5` (`CMD>`) to jump to the previous or next command block.
2. Press `Arrows`, `F/Z/X/C`, or `H/J/K/L` to scroll lines (`u` and `d` scroll a half page).
3. If a wide table wraps across lines, press `7` (`2D PAN`) or `w` to pan left and right.
4. Press `6` (`->OV`), `o`, or `Enter` to open the command output in `ov` (`Shift + 6` opens all history).
5. Press `8` (`LIVE`), `Esc`, or `q` to return to the live shell prompt.

`ov` (`cz-ov`) is the default pager for `PAGER`, `MANPAGER`, `GIT_PAGER`, and `SYSTEMD_PAGER` (`ovs`, `ovt`, `ovn`, and `ovl` aliases). When `cz-term` opens `ov` from `->OV`, `ov` runs in a separate overlay terminal and leaves your shell prompt untouched:

- Jump between sections: Press `Space` or `]` for the next section, and `[` for the previous section.
- List or fold sections: Press `S` for the section list, or press `z` to hide other sections.
- Read wide tables: Press `w` to toggle line wrap, `H` to pin headers, or `a` to align columns.
- Switch view modes or search: Press `p` to pick a preset (`cli`, `man`, `table`, `nmap`, `git`), or `/` to search.
- Close `ov`: Press `q` or `Esc` to return to `cz-term` (or hold `Esc` for `1.2s`).

`tldr` (`tealdeer`) is also preinstalled with an offline cache of Linux and common command examples. It uses a compact layout so examples fit on the `320x170` screen without internet access:

- Look up examples for a tool: Run `tldr nmap`, `tldr ip`, or `tldr tcpdump`.
- Open a long page in `ov`: Press `Fn + E` in `cz-term`, or run `tldr --pager nmap`.
- Refresh the offline cache: If the device is online, run `tldr --update`.

### How to Use `App Manager` & the Two App Stores

All installed apps appear together in **`Menu -> Apps`**, sorted into category folders (`Media`, `Network`, `System`, `Tools`, `USB`, `Wireless`, `Games`). M5 apps show an `m5` label on the right, and script apps show their language (`py`, `sh`).

To install new apps or remove ones you no longer want, open **`Menu -> Settings -> App Manager`**:

- **Install M5 CardputerZero apps (`[6] M5 Store`)**:
  1. Press physical key **`6`** (**`M5 Store`**) to open the CardputerZero AppStore right on the screen.
  2. Browse or search, install any M5 app, and exit back to `App Manager` (`Esc` from the store's main screen, or hold `Esc` for `2.8s`).
  3. Newly installed M5 apps show up right away in `App Manager` and inside **`Menu -> Apps`** under their matching category folder.
- **Install Flipper apps (`[7] Flipper`)**:
  1. Press physical key **`7`** (**`Flipper`**) to switch to the [`flipperdevices/flipctl-apps`](https://github.com/flipperdevices/flipctl-apps) catalogue (press **`7`** / **`Installed`** anytime to switch back).
  2. Highlight an app and press **`Enter`** (or **`8`** / **`Install`**) to download it into `~/Apps`. *(Note: Flipper apps are built for Flipper One first, so apps that need Flipper One-specific hardware will tell you before starting.)*
- **Check size, run, or uninstall an app (`[8] View` or `Enter`)**:
  1. On the **`Installed`** list in `App Manager`, highlight an app and press **`Enter`** (or **`8`** / **`View`**) to see its type, location, and disk space used.
  2. Press **`7`** (**`Run`**) to launch it, or **`8`** (**`Uninstall`**) to remove any M5 Store `.deb` app or Flipper app you installed. Preinstalled system apps do not show `Uninstall`, so you cannot remove core image tools by mistake.
  3. *(Optional)* When Web KVM (`:8899`) is turned on, you can also open `http://10.55.0.1:8899/apps` in your browser to view, launch, install, or uninstall apps from a computer.

### Flipper Zero Unleashed (Experimental, `Kali Arsenal` / `Menu -> Apps -> System`)

<p align="center">
  <img src="docs/media/screen-flipper-unleashed.png" width="380" alt="Flipper Zero Unleashed running on CardputerZero" /><br />
  <sub><b>Flipper Zero Unleashed</b>: the Flipper desktop with the <code>CC1101 + NFC</code> Cap on the <code>SUB</code> and <code>NFC</code> rails</sub>
</p>

`Flipper Zero Unleashed` is an experiment that builds on [`zero2zero`](https://github.com/on-my-machine-works/zero2zero). Instead of pairing two separate handhelds, it emulates the Flipper system on the CardputerZero and maps virtual peripherals to real hardware. This brings the existing Flipper software library to CardputerZero. With the `CC1101 + NFC` Cap, Sub-GHz and NFC work in part (see [`docs/flipper-zero-unleashed.md`](docs/flipper-zero-unleashed.md#cc1101--nfc-cap-partial)).

The `QEMU` `STM32WB55` engine draws extra battery power while running, so `czctl` freezes it at `0%` CPU when you background or close it. The `9.6 MiB` runtime uses `0 B` of idle RAM when closed and ships no third-party firmware in the image:

- First-run download: On first launch, the app queries [`DarkFlippers/unleashed-firmware`](https://github.com/DarkFlippers/unleashed-firmware) on GitHub over HTTPS and compares the SHA-256 digest of the Extra (`e`) archive. It then flashes the virtual `STM32WB55` and formats a `256 MiB` FAT32 virtual SD card in user space.
- On-device lifecycle: Press key `8` (`Info`) inside the app to run `Update`, `Reinstall` (keeps Bluetooth bonds and saved SD files), `Reset`, or `Uninstall`.
- Hardware bridges: Connects the virtual Flipper on demand to `BCM4343A2` Bluetooth LE, `GPIO12` and `GPIO13` LIRC infrared, and `/dev/hidg0` BadUSB HID. It also bridges `ES8389` piezo audio and `TI BQ27220` battery telemetry. Read [`docs/flipper-zero-unleashed.md`](docs/flipper-zero-unleashed.md) for full controls and CLI commands.

---

## Composite USB-C OTG Arsenal, Wireless & HDMI

### USB-C OTG Gadget & BadUSB (`cz-usb-gadget` / `cz-badusb`)

To connect CardputerZero to a computer as a USB device (for USB Ethernet `10.55.0.1`, USB VNC, Web KVM, MTP, or BadUSB):

1. Flip the **physical USB switch on the left side** up to **`SLAVE`** (Device mode). *(Flip it back down to **`HOST`** when using USB-A or left-side `USB-C1` peripherals.)*
2. Plug a **USB data cable** *(not a charge-only cable)* into **`USB-C2` on the right side** (the charging port — it charges the battery and carries USB data at the same time; if you flipped the switch while already plugged in, unplug and replug the cable once).
3. Enable a gadget mode from **`Menu -> Network -> USB OTG Gadget`** (or CLI below). Composite modes keep `usb0` (`10.55.0.1/24`, handing your computer `10.55.0.2` without touching its Wi-Fi internet) online alongside HID, MTP, or storage:

```bash
sudo cz-usb-gadget combo                            # usb0 (10.55.0.1/24) + /dev/hidg0 BadUSB HID
sudo cz-usb-gadget mtp                              # usb0 + MTP (/home/kali, isos, payloads) + ttyGS0
sudo cz-usb-gadget create-loot 64                   # Create 64 MB FAT32 loot image in ~/isos/
sudo cz-usb-gadget loot ~/isos/kali-loot-64m.img    # usb0 + read-write USB flash drive
sudo cz-usb-gadget iso ~/isos/netboot.iso           # usb0 + read-only bootable USB CD-ROM/drive
sudo cz-usb-gadget net                              # usb0 Ethernet only (ssh kali@10.55.0.1 | :8899)
sudo cz-usb-gadget hid                              # /dev/hidg0 USB HID keyboard only
sudo cz-usb-gadget off                              # Tear down gadget & return mux to USB Host mode

# Fire DuckyScript 1.0 payloads (auto-enables combo mode so SSH/:8899 stay reachable):
cz-badusb ~/payloads/01-linux-recon-terminal.duck
cz-badusb --menu
```

### Wireless, Monitor Mode & Kali Toolsets

- **Onboard `wlan0` (2.4 GHz)**: join networks from `Idle -> [4] WiFi` (including **`Scan Wi-Fi QR code`** via the 30 FPS `IMX219` camera viewfinder and **`Share Wi-Fi QR`** for saved profiles), `nmtui`, or `nmcli dev wifi connect "<SSID>" password "<PASS>"`.
- **External USB Wi-Fi Monitor/Injection (`wlan1`)**: plug a supported adapter (`RTL8812AU`/`RTL8821AU` via [`rtl8812au`](https://github.com/aircrack-ng/rtl8812au) `88XXau.ko`, `MT7612U`, `AR9271`) into USB-A and open `Wi-Fi Recon` or run `sudo monstart` / `sudo wifite` / `sudo monstop`.
- **Kali Metapackages & [`zero2zero`](https://github.com/on-my-machine-works/zero2zero) (`cz-kali-pkgs`)**:
  ```bash
  sudo cz-kali-pkgs install wireless   # kali-tools-802-11 + bluetooth + rfid (~2 GB)
  sudo cz-kali-pkgs install top10      # kali-tools-top10 (~3 GB)
  sudo cz-kali-pkgs install sniff      # kali-tools-sniffing-spoofing (~2 GB)
  sudo cz-kali-pkgs install hardware   # kali-tools-hardware (~2 GB)
  sudo cz-kali-pkgs install webpass    # kali-tools-web + kali-tools-passwords (~6 GB)
  sudo cz-kali-pkgs install headless   # kali-linux-headless (~10 GB, 32 GB+ SD)
  sudo cz-kali-pkgs install default    # kali-linux-default (~15 GB, 32 GB+ SD)
  sudo cz-kali-pkgs install zero2zero  # Flipper Zero BLE companion (~1 MB, SHA-256 verified)
  sudo cz-kali-pkgs upgrade            # Safe apt full-upgrade (keeps CM0 holds, disables heavy boot daemons)
  ```
  `sudo cz-kali-pkgs upgrade` (or `sudo apt full-upgrade`) keeps APT holds on the Raspberry Pi CM0 kernel and wireless firmware so upgrades do not break M5Stack drivers. It also disables heavy server daemons (`apache2`, `mariadb`, `postgresql`) at boot.

### Kali Desktop over HDMI or VNC (`Menu -> Kali Desktop`)

No desktop runs in handheld mode, which saves battery and RAM for pocket tools. When you connect an HDMI monitor, the Kali tiling desktop starts automatically. When you unplug the monitor, the desktop stops. You can also run the desktop without a monitor over VNC:

<table>
  <tr>
    <td colspan="2" align="center">
      <img src="docs/media/desktop-sway-tiling.png" width="100%" alt="Kali Sway Tiling Desktop with foot terminal and Interactive Tiling Guide" /><br />
      <sub><b>Sway Tiling Desktop + Tiling Guide</b>: <code>foot</code> terminal, live status bar, and interactive tutorial (~120-150 MiB RAM)</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2" align="center">
      <img src="docs/media/desktop-app-launcher.png" width="100%" alt="Kali Cyberdeck Wallpaper and fuzzel App Launcher" /><br />
      <sub><b><code>fuzzel</code> App Launcher (<code>Opt + Space</code>)</b>: searchable Kali app menu and desktop shortcut reference</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/media/screen-kali-desktop.png" width="380" alt="1.9-inch Kali Desktop Control Menu" /><br />
      <sub><b><code>Kali Desktop</code> Menu</b>: control HDMI/VNC modes, workspaces, layouts, and audio from the 1.9" screen</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/media/screen-desktop-input.png" width="380" alt="1.9-inch Input Keyboard and Mouse Live HUD" /><br />
      <sub><b><code>Input (Kbd + Mouse)</code> HUD</b>: drive the desktop from the built-in keyboard with live telemetry and shortcuts</sub>
    </td>
  </tr>
</table>

- **Use CardputerZero as Keyboard & Mouse**: open **`Menu -> Kali Desktop -> Input (Kbd + Mouse)`** to drive the desktop from the built-in keyboard while seeing workspace, window, CPU/RAM, and shortcut hints on the 1.9" screen. Press **`Ctrl + Opt`** anytime to toggle **Mouse** mode (**`F / Z / X / C`** or Arrows move the cursor, **`Enter` / `Backspace`** click, **`Tab`** locks drag, **`W / S`** scroll), and **hold `Esc`** to return to the 1.9" menu.
- **Connect over VNC (`:5900`)**:
  - **Over USB cable (`USB`)**: flip the **left-side USB switch** up to **`SLAVE`**, plug a USB data cable into **`USB-C2` on the right side**, set **`Menu -> Kali Desktop -> Remote VNC (:5900)`** to **`< USB >`** (confirm turning on USB Gadget if prompted), and connect your VNC viewer to **`10.55.0.1:5900`** (`kali` / `kali`).
  - **Over Wi-Fi / Ethernet (`LAN`)**: set **`Remote VNC (:5900)`** to **`< LAN >`** and connect to **`<device-ip>:5900`** (`kali` / `kali`).
- **Built-in Tiling Guide**: press **`Fn + H`** (`[HELP]`) or click **`[? Guide]`** in the top bar anytime for a quick interactive guide and shortcut cheat-sheet.

---

## Hardware Support

Board support combines [Raspberry Pi Linux](https://github.com/raspberrypi/linux) (`6.18.39+rpt-rpi-v8`), out-of-tree drivers and Device Tree overlays from [`m5stack-linux-dtoverlays`](https://github.com/m5stack/m5stack-linux-dtoverlays), and audio/display/APT configuration from [`CardputerZero/pi-gen`](https://github.com/CardputerZero/pi-gen):

| Subsystem | Hardware / Bus | Kernel Driver(s) & Firmware | User-Space |
| :--- | :--- | :--- | :--- |
| **SoC & Boot** | Raspberry Pi CM0 Lite (`RP3A0` / `BCM2837`, Cortex-A53 `arm64`, 512 MB LPDDR2) | `bcm2710-rpi-cm0.dtb`, `raspi-firmware`, Linux `6.18.39+rpt-rpi-v8` (`apt-mark hold`), `zstd` ZRAM (75%) | `ext4` (`noatime`), `cz-firstboot-resize`, SSH host keygen, strict ARMv8.0 LSE gate |
| **1.9" IPS LCD** | `ST7789v3` `320x170` RGB565 on SPI0 CS0 (`GPIO25` DC) + `M5IOE1` PWM3 backlight | `panel-mipi-dbi-m.ko`, `st7789v_m5stack.ko`, `pwm_bl_m5stack.ko`, `cardputerzero,st7789v_lcd.bin`, `fb_load.service` | `czctl` DRM/KMS shell + headless `sway` Wayland host + `/dev/fb_lcd` (`cz-term`, `APPLaunch`), `fbcon=map:99` |
| **HDMI Output** | VideoCore IV KMS (`vc4-kms-v3d,cma-64`) | `vc4`, `zz-cardputerzero-hdmi-display.rules`, `91-cz-hdmi-hotplug.rules` | On-demand Sway Wayland desktop & `:5900` VNC (`cz-hdmi-hotplug`, `cz-desktop-ctl`), `VT2`-`VT6` consoles |
| **46-Key Keypad + LEDs** | `TCA8418` (`0x34` I2C1, IRQ `GPIO27`) + Caps/Fn/Tab LEDs on `M5IOE1` | `tca8418_keypad_m5stack.ko` (`cardputerzero-v5-overlay.dtbo`) | Isolated on `seat1` (`72-seat-cardputer-czctl.rules`), `tty1` masked, `/dev/uinput` Web KVM & desktop input |
| **Audio** | Everest `ES8389` (`0x10` I2C1 + I2S), 1W speaker (`GPIO24`), mic, 3.5mm jack detect (`GPIO17`) | `es8389_m5stack.ko`, `simple-amplifier.ko`, `cardputerzero-audio.ko` | PipeWire + WirePlumber + RTKit (ES8389 prioritized over HDMI) |
| **Onboard Wi-Fi** | `BCM43439` / `CYW4343A2` SDIO (`wlan0`, 2.4 GHz) | `brcmfmac` + CM0 `cyfmac43439-sdio.txt` (`boardflags3=0x04000000`, `nexmon` excluded) | `NetworkManager`, `czctl` Wi-Fi UI (30 FPS QR scan & profile QR share), `Wi-Fi Recon` |
| **USB Wireless** | USB-A Host / USB-C OTG (`wlan1`) | Patched `realtek-rtl88xxau-dkms` (`88XXau.ko` on Linux 6.18, USB hotplug) + `atheros` / `mediatek` / `realtek` firmware | `Wi-Fi Recon`, `monstart` / `monstop`, `aircrack-ng`, `wifite`, `hcxdumptool`, `kismet`, `bettercap` |
| **Bluetooth 5.0** | `BCM4343A2` HCI UART (`/dev/serial1` -> `ttyAMA0`) | `BCM4343A2.raspberrypi,0-compute-module.hcd`, `pi-bluetooth` (`btuart` / `hciuart.service`) | `bluez` (`AutoEnable=false` at boot), `Bluetooth & BLE`, `BT/USB HID Pad` (BLE HID over GATT) |
| **CSI Camera** | Sony `IMX219` 8 MP (`dtoverlay=imx219`, `camera_auto_detect=0`) | `imx219`, `unicam`, `/dev/dma_heap/vidbuf_cached` (`60-dma-heap.rules`) | SONAME-matched `/opt/rpi-libcamera` (`libcamera.so.0.8` + `ipa_rpi_vc4.so`), `rpicam-{hello,still,jpeg,vid,raw}` (`libcamera-*` aliases), 30 FPS `cz-qr-scan` (`libzbar`), `/dev/fb_lcd` `camera_app` wrapper |
| **Battery & Power** | TI `BQ27220` (`0x55` I2C1) / `ETA6965` + `M5IOE1` (`8 s` hold-up, `GPIO6` IRQ) | `bq27xxx_battery.ko`, `bq27xxx_battery_i2c.ko` (`bq27220_v5.dtbo`), hardened `powerfail_suo.ko` (`150 ms` debounce + synchronous sync & R/O remount), `i2c-dev` | `/sys/class/power_supply/`, `czctl` Battery Info, `cz-hw-status` |
| **IMU + Mag** | Bosch `BMI270` (`0x68` I2C1) + `BMM150` | `bmi270_core.ko`, `bmi270_i2c.ko`, `bmc150_magn.ko`, `bmc150_magn_bmi270.ko`, `bmi270-init-data.fw` | `/sys/bus/iio/devices/iio:device*`, M5 `Compass` |
| **RTC** | Epson `RX8130CE` (`0x32` I2C1) | `rtc-ds1307` (`epson,rx8130`), udev `hwclock --hctosys` at boot | `/dev/rtc0` (`hwclock -r` / `hwclock -w`) |
| **Infrared** | IR TX (`GPIO12`) + IR RX (`GPIO13`) | `gpio-ir-tx` & `gpio-ir` (`/dev/lirc0`, `/dev/lirc1`, group `video`) | `IR Arsenal` (LIRC TX/RX + `~/ir/tv-universal.ir`), `ir-ctl`, M5 `IR Remote` & `IR Chat` |
| **USB OTG + Power Mux** | `dwc2` USB 2.0 OTG + `M5IOE1` (`0x4f` I2C1) | `m5ioe1.ko`, `libcomposite`, `/sys/class/leds/{ext_usb_gpio_fun,ext_5v_out,grove_5v_out,grove_fun}` | `USB Arsenal`, `cz-usb-gadget` / `cz-flipper-gadget`, `cz-badusb`, `umtprd` MTP, `czctl` 5V/mux toggles |
| **14-Pin Cap & Grove** | SPI0 (`CS1` + `GPIO22` `CS2`), UART0 (`/dev/ttyS0`), I2C1, GPIO + PWM | `gpio-forwarder.ko`, `spi0-spidev2-gpio22-overlay.dtbo`, `raspi-utils-dt`, [`pigpio`](https://github.com/joan2937/pigpio) (`pigpiod`) | LoRa `SX1262` + `ATGM336H` GNSS (`gpsd.socket` on `/dev/ttyS0`), `CC1101` Sub-GHz + NFC (`libnfc`, `mfoc`, `mfcuk`) |

---

## Build from Source & Live Deployment

Building follows the [Kali custom Raspberry Pi image](https://www.kali.org/docs/development/custom-raspberry-pi-image/) layout on a Debian, Ubuntu, or Kali host (~15 GB free disk space). APT indices and M5Stack sources are checked against PGP `InRelease` metadata and [`upstream.lock.json`](upstream.lock.json), and every Cortex-A53 binary is checked with `objdump -d` to reject unguarded ARMv8.1+ LSE instructions.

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

### Flash, Pre-Seed SSH Key, or Deploy Live Over SSH

```bash
# Flash directly with root-disk safety checks, and optionally pre-seed an SSH key:
sudo FLASH_DEV=/dev/sdX ./build.sh flash
sudo DEPLOY_SSH_DEV=/dev/sdX DEPLOY_SSH_PUBKEY=~/.ssh/id_ed25519.pub ./build.sh deploy-ssh

# Deploy czctl, Wayland apps, C utilities, OTG tools & camera fix live to a running unit:
./scripts/deploy-live.sh kali@<cardputer-ip>

# Run UI token checks, Rust workspace tests, and standalone C/installer checks:
sh shell/ci/no-raw-colours.sh
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_BUILD_JOBS=2 cargo test --manifest-path shell/Cargo.toml --workspace --features flipctl/device,flipctl/slint,flipctl/remote,flipctl/wayland
CZ_FIXTURE_DIR="$PWD/deck/fixtures" CARGO_PROFILE_TEST_DEBUG=0 cargo test --manifest-path deck/Cargo.toml --workspace --locked
CARGO_PROFILE_TEST_DEBUG=0 cargo test --manifest-path emulation/cz-unleashed/Cargo.toml
./scripts/build-cz-shell.sh
make -C src && make -C src check
make -C installer check
```

### Test a Running Device

You can run [`scripts/test-live-device.py`](scripts/test-live-device.py) from your computer over SSH or on the CardputerZero with `--local`. The script runs 49 tests across six stages. Before exit, it restores temporary configuration files for Web KVM and VNC. It does not change network interfaces, radio states, or files in `/boot/firmware`.

The six stages make sure that each layer of the OS works on hardware:

1. Boot and security: `/etc/cz-release` matches `uname -r`, mounts are read-write, `zram` and APT holds are active, system paths are `0:0`, and `visudo` passes.
2. Hardware drivers: display, `seat1` keypad, battery gauge, `powerfail_suo`, audio, RTC, IMU, IR, and camera nodes exist, and backlight and `M5IOE1` rails are writable.
3. Cortex-A53 binaries: `czctl`, `kali-usb-deck`, `cz-term`, `cz-qr-scan`, `ov`, and `tldr` run without `SIGILL`, `/usr/bin` FHS links match, and `/opt/rpi-libcamera` resolves.
4. Shell and themes: `czctl.service` stays within its memory limit, `flipctl.sock` answers `/status` and `czctl reload`, and seven screens render across three themes.
5. Live UI and Wayland: `:8899` loopback KVM requires PIN login, streams `320x170` frames, steps through menus with softkeys, and runs `System Monitor`.
6. Desktop and OTA: `cz-ota status` reads `/usr/share/czctl/ota-pub.pem`, and `cz-desktop.service` starts Sway, answers `swaymsg`, and stops.

Run the test suite from your host computer or on the CardputerZero:

```bash
./scripts/test-live-device.py kali@<cardputer-ip>          # Full 49-test suite over SSH (~29s)
./scripts/test-live-device.py kali@<cardputer-ip> --fast   # Skip Wayland app and Sway desktop stages (~12s)
./scripts/test-live-device.py --local                      # Run on the CardputerZero
```

If the CardputerZero uses password login without SSH keys, set `CZ_SSH_PASSWORD=<password>` before you run the command.

---

## Repository Layout

- [`build.sh`](build.sh): stage-resumable ARM64 `ext4` image builder, hardware and LSE verifier, SD flasher, and SSH key installer.
- [`installer/`](installer/): CardputerZero Store app (`share_code: KALI`) that installs or dual-boots Kali Cyberdeck Edition from Stock OS with no PC.
- [`shell/`](shell/): Rust and Slint workspace for `czctl` (launcher, `:8899` Web KVM, headless `sway` host, and `cz/` modules) and `kali-usb-deck` (per-app Wayland deck).
- [`deck/`](deck/): handheld diagnostic and hardware GUI suite (`cz-lookglass`, `cz-jack`, `cz-netmap`, `cz-pktlens`, `cz-spiflash`) and shared `cz-kit`, `cz-hub`, and `cz-runner` crates installed under `/usr/share/czctl/apps/`.
- [`emulation/cz-unleashed/`](emulation/cz-unleashed/): pure-Rust Wayland `wl_shm` host wrapper, GitHub Extra firmware installer, hardware bridges, and trimmed `STM32WB55` QEMU overlay for [`Flipper Zero Unleashed`](docs/flipper-zero-unleashed.md).
- [`overlays/`](overlays/): `/etc` rootfs drop-ins (`rootfs/`), boot configuration (`boot/`), sudoers (`etc/`), 15 `.fap.sh` launchers, Sway and GTK3 configuration files, payloads, and systemd units.
- [`src/`](src/): `320x170` C and C++ tools (`cz-term.c`, `cz-qr-scan.cpp`), `libcz_fb_lcd.c` framebuffer shim, and `powerfail_suo.c` power-switch cutoff driver.
- [`scripts/`](scripts/): build, OTA, sync, lint, deploy, and live-test tools (`build-cz-shell.sh`, `build-ota-bundle.sh`, `lint-linux-policy.sh`, `sync-flipctl.py`, `deploy-live.sh`, `test-live-device.py`), plus `/usr/bin/cz-*` helpers.

## Shout-Out

This remix builds on open-source work from several hardware, firmware, and Linux projects. Thank you to the maintainers and contributors behind each project below:

- [Flipper One](https://docs.flipper.net/one) at Flipper Devices ([`flipctl-slint`](https://github.com/flipperdevices/flipctl-slint) and [`flipctl-apps`](https://github.com/flipperdevices/flipctl-apps)): handheld Linux UI tokens, `:8899` Web KVM design, Wayland app hosting model, AppImage catalog, and pixel fonts.
- [Unleashed Firmware](https://github.com/DarkFlippers/unleashed-firmware) and [Flipper Zero Firmware](https://github.com/flipperdevices/flipperzero-firmware): open-source `STM32WB55` firmware and Extra application packages that users download and run inside [`Flipper Zero Unleashed`](docs/flipper-zero-unleashed.md).
- [FlipperZeroEmu](https://github.com/KaraZajac/FlipperZeroEmu) by Kara Zajac and [QEMU](https://www.qemu.org/): `STM32WB55RG` `flipper-zero` machine model, radio and enclave peripherals, and ARM Cortex-M translation engine.
- [M5Stack](https://github.com/m5stack/m5stack-linux-dtoverlays) and the [CardputerZero](https://github.com/CardputerZero) community ([`APPLaunch`](https://github.com/CardputerZero/launcher) and [`pi-gen`](https://github.com/CardputerZero/pi-gen)): board Device Tree overlays, kernel modules, audio configuration, and stock launcher integration.
- [Kali Linux](https://www.kali.org/), [Raspberry Pi](https://github.com/raspberrypi/linux), and [Sway / wlroots](https://swaywm.org/): rolling `arm64` security packages, `BCM2710` Linux kernel, and low-memory Wayland compositor.

## License and Attribution

Each component in this repository and in the built system image ships under its upstream open-source license. Full license files install on the root filesystem under `/usr/share/doc/czctl/` and `/usr/share/doc/cz-unleashed/`. Review the list below for the license of each part:

- Repository source code (`MIT`): scripts, C tools, `shell/`, `overlays/`, and [`emulation/cz-unleashed/`](emulation/cz-unleashed/) use MIT ([`LICENSE`](LICENSE), [`shell/LICENSE`](shell/LICENSE), and [`emulation/cz-unleashed/LICENSE`](emulation/cz-unleashed/LICENSE)). Portions adapt [`flipctl-slint`](https://github.com/flipperdevices/flipctl-slint) (`MIT`).
- Compiled `czctl`, `kali-usb-deck`, and `cz-deck` binaries (`GPL-3.0-only`): prebuilt shell and Deck binaries link Slint statically under the `GPL-3.0-only` license ([`shell/LICENSES/GPL-3.0-only.txt`](shell/LICENSES/GPL-3.0-only.txt) and [`shell/THIRD-PARTY-LICENSES.md`](shell/THIRD-PARTY-LICENSES.md)).
- `Flipper Zero Unleashed` host wrapper (`/usr/lib/cz-unleashed/panel`, `MIT`): runs as a separate pure-Rust executable (`libc` and `libgcc_s` only) over pipes and Unix sockets. Crate and font notices live in [`emulation/cz-unleashed/THIRD-PARTY-LICENSES.md`](emulation/cz-unleashed/THIRD-PARTY-LICENSES.md).
- `Flipper Zero Unleashed` virtual machine (`/usr/lib/cz-unleashed/qemu-system-arm`, `GPL-2.0`): built from [QEMU 11.1.3](https://www.qemu.org/) (`GPL-2.0` and `LGPL-2.1`) and `libfdt` (`BSD-2-Clause`). It integrates `STM32WB55` board sources from [`KaraZajac/FlipperZeroEmu`](https://github.com/KaraZajac/FlipperZeroEmu) (`BSD-3-Clause`, [`FlipperZeroEmu.LICENSE`](emulation/cz-unleashed/qemu-flipper/FlipperZeroEmu.LICENSE)), built by [`build-qemu.sh`](emulation/cz-unleashed/tools/build-qemu.sh). Each GitHub Release hosts the exact `GPL-2.0` corresponding source archives alongside the binary assets.
- Guest Flipper firmware (`GPL-3.0`, not bundled): no Flipper or Unleashed firmware or third-party Sub-GHz keystore ships in this repository, `.img.xz` images, or `cz-ota` bundles. Users download Unleashed directly from [`DarkFlippers/unleashed-firmware`](https://github.com/DarkFlippers/unleashed-firmware) on first launch.
- Pixel and terminal fonts: `HaxrCorp 4090 (FlipCTL)` uses `CC-BY-SA-3.0` (adapted from [HaxrCorp 4089](https://fontstruct.com/fontstructions/show/192981/haxrcorp_4089) by `sahwar` and Flipper Devices, [`shell/third_party/flipctl-fonts/HaxrCorp4090-FlipCTL/LICENSE`](shell/third_party/flipctl-fonts/HaxrCorp4090-FlipCTL/LICENSE)). `Busy9px` and `ProFont` ([`src/fonts/LICENSE-ProFont.txt`](src/fonts/LICENSE-ProFont.txt)) use `MIT`, `Born2bSportyV2` uses `Unlicense`, and `helvb08` uses `X11 / Adobe-DEC` ([`shell/third_party/flipctl-fonts/helvb08-FlipCTL/LICENSE`](shell/third_party/flipctl-fonts/helvb08-FlipCTL/LICENSE)).
- Bundled CLI pager and boot emblem: [`ov`](https://github.com/noborus/ov) ships under `MIT` ([`overlays/rootfs/usr/share/doc/ov/copyright`](overlays/rootfs/usr/share/doc/ov/copyright)), and the Kali Dragon boot splash emblem (`emblem-kali.png`, from `kali-themes`) ships under `GPL-3.0+`.
- System image packages and hardware firmware: built microSD images include packages, kernel modules, and radio firmware from Kali Linux, Debian, Raspberry Pi, and M5Stack. Each package remains under its upstream open-source or vendor redistribution license.

### Trademark Notice

This repository is an independent open-source community project. It is not an official release of OffSec Services Limited, Flipper Devices Inc., M5Stack, or Raspberry Pi Ltd. None of those organizations endorse or sponsor this project.

- `Kali Linux` and `OffSec` are trademarks of OffSec Services Limited.
- `Flipper Zero` and `Flipper One` are trademarks of Flipper Devices Inc.
- `M5Stack`, `Cardputer`, and `CardputerZero` are trademarks of M5Stack (Shenzhen MingZhan Information Technology Co., Ltd.).
- `Raspberry Pi` is a trademark of Raspberry Pi Ltd.
- `Bluetooth` is a registered trademark of Bluetooth SIG, Inc.
- All other product names identify compatible hardware or software and belong to their respective owners.
