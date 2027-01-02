# Kali Cyberdeck Installer for M5Stack CardputerZero

Kali Cyberdeck Installer writes [Kali Linux Cyberdeck Edition](https://github.com/on-my-machine-works/kali-on-cardputerzero) onto your M5Stack CardputerZero over Wi-Fi or Ethernet, or from a local `.img.xz` file. You do not need a computer or an SD card reader. You can share the microSD card with Stock CardputerZero OS in Dual-Boot mode, or replace Stock OS with Kali across the full card.

<p align="center">
  <img src="screenshots/01-home.png" width="320" alt="Home Screen: Dual-Boot and Full Replace" />
  <img src="screenshots/02-dualboot-split.png" width="320" alt="Dual-Boot Space Split" />
</p>
<p align="center">
  <img src="screenshots/03-downloading.png" width="320" alt="Download Progress" />
  <img src="screenshots/05-dualboot-ready.png" width="320" alt="Switch Between Original OS and Kali" />
</p>

## Install on Stock CardputerZero OS

You can install the app on Stock CardputerZero OS from the CardputerZero AppStore or from the terminal. Both methods install the `Kali Cyberdeck` launcher entry on the Stock OS home screen. Connect the CardputerZero to Wi-Fi or Ethernet before you start.

### Install from the CardputerZero AppStore

View the store page at [cardputer.cc/#/apps/KALI](https://cardputer.cc/#/apps/KALI), or install the app directly on Stock CardputerZero OS:

1. Connect to Wi-Fi on Stock CardputerZero OS in `SETTING -> Wi-Fi`, or plug in an Ethernet cable.
2. Open `STORE` from the Stock OS launcher, press `5` (`Share Code`), type `KALI`, and press `Enter`.
3. Open `Kali Cyberdeck` from the Stock OS launcher.

### Install from the Stock OS Terminal

You can also install the Debian package from the built-in `CLI` app on Stock CardputerZero OS. Make sure that the device has an active internet connection first. Open `CLI` on Stock CardputerZero OS and run these commands:

```bash
curl -fsSLO https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest/download/kali-cyberdeck-installer-arm64.deb
sudo apt install ./kali-cyberdeck-installer-arm64.deb
```

## Installation Modes

The Home screen offers Dual-Boot and Full In-Place Replace. Both modes show an estimated flash time for your microSD card before you start. Press `5` (SOURCE) to cycle through GitHub and any available Local or Cached images. The square beside the source is green when ready, amber while checking or waiting to retry, and red when unavailable.

With GitHub selected, the installer checks the latest release and reads the first six bytes of the image from the download server. Local and Cached only check the file on disk. Press `4` (CHECK) on any source to check the latest GitHub release and its signature manually.

### Dual-Boot (Keep Stock OS and Kali)

Dual-Boot keeps Stock CardputerZero OS, its files, and its apps intact, and copies your saved Wi-Fi network configuration into Kali. The installer downloads the release archive (resuming if the connection drops) and uses Ed25519 signatures and SHA-256 hashes to make sure that the download is authentic. It then reboots into a RAMdisk (a temporary system in memory) to shrink Stock OS. After the shrink, the RAMdisk writes Kali onto a new partition (a separate section of the microSD card). On large cards, the installer moves temporary `.img.xz` downloads to unused space at the end of the card before the shrink begins.

Do not cut power while the RAMdisk shrinks the Stock OS partition. Power loss during an in-place filesystem shrink corrupts Stock OS. If a card requires a long shrink, the installer requires a USB-C power cable or sufficient battery charge before you can arm the operation. If a card is larger than 512 GiB, Dual-Boot blocks on-device shrinking so that you flash from a computer instead. A card that big was probably on its way to a camera and got lost.

If the installer returns to Stock at 0%, check `/boot/firmware/kali-engine.log` before retrying. Each staging run builds a fresh RAMdisk from the installed package. After a package upgrade, run the installer again before rebooting if an older installation was already staged. For the same release, the installer checks the cached download or recovers the verified archive from the end of the card when available.

After installation, the CardputerZero boots into the last OS that you used until you switch or remove Kali:

- If you are in Kali, open `Menu -> Apps -> System -> Boot Original OS` or run `sudo cz-boot-stock` to boot Stock OS.
- If you are in Stock OS, open `Kali Cyberdeck` and press `7` (`BOOT`) to boot Kali.
- To remove Kali, select `Remove Kali & Reclaim SD` in `Kali Cyberdeck` on Stock OS to reclaim the card online.

### Full In-Place Replace (Single OS)

Full In-Place Replace erases Stock CardputerZero OS and writes Kali Linux Cyberdeck Edition across the entire microSD card. In the RAMdisk, the installer copies the `.img.xz` archive to the end of the card first. It then uses a SHA-256 hash to make sure that every byte matches before overwriting sector zero. A two-step safety lock requires you to press `5` (`ARM`) and then `7` (`WIPE!`) before staging begins. If you cancel or reboot before the disk write starts, the installer restores your Stock OS boot files.

### Install Offline from a Local File

You can install Kali without internet access from a saved `kali-cardputerzero-arm64.img.xz` archive. Copy `kali-cardputerzero-arm64.img.xz` into `~/Downloads` on Stock OS or to the top folder of a USB drive mounted under `/media` or `/run/media`. Open `Kali Cyberdeck` on Stock OS and press `5` (`SOURCE`) on the Home screen to switch the source from `GitHub` to `Local`.

## Controls and Live Log

The footer maps keys `4` through `8` on the CardputerZero keyboard to five on-screen buttons. While a job runs, press `5` (`LOG`) to open a live scrollable log. Press `4` (`BACK`) to return from the log to the progress bar. On the Dual-Boot split screen, the installer picks 1 GB, 2 GB, or 4 GB steps by card size. If you hold `Shift` on the split screen, `Z` and `C` adjust the split in 1 GB steps.

| Key | Action |
| :--- | :--- |
| `F` / `X` (or Up / Down) | Move selection up or down |
| `Z` / `C` (or Left / Right) | Adjust Dual-Boot space split by 1 GB, 2 GB, or 4 GB |
| `Shift+Z` / `Shift+C` | Fine-tune Dual-Boot space split by 1 GB |
| `4` `5` `6` `7` `8` | Activate the five buttons along the bottom of the screen |
| `6` on Home / `H` / `Fn+H` | Open Help and About |
| `7` or `Enter` on Dual-Boot | Open the space split screen |
| `L` | Show or hide the live log |
| `Enter` / `Esc` | Select item or go back (hold `Esc` for 2 seconds to exit) |

## Build and Test from Source

You can build the ARM64 binaries, icons, screenshots, and Debian package from the `installer/` directory on Linux. The test suite runs CardputerZero Store policy gates and Cortex-A53 instruction gates on the built package. It also tests Dual-Boot, OS switching, online removal, Full Replace, and 200 GB sparse SD images on loop devices. Why 200 GB? There is a 200 GB SanDisk Ultra in my drawer, and it never learned its powers of two. Run these commands in `installer/`:

```bash
make deb          # Build ARM64 binaries, icons, screenshots, and .deb package
make check        # Run CardputerZero Store policy and Cortex-A53 ABI gates
sudo ./tests/test_offline_shrink.sh  # Reproduce issue #13 and test the fix (requires faketime)
sudo make test    # Run end-to-end loop tests (Dual-Boot, switch, removal, Replace, 200 GB SD)
```

## License

This installer is available under the MIT License. Read [`LICENSE`](../LICENSE) in the repository root for the full license terms. Use Kali Linux security tools only on devices and networks that you own or have permission to test.
