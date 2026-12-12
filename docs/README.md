# Kali Cyberdeck Edition Documentation

[Kali Cyberdeck Edition](../README.md) / Docs

These pages explain how to install, use, and build Kali Linux Cyberdeck Edition for the M5Stack CardputerZero. The [project README](../README.md) gives the overview, screenshots, and measured numbers.

Cyberdeck Edition is text-first and keyboard-driven. It supports the CardputerZero hardware and can dual-boot with Stock OS. [Who It Is For](../README.md#who-it-is-for) explains more.

## Use the Device

- [Install and First Boot](install.md): install from Stock CardputerZero OS with no PC (Dual-Boot or Full Replace), or flash the image from a computer. Default login and SSH access.
- [Controls, Menus and App Stores](controls.md): the physical keymap, every built-in menu, the M5 Launcher, and the `App Manager` for M5 and Flipper apps.
- [Reading Long CLI Output in `cz-term` and `ov`](terminal.md): scrollback, command marks, `DECK` mode, the `ov` pager, `tldr` pages, pictures, and the Chawan web browser.
- [Web KVM in a Browser](web-kvm.md): use the device, the Kali desktop, and the App Deck from a browser on a computer or phone.
- [Stealth Mode and Web KVM Security](security.md): lock down incoming access on hostile networks, and choose and protect the Web KVM PIN.
- [Over-the-Air and Offline Updates](updates.md): signed `cz-ota` updates and rollback.

## Hardware, Connectivity and Desktop

- [USB-C OTG Gadget, BadUSB and Wireless](usb-and-wireless.md): `usb0` Ethernet, BadUSB, MTP, bootable ISOs, monitor mode, and Kali metapackages.
- [Hotspot and Network Sharing](sharing.md): share Ethernet as a Wi-Fi hotspot, or share Wi-Fi with a wired device on `lan0`.
- [Kali Desktop over HDMI or VNC](desktop.md): the on-demand Sway desktop over HDMI, VNC, or a browser tab, and how to drive it from the CardputerZero keyboard.
- [Hardware Support](hardware.md): every subsystem with its chip, driver, and user-space tools, notes on the Ethernet, Grove, and Cap ports, and measured battery life.
- [Flipper Zero Unleashed](flipper-zero-unleashed.md): the experimental Flipper Zero system emulator and its hardware bridges.

## Develop

- [Build, Deploy and Test](building.md): build the image, deploy to a running device, run the checks, and the repository layout.
- [Installer](../installer/README.md): the CardputerZero Store app that installs or dual-boots Kali Cyberdeck Edition.
- [Licenses and Attribution](licenses.md): the license of each component in the repository and the system image.
