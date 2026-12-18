# Hardware Support

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Hardware Support

Board support combines [Raspberry Pi Linux](https://github.com/raspberrypi/linux) (`6.18.39+rpt-rpi-v8`), out-of-tree drivers and Device Tree overlays from [`m5stack-linux-dtoverlays`](https://github.com/m5stack/m5stack-linux-dtoverlays), and audio/display/APT configuration from [`CardputerZero/pi-gen`](https://github.com/CardputerZero/pi-gen):

| Subsystem | Hardware / Bus | Kernel Driver(s) & Firmware | User-Space |
| :--- | :--- | :--- | :--- |
| **SoC & Boot** | Raspberry Pi CM0 Lite (`RP3A0` / `BCM2837`, Cortex-A53 `arm64`, 512 MB LPDDR2) | `bcm2710-rpi-cm0.dtb`, `raspi-firmware`, Linux `6.18.39+rpt-rpi-v8` (`apt-mark hold`), `zstd` ZRAM (75%) | `ext4` (`noatime`), `cz-firstboot-resize`, SSH host keygen, strict ARMv8.0 LSE gate |
| **1.9" IPS LCD** | `ST7789v3` `320x170` RGB565 on SPI0 CS0 (`GPIO25` DC) + `M5IOE1` PWM3 backlight | `panel-mipi-dbi-m.ko`, `st7789v_m5stack.ko`, `pwm_bl_m5stack.ko`, `cardputerzero,st7789v_lcd.bin`, `fb_load.service` | `czctl` DRM/KMS shell + headless `sway` Wayland host + `/dev/fb_lcd` (`cz-term`, `APPLaunch`), `fbcon=map:99` |
| **HDMI Output** | VideoCore IV KMS (`vc4-kms-v3d,cma-64`) | `vc4`, `zz-cardputerzero-hdmi-display.rules`, `91-cz-hdmi-hotplug.rules` | On-demand Sway Wayland desktop & `:5900` VNC (`cz-hdmi-hotplug`, `cz-desktop-ctl`), `VT2`-`VT6` consoles |
| **46-Key Keypad + LEDs** | `TCA8418` (`0x34` I2C1, IRQ `GPIO27`) + Caps/Fn/Tab LEDs on `M5IOE1` | `tca8418_keypad_m5stack.ko` (`cardputerzero-v5-overlay.dtbo`) | Isolated on `seat1` (`72-seat-cardputer-czctl.rules`), `tty1` masked, `/dev/uinput` Web KVM & desktop input |
| **Audio** | Everest `ES8389` (`0x10` I2C1 + I2S), 1W speaker (`GPIO24`), mic, 3.5mm jack detect (`GPIO17`) | `es8389_m5stack.ko`, `simple-amplifier.ko`, `cardputerzero-audio.ko` | PipeWire + WirePlumber + RTKit (ES8389 prioritized over HDMI) |
| **Onboard Wi-Fi** | `BCM43439` / `CYW4343A2` SDIO (`wlan0`, 2.4 GHz) | `brcmfmac` + CM0 `cyfmac43439-sdio.txt` (`boardflags3=0x04000000`, `nexmon` excluded) | `NetworkManager`, `czctl` Wi-Fi UI (30 FPS QR scan & profile QR share), `Wi-Fi Recon` |
| **Wired Ethernet** | CoreChips USB 10/100 LAN (`0fe6:9900`) on internal USB hub port `1-1.1` | `r8152` (registers first as `cdc_ether`), `10-cz-lan0.link` | Always named `lan0`, `NetworkManager`, `Ethernet / OTG` page, `Jack Profiler` |
| **USB Wireless** | USB-A Host / USB-C OTG (`wlan1`) | Patched `realtek-rtl88xxau-dkms` (`88XXau.ko` on Linux 6.18, USB hotplug) + `atheros` / `mediatek` / `realtek` firmware | `Wi-Fi Recon`, `monstart` / `monstop`, `aircrack-ng`, `wifite`, `hcxdumptool`, `kismet`, `bettercap` |
| **Bluetooth 5.0** | `BCM4343A2` HCI UART (`/dev/serial1` -> `ttyAMA0`) | `BCM4343A2.raspberrypi,0-compute-module.hcd`, `pi-bluetooth` (`btuart` / `hciuart.service`) | `bluez` (`AutoEnable=false` at boot), `Bluetooth & BLE`, `BT/USB HID Pad` (BLE HID over GATT) |
| **CSI Camera** | Sony `IMX219` 8 MP (`dtoverlay=imx219`, `camera_auto_detect=0`) | `imx219`, `unicam`, `/dev/dma_heap/vidbuf_cached` (`60-dma-heap.rules`) | SONAME-matched `/opt/rpi-libcamera` (`libcamera.so.0.8` + `ipa_rpi_vc4.so`), `rpicam-{hello,still,jpeg,vid,raw}` (`libcamera-*` aliases), `cz-qr-scan` (`libzbar`, 160×120 preview, 1×/2× zoom), `/dev/fb_lcd` `camera_app` wrapper |
| **Battery & Power** | TI `BQ27220` (`0x55` I2C1) / `ETA6965` + `M5IOE1` (`8 s` hold-up, `GPIO6` IRQ) | `bq27xxx_battery.ko`, `bq27xxx_battery_i2c.ko` (`bq27220_v5.dtbo`), hardened `powerfail_suo.ko` (`150 ms` debounce + synchronous sync & R/O remount), `i2c-dev` | `/sys/class/power_supply/`, `czctl` Battery Info, `cz-hw-status` |
| **IMU + Mag** | Bosch `BMI270` (`0x68` I2C1) + `BMM150` | `bmi270_core.ko`, `bmi270_i2c.ko`, `bmc150_magn.ko`, `bmc150_magn_bmi270.ko`, `bmi270-init-data.fw` | `/sys/bus/iio/devices/iio:device*`, M5 `Compass` |
| **RTC** | Epson `RX8130CE` (`0x32` I2C1) | `rtc-ds1307` (`epson,rx8130`), udev `hwclock --hctosys` at boot | `/dev/rtc0` (`hwclock -r` / `hwclock -w`) |
| **Infrared** | IR TX (`GPIO12`) + IR RX (`GPIO13`) | `gpio-ir-tx` & `gpio-ir` (`/dev/lirc0`, `/dev/lirc1`, group `video`) | `IR Arsenal` (LIRC TX/RX + `~/ir/tv-universal.ir`), `ir-ctl`, M5 `IR Remote` & `IR Chat` |
| **USB OTG + Power Mux** | `dwc2` USB 2.0 OTG + `M5IOE1` (`0x4f` I2C1) | `m5ioe1.ko`, `libcomposite`, `/sys/class/leds/{ext_usb_gpio_fun,ext_5v_out,grove_5v_out,grove_fun}` | `USB Arsenal`, `cz-usb-gadget` / `cz-flipper-gadget`, `cz-badusb`, `umtprd` MTP, `czctl` 5V/mux toggles |
| **14-Pin Cap & Grove** | SPI0 (`CS1` + `GPIO22` `CS2`), mini UART (`/dev/ttyS0` on `GPIO14`/`GPIO15`), I2C1, GPIO + PWM | `gpio-forwarder.ko`, `spi0-spidev2-gpio22-overlay.dtbo`, `raspi-utils-dt`, [`pigpio`](https://github.com/joan2937/pigpio) (`pigpiod`) | LoRa `SX1262` + `ATGM336H` GNSS (`gpsd.socket` on `/dev/ttyS0`), `CC1101` Sub-GHz + NFC (`libnfc`, `mfoc`, `mfcuk`) |

## QR Scanner

The camera scanner (`cz-qr-scan`) has these modes and limits:

- **Standard mode** is the default. The target is 30 FPS. The sensor combines each 2×2 block of pixels.
- **High-resolution mode** (`--hi-res`) has a target of 15 FPS. It reads all 3280×2464 pixels, so the 2× zoom keeps the full detail. Tunnel scans (`--tunnel-only`) use this mode, unless you add `--fast`. If the camera memory is not sufficient, the scanner uses the standard mode.
- **Formats**: By default, the scanner reads QR, EAN-13, UPC-A, Code 128, and Code 39. With `--all-barcodes`, it reads all the formats that `zbar` knows. Wi-Fi and tunnel scans read only QR codes.
- **Range**: The lens has a fixed focus. It is sharp at about 40–50 cm.

## Notes on Ports

- **Built-in Ethernet is `lan0`**: the LAN chip resets once during boot to change drivers. A USB network adapter plugged in at boot can take `eth0` during that reset. The `10-cz-lan0.link` rule names the built-in port `lan0` every time. USB adapters keep the kernel names `eth0`, `eth1`, and so on. Stealth Mode, the deck apps, and the shell all know the `lan0` name.
- **Grove and the 14-pin Cap share one UART**: in UART mode, the Grove port uses `GPIO14`/`GPIO15`, the same pins as the Cap UART (`/dev/ttyS0`). You cannot use a Grove UART device and a serial Cap at the same time. For Caps, see [14-Pin Header and Caps](#14-pin-header-and-caps).
- **To use a Grove UART device**: run `sudo cz-cap-uart on` and reboot. Then set `Grove Pin Mode` to `UART` and `Grove 5V Out` to `ON` in `Menu -> Cardputer HW`. The UART locks the VideoCore clock at 250 MHz, so turn it off again (`sudo cz-cap-uart off`) when you are done to save battery.
- **Cellular modules on Grove**: Linux can use a serial modem as a network link only if the modem supports PPP dial-up. The M5Stack Cat-1 unit (China Mobile `ML307R`) does not: its dial-up modes (RNDIS and ECM) need the module's USB lines, and the Grove cable carries only the UART. You can still drive its internal TCP/IP stack with AT commands.

## 14-Pin Header and Caps

Turn off the device before you install or remove a Cap. Then set these items in `Menu -> Cardputer HW`:

| Setting | Value for a Cap | Function |
| :--- | :--- | :--- |
| `EXT 5V Rail` | `ON` | Supplies the Cap. It also connects the UART, I2C, and SPI pins to the header. The rail is off after a restart |
| `14P Cap UART` | `ON` for a serial Cap (GPS), then reboot | Enables `/dev/ttyS0` on `GPIO14`/`GPIO15`. Set it to `OFF` when you do not use it, to save battery |
| `USB-C OTG Mux` | `Host` | Keeps `GPIO23` and `GPIO26` on the header. `OTG` connects these two pins to the internal USB hub. This setting does not change the USB-C port, which has a [physical switch](usb-and-wireless.md#usb-c-otg-gadget--badusb-cz-usb-gadget--cz-badusb) |

- **M5Stack `LoRa` and `GPS` apps** turn on the 5V rail when they start, and restore it when they close. The GPS app also needs `14P Cap UART`.
- **LoRa Caps**: the M5Stack `LoRa` app supports the [Cap LoRa-1262](https://docs.m5stack.com/en/cap/Cap_LoRa-1262). It does not support the older [Cap LoRa868](https://docs.m5stack.com/en/cap/Cap_LoRa868), which has GPS but no Grove port. With that Cap, the app shows `0x43 not found`.
- **CC1101 + NFC Cap**: see [Flipper Zero Unleashed](flipper-zero-unleashed.md#cc1101--nfc-cap-partial).

To use the header pins as GPIO, remove the Cap. For `GPIO14` or `GPIO15`, also set `14P Cap UART` to `OFF` and reboot, because the UART uses these pins. Then turn on the 5V rail:

```bash
echo 1 > /sys/class/leds/ext_5v_out/brightness   # Connect the header pins
pinctrl set 15 op dh                             # GPIO15 high
pinctrl set 15 ip                                # Set it back to an input
```

- If the rail is off, `pinctrl get 15` still shows `hi`, but the level does not reach the header. `GPIO22`, `GPIO23`, and `GPIO26` do not go through the level shifters, so they do not need the rail.
- Do not drive `GPIO2`/`GPIO3` (I2C) or `GPIO7`, `GPIO9`, `GPIO10`, and `GPIO11` (SPI). The keyboard and the LCD use the same buses.
- For the pin positions, see the [M5Stack CardputerZero page](https://docs.m5stack.com/en/CardputerZero).

## Battery Life

The battery is rated at 1,750 mAh. The numbers below come from the battery gauge (`bq27220`) on a CardputerZero with v0.9.0, on battery at about 4.05 V. Wi-Fi was connected, with no HDMI, USB devices, or Cap module. Each state ran for 15 s to settle, then the gauge was read once per second for 45 s. The runtime is the full charge that the gauge reported (1,685 mAh on this unit) divided by the draw.

**Test settings**

- `LCD Backlight`: 60%.
- `LCD Timeout`: 120 s. The backlight turns off after 2 minutes with no key press.
- Wi-Fi Power Saving was on. It now defaults to off.
- CPU: `ondemand` governor, 600 to 1000 MHz. The CPU stays at 600 MHz when idle.
- Kali Desktop and VNC: off.

| State | Draw | Runtime |
| :--- | :---: | :---: |
| Idle, backlight off (**default** after 2 minutes with no key press) | 146 mA | ~11.5 h |
| Idle, backlight at 60% (**default** while you use the device) | 177 mA | ~9.5 h |
| Idle, backlight at 100% | 196 mA | ~8.5 h |
| Idle, backlight off, Wi-Fi power save off | 148 mA | ~11.5 h |
| Kali Desktop and VNC on, no viewer connected, backlight off | 151 mA | ~11 h |
| One CPU core busy (1000 MHz) | 284 mA | ~6 h |
| All four CPU cores busy (1000 MHz, CPU at 58 °C) | 643 mA | ~2.5 h |
| All four CPU cores busy, CPU limited to 600 MHz | 391 mA | ~4.3 h |

What to expect:

- **Light use**: The device is idle most of the time. With the default settings, the battery lasts from about 9.5 h (screen always on) to 11.5 h (screen mostly off).
- **Heavy CPU work**: Password cracking or compiling on all four cores uses about 4 times the idle draw. The battery lasts about 2.5 h.
- **The backlight**: The backlight is the largest cost at idle. At 60%, it adds about 30 mA (20%). A shorter `LCD Timeout` or a lower `LCD Backlight` gives the most extra time.
- **A lower CPU speed**: At 600 MHz, the draw is 39% lower, but a job takes 1.67 times as long. The energy for one job is almost the same, so the system has no CPU power profiles.
- **HDMI**: While a monitor is connected, the CPU stays at 1000 MHz. At a lower speed, the video clock also slows, and the picture flickers. The full speed adds about 30 mA.
- **Not measured**: Wi-Fi with heavy traffic, Bluetooth, a connected VNC viewer, a full HDMI session, USB devices, Cap modules, and modems. Each of these shortens the runtime.
- **Battery age**: A battery holds less charge as it gets older. The gauge reports the current full charge in `charge_full`.
- **Low-battery warnings**: When the device runs on battery and is not locked, `czctl` lights up the LCD and shows a popup at the level you choose in `Settings -> Power -> Low Battery Warning` (`5%`, `10%`, `15%`, or `20%`; the default is `15%`). If you choose more than `5%`, a `Critical battery` warning also shows at `5%`. Choose `OFF` to turn the warning off. If another popup or prompt is open, `czctl` waits until it closes. Plugging in `USB-C2` closes an open warning automatically.

To read the draw on your device, run `cat /sys/class/power_supply/bq27220-0/current_now`. The value is in µA, and it is negative when the device runs on battery.
