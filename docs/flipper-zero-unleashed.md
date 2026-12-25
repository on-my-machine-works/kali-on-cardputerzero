# Flipper Zero Unleashed on CardputerZero (Experimental)

<p align="center">
  <img src="media/screen-flipper-unleashed.png" width="380" alt="Flipper Zero Unleashed running on CardputerZero" /><br />
  <sub><b>Flipper Zero Unleashed</b>: the Flipper desktop with the <code>CC1101 + NFC</code> Cap on the <code>SUB</code> and <code>NFC</code> rails</sub>
</p>

`Flipper Zero Unleashed` runs Flipper Zero `F7` firmware inside a virtual `STM32WB55` microcontroller on Kali Linux Cyberdeck Edition. The operating system includes only two programs for it, about `9.5 MiB` together: the host panel (`1.8 MiB`) and a trimmed `qemu-system-arm` engine (`7.7 MiB`). No third-party firmware or virtual SD card image ships inside the Kali image.

## Why Emulate Flipper Zero Here?

This experimental feature tests a new direction for [`zero2zero`](https://github.com/on-my-machine-works/zero2zero). Instead of linking two separate devices, it emulates the Flipper system and uses the onboard hardware. The emulator uses extra battery power while it runs, so `czctl` freezes it at `0%` CPU when you switch away.

The Flipper community already maintains a rich collection of field tools and protocols. With the `CC1101 + NFC` Cap, the Flipper Sub-GHz and NFC apps use real radios on the CardputerZero. This support works only in part (see [CC1101 + NFC Cap (Partial)](#cc1101--nfc-cap-partial)).

When you open the app for the first time, it connects to [`DarkFlippers/unleashed-firmware`](https://github.com/DarkFlippers/unleashed-firmware) on GitHub over HTTPS. It downloads the latest Extra (`e`) update archive and makes sure that the SHA-256 digest matches the release metadata. It then writes the firmware to virtual flash and formats a `256 MiB` FAT32 virtual SD card in user space.

## Where to Open the App

`czctl` registers `Flipper Zero Unleashed` in two menus and exposes a command-line launcher. Use any of these three paths to start it:

1. Press key `8` (`Kali`) on the idle home screen, select `Flipper Zero Unleashed`, and press `Enter`.
2. Open `Menu -> Apps -> System`, select `Flipper Zero Unleashed`, and press `Enter`.
3. Over SSH or in `cz-term`, run `czctl open /usr/share/czctl/apps/System/flipper-unleashed.fap.sh`.

## First-Run Firmware Download

Before you install the firmware, make sure that the CardputerZero has an active Wi-Fi, Ethernet, or USB network route to GitHub. The downloaded images live in `~/.local/share/cz-unleashed/profile/`. Follow these steps on first launch:

1. Open `Flipper Zero Unleashed` from `Kali Arsenal` or `Menu -> Apps -> System`.
2. Wait for the setup card to read the latest Extra release metadata from GitHub.
3. Press `Enter` or key `5` (`Install`) to start the archive download.
4. Wait for the SHA-256 comparison, flash write, and FAT32 file extraction to reach `100%`.

When extraction finishes, the virtual `STM32WB55` boots straight into Unleashed. If Wi-Fi drops during download, open the app again and press key `5` (`Retry`). If a complete archive is already on disk with a matching SHA-256 digest, the installer reuses it without downloading again.

## Controls and Theme Sync

By default, the `128x64` Flipper LCD palette tracks your active `czctl` UI theme (`Kali Dark`, `OG Flipper`, `Flipper Mono`, or `Catppuccin Mocha`). When you press `Tab` to switch apps, `czctl` freezes the emulator process group at `0%` CPU until you focus it again. Physical keys `4` through `8` map to the five bottom softkeys:

1. Press the arrow keys (or `W`, `A`, `S`, `D`) to move across Flipper menus.
2. Press `Enter` or `Space` to send `OK` to the Flipper.
3. Press `Esc` or `Backspace` to send `Back` to the Flipper.
4. Press key `4` (`Exit`) to stop the virtual machine and return to `czctl`.
5. Press key `5` (`LCD:Kali`, `LCD:Mono`, `LCD:Mocha`, or `LCD:OG`) to cycle the LCD palette.
6. Press key `6` (`Pause` or `Resume`) to freeze or resume the guest CPU at `0%`.
7. Press key `7` (`Mute` or `Unmute`) to mute or unmute the `ES8389` piezo speaker output.
8. Press key `8` (`Info`) to open hardware bridge status and firmware management controls.

If you cycle key `5` back to the palette that matches your active `czctl` theme, automatic theme tracking resumes.

## Upgrade, Reinstall, Reset, and Uninstall

You can upgrade, repair, or remove the installed firmware from the CardputerZero keyboard without SSH. Destructive actions require a second press on `Confirm` or `Enter` before any file changes on disk. Press key `8` (`Info`) inside the app to use these softkey actions:

1. If a newer Extra release exists on GitHub, press `Enter` or key `5` (`Update`) to upgrade in place.
2. To repair the current version, press key `5` (`Reinstall`), then press `Enter` or key `5` (`Confirm`).
3. To wipe all guest data and start fresh, press key `6` (`Reset`), then press `Enter` or key `6` (`Confirm`).
4. To remove the firmware and SD image, press key `7` (`Uninstall`), then press `Enter` or key `7` (`Confirm`).

`Update` and `Reinstall` preserve internal `/int` Bluetooth bonds and saved SD files. During `Reset`, the app downloads and hashes the archive before it deletes `flash.img` and `sd.img`. If a bad firmware build halts the virtual CPU or fails to boot within `20` seconds, the window stays open at `0%` CPU. Press key `8` (`Recover`) to reinstall, reset, or uninstall from the keyboard.

## Hardware Bridges on CardputerZero

The host wrapper connects virtual Flipper peripherals to physical CardputerZero hardware on demand. Unused bridges stay closed so idle sessions consume minimal power.

| Flipper Peripheral | CardputerZero Hardware | Runtime Behavior |
| :--- | :--- | :--- |
| `128x64` LCD, RGB LED, Vibro | `320x170` Wayland `wl_shm` panel | Integer `2x` (`256x128`) LCD scaling with duplicate-frame deduplication and side status pills |
| Bluetooth LE (`STM32WB55` HCI) | `BCM4343A2` (`hci0`) via `BlueZ` D-Bus | Lazy pure-Rust `zbus` daemon (`0 B` when Flipper Bluetooth is off) for Mobile App RPC, `0x1812` BLE HID, Extra Beacons, and 6-digit pairing |
| Infrared TX and RX | `GPIO12` (`/dev/lirc0`) and `GPIO13` (`/dev/lirc1`) | Transmits carrier waveforms on `/dev/lirc0` and streams `MODE2` pulses from `/dev/lirc1` into the virtual IR receiver |
| Piezo Speaker (`TIM16` PWM) | `ES8389` (`PipeWire` / `libpulse-simple`) | Opens an audio stream only while a tone plays and closes `250 ms` after silence (`0%` idle audio CPU) |
| USB BadUSB HID and CDC CLI | `dwc2` USB-C OTG (`/dev/hidg0`, `/dev/ttyGS0`) | Keeps the virtual USB cable detached on battery for `FreeRTOS` `WFI` sleep and forwards boot keyboard reports during BadUSB |
| Battery Gauge (`BQ27520`) | `TI BQ27220` (`/sys/class/power_supply/`) | Syncs real charge percentage, voltage, current, charging state, and temperature every `15` seconds |
| Sub-GHz radio (`CC1101`) | `CC1101 + NFC` Cap (`/dev/spidev0.1`, `GDO0` on `GPIO15`) | Opens the Cap only while a Sub-GHz app uses the radio. Receives and transmits through the real chip (partial, see below) |
| NFC (`ST25R3916`) | `CC1101 + NFC` Cap (`/dev/spidev0.2`, `IRQ` on `GPIO23`) | Loads the `spi0-spidev2-gpio22` overlay when the Cap answers, and unloads it with the power. Reads cards through the real chip (partial, see below) |

To pair the Flipper Mobile App over Bluetooth LE, follow these four steps:

1. Open `Settings -> Bluetooth` inside the Flipper menu and turn Bluetooth `ON`.
2. Start pairing to your Flipper from the Flipper Mobile App on your phone.
3. Make sure that the 6-digit passkey on the Flipper LCD matches the code on your phone.
4. Press `Enter` on the CardputerZero and accept the prompt on your phone.

To send BadUSB keystrokes over USB-C, flip the left-side USB switch on the CardputerZero to `SLAVE`. Connect a USB data cable to `USB-C2` on the right side, and enable `combo` or `hid` mode in `Menu -> Network -> Links & Radios -> USB OTG Gadget`.

## CC1101 + NFC Cap (Partial)

The `CC1101 + NFC` Cap has the same two radio chips as a Flipper Zero. When the Cap is on the 14-pin header, the Flipper Sub-GHz and NFC apps use these chips. This support is experimental, and only some functions work:

| Function | Status | Limits |
| :--- | :--- | :--- |
| Sub-GHz `Read` | Works | |
| Sub-GHz transmit (`Send` a saved signal) | Works | The timing of each pulse can be late by up to `20 µs` |
| Sub-GHz `Frequency Analyzer` | Not tested | |
| NFC `Read` | Works, slow | Tested with `NTAG215`. A read takes about `4` seconds (about `1` second on a real Flipper). The first read after the NFC app opens takes about `15` seconds |
| NFC card emulation (`Emulate`) | Partial | A reader sees the card ID. Most readers stop before the emulated firmware answers a data request |

The emulated firmware runs about four times slower than a real Flipper. This speed causes the slow NFC reads and the emulation limit.

Turn off the device before you attach or remove the Cap. If no Cap answers when the app starts, the app turns off the 5V rail of the header until you open the app again. It also turns off the rail when it closes.

The side rails of the app show two status pills. Press key `8` (`Info`) to read the full status of each chip:

- `SUB`: gray when no Cap answers, lit when the `CC1101` is ready, green while it receives, yellow while it transmits, and red on an error.
- `NFC`: gray when no Cap answers, lit when the `ST25R3916` is ready, yellow while the field is on, and green while it reads a card or talks to a reader.

If an app that works in the background has the Cap, such as the [`libnfc` bridge](radio.md#libnfc-tools) of `NFC`, both pills are red, and `Info` shows `Another app uses the Cap: close it`. The pills change by themselves when that app is done.

If the keyboard bus is blocked, a notice comes up over the Flipper screen, because no key works then. [14-Pin Header and Caps](hardware.md#14-pin-header-and-caps) tells you what to do.

The Cap shares its power and pins with other functions. Do not use them at the same time as the Cap (see [14-Pin Header and Caps](hardware.md#14-pin-header-and-caps)):

1. If `USB-C OTG Mux` is set to `OTG`, the Cap has no power. `Info` shows `No power: USB-C is in device mode`. Set it to `Host`. Apps that borrow the USB-C port also turn off the 5V rail until they close.
2. If the header UART (`cz-cap-uart`) is on, it uses `GPIO14` and `GPIO15`. `Info` shows `GDO0 (GPIO15) busy: Cap UART on?`.

## Command-Line Usage

You can manage firmware images or talk to a running Flipper session from `cz-term` or SSH with `/usr/bin/cz-unleashed`. Update commands acquire a file lock on `~/.local/share/cz-unleashed/session.lock` so two processes cannot write to `sd.img` at the same time. The `--cli` flag attaches the virtual USB cable for the command and detaches it on exit so `FreeRTOS` sleep resumes:

```bash
cz-unleashed --check-update                 # Compare installed firmware against GitHub latest Extra
cz-unleashed --update                       # Install or upgrade non-destructively from GitHub
cz-unleashed --update ~/custom-f7.tgz       # Install or downgrade from a local F7 .tgz archive
cz-unleashed --reinstall                    # Reflash current Extra release while keeping user data
cz-unleashed --reset                        # Clean factory wipe and fresh install from GitHub
cz-unleashed --uninstall-firmware           # Delete flash.img and sd.img (~257 MiB logical)
cz-unleashed --cli "info device"            # Run a Flipper CLI command over virtual USB CDC
cz-unleashed --hmp "info power"             # Query the private QEMU HMP monitor socket
```

## Resource Footprint and Licensing

The app adds no APT packages. When it is closed, it uses no RAM or CPU:

- Compressed `.img.xz` and `cz-ota` size delta: about 2.5 MiB
- Uncompressed rootfs files (`/usr/lib/cz-unleashed/` and `/usr/bin/cz-unleashed`): about 10 MiB
- Active emulator memory (`panel` + trimmed `qemu-system-arm`): about 30 MiB PSS (about 45 MiB with the headless `sway` `pixman` host and the active `zbus` BLE daemon)
- Host wrapper license (`/usr/lib/cz-unleashed/panel`): `MIT` ([`LICENSE`](../emulation/cz-unleashed/LICENSE) and [`THIRD-PARTY-LICENSES.md`](../emulation/cz-unleashed/THIRD-PARTY-LICENSES.md))
- Virtual machine license (`/usr/lib/cz-unleashed/qemu-system-arm`): `GPL-2.0` ([QEMU](https://www.qemu.org/)) with `BSD-3-Clause` board sources from [`KaraZajac/FlipperZeroEmu`](https://github.com/KaraZajac/FlipperZeroEmu), with corresponding source archives hosted on each GitHub Release
- Downloaded guest firmware (`~/.local/share/cz-unleashed/profile/`): `GPL-3.0`, downloaded by the user at runtime from [`DarkFlippers/unleashed-firmware`](https://github.com/DarkFlippers/unleashed-firmware)

`Flipper Zero Unleashed` is an independent open-source project. It is not affiliated with or endorsed by Flipper Devices Inc., OffSec Services Limited, M5Stack, or the Unleashed Firmware maintainers. `Kali Linux`, `Flipper Zero`, `M5Stack`, `CardputerZero`, `Raspberry Pi`, and `Bluetooth` are trademarks of their respective owners.
