# Controls, Menus and App Stores

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Controls, Menus and App Stores

## Physical Keymap & Gestures

| Keys / Gesture | In `czctl` & Hosted Apps | In Text Inputs & Terminals |
| :--- | :--- | :--- |
| **`4` `5` `6` `7` `8`** | **1:1 bezel-aligned softkeys** (`WiFi`, `Menu`, `Term`, `SysMon`, `Kali` on Idle) | Digits `'4'`-`'8'` (`Fn` + `Ctrl`/`Opt` + `4..8` = `F4..F8` bezel bar, `1`-tap `4..8` in `DECK` and `?HLP`) |
| `F / Z / X / C` (or `W / A / S / D`, `H / J / K / L`, `, / / / ; / .`) | Thumb D-Pad (`Up` / `Left` / `Down` / `Right`). Hold `Up` or `Down` to repeat | Literal characters (`DECK` mode: scroll and 2D pan) |
| `Enter / Space` and `Esc / Backspace / Q` | Confirm (`OK`) and step back (`Back`) | `Enter` / `Space` / `Escape` / `Backspace` / `'q'` |
| `Shift` / `Sym` / `Fn` | Full 46-key and 32-symbol `TCA8418` hardware layers | Full punctuation, symbols, `Fn + H` (`?HLP`), and `F1`-`F12` |
| Tap `Tab` | Open live App Switcher across running Wayland apps (`[4] Kill` closes an app) | `Tab` completion |
| `Fn + V` (`Ctrl + Shift + V` on an external keyboard) | Open the recent values in `Looking Glass` and `Net Map` | Open the recent values in `cz-term`. `Enter` pastes the selected value |
| `Opt+Tab` | Open the App Switcher, like `Tab` | Hide `cz-term` or the browser and open the App Switcher. Its programs keep running, and its card brings it back |
| `Ctrl+K` (or Flipper on-screen keyboard) | Flipper text prompts accept physical typing automatically, and `Ctrl+K` toggles `KBD` mode (`Esc` exits) | N/A |
| `Alt` (left Alt on an external keyboard) | Wi-Fi password and Web KVM PIN prompts | Tap to show or hide. Hold to peek. Web KVM viewers can see what you reveal. |
| Hold `Tab` (`1.2s`) | Lock keypad and turn off LCD PWM backlight. `Settings -> Security -> Device Lock` can ask for your login password to unlock (see [Lock the Device](security.md#lock-the-device)) | N/A |
| Hold `Esc` (`2.8s`) | Force-close a hung `/dev/fb_lcd` app (`M5 Launcher`, `M5 Store`, `Camera`) and reclaim the LCD | Exit `cz-term`, also from `ov`. `Ctrl/Opt+F10` closes `ov` first |

If the panel asks for your login password, press `Enter` to approve or `Esc` to cancel. Tap `Alt` to show or hide the password, or hold it to peek. For remote approval, use [Web KVM over HTTPS](web-kvm.md#https-and-sudo).

## Built-In Menus, Terminals & App Stores

- **Kali Arsenal (`[8]` from Idle)**:
  - Six rows fit on one screen without scrolling:
    - **`Recon & Mapping`**: `Looking Glass`, `Net Map`, `Jack Profiler`, `Net Matrix`, and `LAN Recon`.
    - **`Packets & Tunnels`**: `Packet Lens`, `Packet Capture`, and `Tunnel / VPN` (see [Proxy, Tunnel and VPN](tunnel.md)).
    - **`Wireless & RF`**: `Wi-Fi Recon`, `Bluetooth & BLE`, and `IR Arsenal`.
    - **`USB & Hardware`**: `USB Arsenal`, `BT/USB HID Pad`, `SPI Flash`, and `BadUSB & ISOs` (`cz-badusb --menu`).
    - **`CLI Toolsets`**: `Kali QuickMenu` (`cz-kali-menu`) and `Kali Packages` (`cz-kali-pkgs`).
    - **[`Flipper Zero Unleashed`](flipper-zero-unleashed.md)**: direct entry at the bottom of the list.
  - **Terminal & Pagers**: press `[6] Term` on Idle or open `Menu -> Apps -> System -> Terminal` for `cz-term` (ProFont `53x14`, `45x11`, `53x15`, and `80x24` from [`u8g2`](https://github.com/olikraus/u8g2) BDF glyphs), [`ov`](https://github.com/noborus/ov) (`cz-ov`), and [`tealdeer`](https://github.com/tealdeer-rs/tealdeer) (`tldr` examples, from `Extra Packages`).
- **Kali Desktop (`Menu -> Kali Desktop`)**:
  - Control your HDMI or VNC desktop right from the 1.9" screen: enter **`Input (Kbd + Mouse)`** to type and move the desktop mouse with the Cardputer keyboard, check **`Desktop info`**, switch workspaces/layouts/resolution, switch **`Audio Output`** between the speaker and HDMI, launch apps, or enable **`Remote VNC (:5900)`** (`USB` or `LAN`).
- **Unified `Apps` (`Menu -> Apps`) & `App Manager` (`Settings -> Apps & Updates -> App Manager`)**:
  - **`Menu -> Apps`**: sorts built-in Kali Wayland apps, official and Store-installed [CardputerZero](https://github.com/CardputerZero) M5 apps (`Camera`, `Recorder`, `Files`, `Calculator`, `Compass`, `ZClaw`, `IR Remote`, `IR Chat`, `LoRa`, `GPS`, `NFC`, `SubG Chat`), and Flipper apps into shared category folders (`Media`, `Network`, `System`, `Tools`, `USB`, `Wireless`, `Games`).
  - **`Settings -> Apps & Updates -> App Manager`**: single place to check app sizes, uninstall apps you added, open **`[6] M5 Store`**, or browse **`[7] Flipper`** apps.
- **Network (`Menu -> Network`)**:
  - Six rows fit on one screen without scrolling:
    - **`Wi-Fi`**: scan networks, join with a QR code, or edit profile addresses.
    - **`Links & Radios`**: `Airplane mode`, `Ethernet / OTG` (the built-in `lan0` port, USB adapters, and the USB-C `usb0` link), `Bluetooth`, `5G Modem` (when attached), `USB OTG Gadget`, and `Routing info`.
    - **`Net Sharing`**: `Mode`, `Uplink`, and `Sharing info` (see [Hotspot and Network Sharing](sharing.md)).
    - **`Tunnel / VPN`**: six-row VPN and proxy scene controller (see [Proxy, Tunnel and VPN](tunnel.md)).
    - **`Web KVM`**: mode, PIN, and HTTPS controls for `:8899` (see [Stealth Mode and Web KVM](security.md#stealth-mode-and-web-kvm)).
    - **`Stealth mode`**: direct toggle at the bottom of the screen.
- **Cardputer HW (`Menu -> Cardputer HW`)**:
  - Dedicated strictly to hardware controls and power rails: `Audio Volume`, `LCD Backlight`, `LCD Timeout` (synced with `~/.config/cardputerzero/config.json`), `USB OTG Gadget`, `HDMI Desktop`, `EXT 5V Rail`, `Grove 5V Out`, `Grove Pin Mode` (`UART` or `I2C`), `USB-C OTG Mux`, and `14P Cap UART` (`cz-cap-uart on|off|status` to switch `/dev/ttyS0` between 14-pin serial Cap mode and 150 MHz idle battery-save mode). For the settings that a Cap needs, see [14-Pin Header and Caps](hardware.md#14-pin-header-and-caps).
- **Web Browser (`Menu -> Web Browser`)**:
  - Opens [Chawan](terminal.md#pictures-wide-characters-and-the-web-browser), the text web browser, at the `Start Page` or the `Bookmarks`. `Search Engine` cycles `DuckDuckGo`, `Bing`, `Brave`, and `Marginalia`. You can also open `Browser Help` and `Browser Settings`. If Chawan is not installed, the menu shows `Install Browser`.
- **QR Scanner (`Menu -> QR Scanner`)**:
  - Scans text, Wi-Fi, WireGuard, and SSH key codes with the camera (see [QR Scanner](#qr-scanner)).
- Settings (`Menu -> Settings`):
  - Six categories fit on one screen without scrolling:
    - **`Display & Sound`**: `LCD Backlight`, `LCD Timeout`, `Audio Volume`, `UI Theme` (`Kali Dark`, `OG Flipper`, `Flipper Mono`, `Catppuccin Mocha`), and `App Scaling` (`Reflow`, `Fit`, `Center` for `256x144` Flipper apps).
    - **`Input & Editor`**: `Ext. Kbd Layout` (the layout of a USB keyboard) and `Text Editor`.
    - **`Apps & Updates`**: `App Manager`, `Extra Packages`, and `Update Kali CZ`.
    - **`Security`**: `Device Lock`, `Login & Access`, `Network & USB`, and `Hardening` (see [Lock the Device](security.md#lock-the-device)).
    - **`System Info`**: `System info` (with `[5] Revisions`), `Battery info`, `Disk info` (microSD capacity plus `Kali Root`, `Boot`, and Dual-Boot `Stock OS` partitions), `Help` (renders the build's raw GitHub Markdown documentation in Chawan via `cgi-bin:cz-help`), and `About` (build version, commit, licenses, and upstream credits).
    - **`Power`**: `Low Battery Warning` (pick the level from a list: `OFF`, `5%`, `10%`, `15%`, or `20%`; the default is `15%`), `Lock Screen`, `Reboot`, and `Shutdown`.
  - `Text Editor` (`Settings -> Input & Editor -> Text Editor`) selects the editor that terminal programs open, such as `Browser Settings` and `sudoedit`. The list shows `vim` (the default), `nano`, `Neovim`, `micro`, and `Helix`, and marks the one in use. Select an installed editor to use it. Select one that is not installed to see its size and install it. The install runs in a terminal and needs a network connection. The choice is in `~/.selected_editor`, the same file that Debian's `select-editor` writes. New shells also set `EDITOR` and `VISUAL` from it, unless you set them yourself.
  - `Extra Packages` (`Settings -> Apps & Updates -> Extra Packages`) lists software that the system does not need: `Web Browser` (Chawan), `Man Pages` (`man`), `tldr Pages`, `Git`, `Build Tools` (`gcc` and `make`), `Search Tools` (`rg`, `fdfind`, and `batcat`), `Python Dev` (`pip` and `venv`), `sing-box`, `Ligolo-ng`, `Tailscale`, and `Tor`. Each row shows `Installed` or about how much disk it takes. Select a row that is not installed to install it. The install runs in a terminal and needs a network connection. The list also opens `Text Editors` and `Kali Packages`. To remove a package, use `sudo apt remove`.
- Try M5 Apps with the Stock M5 Launcher (`Menu -> M5 Launcher`):
  - Opens the unmodified M5 `APPLaunch` carousel (`STORE`, `ZClaw`, built-in M5 apps, and community `.deb` apps) only when you ask for it, so it uses zero CPU or battery while you are in Kali.
  - Pick the **`Kali Cyberdeck`** card inside M5 Launcher (or hold **`Esc`** for `2.8s`) to close it and jump right back to Kali:
  ```bash
  sudo cz-ui-mode czctl       # Return to Kali Cyberdeck Shell (always the default boot screen)
  sudo cz-ui-mode applaunch   # Open a temporary M5 Launcher session from SSH or terminal
  cz-ui-mode status           # Show which screen is active, Stealth Mode, and Web KVM status
  ```

<table>
  <tr>
    <td width="50%" align="center">
      <img src="media/screen-settings.png" width="380" alt="Settings menu showing six categories on one screen" /><br />
      <sub><b><code>Settings</code></b>: six categories fit on one screen without scrolling</sub>
    </td>
    <td width="50%" align="center">
      <img src="media/screen-disk-info.png" width="380" alt="Disk info page showing microSD size, Kali Root, Boot, and Dual-Boot Stock OS partitions" /><br />
      <sub><b><code>Disk info</code></b>: microSD capacity plus <code>Kali Root</code>, <code>Boot</code>, and Dual-Boot <code>Stock OS</code> partitions</sub>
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

## QR Scanner

`QR Scanner` scans a code with the camera and uses its content.

1. Open `Menu -> QR Scanner`.
2. Hold the camera about 40–50 cm from the code. Keep the full white border in view.
3. If the code looks small, press **[6] Zoom** for 2×.

The result depends on the content of the code:

- **Text or a URL**: The device adds it to the recent values. To paste it, press `Fn + V` in the terminal, `Looking Glass`, or `Net Map`. If the desktop is on, the device also copies it to the desktop clipboard. Text with more than one line goes only to the desktop clipboard, so the desktop must be on.
- **Wi-Fi**: The device joins the network.
- **WireGuard profile**: The device imports the profile. `Profile Storage` in `Tunnel / VPN` selects RAM or the disk.
- **SSH public key** (`ssh-ed25519` or `ssh-rsa`): The device shows the SHA256 fingerprint. Compare it with the fingerprint on your computer. If they are the same, press **`Allow`** and type the login password. Then this key can log in over SSH.
- **Private keys and URLs with credentials**, for example `otpauth://` or `vless://`: The device does not save or copy them.

Codes on monitors, phones, and paper scan well. A dense code on the screen of another CardputerZero is too small for the camera. Send that data over the network or a cable. For the scan modes and the code formats, see [Hardware Support](hardware.md#qr-scanner).

## How to Use `App Manager` & the Two App Stores

All installed apps appear together in **`Menu -> Apps`**, sorted into category folders (`Media`, `Network`, `System`, `Tools`, `USB`, `Wireless`, `Games`). Both this list and **App Manager → Installed** show a badge on the right for bundles named `*.fap.AppImage` (`f1`), M5 apps (`m5`), and scripts with a runtime (`py`, `sh`).

To install new apps or remove ones you no longer want, open **`Menu -> Settings -> Apps & Updates -> App Manager`**:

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
  3. *(Optional)* When Web KVM (`:8899`) is turned on, you can also open the [App Deck](web-kvm.md#app-deck) at `http://10.55.0.1:8899/apps` in your browser to view, run, install, or uninstall apps from a computer.
