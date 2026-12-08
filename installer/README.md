# Kali Cyberdeck Installer for M5Stack CardputerZero (`arm64`)

Install **[Kali Linux Cyberdeck Edition](https://github.com/on-my-machine-works/kali-on-cardputerzero)** right on your **M5Stack CardputerZero** over Wi-Fi or from a saved `.img.xz` file. **You do not need a computer or an SD card reader.**

<p align="center">
  <img src="screenshots/01-home.png" width="320" alt="Home Screen — Dual-Boot vs Full Replace" />
  <img src="screenshots/02-dualboot-split.png" width="320" alt="Dual-Boot Space Split" />
</p>
<p align="center">
  <img src="screenshots/03-downloading.png" width="320" alt="Download Progress and Verification" />
  <img src="screenshots/05-dualboot-ready.png" width="320" alt="Switch Between Stock OS and Kali" />
</p>

---

## Install on Stock CardputerZero OS

### Option A: CardputerZero AppStore (Share Code: `KALI`)
View the store page at [cardputer.cc/#/apps/KALI](https://cardputer.cc/#/apps/KALI), or install on the device:
1. Connect to Wi-Fi in Stock OS (`SETTING -> Wi-Fi`).
2. Open `STORE`, press `5` (`Share Code`), type `KALI`, and press `Enter`.
3. Open `Kali Cyberdeck` from the home screen.

### Option B — Two Commands in the `CLI` App
Open **`CLI`** on Stock CardputerZero OS and run:
```bash
curl -fsSLO https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest/download/kali-cyberdeck-installer-arm64.deb
sudo apt install ./kali-cyberdeck-installer-arm64.deb
```

---

## Two Ways to Install

### 1. Dual-Boot (`Keep Stock OS + Kali`) — *Best for 32 GB+ microSD cards*
- **Keeps your Stock OS safe**: Your existing Stock CardputerZero OS, files, and apps stay untouched, and your Wi-Fi settings carry over to Kali automatically.
- **How it works**:
  1. Downloads the latest Kali Cyberdeck image (resuming automatically if Wi-Fi drops) and checks its digital signature and checksum.
  2. Restarts once into a small helper screen in memory to resize the SD card safely and write Kali into its own partition with a live progress bar.
- **Easy switching between systems**:
  - **From Kali**: Open **`Menu -> Apps -> System -> Boot Stock OS`** (or run `sudo cz-boot-stock`).
  - **From Stock OS**: Open **`Kali Cyberdeck`** and press **`[7] BOOT`**.
  - The CardputerZero remembers the OS that you shut down from across power-offs and reboots until you switch.
- **Remove Kali anytime**: Pick **`Remove Kali & Reclaim SD`** inside the app on Stock OS to delete Kali and give 100% of your SD card space back to Stock OS right away without rebooting.

### 2. Full Replace (`Kali Only`) — *Works on 16 GB+ microSD cards*
- Turns the whole microSD card into a clean Kali Linux Cyberdeck Edition system, just like flashing the image from a PC.
- **Two-step safety lock**: Asks you to press **`[5] ARM`** and then **`[7] WIPE!`** before erasing anything, and restores your Stock boot files automatically if canceled before writing starts.

### Install Offline from a Local File
Copy `kali-cardputerzero-arm64.img.xz` into `~/Downloads` or onto a USB drive (`/media`), then press **`[5] SOURCE`** on the Home screen to switch from `GitHub` to `Local`.

---

## Keys

| Key | What it does |
| :--- | :--- |
| **`F` / `X`** *(or Up/Down)* | Move up / down |
| **`Z` / `C`** *(or Left/Right)* | Change how much SD space each OS gets (`-1 GB` / `+1 GB`) |
| **`4` `5` `6` `7` `8`** | Bottom screen buttons (`CHECK`, `SOURCE`, `SPLIT`, `NEXT`/`INSTALL`, `EXIT`) |
| **`H` / `Fn+H`** | Open Help & About |
| **`Enter` / `Esc`** | Select / Go back (hold `Esc` for 2 seconds to exit from any screen) |

---

## Build & Test from Source

```bash
make deb          # Build ARM64 binaries, icons, screenshots, and .deb package
make check        # Run CardputerZero Store policy and Cortex-A53 CPU checks
sudo make test    # Test Dual-Boot, OS switching, removal, and Full Replace on loop images

# Publish to the CardputerZero Store with CardputerZero/AppBuilder:
/path/to/AppBuilder/czdev publish
```

## License

MIT License — see [`LICENSE`](LICENSE). Only use Kali Linux security tools on devices and networks you own or have permission to test.
