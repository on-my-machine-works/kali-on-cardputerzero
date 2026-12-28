# Camera and QR Codes

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Camera and QR Codes

- [`Field Camera`](#field-camera) takes photos of cabinets, cables, and labels.
- [`QR Scanner`](#qr-scanner) reads QR codes and barcodes.
- [`QR Ferry`](#qr-ferry) shows small files as QR codes, so that a phone can read them.

## Field Camera

`Field Camera` takes photos of cabinets, cables, and labels, and adds a tag, a barcode, or a voice memo to each one. Open `Menu -> Camera`, or run `cz-camera`. The M5 `Camera` app is still in `Menu -> Apps` and in `M5 Launcher`.

The app saves everything in `~/captures/photos`, so the [storage vault](vault.md) can encrypt it. During an [engagement session](field-tools.md#engagement-sessions), it saves in the session folder, and shows only the photos of that session. Under **Storage**, `Vault` means the folder is encrypted and `Local` means it is unencrypted. If the vault is locked, the app shows `Unlock Storage Vault first` and does not start the camera.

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
- Hold **`Fn`** and press **`4`-`8`** for the actions along the bottom. The `Fn` label next to them is a reminder. On an external keyboard, use **`F4`-`F8`**.
- `Fn + 4` or `Esc` cancels, `Fn + 5` clears the tag, and `Fn + 8` or `Enter` applies it.
- Up and Down select a target. **`Fn + 7`** links or unlinks it. `Enter` links the selected target and applies the tag, if you did not type a name or change the category after you selected it.
- **`Fn + 6`** (`Mic`) opens the voice memo of the photo. For the next photos, there is no `Mic`.

In the voice memo screen, use the number keys without Fn. Recording starts immediately if the photo has no memo and stops at 20 seconds. Press **`8`** to save or **`4`** to discard the take. With a saved memo, **`5`** plays or stops it, **`6`** then **`5`** deletes it, and **`8`** starts a replacement. The original stays until you save.

> [!NOTE]
> A memo plays only in headphones in the 3.5 mm jack. The speaker is off while it plays. If you remove the headphones, the sound stops and the app shows `Plug in headphones to play`. The app makes no other sounds. A pre-release [V0.3 board](hardware.md#pre-release-board-v03) cannot detect headphones, so memos do not play on it.

### Files

Photos use UTC time, for example `20261221-101500_port_4f-idf.jpg`. The category and name are optional. A number distinguishes shots taken in the same second. Editing a tag updates the matching `.json` file and leaves the filename alone. The JSON also holds any barcode. A saved memo has the same base name and ends in `.opus`. JPEGs contain no EXIF data.

### Camera Details

`Field Camera` (`cz-deck --camera`) starts `cz-camera-engine` for the sensor, the JPEG files, and the barcodes. Nothing runs when the app is closed.

- The 188×141 viewfinder preserves the picture’s proportions. At full resolution, `1X` uses all 3280×2464 pixels, `2X` the middle 1640×1232, and `4X` the middle 820×616. In Review, `1:1` maps one photo pixel to one screen pixel.
- **Camera memory**: the camera and the HDMI desktop share 64 MiB of CMA memory. When full resolution is unavailable, `2 MP` under **Zoom** indicates a 1640×1232 sensor mode. Zoom crops that smaller frame.
- **One app at a time**: if another app uses the camera, `Field Camera` shows `Camera busy` and tries again each second. It releases the camera when another app is in front, or when the screen is off.
- **Sound**: voice memos are mono Opus files at 16 kHz. The app reads the headphone switch of the `ES8389` codec (`GPIO17`) before and during playback, and disables the speaker amplifier (`GPIO24`) before starting audio. Playback requires a confirmed headphone connection and speaker mute.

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

Codes on monitors, phones, and paper scan well. A dense code on the screen of another CardputerZero is too small for the camera. Send that data over the network or a cable.

### Scan Modes and Formats

The camera scanner (`cz-qr-scan`) has these modes and limits:

- **Standard mode** is the default. The target is 30 FPS. The sensor combines each 2×2 block of pixels.
- **High-resolution mode** (`--hi-res`) has a target of 15 FPS. It reads all 3280×2464 pixels, so the 2× zoom keeps the full detail. Tunnel scans (`--tunnel-only`) use this mode, unless you add `--fast`. If the camera memory is not sufficient, the scanner uses the standard mode.
- **Formats**: By default, the scanner reads QR, EAN-13, UPC-A, Code 128, and Code 39. With `--all-barcodes`, it reads all the formats that `zbar` knows. Wi-Fi and tunnel scans read only QR codes.
- **Range**: The lens has a fixed focus. It is sharp at about 40-50 cm.

## QR Ferry

`QR Ferry` shows a small file from `~/captures` (or staged RAM files in `/run/user/1000/cz-loot`, marked `[TMP]`, while the [storage vault](vault.md) is locked) as QR codes. A phone can then read the file with no network and no cable.

1. Open `Menu -> Kali Arsenal -> CLI Toolsets -> QR Ferry`. In an active [session](field-tools.md#engagement-sessions), you can also press `5` (`Ferry`).
2. Select a file. The limit is 4 KB, and larger files show `[>4KB]`. Files with the same name, such as the report of each session, show the name of their folder too.
3. Press `8` (`Export`), and scan the screen with a phone.

For single decoded records or radio events inside larger captures, `NFC`, `Sub-GHz Scout`, `LoRa Inspector`, `Mesh`, and `Radio SDR` also have an in-app `QR` key on their detail screens.

<p align="center">
  <img src="media/screen-qr-ferry.png" width="380" alt="QR Ferry showing a small configuration file as one QR code" /><br />
  <sub><b><code>QR Ferry</code></b>: a short text file is one plain QR code</sub>
</p>

- **A short text file** is one normal QR code. Any camera app can read it.
- **Other files** become a series of codes that change two times each second. The [qrs web page](#receive-the-file) joins them.

| Key | Function |
| :--- | :--- |
| `Space` or `Enter` | Play or pause |
| Left / Right | Pause, and go to the previous or next code |
| `5` | Change the speed: 1, 2, or 4 codes each second. The next file uses the same speed |
| `7` | Change the size: `3px` is easier to scan, and `2px` holds more data in each code |
| `Esc` | Close |

> [!CAUTION]
> The codes are not encrypted. Anyone who can see or photograph the screen can read the file.

### Receive the File

To receive a series of codes, use [qrs](https://github.com/qifi-dev/qrs). It is an open-source web page that reads the codes with the camera of a phone or a computer: [qrss.netlify.app/scan](https://qrss.netlify.app/scan).

1. On the device, press `6` (`Page`) in the file list, and scan the code. It opens qrs on the phone.
2. Press `Esc`, select the file, and press `8` (`Export`).
3. On the phone, allow the camera. Then hold the QR code between the yellow corners until **Download as file** appears.
4. Select it. The file keeps its name.

- Open qrs one time while the phone is online. After that, it also opens with no network.
- If qrs cannot read the codes, turn up the brightness of the device, or press `7` for the larger `3px` codes.
- Do not scan a short text file with qrs. Use the normal camera app for it.
- qrs is not part of this project. It reads the codes in the browser of the phone. For sensitive files, you can host your own copy.
