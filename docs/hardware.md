# Hardware Support

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Hardware Support

Board support combines [Raspberry Pi Linux](https://github.com/raspberrypi/linux) (`6.18.39+rpt-rpi-v8`), out-of-tree drivers and Device Tree overlays from [`m5stack-linux-dtoverlays`](https://github.com/m5stack/m5stack-linux-dtoverlays), and audio/display/APT configuration from [`CardputerZero/pi-gen`](https://github.com/CardputerZero/pi-gen):

| Subsystem | Hardware / Bus | Kernel Driver(s) & Firmware | User-Space |
| :--- | :--- | :--- | :--- |
| **SoC & Boot** | Raspberry Pi CM0 Lite (`RP3A0` / `BCM2837`, Cortex-A53 `arm64`, 512 MB LPDDR2) | `bcm2710-rpi-cm0.dtb`, `raspi-firmware`, Linux `6.18.39+rpt-rpi-v8` (`apt-mark hold`), `zstd` ZRAM (75%) | `ext4` (`noatime`), `cz-firstboot-resize`, SSH host keygen, strict ARMv8.0 LSE gate |
| **1.9" IPS LCD** | `ST7789v3` `320x170` RGB565 on SPI0 CS0 (`GPIO25` DC) + `M5IOE1` PWM3 backlight | `panel-mipi-dbi-m.ko`, `st7789v_m5stack.ko`, `pwm_bl_m5stack.ko`, `cardputerzero,st7789v_lcd.bin`, `fb_load.service` | `czctl` DRM/KMS shell + headless `sway` Wayland host + `/dev/fb_lcd` (`cz-term`, `APPLaunch`), `fbcon=map:99` |
| **HDMI Output** | VideoCore IV KMS (`vc4-kms-v3d,cma-64`) | `vc4`, `zz-cardputerzero-hdmi-display.rules`, `91-cz-hdmi-hotplug.rules` | On-demand Sway Wayland desktop & `:5900` VNC (`cz-hdmi-hotplug`, `cz-desktop-ctl`), `VT2`-`VT6` consoles |
| **46-Key Keypad + LEDs** | `TCA8418` (`0x34` I2C1, IRQ `GPIO27`) + Caps/Fn/Tab LEDs on `M5IOE1` | `tca8418_keypad_m5stack.ko` (`cardputerzero-v5-overlay.dtbo`, and `cz-v3-keys.dtbo` on a [V0.3 board](#pre-release-board-v03)) | Isolated on `seat1` (`72-seat-cardputer-czctl.rules`), `tty1` masked, `/dev/uinput` Web KVM & desktop input |
| **Audio** | Everest `ES8389` (`0x10` I2C1 + I2S), 1W speaker (`GPIO24`), mic, 3.5mm jack detect (`GPIO17`) | `es8389_m5stack.ko`, `simple-amplifier.ko`, `cardputerzero-audio.ko` | PipeWire + WirePlumber + RTKit (ES8389 prioritized over HDMI) |
| **Onboard Wi-Fi** | `BCM43439` / `CYW4343A2` SDIO (`wlan0`, 2.4 GHz) | `brcmfmac` + CM0 `cyfmac43439-sdio.txt` (`boardflags3=0x04000000`, `nexmon` excluded) | `NetworkManager`, `czctl` Wi-Fi UI (30 FPS QR scan & profile QR share), `Wardrive` |
| **Wired Ethernet** | CoreChips USB 10/100 LAN (`0fe6:9900`) on internal USB hub port `1-1.1` | `r8152` (registers first as `cdc_ether`), `10-cz-lan0.link` | Always named `lan0`, `NetworkManager`, `Ethernet / OTG` page, `Jack Profiler` |
| **USB Wireless** | USB-A Host / USB-C OTG (`wlan1`) | Patched `realtek-rtl88xxau-dkms` (`88XXau.ko` on Linux 6.18, USB hotplug) + `atheros` / `mediatek` / `realtek` firmware | `Wardrive`, `monstart` / `monstop`, `aircrack-ng`, `wifite`, `hcxdumptool`, `kismet`, `bettercap` |
| **Bluetooth 5.0** | `BCM4343A2` HCI UART (`/dev/serial1` -> `ttyAMA0`) | `BCM4343A2.raspberrypi,0-compute-module.hcd`, `pi-bluetooth` (`btuart` / `hciuart.service`) | `bluez` (`AutoEnable=false` at boot), `Bluetooth & BLE`, `BT/USB HID Pad` (BLE HID over GATT) |
| **CSI Camera** | Sony `IMX219` 8 MP (`dtoverlay=imx219`, `camera_auto_detect=0`) | `imx219`, `unicam`, `/dev/dma_heap/vidbuf_cached` (`60-dma-heap.rules`) | SONAME-matched `/opt/rpi-libcamera` (`libcamera.so.0.8` + `ipa_rpi_vc4.so`), `rpicam-{hello,still,jpeg,vid,raw}` (`libcamera-*` aliases), `cz-qr-scan` (`libzbar`, 160×120 preview, 1×/2× zoom), `cz-camera-engine` (`Field Camera`), `/dev/fb_lcd` `camera_app` wrapper |
| **Battery & Power** | TI `BQ27220` (`0x55` I2C1) / `ETA6965` + `M5IOE1` (`8 s` hold-up, `GPIO6` IRQ) | `m5_bq27xxx_battery.ko`, `m5_bq27xxx_battery_i2c.ko` (`bq27220_v5.dtbo`), hardened `powerfail_suo.ko` (`150 ms` debounce + synchronous sync & R/O remount, [`M5IOE1` status](#read-the-status-of-the-power-chip)), `i2c-dev` | `/sys/class/power_supply/`, `czctl` Battery Info, `cz-hw-status` |
| **IMU + Mag** | Bosch `BMI270` (`0x68` I2C1) + `BMM150` | `bmi270_core.ko`, `bmi270_i2c.ko`, `bmc150_magn.ko`, `bmc150_magn_bmi270.ko`, `bmi270-init-data.fw` | `/sys/bus/iio/devices/iio:device*`, M5 `Compass` |
| **RTC** | Epson `RX8130CE` (`0x32` I2C1) | `rtc-ds1307` (`epson,rx8130`), udev `hwclock --hctosys` at boot | `/dev/rtc0` (`hwclock -r` / `hwclock -w`) |
| **Infrared** | IR TX (`GPIO12`) + IR RX (`GPIO13`) | `gpio-ir-tx` & `gpio-ir` (`/dev/lirc0`, `/dev/lirc1`, group `video`) | `IR Arsenal` (LIRC TX/RX + `~/ir/tv-universal.ir`), `ir-ctl`, M5 `IR Remote` & `IR Chat` |
| **USB OTG + Power Mux** | `dwc2` USB 2.0 OTG + `M5IOE1` (`0x4f` I2C1) | `m5ioe1.ko`, `libcomposite`, `/sys/class/leds/{ext_usb_gpio_fun,ext_5v_out,grove_5v_out,grove_fun}` | `USB Arsenal`, `cz-usb-gadget` / `cz-flipper-gadget`, `cz-badusb`, `umtprd` MTP, `czctl` 5V/mux toggles |
| **14-Pin Cap & Grove** | SPI0 (`CS1` + `GPIO22` `CS2`), mini UART (`/dev/ttyS0` on `GPIO14`/`GPIO15`), I2C1, GPIO + PWM | `gpio-forwarder.ko`, `spi0-spidev2-gpio22-overlay.dtbo`, `raspi-utils-dt`, [`pigpio`](https://github.com/joan2937/pigpio) (`pigpiod`) | [Cap apps](radio.md), `Probe Bench`, LoRa `SX1262` + `ATGM336H` GNSS (`gpsd.socket` on `/dev/ttyS0`), `CC1101` Sub-GHz + NFC (`libnfc`, `mfoc`, `mfcuk`) |

## Pre-Release Board (V0.3)

M5Stack made a V0.3 board before the retail board (V0.6). When the device starts, `cz-board` reads the board version. On a V0.3 board, it changes these settings:

- **Keys**: the `Sym` layer gives the symbols printed on the V0.3 keys. On the `Fn` layer, `PgUp`, `PgDn`, `Home`, `Ins`, and `End` are on `K`, `L`, `N`, `M`, and `B`. The shortcuts of the apps, such as `Fn + T`, stay the same.
- **Camera**: `GPIO16` turns on the camera.
- **Battery**: the battery gauge uses 1,200 mAh.
- **Headphones**: if the headphone amplifier (`TPA6130A2`, `0x60` on I2C1) answers, it becomes part of the sound card.
- **Speaker**: the board cannot detect headphones, so the speaker stays on when you plug them in. [Voice memos](camera.md#tags-and-voice-memos) play only when [`Speaker`](controls.md#speaker) is on.

The keys change at the first start. Reboot one time for the other settings.

> [!CAUTION]
> Select `Menu -> Settings -> Power -> Shutdown` before you slide the power switch of a V0.3 board to off. This switch does not warn the system before the power goes off, so you can lose data.

> [!NOTE]
> These settings are not tested on a real V0.3 board yet. They come from the driver files of M5Stack, and the key layout matches the photo in [issue 19](https://github.com/on-my-machine-works/kali-on-cardputerzero/issues/19).

### Key Layout

To see the board version and the key layout, run `cz-board`. If the layout is wrong, set it yourself:

```bash
sudo cz-board v3       # V0.3 keys
sudo cz-board retail   # Retail settings
sudo cz-board auto     # Choose by the board version (default)
```

On a retail board, `sudo cz-board v3` changes only the keys. If `cz-board` does not know the board version, it uses the retail settings and shows the ID of the board.

### Headphones and Speaker

On a V0.3 board, turn the speaker off with [`Speaker`](controls.md#speaker), and set the headphone level with the mixer:

```bash
amixer -c ES8389Audio sset 'TPA6130A2 Headphone' 40   # 0 to 63 (default: 32)
sudo alsactl store                                    # Keep it after a power cut
```

## Camera and QR Scanner

For the camera modes, the memory that they use, and the barcode formats, see [Camera and QR Codes](camera.md#camera-details).

## Hardware Video

`ffmpeg` (`h264_v4l2m2m`) and `rpicam-vid` can use the hardware H.264 codec. It works in the 48 MiB that `gpu_mem` in `config.txt` gives to the firmware. The firmware default is 64 MiB, so Linux gets 16 MiB more RAM.

- **720p** works at any time. Use it while an HDMI monitor is connected: `rpicam-vid -n --codec h264 --width 1280 --height 720 -t 10000 -o video.h264`.
- **1080p** works only while the HDMI desktop is off. With a 1080p desktop, the shared CMA memory is not sufficient, and the recording fails.
- **After you change `gpu_mem`**: restart, and then run `sudo bench-cma-stress.sh`. It takes photos and records and plays 720p video. With `gpu_mem=32`, the playback hangs.

## Notes on Ports

- **Built-in Ethernet is always `lan0`**. USB adapters keep the kernel names `eth0`, `eth1`, and so on.
- **Grove and the 14-pin Cap share one UART**: in UART mode, the Grove port uses `GPIO14`/`GPIO15`, the same pins as the Cap UART (`/dev/ttyS0`). You cannot use a Grove UART device and a serial Cap at the same time. For Caps, see [14-Pin Header and Caps](#14-pin-header-and-caps).
- **To use a Grove UART device**: run `sudo cz-cap-uart on` and reboot. Then set `Grove Pin Mode` to `UART` and `Grove 5V Out` to `ON` in `Menu -> Cardputer HW`. The UART locks the VideoCore clock at 250 MHz, so turn it off again (`sudo cz-cap-uart off`) when you are done to save battery.
- **Cellular modules on Grove**: Linux can use a serial modem as a network link only if the modem supports PPP dial-up. The M5Stack Cat-1 unit (China Mobile `ML307R`) does not: its network modes need USB, and Grove carries only the UART. You can still use it with AT commands.

## 14-Pin Header and Caps

> [!CAUTION]
> Caps are not hot-swappable. Slide the power switch to off before you attach or remove a Cap.
>
> Attach a Cap with screws of `M2 x 4 mm` or shorter. A longer screw can press into the internal circuit board.

Set these items in `Menu -> Cardputer HW`:

| Setting | Value for a Cap | Function |
| :--- | :--- | :--- |
| `EXT 5V Rail` | `ON` | Supplies the Cap. It also connects the UART, I2C, and SPI pins to the header. The rail is off after a restart |
| `14P Cap UART` | `ON` for a serial Cap (GPS), then reboot | Enables `/dev/ttyS0` on `GPIO14`/`GPIO15`. Set it to `OFF` when you do not use it, to save battery |
| `14P USB Mux` | `GPIO` | Keeps `GPIO23` and `GPIO26` on the header. `USB` connects these two pins to port 4 of the internal USB hub. This setting does not change the USB-C port, which has a [physical switch](usb-and-wireless.md#usb-c-otg-gadget--badusb-cz-usb-gadget--cz-badusb) |

- **M5Stack `LoRa` and `GPS` apps** turn on the 5V rail when they start, and restore it when they close. The GPS app also needs `14P Cap UART`.
- **LoRa Caps**: the M5Stack `LoRa` app supports the [Cap LoRa-1262](https://docs.m5stack.com/en/cap/Cap_LoRa-1262). It does not support the older [Cap LoRa868](https://docs.m5stack.com/en/cap/Cap_LoRa868), which has GPS but no Grove port. With that Cap, the app shows `0x43 not found`.
- **CC1101 + NFC Cap**: use the `NFC` and `Sub-GHz Scout` apps, or [Flipper Zero Unleashed](flipper-zero-unleashed.md#cc1101--nfc-cap-partial). They turn off the 5V rail when they stop using the Cap and when they find no Cap, also if you turned it on before. [`cz-nfc-cli`](radio.md#libnfc-tools) does the same for one `libnfc` command.
- **Built-in Cap apps**: [Radio SDR and Cap Apps](radio.md) lists the apps, the Cap that each one needs, and how to use them. They turn on the 5V rail when they start.

The two Grove ports are not wired in the same way:

| Port | Connection |
| :--- | :--- |
| Grove port on the side of the CardputerZero | Behind a switch (`GPIO4`). It carries the UART until you set `Grove Pin Mode` to `I2C` |
| Grove port on the CC1101 + NFC Cap | Directly on the internal I2C bus (`i2c-1`, `GPIO2`/`GPIO3`) while the 5V rail is on. The keyboard (`0x34`) and the `M5IOE1` power and backlight chip (`0x4f`) use the same bus |

If a cable, a device, or a Cap with a bad connection holds one of these two wires low, no key works. `Sub-GHz Scout` and `Flipper Zero Unleashed` check the bus after they turn on the rail, and name the wire (`SCL` or `SDA`). Then:

1. Slide the power switch to off. Do not pull the Cap while the device is on. The Web KVM and SSH still work, so you can save your work and close the app first.
2. Disconnect the Grove cable from the Cap, and check that the Cap sits correctly.
3. Turn on the device.

To use the header pins as GPIO, remove the Cap. For `GPIO14` or `GPIO15`, also set `14P Cap UART` to `OFF` and reboot, because the UART uses these pins. Then turn on the 5V rail:

```bash
echo 1 > /sys/class/leds/ext_5v_out/brightness   # Connect the header pins
pinctrl set 15 op dh                             # GPIO15 high
pinctrl set 15 ip                                # Set it back to an input
```

- If the rail is off, `pinctrl get 15` still shows `hi`, but the level does not reach the header. `GPIO22`, `GPIO23`, and `GPIO26` do not go through the level shifters, so they do not need the rail.
- The NFC device `/dev/spidev0.2` holds `GPIO22` at 3.3V. The Cap apps load this device only while they need it, because the pin sends about 18 mA into a Cap without power. If you load it by hand, unload it after use with `sudo dtoverlay -r spi0-spidev2-gpio22-overlay`, and then set the pin back with `pinctrl set 22 ip`.
- A Cap can stop the LCD while its 5V rises: the backlight stays on, but the picture is gone. The Cap apps send no data to the LCD during that time. After each switch of the 5V, they also check the frame signal of the LCD on `GPIO5`, and reset an LCD that has stopped. To do this check yourself, run `cz-cap check-lcd`. To reset the LCD in any case, run `cz-cap reset-lcd`.
- Do not drive `GPIO2`/`GPIO3` (I2C) or `GPIO7`, `GPIO9`, `GPIO10`, and `GPIO11` (SPI). The keyboard and the LCD use the same buses.
- For the pin positions, see the [M5Stack CardputerZero page](https://docs.m5stack.com/en/CardputerZero).

## Find the Cause of an Unexpected Restart

At each boot, the system writes one record to `/run/cz-boot-status`. This file is in RAM, and only `root` can read it. The record has no boot ID, network name, address, hostname, or user name. To show it, run `sudo cz-boot-status`:

| Field | Meaning |
| :--- | :--- |
| `boot_utc` | The time of the record, a few seconds after the kernel starts. |
| `last_saved_utc` | The last time that the previous boot saved its clock. It does this every minute, and when it shuts down. In `Passive`, internet time is off, so this time can be old. |
| `clock_gap_s` | The seconds between these two times. A restart gives less than about 90. A larger value shows that the device was off, or did not respond, for that time. A negative value shows that the clock went back. |
| `rsts`, `throttled` | The reset cause and the power flags of the firmware (`vcgencmd get_rsts` and `get_throttled`). |
| `ext4_recovery` | `1`: the kernel repaired the filesystem at this boot, or the filesystem has saved errors. This is usual after a sudden loss of power. |
| `batt_pct`, `batt_mv` | The battery level and voltage at boot. |
| `persist`, `prev_stop` | `0` and `na`, unless you save the records (see below). |

`na` means that the value is not known. After an update, for example, the time fields are `na` until the next boot.

By default, nothing is written to the card. To find a problem that comes back after many restarts, save the records for a time:

1. Run `sudo cz-boot-status persist on`. The device then keeps the last 32 records in `/var/lib/cz-boot`, which only `root` can open.
2. After an unexpected restart, run `sudo cz-boot-status` and look at `prev_stop`:
   - `clean`: a usual shutdown or restart.
   - `powerfail`: somebody turned the power switch off.
   - `unclean`: the power went away, or the system stopped with no shutdown.
   - `first`: there is no record of an earlier boot.
3. When you are done, run `sudo cz-boot-status persist off`. It overwrites the saved records with zeros and deletes them.

A microSD card can keep old copies of overwritten data in places that software cannot reach. The [emergency wipe PIN](vault.md#emergency-wipe-pin) also deletes the saved records.

## Read the Status of the Power Chip

The `M5IOE1` chip (`0x4f` on `i2c-1`) keeps the power on after you flip the power switch off, so that Linux can save its data. This takes about 3 seconds, and the key LEDs run in reverse during that time. If the SD card is slow or the save fails, the power stays on for up to 8 seconds. The kernel driver of the chip shows the state of the chip to all users, without `sudo`:

```bash
cat /sys/devices/platform/powerfail/m5ioe1_status
```

| Field | Meaning |
| :--- | :--- |
| `uid`, `rev` | The type of the chip and its firmware. Other firmware than `0x5a` shows only these two. |
| `ready` | `1`: Linux has started. With `0`, the key LEDs show the start pattern. |
| `gpio_lock` | `1`: the pin that holds the power is protected. |
| `pwr_off_delay_ms` | The longest time that the power stays on after the switch goes off. |
| `pwr_state` | `0` idle, `1` on, `2` the switch moved, `3` the power goes off soon, `4` back to idle. |
| `pwr_det_mv`, `pwr_det_th_mv` | The voltage behind the switch, and the level above which the switch counts as on. The battery has about two times `pwr_det_mv`. |
| `hw_version`, `minor_version` | The board version: `0x03` is V0.3, `0x06` is V0.6, and `0x07` to `0x0a` are V7 to V10. |
| `pwr_led_status` | Bits: `0x01` switch on, `0x02` power held, `0x04` key LEDs, `0x10` backlight. |
| `key_led1`, `key_led2`, `key_led3` | The `Shift`, `Fn`, and `Sym` LEDs: `0` normal, `1` slow blink, `2` fast blink, `3` on. |

A read does not change anything on the chip. The values are up to 250 ms old, because all programs share one read of the keyboard bus. `Probe Bench` shows the same values on [its `Chip` page](field-tools.md#rails).

## Battery Life

The battery is rated at 1,750 mAh. These numbers come from the battery gauge (`bq27220`) on a CardputerZero with v0.9.0. Wi-Fi was connected, with no HDMI, USB devices, or Cap. Each state is an average of 45 seconds. The runtime is the full charge of this unit (1,685 mAh) divided by the draw.

**Test settings**

- `LCD Backlight`: 60%.
- `LCD Timeout`: 120 s. The backlight turns off after 2 minutes with no key press, also in the terminal. The key that turns it on again does nothing else.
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
- **Low-battery warnings**: on battery, the LCD lights up and shows a warning at the level in `Settings -> Power -> Low Battery Warning` (the default is `15%`). If that level is higher than `5%`, a `Critical battery` warning also shows at `5%`. `OFF` turns both off. A locked device shows no warning.

The home screen shows the live flow under `Power flow` (`+` into the battery, `-` out of it). To switch it between `W` and `mA`, open `Settings -> Power -> Power Flow`. To read the raw draw in a terminal, run `cat /sys/class/power_supply/bq27220-0/current_now`. The value is in µA, and it is negative when the device runs on battery.
