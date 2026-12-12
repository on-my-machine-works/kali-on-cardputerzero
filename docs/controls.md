# Controls, Menus and App Stores

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Controls, Menus and App Stores

## Physical Keymap & Gestures

| Keys / Gesture | In `czctl` & Hosted Apps | In Text Inputs & Terminals |
| :--- | :--- | :--- |
| **`4` `5` `6` `7` `8`** | **1:1 bezel-aligned softkeys** (`WiFi`, `Menu`, `Term`, `SysMon`, `Kali` on Idle) | Digits `'4'`-`'8'` (`Fn` + `Ctrl`/`Opt` + `4..8` = `F4..F8` bezel bar, `1`-tap `4..8` in `DECK` and `?HLP`) |
| `F / Z / X / C` (or `W / A / S / D`, `H / J / K / L`, `, / / / ; / .`) | Thumb D-Pad (`Up` / `Left` / `Down` / `Right`) with hold repeat | Literal characters (`DECK` mode: scroll and 2D pan) |
| `Enter / Space` and `Esc / Backspace / Q` | Confirm (`OK`) and step back (`Back`) | `Enter` / `Space` / `Escape` / `Backspace` / `'q'` |
| `Shift` / `Sym` / `Fn` | Full 46-key and 32-symbol `TCA8418` hardware layers | Full punctuation, symbols, `Fn + H` (`?HLP`), and `F1`-`F12` |
| Tap `Tab` | Open live App Switcher across running Wayland apps (`[4] Kill` closes an app) | `Tab` completion |
| `Opt+Tab` | Open the App Switcher, like `Tab` | Hide `cz-term` or the browser and open the App Switcher. Its programs keep running, and its card brings it back |
| `Ctrl+K` (or Flipper on-screen keyboard) | Flipper text prompts accept physical typing automatically, and `Ctrl+K` toggles `KBD` mode (`Esc` exits) | N/A |
| Hold `Tab` (`1.2s`) | Lock keypad and turn off LCD PWM backlight | N/A |
| Hold `Esc` (`2.8s`) | Force-close a hung `/dev/fb_lcd` app (`M5 Launcher`, `M5 Store`, `Camera`) and reclaim the LCD | Hold `Esc` `1.2s` or `Ctrl/Opt+F10` closes `ov` overlay or exits `cz-term` |

## Built-In Menus, Terminals & App Stores

