# USB-C OTG Gadget, BadUSB and Wireless

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / USB-C OTG Gadget, BadUSB and Wireless

## USB-C OTG Gadget & BadUSB (`cz-usb-gadget` / `cz-badusb`)

To connect CardputerZero to a computer as a USB device (for USB Ethernet `10.55.0.1`, USB VNC, Web KVM, MTP, or BadUSB):

1. Flip the **physical USB switch on the left side** up to **`SLAVE`** (Device mode). *(Flip it back down to **`HOST`** when using USB-A or left-side `USB-C1` peripherals.)*
2. Plug a **USB data cable** *(not a charge-only cable)* into **`USB-C2` on the right side** (the charging port — it charges the battery and carries USB data at the same time; if you flipped the switch while already plugged in, unplug and replug the cable once).
3. Enable a gadget mode from **`Menu -> Network -> Links & Radios -> USB OTG Gadget`** (or CLI below). Composite modes keep `usb0` (`10.55.0.1/24`, handing your computer `10.55.0.2` without touching its Wi-Fi internet) online alongside HID, MTP, or storage:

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

While tethered in `SLAVE` mode, the CardputerZero can borrow an HTTP or SOCKS5 proxy on your computer (`10.55.0.2`). Tools such as `apt`, `cz-ota`, `git`, `curl`, and Chawan then reach the internet over USB-C while `wlan0` stays disconnected. Select `Borrow Host Proxy` in `USB Arsenal`, pick `Sidekick` in `Menu -> Network -> Tunnel / VPN -> Scene`, or run `sudo cz-tunnel up --scene sidekick`. See [Proxy, Tunnel and VPN](tunnel.md#scene-1-sidekick-borrow-a-host-proxy-over-usb-c).

Rules for disk images:

- **`create-loot` does not replace an image.** If `~/isos/kali-loot-64m.img` exists, the command stops. Move or delete the image first, because a new image erases the files in it.
- **Put the images that you mount directly in `~/isos`.** Use a name with letters, digits, `.`, `_`, `+`, or `-` only, for example `netboot.iso`. `USB Arsenal` uses this folder. When `sudo` runs the command for the `kali` user, the image must be a regular file in `~/isos` that belongs to `kali`. A link to a file in another folder does not work. Only `root` itself can mount an image from another folder.

## Wireless, Monitor Mode & Kali Toolsets

- **Wi-Fi (`wlan0`, 2.4 GHz)** — Press **[4] WiFi** on the home screen. Choose a network or scan a Wi-Fi QR code. Press **[6] Zoom** to switch between 1× and 2×, or use Left and Right. The scanner counts down from 14 seconds. Press **[8] +10s** to add ten seconds without restarting. If it times out, press **[8] Retry** or **[4] Back**. Open a connected or saved network to share its QR code or change its settings. In a terminal, use `nmtui` or `nmcli`.
  - **Power Saving** is off by default. Turn it on to conserve battery.
  - **Connection Retries** — With **Auto Join** on, choose **Unlimited** to keep trying until the network is back.
  - **IPv4 / IPv6** — Press **Enter** to edit the address or DNS, then **[8] Apply**. If connected, press **[8] Keep** within 30 seconds or the previous settings return. Changing the address can interrupt SSH.
- **External USB Wi-Fi Monitor/Injection (`wlan1`)**: plug a supported adapter (`RTL8812AU`/`RTL8821AU` via [`rtl8812au`](https://github.com/aircrack-ng/rtl8812au) `88XXau.ko`, `MT7612U`, `AR9271`) into USB-A and open `Wi-Fi Recon` or run `sudo monstart` / `sudo wifite` / `sudo monstop`.
- **Kali Metapackages (`cz-kali-pkgs`)**:
  ```bash
  sudo cz-kali-pkgs install wireless   # kali-tools-802-11 + bluetooth + rfid (~2 GB)
  sudo cz-kali-pkgs install top10      # kali-tools-top10 (~3 GB)
  sudo cz-kali-pkgs install sniff      # kali-tools-sniffing-spoofing (~2 GB)
  sudo cz-kali-pkgs install hardware   # kali-tools-hardware (~2 GB)
  sudo cz-kali-pkgs install webpass    # kali-tools-web + kali-tools-passwords (~6 GB)
  sudo cz-kali-pkgs install headless   # kali-linux-headless (~10 GB, 32 GB+ SD)
  sudo cz-kali-pkgs install default    # kali-linux-default (~15 GB, 32 GB+ SD)
  sudo cz-kali-pkgs upgrade            # Safe apt full-upgrade (keeps CM0 holds, disables heavy boot daemons)
  ```
  `sudo cz-kali-pkgs upgrade` (or `sudo apt full-upgrade`) keeps APT holds on the Raspberry Pi CM0 kernel and wireless firmware so upgrades do not break M5Stack drivers. It also disables heavy server daemons (`apache2`, `mariadb`, `postgresql`) at boot.
