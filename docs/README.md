# Kali Cyberdeck Edition Documentation

[Kali Cyberdeck Edition](../README.md) / Docs

> The code and docs on `main` may include unreleased features. On your CardputerZero, check **Settings → System → About** (or **Settings → System → System info → Cyberdeck**) for your version. Up to v0.14, `System` has the name `System Info`. To read its docs, open the `main` dropdown on [GitHub](https://github.com/on-my-machine-works/kali-on-cardputerzero), choose **Tags**, and select your version.

These pages explain how to install, use, and build Kali Linux Cyberdeck Edition for the M5Stack CardputerZero. The [project README](../README.md) gives the overview, screenshots, and [who it is for](../README.md#who-it-is-for).

## Use the Device

- [Install and First Boot](install.md): install from Stock CardputerZero OS with no PC, or flash the image from a computer.
- [Controls, Menus and App Stores](controls.md): the keymap, the built-in menus, the text editor, the M5 Launcher, and the `App Manager`.
- [Field Tools and Sessions](field-tools.md): `Looking Glass`, `Net Map`, `Jack Profiler`, `Packet Lens`, `SPI Flash`, `Probe Bench`, Bluetooth, infrared, the HID pad, and engagement sessions with a report.
- [Radio SDR and Cap Apps](radio.md): RTL-SDR dongles (experimental), and the NFC, Sub-GHz, GPS, Meshtastic, wardriving, and LoRa apps.
- [Camera and QR Codes](camera.md): the Field Camera, the QR Scanner, and `QR Ferry`.
- [Terminal, Sessions and Web Browser](terminal.md): scrollback, sessions, `DECK` mode, the `ov` pager, `tldr` pages, pictures, and the Chawan web browser.
- [Web KVM in a Browser](web-kvm.md): the `Screen`, `Terminal`, `Desktop`, and `App Deck` pages in a browser on a computer or phone, Wireshark captures, and a proxy into the networks of the device.
- [Security: Device Lock, Stealth and Web KVM](security.md): the device lock, login password, SSH keys, `sudo`, one-step hardening, Stealth and Passive, and the Web KVM PIN.
- [Encrypted Storage](vault.md): the storage vault for `~/captures`, USB drives, and the emergency wipe PIN.
- [Over-the-Air and Offline Updates](updates.md): signed `cz-ota` updates and rollback.

## Hardware, Connectivity and Desktop

- [USB-C OTG Gadget, BadUSB and Wireless](usb-and-wireless.md): `usb0` Ethernet, BadUSB, MTP, bootable ISOs, monitor mode, and Kali metapackages.
- [Hotspot and Network Sharing](sharing.md): share Ethernet as a Wi-Fi hotspot, or share Wi-Fi with a wired device on `lan0`.
- [Proxy, Tunnel and VPN](tunnel.md): six `cz-tunnel` scenes for proxies and VPNs, the `px` command wrapper, and profile import.
- [Kali Desktop over HDMI or VNC](desktop.md): the on-demand Sway desktop, and how to drive it from the CardputerZero keyboard.
- [Hardware Support](hardware.md): the chip, driver, and tools for each part, hardware video, notes on the ports, [Cap and 14-pin header settings](hardware.md#14-pin-header-and-caps), and measured battery life.
- [Flipper Zero Unleashed](flipper-zero-unleashed.md): the experimental Flipper Zero system emulator and its hardware bridges.

## Develop

- [Build, Deploy and Test](building.md): build the image, deploy to a running device, run the checks, and the repository layout.
- [Installer](../installer/README.md): the CardputerZero Store app that installs or dual-boots Kali Cyberdeck Edition.
- [Licenses and Attribution](licenses.md): the license of each component in the repository and the system image.