- **Kali Arsenal (`[8]` from Idle)**:
  - Hosted Wayland Deck (`cz-deck`, `kali-usb-deck`, and `cz-unleashed`): `Looking Glass`, `Jack Profiler`, `Net Map`, `Packet Lens`, `SPI Flash`, `USB Arsenal`, `Wi-Fi Recon`, `Bluetooth & BLE`, `IR Arsenal`, `Net Matrix`, `LAN Recon`, `Packet Capture`, `System Monitor`, and [`Flipper Zero Unleashed`](flipper-zero-unleashed.md). `Menu -> Apps -> USB` also includes `BT/USB HID Pad`.
  - **Terminals & TUIs**: `Terminal (Zsh)` (`cz-term` ProFont `53x14`, `45x11`, `53x15`, and `80x24` from [`u8g2`](https://github.com/olikraus/u8g2) BDF glyphs), [`ov`](https://github.com/noborus/ov) (`cz-ov`), [`tealdeer`](https://github.com/tealdeer-rs/tealdeer) (`tldr` examples, from `Extra Packages`), `Kali QuickMenu` (`cz-kali-menu`), `BadUSB & ISOs` (`cz-badusb --menu`), and `Kali Packages` (`cz-kali-pkgs`).
- **Kali Desktop (`Menu -> Kali Desktop`)**:
  - Control your HDMI or VNC desktop right from the 1.9" screen: enter **`Input (Kbd + Mouse)`** to type and move the desktop mouse with the Cardputer keyboard, check **`Desktop info`**, switch workspaces/layouts/resolution, switch **`Audio Output`** between the speaker and HDMI, launch apps, or enable **`Remote VNC (:5900)`** (`USB` or `LAN`).
- **Unified `Apps` (`Menu -> Apps`) & `App Manager` (`Settings -> App Manager`)**:
  - **`Menu -> Apps`**: sorts built-in Kali Wayland apps, official and Store-installed [CardputerZero](https://github.com/CardputerZero) M5 apps (`Camera`, `Recorder`, `Files`, `Calculator`, `Compass`, `ZClaw`, `IR Remote`, `IR Chat`, `LoRa`, `GPS`, `NFC`, `SubG Chat`), and Flipper apps into shared category folders (`Media`, `Network`, `System`, `Tools`, `USB`, `Wireless`, `Games`).
  - **`Settings -> App Manager`**: single place to check app sizes, uninstall apps you added, open **`[6] M5 Store`**, or browse **`[7] Flipper`** apps.
- **Network (`Menu -> Network`)**:
  - `Stealth mode` and `Web KVM (:8899)` (see [Stealth Mode and Web KVM Security](security.md)), `Airplane mode`, `Wi-Fi`, `Bluetooth`, `Ethernet / OTG` (the built-in `lan0` port, USB adapters, and the USB-C `usb0` link), `Net Sharing` and `Sharing info` (see [Hotspot and Network Sharing](sharing.md)), `Routing info`, and `USB OTG Gadget`.
- **Cardputer HW (`Menu -> Cardputer HW`)**:
  - Dedicated strictly to hardware controls and power rails: `Audio Volume`, `LCD Backlight`, `LCD Timeout` (synced with `~/.config/cardputerzero/config.json`), `USB OTG Gadget`, `HDMI Desktop`, `EXT 5V Rail`, `Grove 5V Out`, `Grove Pin Mode` (`UART` or `I2C`), `USB-C OTG Mux`, and `14P Cap UART` (`cz-cap-uart on|off|status` to switch `/dev/ttyS0` between 14-pin serial Cap mode and 150 MHz idle battery-save mode).
- **Web Browser (`Menu -> Web Browser`)**:
  - Opens [Chawan](terminal.md#pictures-wide-characters-and-the-web-browser), the text web browser, at the `Start Page` or the `Bookmarks`. `Search Engine` cycles `DuckDuckGo`, `Bing`, `Brave`, and `Marginalia`. You can also open `Browser Help` and `Browser Settings`. If Chawan is not installed, the menu shows `Install Browser`.
- Settings (`Menu -> Settings`):
  - Cycle `UI Theme` (`Kali Dark`, `OG Flipper`, `Flipper Mono`), `App Scaling` (`Reflow`, `Fit`, `Center` for `256x144` Flipper apps), and `Ext. Kbd Layout` (the layout of a USB keyboard). You can also open `Text Editor`, `Extra Packages`, `Update Kali CZ`, `App Manager`, system/battery/disk pages, `Lock Screen`, `Reboot`, and `Shutdown`.
  - `Text Editor` selects the editor that terminal programs open, such as `Browser Settings` and `sudoedit`. The list shows `vim` (the default), `nano`, `Neovim`, `micro`, and `Helix`, and marks the one in use. Select an installed editor to use it. Select one that is not installed to see its size and install it. The install runs in a terminal and needs a network connection. The choice is in `~/.selected_editor`, the same file that Debian's `select-editor` writes. New shells also set `EDITOR` and `VISUAL` from it, unless you set them yourself.
  - `Extra Packages` lists software that the system does not need: `Web Browser` (Chawan), `Man Pages` (`man`), `tldr Pages`, `Git`, `Build Tools` (`gcc` and `make`), `Search Tools` (`rg`, `fdfind`, and `batcat`), and `Python Dev` (`pip` and `venv`). Each row shows `Installed` or about how much disk it takes. Select a row that is not installed to install it. The install runs in a terminal and needs a network connection. The list also opens `Text Editors` and `Kali Packages`. To remove a package, use `sudo apt remove`.
- Try M5 Apps with the Stock M5 Launcher (`Menu -> M5 Launcher`):
  - Opens the unmodified M5 `APPLaunch` carousel (`STORE`, `ZClaw`, built-in M5 apps, and community `.deb` apps) only when you ask for it, so it uses zero CPU or battery while you are in Kali.
  - Pick the **`Kali Cyberdeck`** card inside M5 Launcher (or hold **`Esc`** for `2.8s`) to close it and jump right back to Kali:
  ```bash
  sudo cz-ui-mode czctl       # Return to Kali Cyberdeck Shell (always the default boot screen)
  sudo cz-ui-mode applaunch   # Open a temporary M5 Launcher session from SSH or terminal
  cz-ui-mode status           # Show which screen is active, Stealth Mode, and Web KVM status
  ```

## How to Use `App Manager` & the Two App Stores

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
  3. *(Optional)* When Web KVM (`:8899`) is turned on, you can also open the [App Deck](web-kvm.md#app-deck) at `http://10.55.0.1:8899/apps` in your browser to view, run, install, or uninstall apps from a computer.
