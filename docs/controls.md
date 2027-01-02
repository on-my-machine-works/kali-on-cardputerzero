# Controls, Menus and App Stores

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Controls, Menus and App Stores

## Physical Keymap & Gestures

| Keys / Gesture | In `czctl` & Hosted Apps | In Text Inputs & Terminals |
| :--- | :--- | :--- |
| **`4` `5` `6` `7` `8`** | **1:1 bezel-aligned softkeys** (`WiFi`, `Menu`, `Term`, `SysMon`, `Kali` on Idle) | Digits `'4'`-`'8'` (`Fn` + `Ctrl`/`Alt` + `4..8` = `F4..F8` bezel bar, `1`-tap `4..8` in `DECK` and `?HLP`) |
| `F / Z / X / C` (or `W / A / S / D`, `H / J / K / L`, `, / / / ; / .`) | Thumb D-Pad (`Up` / `Left` / `Down` / `Right`). Hold `Up` or `Down` to repeat | Literal characters (`DECK` mode: scroll and 2D pan) |
| `PgUp`, `PgDn`, `Home`, `End` (`Fn + L`, `Fn + M`, `Fn + K`, `Fn + N`) | Move one page in a list, or go to its start or end | `Home` and `End` move the cursor. In a terminal, the program gets the key |
| `Enter / Space` and `Esc / Backspace / Q` | Confirm (`OK`) and step back (`Back`) | `Enter` / `Space` / `Escape` / `Backspace` / `'q'` |
| `Shift` / `Sym` / `Fn` | Full 46-key and 32-symbol `TCA8418` hardware layers | Full punctuation, symbols, `Fn + H` (`?HLP`), and `F1`-`F12` |
| Tap `Tab` | Open live App Switcher across running Wayland apps (`[4] Kill` closes an app) | `Tab` completion |
| `Fn + T` (`Ctrl + Shift + T` on an external keyboard) | N/A | Start a new shell session in `cz-term` |
| `Fn + G` (`Ctrl + Shift + G` on an external keyboard) | N/A | Open the [session picker](terminal.md#sessions) in `cz-term` |
| `Fn + V` (`Ctrl + Shift + V` on an external keyboard) | Open the recent values in `Looking Glass`, `Net Map`, `Packet Lens`, `Mesh`, and `NFC` NDEF prompts | Open the recent values in `cz-term`. `Enter` pastes the selected value |
| `Alt+Tab` | Open the App Switcher, like `Tab` | Hide `cz-term` or the browser and open the App Switcher. Its programs keep running, and its card brings it back |
| `Ctrl+K` (or an app's on-screen keyboard) | Toggle `KBD` mode to type into an app (`Esc` ends it, and the app stays open). Deck text prompts accept typing without it | N/A |
| `Alt` (left Alt on an external keyboard) | Wi-Fi password and Web KVM PIN prompts | Tap to show or hide. Hold to peek. Web KVM viewers can see what you reveal. |
| Hold `Tab` (`1.2s`) | Lock the keypad and turn off the LCD (see [Lock the Device](security.md#lock-the-device)) | N/A |
| Hold `Esc` (`1.6s`, or [your choice](#hold-esc-to-quit)) | Force-close a hung `/dev/fb_lcd` app (`M5 Launcher`, `M5 Store`, `Camera`) and reclaim the LCD | Exit `cz-term`, also from `ov`. `Ctrl/Alt+F10` closes `ov` first |

**Pre-release keyboard.** The pre-release CardputerZero (V0.3) has other symbols on its keys. The device finds this board and changes the `Sym` layer to match. The `Fn` shortcuts in the table stay the same, but `PgUp`, `PgDn`, `Home`, and `End` are on other keys. See [Pre-Release Board](hardware.md#pre-release-board-v03).

**Held keys.** In menus, text fields, and the terminal, software repeat starts after half a second and stops 10 seconds after the initial press. Release and press the key again to continue. This limit also applies to the Web KVM `Screen` page. External keyboards that generate their own repeats can behave differently.

**External keyboards.** On a USB or Bluetooth keyboard, the arrows, `Enter`, and `Esc` also move through the menus and the apps. An app that uses letters, such as the Camera, gets all the keys of the keyboard.

**Network addresses.** The home screen shows the addresses of each network interface. If they do not all fit, a scrollbar shows next to them. Press `Up` or `Down` to scroll, or use `PgUp`, `PgDn`, `Home`, and `End`.

**Background badges.** When something that uses power works in the background, the home screen shows badges under the temperature:

| Badge | What works |
| :--- | :--- |
| `MESH`, `MESH: 3` | The Meshtastic service. The number shows how many messages you have not read in [`Mesh`](radio.md#mesh) |
| `SHARE` | [Hotspot or network sharing](sharing.md) |
| `NFC` | The [`libnfc` bridge](radio.md#libnfc-tools) |
| `MON` | A handshake capture from [`Wardrive`](radio.md#wardrive) |
| `SDR` | A radio server (`rtl_tcp`) on port `1234` |
| `VNC`, `DESK` | [Remote VNC](security.md#vnc-password), or the [Kali Desktop](desktop.md) without it |

**Screen in live views.** `LCD Timeout` does not turn off the screen while you watch a live view in `LoRa Inspector`, `Sub-GHz Scout`, `Radio SDR`, `NFC`, `Wardrive`, or `Packet Lens`. When you stop the view or leave the app, the full time starts again. To turn off the screen at once, hold `Tab`.

If the panel asks for your login password, press `Enter` to approve or `Esc` to cancel. Tap `Alt` to show or hide the password, or hold it to peek. For remote approval, use [Web KVM over HTTPS](web-kvm.md#https-and-sudo).

## Built-In Menus, Terminals & App Stores

- **Kali Arsenal (`[8]` from Idle)**: see [Field Tools and Sessions](field-tools.md) and [Radio SDR and Cap Apps](radio.md).
  - **`Recon & Mapping`**: `Looking Glass`, `Net Map` (live ARP neighbors, `Quick` scan, and subnet diff), `Jack Profiler`, and `Field Camera`.
  - **`Packets & Tunnels`**: `Packet Lens` (conversation stats, `Raw` packet view, and `.pcapng` capture) and `Tunnel / VPN` (see [Proxy, Tunnel and VPN](tunnel.md)).
  - **`Wireless & RF`**: `Bluetooth & BLE`, `IR Arsenal`, `Radio SDR` (experimental), and **`Cap Expansion`** (`NFC`, `Sub-GHz Scout`, `GNSS & Time`, `Mesh`, `Wardrive` with `Channels` view and WiGLE/GPX recording, and `LoRa Inspector`).
  - **`USB & Hardware`**: `USB Arsenal` (USB Ethernet, BadUSB payloads, `.iso` images, and host proxy; `cz-badusb` also runs in a terminal), `BT/USB HID Pad`, `SPI Flash`, and `Probe Bench`.
  - **`CLI Toolsets`**: `Engagement Session`, [`QR Ferry`](camera.md#qr-ferry), `Kali QuickMenu` (`cz-kali-menu`), and `Kali Packages` (`cz-kali-pkgs`).
  - **[`Flipper Zero Unleashed`](flipper-zero-unleashed.md)**.
- **Terminal (`[6] Term` from Idle, or `Menu -> Apps -> System -> Terminal`)**:
  - Opens `cz-term` with the `ov` pager. See [Terminal, Sessions and Web Browser](terminal.md). The ProFont glyphs come from [`u8g2`](https://github.com/olikraus/u8g2), at `53x14`, `45x11`, `53x15`, or `80x24` characters.
- **Kali Desktop (`Menu -> Kali Desktop`)**:
  - **`Input (Kbd + Mouse)`** types and moves the desktop mouse with the Cardputer keyboard.
  - **`Remote VNC (:5900)`** opens the desktop over `USB` or `LAN`.
  - **[`VNC Password`](security.md#vnc-password)** lets you show, change, or generate the password for VNC viewers, and require encryption.
  - Other rows show the desktop info, launch apps, and change the workspace, layout, resolution, and **`Audio Output`** (speaker or HDMI).
- **Apps (`Menu -> Apps`)**:
  - Shows Kali, M5, and Deck catalog apps together in category folders. To add or remove apps, use [`App Manager`](#how-to-use-app-manager--the-two-app-stores).
- **Network (`Menu -> Network`)**:
  - **`Wi-Fi`**: scan networks, join with a QR code, or edit profile addresses. For a network that does not show its name, use `Connect to Hidden Network`.
  - **`Links & Radios`**: `Airplane mode`, `Ethernet / OTG` (`lan0`, USB adapters, and the USB-C `usb0` link; open a port to change its [addresses](usb-and-wireless.md#wireless-monitor-mode--kali-toolsets)), `Bluetooth`, `5G Modem` (when attached), `USB OTG Gadget`, and `Routing info` (live links, tunnel state, and ARP neighbors).
  - **`Net Sharing`**: `Mode`, `Uplink`, and `Sharing info` (see [Hotspot and Network Sharing](sharing.md)).
  - **`Tunnel / VPN`**: VPN and proxy scenes (see [Proxy, Tunnel and VPN](tunnel.md)).
  - **`Web KVM`**: mode, PIN, and HTTPS controls for `:8899` (see [Web KVM in a Browser](web-kvm.md)).
  - **`Stealth mode`**: `OFF`, `Stealth`, or `Passive`. Press **OK** to open the list, and **OK** again to use the selected mode. `Esc` or `4` closes the list and changes nothing (see [Stealth, Passive and Web KVM](security.md#stealth-passive-and-web-kvm)).
- **Cardputer HW (`Menu -> Cardputer HW`)**:
  - Screen and sound: `Audio Volume`, `LCD Backlight`, `LCD Timeout`, and `HDMI Desktop`.
  - Power rails and ports: `EXT 5V Rail`, `Grove 5V Out`, `Grove Pin Mode` (`UART` or `I2C`), `USB OTG Gadget`, `14P USB Mux`, and `14P Cap UART`. For the settings that a Cap needs, see [14-Pin Header and Caps](hardware.md#14-pin-header-and-caps).
- **Web Browser (`Menu -> Web Browser`)**:
  - Opens [Chawan](terminal.md#pictures-wide-characters-and-the-web-browser) at the `Start Page` or the `Bookmarks`, and selects the `Search Engine`. `Browser Help` opens the help page of Chawan, and `Browser Settings` opens its settings file. If Chawan is not installed, the menu shows `Install Browser`.
- **Camera (`Menu -> Camera`)**:
  - Takes inspection photos with tags, barcodes, and voice memos (see [Field Camera](camera.md#field-camera)).
- **QR Scanner (`Menu -> QR Scanner`)**:
  - Scans text, Wi-Fi, WireGuard, and SSH key codes with the camera (see [QR Scanner](camera.md#qr-scanner)).
- **QR Ferry (`Menu -> QR Ferry`)**:
  - Shows a small file as QR codes for a phone to read (see [QR Ferry](camera.md#qr-ferry)). It is also in `Kali Arsenal -> CLI Toolsets`.
- **Engagement Session (`Menu -> Engagement Session`)**:
  - Keeps the commands and files of one job in one folder, with a report (see [Engagement Sessions](field-tools.md#engagement-sessions)). It is also in `Kali Arsenal -> CLI Toolsets`.
- **Settings (`Menu -> Settings`)**:
  - **`Display & Sound`**: `LCD Backlight`, `LCD Timeout`, `Audio Volume`, [`Speaker`](#speaker), `UI Theme` (`Kali Dark`, `OG Flipper`, `Flipper Mono`, `Catppuccin Mocha`), and `App Scaling` (`Reflow`, `Fit`, `Center` for `256x144` catalog apps).
  - **`Input & Editor`**: `Ext. Kbd Layout` (the layout of a USB keyboard), [`Hold Esc to Quit`](#hold-esc-to-quit), and [`Text Editor`](#text-editor-and-extra-packages).
  - **`Apps & Updates`**: `App Manager`, [`Extra Packages`](#text-editor-and-extra-packages), and [`Update Kali CZ`](updates.md).
  - **`Security`**: `Device Lock`, `Login & Access`, `Network & USB`, [`Encrypted Storage`](vault.md), and `Hardening` (see [Lock the Device](security.md#lock-the-device)).
  - **`System`**: `System info` (with `[5] Revisions`), `Battery info`, `Disk info`, [`Date & Time`](#date-and-time), `Help` (these pages, in Chawan), and `About` (version, licenses, and credits).
  - **`Power`**: `Temperature` (`C` or `F`), `Power Flow` (`W` or `mA` on the home screen), `Low Battery Warning` (`OFF`, or a level from `5%` to `20%`), `Lock Screen`, `Reboot`, and `Shutdown`. On a Dual-Boot card, `Reboot to Original OS` asks for confirmation, and then restarts the device into the system that was there before Kali.
- **M5 Launcher (`Menu -> M5 Launcher`)**:
  - Opens the stock M5 `APPLaunch` carousel (`STORE`, `ZClaw`, built-in M5 apps, and community `.deb` apps). It uses no CPU or battery until you open it.
  - To go back to Kali, pick the **`Kali Cyberdeck`** card, or [hold **`Esc`**](#hold-esc-to-quit). You can also switch from a terminal:
  ```bash
  sudo cz-ui-mode czctl       # Return to Kali Cyberdeck Shell (always the default boot screen)
  sudo cz-ui-mode applaunch   # Open a temporary M5 Launcher session from SSH or terminal
  cz-ui-mode status           # Show which screen is active, the Stealth mode, and Web KVM status
  ```
  - To update the launcher and the M5 apps, open the launcher and go to `Settings -> System -> Software`. After a launcher update, close the launcher and open it again to use the new version.
  - The launcher shares the `LCD Timeout` setting and shows it as `Settings -> Screen -> DarkTime`. It has no `2m` or `10m`, so it uses `1m` or `5m` for them. If you change the time in the launcher, `LCD Timeout` changes too.
  - The launcher also uses the `LCD Backlight` level. If you change the brightness in the launcher, `LCD Backlight` changes too.

<table>
  <tr>
    <td width="50%" align="center">
      <img src="media/screen-settings.png" width="380" alt="Settings menu showing six categories on one screen" /><br />
      <sub><b><code>Settings</code></b>: six categories fit on one screen without scrolling</sub>
    </td>
    <td width="50%" align="center">
      <img src="media/screen-disk-info.png" width="380" alt="Disk info page showing microSD size, Kali Root, Boot, and Dual-Boot Original OS partitions" /><br />
      <sub><b><code>Disk info</code></b>: microSD capacity plus <code>Kali Root</code>, <code>Boot</code>, and Dual-Boot <code>Original OS</code> partitions</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="media/screen-cz-help.png" width="380" alt="Documentation rendered inside Chawan through cgi-bin:cz-help" /><br />
      <sub><b><code>Help</code> (<code>cgi-bin:cz-help</code>)</b>: repository Markdown documentation rendered in Chawan</sub>
    </td>
    <td width="50%" align="center">
      <img src="media/screen-about.png" width="380" alt="About page showing version, commit, and licenses" /><br />
      <sub><b><code>About</code></b>: build version, commit, and licenses</sub>
    </td>
  </tr>
</table>

## Date and Time

The status bar shows the time in the center. When the icons need that space, the clock is hidden. To change it, open `Settings -> System -> Date & Time`:

- **`Show Clock`**: shows or hides the clock in the status bar. The terminal and the desktop have their own clocks, and always show them.
- **`Time Zone`**: `UTC` until you change it. Select a region, then a city. In the list of cities, Left and Right go to the previous or next letter, and `Esc` goes back to the regions.
- **`Time Format`**: `24h` or `12h`, for all clocks.
- **`Automatic Time`**: sets the clock from the internet (NTP). It is on by default. In [`Passive`](security.md#what-passive-locks), it shows `Paused (Passive)`, and the hardware clock keeps the time.
- **`Set Date & Time`**: sets the clock by hand. Each number has its own field, and the day of the week follows the date. Type the numbers one after the other, or select a field with `Left` and `Right` and change it with `Up` and `Down`. With `12h`, press `A` or `P` in the last field. When you change only the date, the time goes on without a break. When you change the hour or the minute, the seconds stop at `00`, and you can set them too. The clock starts from the time on the screen at the moment you press `Enter`. If `Automatic Time` is on, the device asks you to turn it off first.

Without internet, you can also [set the clock from GPS](radio.md#gnss--time).

## Hold Esc to Quit

Hold `Esc` to leave the terminal, or to close the `M5 Launcher`, the `M5 Store`, a connected [`BT/USB HID Pad`](field-tools.md#btusb-hid-pad), or an app that does not respond. **`Hold Esc to Quit`** (`Settings -> Input & Editor`) sets how long: `1.0s`, `1.6s` (the default), `2.2s`, or `2.8s`.

- A shorter press goes to the program, as usual.
- Your shells keep running when you leave the terminal. An app that you close this way stops, so save your work first.
- The longest time is `2.8s` because the M5 Launcher uses a hold of 3 seconds to go to its own home screen.

## Speaker

**`Speaker`** (`Settings -> Display & Sound`) allows or blocks built-in speaker playback across all apps. It is `ON` until you change it, and it stays as you set it after a restart.

- The speaker amplifier stays off when idle, turns on only while audio plays on the speaker, and turns off again as soon as playback stops.
- Headphones in the 3.5 mm jack always win over the speaker. Removing headphones during playback stops the sound and keeps the speaker off.
- [Voice memos](camera.md#tags-and-voice-memos) and [`Radio SDR`](radio.md) never play on the speaker in `Stealth` or `Passive`, also when the setting is `ON`.
- To make all sound quiet, also in headphones, mute `Audio Volume` with `OK`.

## Settings After a Restart

The device keeps your settings after a restart, and also after you flip the power switch off. These items go back to their default state:

- **Power rails and pins**: `EXT 5V Rail` and `Grove 5V Out` are off. `Grove Pin Mode` is `UART`, and `14P USB Mux` is `GPIO`.
- **`USB OTG Gadget`** is off. To use the Web KVM or VNC over USB-C, turn it on again.
- **[Net Sharing](sharing.md)** is off. If the profile of a tunneled `Uplink` is on the disk, the device keeps that `Uplink`.
- **[`Tunnel / VPN`](tunnel.md)** is off, and the profiles in RAM are gone.
- **[Encrypted storage](vault.md)** is locked.

## Text Editor and Extra Packages

**`Text Editor`** (`Settings -> Input & Editor`) selects the editor that terminal programs open, such as `sudoedit`. Choose `vim` (the default), `nano`, `Neovim`, `micro`, or `Helix`. If the editor is not installed, the menu shows its size and installs it. The choice is in `~/.selected_editor`, the file that `select-editor` writes. New shells set `EDITOR` and `VISUAL` from it, unless you set them yourself.

Install optional software from **`Settings -> Apps & Updates -> Extra Packages`**.

- **Reading**: `Web Browser` (Chawan), `Man Pages`, and `tldr Pages`.
- **Development**: `Git`, `Build Tools` (`gcc` and `make`), `Search Tools` (`rg`, `fdfind`, and `batcat`), and `Python Dev` (`pip` and `venv`).
- **Network**: `sing-box`, `Ligolo-ng`, `Tailscale`, and `Tor`.
- **Radio**: `Meshtastic Daemon`, the service for [`Mesh`](radio.md#mesh). It runs `sudo cz-cap setup meshtastic`.
- **NFC**: `NFC Freefare Tools` (`libfreefare-bin`), commands for MIFARE Ultralight and DESFire cards. They use the Cap through the [`libnfc` bridge](radio.md#libnfc-tools).
- **More menus**: `Text Editors` opens the `Text Editor` menu, and `Kali Packages` opens the [Kali tool sets](usb-and-wireless.md#wireless-monitor-mode--kali-toolsets).

Each row shows `Installed` or the estimated disk space required. Select a row to install it. To remove a package, use `sudo apt remove`. Both menus install in a terminal and need a network connection.

## How to Use `App Manager` & the Two App Stores

All installed apps appear in **`Menu -> Apps`**, in category folders (`Media`, `Network`, `SDR`, `System`, `Tools`, `USB`, `Wireless`, `Games`). A badge shows the type of the app: `fap` (Deck / catalog bundle), `m5` (M5), or `py` and `sh` (scripts).

To install new apps or remove ones you no longer want, open **`Menu -> Settings -> Apps & Updates -> App Manager`**:

- **Install M5 CardputerZero apps (`[6] M5 Store`)**:
  1. Press physical key **`6`** (**`M5 Store`**) to open the CardputerZero AppStore right on the screen.
  2. Browse or search, install any M5 app, and exit back to `App Manager` (`Esc` from the store's main screen, or [hold `Esc`](#hold-esc-to-quit)).
  3. Newly installed M5 apps show up right away in `App Manager` and inside **`Menu -> Apps`** under their matching category folder.
- **Install Deck catalog apps (`[7] Catalog`)**:
  1. Press physical key **`7`** (**`Catalog`**) to switch to the [`flipperdevices/flipctl-apps`](https://github.com/flipperdevices/flipctl-apps) catalogue (press **`7`** / **`Installed`** anytime to switch back).
  2. Highlight an app and press **`Enter`** (or **`8`** / **`Install`**) to download it into `~/Apps`. Some upstream catalog apps need dedicated hardware not present on CardputerZero, and they tell you before they start.
- **Check size, run, or uninstall an app (`[8] View` or `Enter`)**:
  1. On the **`Installed`** list in `App Manager`, highlight an app and press **`Enter`** (or **`8`** / **`View`**) to see its type, location, and disk space used.
  2. Press **`7`** (**`Run`**) to launch it, or **`8`** (**`Uninstall`**) to remove it. Preinstalled system apps do not show `Uninstall`.
  3. You can also manage apps from a computer, and install apps from both stores, in the [App Deck](web-kvm.md#app-deck) of the Web KVM.
