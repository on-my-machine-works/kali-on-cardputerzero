# Controls, Menus and App Stores

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Controls, Menus and App Stores

## Physical Keymap & Gestures

| Keys / Gesture | In `czctl` & Hosted Apps | In Text Inputs & Terminals |
| :--- | :--- | :--- |
| **`4` `5` `6` `7` `8`** | **1:1 bezel-aligned softkeys** (`WiFi`, `Menu`, `Term`, `SysMon`, `Kali` on Idle) | Digits `'4'`-`'8'` (`Fn` + `Ctrl`/`Alt` + `4..8` = `F4..F8` bezel bar, `1`-tap `4..8` in `DECK` and `?HLP`) |
| `F / Z / X / C` (or `W / A / S / D`, `H / J / K / L`, `, / / / ; / .`) | Thumb D-Pad (`Up` / `Left` / `Down` / `Right`). Hold `Up` or `Down` to repeat | Literal characters (`DECK` mode: scroll and 2D pan) |
| `Enter / Space` and `Esc / Backspace / Q` | Confirm (`OK`) and step back (`Back`) | `Enter` / `Space` / `Escape` / `Backspace` / `'q'` |
| `Shift` / `Sym` / `Fn` | Full 46-key and 32-symbol `TCA8418` hardware layers | Full punctuation, symbols, `Fn + H` (`?HLP`), and `F1`-`F12` |
| Tap `Tab` | Open live App Switcher across running Wayland apps (`[4] Kill` closes an app) | `Tab` completion |
| `Fn + T` (`Ctrl + Shift + T` on an external keyboard) | N/A | Start a new shell session in `cz-term` |
| `Fn + G` (`Ctrl + Shift + G` on an external keyboard) | N/A | Open the [session picker](terminal.md#sessions) in `cz-term` |
| `Fn + V` (`Ctrl + Shift + V` on an external keyboard) | Open the recent values in `Looking Glass` and `Net Map` | Open the recent values in `cz-term`. `Enter` pastes the selected value |
| `Alt+Tab` | Open the App Switcher, like `Tab` | Hide `cz-term` or the browser and open the App Switcher. Its programs keep running, and its card brings it back |
| `Ctrl+K` (or Flipper on-screen keyboard) | Toggle `KBD` mode to type into an app (`Esc` exits). Flipper text prompts accept typing without it | N/A |
| `Alt` (left Alt on an external keyboard) | Wi-Fi password and Web KVM PIN prompts | Tap to show or hide. Hold to peek. Web KVM viewers can see what you reveal. |
| Hold `Tab` (`1.2s`) | Lock the keypad and turn off the LCD (see [Lock the Device](security.md#lock-the-device)) | N/A |
| Hold `Esc` (`2.8s`) | Force-close a hung `/dev/fb_lcd` app (`M5 Launcher`, `M5 Store`, `Camera`) and reclaim the LCD | Exit `cz-term`, also from `ov`. `Ctrl/Alt+F10` closes `ov` first |

**Held keys.** In menus, text fields, and the terminal, software repeat starts after half a second and stops 10 seconds after the initial press. Release and press the key again to continue. This limit also applies to the Web KVM `Screen` page. External keyboards that generate their own repeats can behave differently.

If the panel asks for your login password, press `Enter` to approve or `Esc` to cancel. Tap `Alt` to show or hide the password, or hold it to peek. For remote approval, use [Web KVM over HTTPS](web-kvm.md#https-and-sudo).

## Built-In Menus, Terminals & App Stores

- **Kali Arsenal (`[8]` from Idle)**:
  - **`Recon & Mapping`**: `Looking Glass`, `Net Map` (live ARP neighbors, `Quick` scan, and subnet diff), `Jack Profiler`, and `Field Camera`.
  - **`Packets & Tunnels`**: `Packet Lens` (conversation stats, `Raw` packet view, and `.pcapng` capture) and `Tunnel / VPN` (see [Proxy, Tunnel and VPN](tunnel.md)).
  - **`Wireless & RF`**: `Bluetooth & BLE`, `IR Arsenal`, `Radio SDR`, and **`Cap Expansion`** (`NFC`, `Sub-GHz Scout`, `GNSS & Time`, `Mesh`, `Wardrive` with `Channels` view and WiGLE/GPX recording, and `LoRa Inspector`).
  - **`USB & Hardware`**: `USB Arsenal` (USB Ethernet, BadUSB payloads, `.iso` images, and host proxy; `cz-badusb` also runs in a terminal), `BT/USB HID Pad`, `SPI Flash`, and `Probe Bench`.
  - **`CLI Toolsets`**: `Engagement Session`, `QR Ferry`, `Kali QuickMenu` (`cz-kali-menu`), and `Kali Packages` (`cz-kali-pkgs`).
  - **[`Flipper Zero Unleashed`](flipper-zero-unleashed.md)**.
- **Terminal (`[6] Term` from Idle, or `Menu -> Apps -> System -> Terminal`)**:
  - Opens `cz-term` with the `ov` pager. See [Terminal, Sessions and Web Browser](terminal.md). The ProFont glyphs come from [`u8g2`](https://github.com/olikraus/u8g2), at `53x14`, `45x11`, `53x15`, or `80x24` characters.
- **Kali Desktop (`Menu -> Kali Desktop`)**:
  - **`Input (Kbd + Mouse)`** types and moves the desktop mouse with the Cardputer keyboard.
  - **`Remote VNC (:5900)`** opens the desktop over `USB` or `LAN`.
  - **[`VNC Password`](security.md#vnc-password)** lets you show, change, or generate the password for VNC viewers, and require encryption.
  - Other rows show the desktop info, launch apps, and change the workspace, layout, resolution, and **`Audio Output`** (speaker or HDMI).
- **Apps (`Menu -> Apps`)**:
  - Shows Kali, M5, and Flipper apps together in category folders. To add or remove apps, use [`App Manager`](#how-to-use-app-manager--the-two-app-stores).
- **Network (`Menu -> Network`)**:
  - **`Wi-Fi`**: scan networks, join with a QR code, or edit profile addresses.
  - **`Links & Radios`**: `Airplane mode`, `Ethernet / OTG` (`lan0`, USB adapters, and the USB-C `usb0` link), `Bluetooth`, `5G Modem` (when attached), `USB OTG Gadget`, and `Routing info` (live links, tunnel state, and ARP neighbors).
  - **`Net Sharing`**: `Mode`, `Uplink`, and `Sharing info` (see [Hotspot and Network Sharing](sharing.md)).
  - **`Tunnel / VPN`**: VPN and proxy scenes (see [Proxy, Tunnel and VPN](tunnel.md)).
  - **`Web KVM`**: mode, PIN, and HTTPS controls for `:8899` (see [Web KVM in a Browser](web-kvm.md)).
  - **`Stealth mode`**: on or off (see [Stealth Mode and Web KVM](security.md#stealth-mode-and-web-kvm)).
- **Cardputer HW (`Menu -> Cardputer HW`)**:
  - Screen and sound: `Audio Volume`, `LCD Backlight`, `LCD Timeout`, and `HDMI Desktop`.
  - Power rails and ports: `EXT 5V Rail`, `Grove 5V Out`, `Grove Pin Mode` (`UART` or `I2C`), `USB OTG Gadget`, `USB-C OTG Mux`, and `14P Cap UART`. For the settings that a Cap needs, see [14-Pin Header and Caps](hardware.md#14-pin-header-and-caps).
- **Web Browser (`Menu -> Web Browser`)**:
  - Opens [Chawan](terminal.md#pictures-wide-characters-and-the-web-browser) at the `Start Page` or the `Bookmarks`, and selects the `Search Engine`. If Chawan is not installed, the menu shows `Install Browser`.
- **Camera (`Menu -> Camera`)**:
  - Takes inspection photos with tags, barcodes, and voice memos (see [Field Camera](#field-camera)).
- **QR Scanner (`Menu -> QR Scanner`)**:
  - Scans text, Wi-Fi, WireGuard, and SSH key codes with the camera (see [QR Scanner](#qr-scanner)).
- **Settings (`Menu -> Settings`)**:
  - **`Display & Sound`**: `LCD Backlight`, `LCD Timeout`, `Audio Volume`, `UI Theme` (`Kali Dark`, `OG Flipper`, `Flipper Mono`, `Catppuccin Mocha`), and `App Scaling` (`Reflow`, `Fit`, `Center` for `256x144` Flipper apps).
  - **`Input & Editor`**: `Ext. Kbd Layout` (the layout of a USB keyboard) and [`Text Editor`](#text-editor-and-extra-packages).
  - **`Apps & Updates`**: `App Manager`, [`Extra Packages`](#text-editor-and-extra-packages), and [`Update Kali CZ`](updates.md).
  - **`Security`**: `Device Lock`, `Login & Access`, `Network & USB`, and `Hardening` (see [Lock the Device](security.md#lock-the-device)).
  - **`System Info`**: `System info` (with `[5] Revisions`), `Battery info`, `Disk info`, `Help` (these pages, in Chawan), and `About` (version, licenses, and credits).
  - **`Power`**: `Low Battery Warning` (`OFF`, or a level from `5%` to `20%`), `Lock Screen`, `Reboot`, and `Shutdown`.
- **M5 Launcher (`Menu -> M5 Launcher`)**:
  - Opens the stock M5 `APPLaunch` carousel (`STORE`, `ZClaw`, built-in M5 apps, and community `.deb` apps). It uses no CPU or battery until you open it.
  - To go back to Kali, pick the **`Kali Cyberdeck`** card, or hold **`Esc`** for `2.8s`. You can also switch from a terminal:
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

## Text Editor and Extra Packages

**`Text Editor`** (`Settings -> Input & Editor`) selects the editor that terminal programs open, such as `sudoedit`. Choose `vim` (the default), `nano`, `Neovim`, `micro`, or `Helix`. If the editor is not installed, the menu shows its size and installs it. The choice is in `~/.selected_editor`, the file that `select-editor` writes. New shells set `EDITOR` and `VISUAL` from it, unless you set them yourself.

Install optional software from **`Settings -> Apps & Updates -> Extra Packages`**.

- **Reading**: `Web Browser` (Chawan), `Man Pages`, and `tldr Pages`.
- **Development**: `Git`, `Build Tools` (`gcc` and `make`), `Search Tools` (`rg`, `fdfind`, and `batcat`), and `Python Dev` (`pip` and `venv`).
- **Network**: `sing-box`, `Ligolo-ng`, `Tailscale`, and `Tor`.

Each row shows `Installed` or the estimated disk space required. Select a row to install it. To remove a package, use `sudo apt remove`. Both menus install in a terminal and need a network connection.

## Field Camera

`Field Camera` takes photos of cabinets, cables, and labels, and adds a tag, a barcode, or a voice memo to each one. Open `Menu -> Camera`, or run `cz-camera`. The M5 `Camera` app is still in `Menu -> Apps` and in `M5 Launcher`.

The app saves everything in `~/captures/photos`, so the [storage vault](security.md#encrypted-storage-cz-vault) can encrypt it. Under **Storage**, `Vault` means the folder is encrypted and `Local` means it is unencrypted. If the vault is locked, the app shows `Unlock Storage Vault first` and does not start the camera.

> [!NOTE]
> The CardputerZero camera is a basic module, and its image quality is limited. Use it to record labels, ports, and cabling, not for detailed photos. The lens has a fixed focus. The working distance is about 40-50 cm, and nearer objects are not sharp. `2X` and `4X` crop the sensor and do not add detail.

### Take a Photo

The arrows on the left show how to adjust zoom and exposure. The right side shows the storage location, any pending saves, the active tag and the screen brightness mode. `Linked` beside the tag means the next photo will include a target.

| Key | Function |
| :--- | :--- |
| `8`, `Enter`, or `Space` | Take a photo with `Snap`. You can take the next one while the app saves |
| Up / Down (`F` / `X`) | Zoom `1X`, `2X`, or `4X`. The zoom uses the real pixels of the sensor, so the photo gets smaller (8, 2, or 0.5 megapixels). In `2X` and `4X`, the middle of the picture sets the exposure |
| Left / Right (`Z` / `C`) | Adjust exposure (`EV`) in half stops from −2 to +2 |
| `0` | Toggle `Dim` to limit panel brightness to 8% without changing the theme. Press it again to restore your level. Leaving the camera or locking the device also restores it |
| `5` | Photo mode: `STD`, `DOC`, or `BST` |
| `6` | Set a tag for the next photos with `Note` |
| `7` | Open `Review` to look at the photos |
| `4` or `Esc` | Close the app |

- **`STD`** takes a color photo.
- **`DOC`** takes a gray photo with high contrast, for labels and paper. It also looks for a barcode or QR code and shows `Code` when it finds one. It saves the text with the photo. It never opens a link or joins a network.
- **`BST`** takes three photos and keeps the sharpest one.

The lens has a fixed focus. Move the device until the **`Focus`** bar is as long as possible. The thin mark shows the best value so far.

### Look at the Photos

Left and Right change the photo, and the newest is first. `5` changes between the full picture (`Fit`) and the real pixels (`1:1`). In `1:1`, the four directions move the picture. The app checks each photo for a barcode. Its text appears across the bottom of the full picture and hides when you pan at `1:1`.

- Press **`6`** (`Del`), then **`5`** (`Delete`) within three seconds to remove the photo, tag, barcode and memo. `4` or `Esc` cancels.
- Press **`7`** (`Note`) to change the tag of this photo.
- Press **`8`** (`→Tgt`) to send the barcode to the recent values. Then press `Fn + V` in the terminal, `Looking Glass`, or `Net Map`. The app does not send text with line breaks.

### Tags and Voice Memos

`Note` sets a category (`Port`, `Cred`, or `Rack`), a short name, and one of the recent targets. If you open it from the camera, all the next photos get this tag until you change it. The category and the name are also in the file name.

- The name field accepts up to 16 letters, digits or hyphens. Type `4f-idf` directly. Left and Right change the category.
- Hold **`Fn`** and press **`4`-`8`** for the actions along the bottom. On an external keyboard, use **`F4`-`F8`**.
- `Fn + 4` or `Esc` cancels, `Fn + 5` clears the tag, and `Fn + 8` or `Enter` applies it.
- Up and Down select a target. **`Fn + 7`** links or unlinks it.
- **`Fn + 6`** (`Mic`) opens the voice memo of the photo. If you opened `Note` from the camera, this is the last photo.

In the voice memo screen, use the number keys without Fn. Recording starts immediately if the photo has no memo and stops at 20 seconds. Press **`8`** to save or **`4`** to discard the take. With a saved memo, **`5`** plays or stops it, **`6`** then **`5`** deletes it, and **`8`** starts a replacement. The original stays until you save.

> [!NOTE]
> A memo plays only in headphones in the 3.5 mm jack. The speaker is off while it plays. If you remove the headphones, the sound stops and the app shows `Plug in headphones to play`. The app makes no other sounds.

### Files

Photos use UTC time, for example `20261221-101500_port_4f-idf.jpg`. The category and name are optional. A number distinguishes shots taken in the same second. Editing a tag updates the matching `.json` file and leaves the filename alone. The JSON also holds any barcode. A saved memo has the same base name and ends in `.opus`. JPEGs contain no EXIF data.

## QR Scanner

`QR Scanner` scans a code with the camera and uses its content.

1. Open `Menu -> QR Scanner`.
2. Hold the camera about 40-50 cm from the code. Keep the full white border in view.
3. If the code looks small, press **[6] Zoom** for 2×.

The result depends on the content of the code:

- **Text or a URL**: The device adds it to the recent values. To paste it, press `Fn + V` in the terminal, `Looking Glass`, or `Net Map`. If the desktop is on, the device also copies it to the desktop clipboard. Text with more than one line goes only to the desktop clipboard, so the desktop must be on.
- **Wi-Fi**: The device joins the network.
- **WireGuard profile**: The device imports the profile. `Profile Storage` in `Tunnel / VPN` selects RAM or the disk.
- **SSH public key** (`ssh-ed25519` or `ssh-rsa`): The device shows the SHA256 fingerprint. Compare it with the fingerprint on your computer. If they are the same, press **`Allow`** and type the login password. Then this key can log in over SSH.
- **Private keys and URLs with credentials**, for example `otpauth://` or `vless://`: The device does not save or copy them.

Codes on monitors, phones, and paper scan well. A dense code on the screen of another CardputerZero is too small for the camera. Send that data over the network or a cable. For the scan modes and the code formats, see [Hardware Support](hardware.md#qr-scanner).

## How to Use `App Manager` & the Two App Stores

All installed apps appear in **`Menu -> Apps`**, in category folders (`Media`, `Network`, `System`, `Tools`, `USB`, `Wireless`, `Games`). A badge shows the type of the app: `f1` (Flipper), `m5` (M5), or `py` and `sh` (scripts).

To install new apps or remove ones you no longer want, open **`Menu -> Settings -> Apps & Updates -> App Manager`**:

- **Install M5 CardputerZero apps (`[6] M5 Store`)**:
  1. Press physical key **`6`** (**`M5 Store`**) to open the CardputerZero AppStore right on the screen.
  2. Browse or search, install any M5 app, and exit back to `App Manager` (`Esc` from the store's main screen, or hold `Esc` for `2.8s`).
  3. Newly installed M5 apps show up right away in `App Manager` and inside **`Menu -> Apps`** under their matching category folder.
- **Install Flipper apps (`[7] Flipper`)**:
  1. Press physical key **`7`** (**`Flipper`**) to switch to the [`flipperdevices/flipctl-apps`](https://github.com/flipperdevices/flipctl-apps) catalogue (press **`7`** / **`Installed`** anytime to switch back).
  2. Highlight an app and press **`Enter`** (or **`8`** / **`Install`**) to download it into `~/Apps`. Some apps need Flipper One hardware, and they tell you before they start.
- **Check size, run, or uninstall an app (`[8] View` or `Enter`)**:
  1. On the **`Installed`** list in `App Manager`, highlight an app and press **`Enter`** (or **`8`** / **`View`**) to see its type, location, and disk space used.
  2. Press **`7`** (**`Run`**) to launch it, or **`8`** (**`Uninstall`**) to remove it. Preinstalled system apps do not show `Uninstall`.
  3. You can also manage apps from a computer, in the [App Deck](web-kvm.md#app-deck) of the Web KVM.
