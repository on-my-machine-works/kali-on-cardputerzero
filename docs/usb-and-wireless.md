# USB-C OTG Gadget, BadUSB and Wireless

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / USB-C OTG Gadget, BadUSB and Wireless

## USB-C OTG Gadget & BadUSB (`cz-usb-gadget` / `cz-badusb`)

To connect CardputerZero to a computer as a USB device (for USB Ethernet `10.55.0.1`, USB VNC, Web KVM, MTP, or BadUSB):

1. Flip the **physical USB switch on the left side** up to **`SLAVE`** (Device mode). *(Flip it back down to **`HOST`** when using USB-A or left-side `USB-C1` peripherals.)*
2. Plug a **USB data cable** *(not a charge-only cable)* into **`USB-C2` on the right side**. This port charges the battery and carries data at the same time. If the cable was already connected when you flipped the switch, unplug it and plug it in again.
3. Enable a gadget mode from **`Menu -> Network -> Links & Radios -> USB OTG Gadget`**, or with the commands below. The modes with `usb0` give your computer the address `10.55.0.2`, and do not change its Wi-Fi internet:

```bash
sudo cz-usb-gadget combo                            # usb0 (10.55.0.1/24) + /dev/hidg0 BadUSB HID
sudo cz-usb-gadget mtp                              # usb0 + MTP (~/Public) + ttyGS0
sudo cz-usb-gadget create-loot 64                   # Create 64 MB FAT32 loot image in ~/isos/
sudo cz-usb-gadget loot ~/isos/kali-loot-64m.img    # usb0 + read-write USB flash drive + /dev/hidg0
sudo cz-usb-gadget iso ~/isos/netboot.iso           # usb0 + read-only bootable USB CD-ROM/drive + /dev/hidg0
sudo cz-usb-gadget net                              # usb0 Ethernet only (ssh kali@10.55.0.1 | :8899)
sudo cz-usb-gadget hid                              # /dev/hidg0 USB HID keyboard only
sudo cz-usb-gadget off                              # Tear down gadget

# Fire DuckyScript 1.0 payloads (a mounted ISO or loot image stays; without a keyboard, combo mode starts):
cz-badusb ~/payloads/01-linux-recon-terminal.duck
cz-badusb --menu
```

You can also use `Menu -> Kali Arsenal -> USB & Hardware -> USB Arsenal`. In `Modes`, the row of the active mode shows `ACTIVE`. While a payload types, `8` (`Stop`) ends it at once, and the `Log` key shows its steps. If you close the app, the payload also stops.

In the `ISOs` tab of `USB Arsenal`, key `8` follows the cursor: `Mount` for an unmounted `.iso` or `.img` file, `Unmount` for the image marked `MOUNTED`, and `Create` on `+ Create Loot 64MB`. If a writable disk image such as `kali-loot-64m.img` is mounted, eject the USB drive on the host computer first so buffered writes finish cleanly. `Unmount` runs `cz-usb-gadget off` and turns off the entire composite USB gadget, including USB Ethernet (`usb0`) and the BadUSB HID keyboard.

