# Install and First Boot

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Install and First Boot

You can install Kali Cyberdeck Edition from Stock CardputerZero OS with no PC, or flash the image from a computer.

## Option A — Install Right on Stock CardputerZero OS (No PC Needed)

If your device is already running Stock CardputerZero OS, you can install **Kali Cyberdeck** over Wi-Fi with no computer or SD card reader. You can **keep Stock OS and Dual-Boot** (32 GB+ microSD recommended, with one-button OS switching and easy removal later) or **replace Stock OS completely** (16 GB+ microSD):

1. From the [CardputerZero AppStore](https://cardputer.cc/#/apps/KALI): Open `STORE`, press `5` (`Share Code`), enter `KALI`, and press `Enter`.
2. **Or from the built-in `CLI` app**:
   ```bash
   curl -fsSLO https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest/download/kali-cyberdeck-installer-arm64.deb
   sudo apt install ./kali-cyberdeck-installer-arm64.deb
   ```
3. Open **`Kali Cyberdeck`** from the launcher and pick **Dual-Boot** or **Full Replace** (downloads resume automatically if Wi-Fi drops, and offline `.img.xz` files also work — see [`installer/README.md`](../installer/README.md)).

## Option B — Flash Prebuilt Image from a PC

1. Download `kali-cardputerzero-arm64.img.xz` (about 800 MiB) and `kali-cardputerzero-arm64.img.xz.sha256` from the [latest GitHub Release](https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest).
2. Write the image to a 16 GB+ microSD card:
   - **Raspberry Pi Imager / BalenaEtcher**: select *Use custom* and skip OS customization so `config.txt` and `cmdline.txt` are not overwritten.
   - **Linux / macOS CLI**:
     ```bash
     sha256sum -c kali-cardputerzero-arm64.img.xz.sha256
     xzcat kali-cardputerzero-arm64.img.xz | sudo dd of=/dev/sdX bs=4M status=progress conv=fsync
     sync
     ```
3. Boot the CardputerZero. On first boot, `cz-firstboot-resize` expands the `ext4` root filesystem online to fill the card and `czctl` starts on the `320x170` LCD.

## Default Access

- **Login**: `kali` / `kali` (passwordless `sudo` enabled)
- **SSH**: `ssh kali@<cardputer-ip>` (or `ssh kali@10.55.0.1` over USB-C OTG)
- **Web KVM (`:8899`)**: **Off by default**. Enable `USB` or `LAN` in `Network -> Web KVM (:8899)` on the device and unlock in your browser with the PIN shown on that menu line. See [Web KVM in a Browser](web-kvm.md).

> [!IMPORTANT]
> Like upstream Kali ARM images, SSH and passwordless `sudo` ship with `kali` / `kali`. Run `passwd` on first login to set your own password, and turn on **Stealth Mode** before connecting to untrusted networks.
