[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / USB-C OTG Gadget, BadUSB and Wireless

# USB-C OTG Gadget, BadUSB and Wireless

## USB-C OTG Gadget & BadUSB (`cz-usb-gadget` / `cz-badusb`)

To connect CardputerZero to a computer as a USB device (for USB Ethernet `10.55.0.1`, USB VNC, Web KVM, MTP, or BadUSB):

1. Flip the **physical USB switch on the left side** up to **`SLAVE`** (Device mode). *(Flip it back down to **`HOST`** when using USB-A or left-side `USB-C1` peripherals.)*
2. Plug a **USB data cable** *(not a charge-only cable)* into **`USB-C2` on the right side** (the charging port — it charges the battery and carries USB data at the same time; if you flipped the switch while already plugged in, unplug and replug the cable once).
3. Enable a gadget mode from **`Menu -> Network -> USB OTG Gadget`** (or CLI below). Composite modes keep `usb0` (`10.55.0.1/24`, handing your computer `10.55.0.2` without touching its Wi-Fi internet) online alongside HID, MTP, or storage:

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

## Wireless, Monitor Mode & Kali Toolsets

- **Onboard `wlan0` (2.4 GHz)**: join networks from `Idle -> [4] WiFi` (including **`Scan Wi-Fi QR code`** via the 30 FPS `IMX219` camera viewfinder and **`Share Wi-Fi QR`** for saved profiles), `nmtui`, or `nmcli dev wifi connect "<SSID>" password "<PASS>"`.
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