In `SLAVE` mode, the CardputerZero can borrow an HTTP or SOCKS5 proxy on your computer. `apt`, `cz-ota`, `git`, `curl`, and Chawan then reach the internet over USB-C, without Wi-Fi. Select `Borrow Host Proxy` in `USB Arsenal`, or see [Proxy, Tunnel and VPN](tunnel.md#scene-1-sidekick-borrow-a-host-proxy-over-usb-c).

Rules for disk images:

- **`create-loot` does not replace an image.** If `~/isos/kali-loot-64m.img` exists, the command stops. Move or delete the image first, because a new image erases the files in it.
- **Put the images that you mount directly in `~/isos`.** The image must be a regular file that belongs to `kali`, not a link. Use only letters, digits, `.`, `_`, `+`, or `-` in its name, for example `netboot.iso`. Only `root` itself can mount an image from another folder.

### Share Files over MTP

Unlock the device and run `sudo cz-usb-gadget mtp`. The MTP responder (`umtprd`) runs with `ProtectHome=tmpfs` and bind-mounts only `~/Public` (`norbind`), so the rest of `/home/kali` is hidden from the service and the computer can read, change, and delete files in `~/Public` only. Copy in just the files you want to share.

When you change `~/Public` on the device, open the folder again on the computer to see the change. Because `/home` outside `~/Public` is an isolated `tmpfs` in the MTP service, a symlink to a file elsewhere in your home folder cannot resolve; copy the file itself into `~/Public`.

[Password lock](security.md#lock-the-device) pauses transfers and keeps USB Ethernet up. Unlock to resume. If the computer timed out, reopen the folder. The default **TAB or ENTER** lock leaves sharing active.

If MTP cannot confirm lock protection, sharing stays off. Run `sudo cz-usb-gadget status` to check the USB mode. If needed, use `sudo cz-usb-gadget net` for Ethernet only.

## Wireless, Monitor Mode & Kali Toolsets

- **Wi-Fi (`wlan0`, 2.4 GHz)**: press **[4] WiFi** on the home screen, then choose a network or scan a Wi-Fi QR code. If the network does not show its name, use `Connect to Hidden Network` and enter the name and the password. When your device scans, it sends out the names of the hidden networks that you saved. Others can use these names to recognize your device, so use `Forget this network` for the ones that you do not need. Open a connected or saved network to share its QR code or change its settings. In a terminal, use `nmtui` or `nmcli`.
  - **QR scan** works best with a large code on a phone, laptop or printed label. Use a phone camera to read a short code on the handheld. Between two CardputerZeros, use a network or copy a file.
  - While scanning, press **[6] Zoom** for 2×. The scanner stops after 14 seconds, and **[8] +10s** adds time.
  - **Power Saving** is off by default. Turn it on to conserve battery.
  - **Connection Retries**: with **Auto Join** on, choose **Unlimited** to keep trying until the network is back.
  - **IPv4 / IPv6**: press **Enter** to edit the address or DNS, then **[8] Apply**. If you do not press **[8] Keep** within 30 seconds, the previous settings return. A new address can interrupt SSH.
  - **MAC Address**: choose the address that your device shows to this network. The change needs a new connection, so it interrupts SSH, and your IP address can change. If the connection fails, or if you do not press **[8] Keep** within 30 seconds, the previous address returns.
    - `Default`: the built-in address, or a random one in [Stealth mode](security.md#stealth-passive-and-web-kvm).
    - `Random`: a new address for each connection.
    - `Per Network`: a made-up address that stays the same for this network. Use it when the router gives your device a fixed IP address.
    - `Custom`: the address that you enter. If you make one up, start it with `02`. Use the address of another device only with permission, and never while that device is on the same network.
- **Ethernet (`lan0` and USB adapters)**: open **Menu -> Network -> Links & Radios -> Ethernet / OTG**, then press **Enter** on a port. You see its link, addresses, gateway, and DNS. To set a fixed address or your own DNS, press **Enter** on the `IPv4` or `IPv6` card. The `MAC Address` card changes the MAC address, and `Per Port` keeps one made-up address for the port. All of this works as it does for Wi-Fi.
  - You can also do this without a cable. The settings then apply when you connect one.
  - The USB-C link (`usb0`) always uses `10.55.0.1`, so you cannot change it here.
- **Monitor mode and injection (`wlan1`)**: plug a supported adapter (`RTL8812AU`/`RTL8821AU` with [`rtl8812au`](https://github.com/aircrack-ng/rtl8812au), `MT7612U`, or `AR9271`) into USB-A. Then run `sudo monstart`, `sudo wifite`, and `sudo monstop`. To record networks and capture handshakes on the screen, use [`Wardrive`](radio.md#wardrive).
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
  An upgrade keeps the Raspberry Pi CM0 kernel and wireless firmware, so it does not break the M5Stack drivers. `cz-kali-pkgs upgrade` also keeps heavy servers (`apache2`, `mariadb`, `postgresql`) from starting at boot.
