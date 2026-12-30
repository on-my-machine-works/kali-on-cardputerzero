# Install and First Boot

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Install and First Boot

You can install Kali Cyberdeck Edition from Stock CardputerZero OS with no PC, or flash the image from a computer.

## Option A: Install Right on Stock CardputerZero OS (No PC Needed)

Choose an installation mode before you start.

- **Dual-Boot** keeps Stock OS and your files. You can switch between the two systems with one button and remove Kali later. We recommend a microSD card of at least 32 GB. The installer is tested on Stock OS only, because other systems can lack required packages in their software sources. If you want to try Dual-Boot with another OS, see [issue #20](https://github.com/on-my-machine-works/kali-on-cardputerzero/issues/20) for helper scripts.
- **Full Replace erases the entire microSD card**, including Stock OS, apps, and personal files. Use a card of at least 16 GB.

> [!WARNING]
> Back up your files first. Connect USB-C power and keep the device on throughout installation, including the reboot. Losing power while Dual-Boot shrinks the Stock OS partition can corrupt Stock OS.

Choose one of these ways to install the **Kali Cyberdeck** app.

- Open the [CardputerZero AppStore](https://cardputer.cc/#/apps/KALI) (`STORE`), press `5` (`Share Code`), enter `KALI`, and press `Enter`.
- Alternatively, run these commands in the built-in `CLI` app.

  ```bash
  curl -fsSLO https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest/download/kali-cyberdeck-installer-arm64.deb
  sudo apt install ./kali-cyberdeck-installer-arm64.deb
  ```

Open **`Kali Cyberdeck`** from the launcher and select **Dual-Boot** or **Full Replace**.

If Wi-Fi drops, the download resumes by itself. You can also install from an offline `.img.xz` file (see [`installer/README.md`](../installer/README.md)).

## Option B: Flash Prebuilt Image from a PC

Download `kali-cardputerzero-arm64.img.xz` (about 800 MiB) and `kali-cardputerzero-arm64.img.xz.sha256` from the [latest GitHub release](https://github.com/on-my-machine-works/kali-on-cardputerzero/releases/latest). Use a microSD card of at least 16 GB.

> [!CAUTION]
> Flashing erases the selected drive. Back up the card and double-check the drive name and capacity before you write.

### Raspberry Pi Imager or balenaEtcher (macOS, Windows, Linux)

On macOS, we recommend [Raspberry Pi Imager](https://www.raspberrypi.com/software/). Select the downloaded `.img.xz` file as a custom OS image and choose the microSD card as the destination. Skip OS customization to preserve `config.txt` and `cmdline.txt`. Start the write and wait for verification to finish.

In balenaEtcher, select the downloaded image file and the microSD card, then flash and wait for verification.

### Command line (Linux only)

In the download directory, verify the image and list the drives.

```bash
sha256sum -c kali-cardputerzero-arm64.img.xz.sha256
lsblk -o NAME,SIZE,MODEL,MOUNTPOINTS
```

Continue only if the checksum reports `OK`. Identify the microSD card by its size and model, then unmount any mounted partitions on that card. Replace `/dev/sdX` below with the **whole card** device path. For example, `/dev/sdb` identifies a whole drive and `/dev/sdb1` identifies its first partition.

```bash
xzcat kali-cardputerzero-arm64.img.xz | sudo dd of=/dev/sdX bs=4M status=progress conv=fsync,nocreat
```

### First boot after flashing

Once the write finishes successfully, eject the card, insert it into the CardputerZero, and power it on. The first boot expands the root filesystem to fill the card, then starts `czctl` on the LCD.

## Default Access

- **Login**: `kali` / `kali` (passwordless `sudo` enabled)
- **SSH**: `ssh kali@<cardputer-ip>` (or `ssh kali@10.55.0.1` over USB-C OTG)
- **Web KVM (`:8899`)**: **Off by default**. Open `Network -> Web KVM`, set `Mode` to `USB` or `LAN`, and enter the PIN shown below it in your browser. See [Web KVM in a Browser](web-kvm.md).

> [!IMPORTANT]
> Like upstream Kali ARM images, SSH and passwordless `sudo` ship with `kali` / `kali`. Run `passwd` on first login to set your own password. Before you leave the device somewhere, [harden it](security.md#harden-the-device). Turn on **Stealth** before connecting to untrusted networks.
