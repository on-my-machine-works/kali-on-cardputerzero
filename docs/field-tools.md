# Field Tools and Sessions

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Field Tools and Sessions

These apps help you examine a network or a circuit board, and keep the results of a job together. They are in `Menu -> Kali Arsenal`, except `System Monitor`, which is `7` (`SysMon`) on the home screen.

| App | Menu | What it does |
| :--- | :--- | :--- |
| [`Looking Glass`](#looking-glass) | `Recon & Mapping` | Looks up DNS records, the network path, and the TLS certificate of a host |
| [`Net Map`](#net-map) | `Recon & Mapping` | Lists the devices on a network, and shows what changed since the last scan |
| [`Jack Profiler`](#jack-profiler) | `Recon & Mapping` | Tells you what an Ethernet port reveals, without sending anything |
| [`Packet Lens`](#packet-lens) | `Packets & Tunnels` | Shows live traffic, and records it |
| [`SPI Flash`](#spi-flash) | `USB & Hardware` | Reads a flash chip two times, compares the copies, and lists what is in it |
| [`Probe Bench`](#probe-bench) | `USB & Hardware` | Finds I2C devices and the speed of a serial port |
| [`Bluetooth & BLE`](#bluetooth--ble) | `Wireless & RF` | Finds, pairs, and connects Bluetooth devices |
| [`IR Arsenal`](#ir-arsenal) | `Wireless & RF` | Sends and learns infrared remote signals |
| [`BT/USB HID Pad`](#btusb-hid-pad) | `USB & Hardware` | Makes the device a keyboard and mouse for another computer |
| [`Engagement Session`](#engagement-sessions) | `CLI Toolsets` | Keeps the commands and files of one job in one folder, with a report |
| [`System Monitor`](#system-monitor) | Home screen | Shows the CPU, the memory, and the programs that use them |

Use these tools only on networks and hardware that you have permission to test. For radio tools, see [Radio SDR and Cap Apps](radio.md).

In each app, keys `4` to `8` press the buttons at the bottom of the screen, and Left and Right change the view. `ToHub` and `Pivot` add a result to the recent values. To paste a recent value in the terminal, `Looking Glass`, `Net Map`, `Packet Lens`, `Mesh`, or an `NFC` NDEF prompt, press `Fn + V`.

<table>
  <tr>
    <td width="50%" align="center">
      <img src="media/screen-jack-devices.png" width="380" alt="Jack Profiler list of devices seen on an Ethernet port, with MAC address, IP address, and VLAN" /><br />
      <sub><b><code>Jack Profiler</code></b>: the devices seen on the port</sub>
    </td>
    <td width="50%" align="center">
      <img src="media/screen-probe-i2c.png" width="380" alt="Probe Bench list of I2C devices with their addresses and probable types" /><br />
      <sub><b><code>Probe Bench</code></b>: the I2C devices, with a guess at each part</sub>
    </td>
  </tr>
</table>

## Looking Glass

`Looking Glass` examines one host name or IP address. Left and Right change between three views:

| View | What it shows |
| :--- | :--- |
| `DNS` | The DNS records of the name (`dig`) |
| `MTR` | Each hop on the path to the host, with the packet loss and the delay (`mtr`, five rounds) |
| `TLS` | The HTTP redirects, the TLS version, and the certificate on port 443 (`curl` and `openssl`) |

1. Select a recent value, or press `6` (`Type`) and enter a name or an address. The list shows only the values that contain your text. `Enter` takes the selected value. If your text is a complete address or a name with a dot, it takes your text, unless you moved to a row with Up or Down.
2. Press `8` (`Query`). The `DNS` view starts immediately. The other views start when you open them.
3. `Enter` on a DNS record, a hop, or a line of the `TLS` view shows the whole value. The details of a hop change while the trace runs.
4. `6` (`Pivot`) lists the names and addresses in the selected line. `8` (`Query`) examines the selected one, and `6` (`ToHub`) adds it to the recent values.
5. `7` (`Export`) writes the results to `~/captures/lookglass/<target>_<time>.json`.

- `4` (`Back`) goes back one page. On the first page, it is `Close`. `Esc` does the same.
- `5` (`Rslvr`) changes the DNS server: the system setting, the server of the local network, `1.1.1.1`, or `9.9.9.9`.
- In the results, `8` (`Query`) opens the list again, for the next host. If you select the same host again, only the current view starts again.

The queries go to the network and to the host. `Passive` locks `Query` and `Rslvr`.

## Net Map

The first page lists the neighbors that the device already knows. It sends nothing.

1. Press `8` (`Scan`) to open the scan page.
2. Left and Right select the type of scan. To use another network, press `6` (`Type`).
3. Press `8` (`Scan`) again to start.

| Scan | What it does |
| :--- | :--- |
| `Quick /24 (ARP+TCP)` | Finds the hosts, and tries eight common ports on each: 22, 53, 80, 443, 445, 3389, 8080, and 8899. IPv4 only, up to 256 addresses |
| `Ping/ARP Sweep` | Finds the hosts only (`nmap -sn`) |
| `Fast Top-100` | Tries the 100 most common ports (`nmap -F`) |
| `Service Version` | Also finds the version of each service (`nmap -sV`) |

The results show what changed since the last scan, such as `[+PORT]`, `[-PORT]`, or `[-GONE]`. `7` (`Hist`) lists the older scans. There, `Enter` opens a scan, `7` (`Mark`) selects one to compare with, and `8` (`Diff`) shows the difference. A scan that is not finished continues while you look at the older ones. Net Map keeps the latest 20 scans per network. Use `jq . ~/captures/netmap/netmap.json` to read the history outside a session. With the vault locked, new scans stay in RAM until unlock. On first history access, Net Map tries to import a legacy `netmap.db` with system Python and leaves the original intact.

## Jack Profiler

`Jack Profiler` listens on an Ethernet port. It shows the switch, the VLANs, the subnets, the devices, and if the port uses 802.1X.

Its behavior depends on the port when you open the app:

- **The port has no connection yet**: the app isolates it. The device sends no DHCP requests and no IPv6 messages, and only listens. The `[TX]` label counts the packets that the device sent.
- **The port is already in use**: the app shows `[OBSERVE]`, and leaves your connection as it is. To isolate it, press `8` (`Isolate`).

When you close the app, it restores the settings of the port.

| View | What it shows |
| :--- | :--- |
| `Switch & Port` | The name of the switch and the port number (LLDP and CDP) |
| `VLANs & Subnets` | The VLANs, the spanning tree, and the subnets |
| `L2 Neighbors` | The devices that the app saw, with their MAC address, IP address, and VLAN |
| `802.1X & Link` | If the port requires a login, the link speed, and the packet counters |

- **`Listen`** (`8`) starts a capture. A capture stops after 65 seconds or 4,000 packets. If you connect the cable late, it continues until the app has listened for a full minute. To listen again, press `8` or `Enter`.
- The app says that a port does not use 802.1X only after it listened for 60 seconds on a connected cable.
- **`Lease`** (`6`) requests an address with DHCP, to show the subnet and gateway that a normal device gets. It sends packets.
- **`Clone`** (`8` in `L2 Neighbors`) gives the port the MAC address of the selected device, and requests an address. It sends packets. **`Restore`** puts your own MAC address back.
- **`Save`** (`7`) writes a report (`.json`) and the packets (`.pcapng`) to `~/captures/jack`.

> [!CAUTION]
> Use `Clone` only with permission. If the other device is on the same network, the two devices with one MAC address can interrupt each other.

`Passive` locks `Lease` and `Clone`.

## Packet Lens

`Packet Lens` only reads traffic. Left and Right change between five views:

- `Raw Packets`: one line for each packet
- `Top Talkers`: the connections with the most traffic
- `Name Queries`: the names that devices look up
- `TLS SNI & HTTP`: the names of the websites and servers
- `ARP & Bcast`: ARP and broadcast traffic

`8` (`Run` or `Pause`) starts and stops the view. `5` (`Iface`) changes the interface, clears the views, and ends a recording. `6` (`Filter`) cycles the built-in capture filters. To enter a custom capture filter (`BPF>`), or to paste a recent host, network, MAC address, or port into it, press `Fn + V` (or `Ctrl + K`).

To save traffic:

- In `Raw Packets`, `7` (`Record`) writes every packet to `~/captures/pktlens` (`.pcap`). `7` is `StopRec` in every view until the recording ends. If you close the app, the recording ends too.
- In the other views, `7` (`Freeze`) keeps the last packets, up to 30 MiB. This includes the packets from before a `Pause`. The files go to `~/captures/pcap` (`.pcapng`).

To see the traffic live in Wireshark on your computer, use the [Web KVM](web-kvm.md#capture-traffic-with-wireshark).

## SPI Flash

`SPI Flash` copies the contents of an SPI flash chip, such as the firmware chip of a router. It uses [`flashrom`](https://www.flashrom.org/) and only reads. It cannot erase or write a chip.

> [!CAUTION]
> Check the voltage of the chip before you connect it. Many chips use 3.3 V, and some use 1.8 V. Turn off the power of the board first.
>
> The signals of the 14-pin header are 3.3 V, but its power pins (`5V IN` and `5V OUT`) are 5 V. Do not connect them to the chip.

The app has four steps. Left and Right, or `6` (`Step`), change the step.

1. **`Bus Picker`**: select how the chip is connected: `14-pin EXT SPI`, `USB-A CH341A`, or `USB Serprog` (`/dev/ttyACM0`). `Dummy Self-Test` works without a chip. `5` (`Speed`) sets the speed of `EXT SPI`, from 500 kHz to 8 MHz. For `EXT SPI`, turn off the device and remove the Cap first: the app does not read a chip while it finds a `CC1101 + NFC` or `LoRa-1262` Cap on the header.
   If you select another connection, the app deletes the copies of the last chip.
2. **`Probe Chip`**: `8` (`Probe`) finds the chip, and shows its name and size.
3. **`Dual-Read`**: `8` (`Read`) reads the chip two times, and compares the SHA-256 checksums. If they are different, the app shows `MISMATCH: check clip`. Fix the connection, and read again.
4. **`Partitions`**: opens only after the two copies match. `8` (`Scan`) finds known data in the copy with [`binwalk`](https://github.com/ReFirmLabs/binwalk).

While the app works, `8` is `Stop`. It ends `flashrom` or `binwalk`, and sets the `EXT 5V Rail` back.

To save the copy, press `5` (`Save`) in step 3 or 4. `7` (`Detail`) shows more about the selected line, and `4` (`Back`) goes back. In step 1, `4` is `Close`.

The files go to `~/captures/firmware/spi-<chip>-<time>`:

| File | Contents |
| :--- | :--- |
| `firmware.bin` | The contents of the chip |
| `partition_map.json` | The chip, the speed, the size, the SHA-256 checksum, and the partitions |

Save before you leave the app. When you close it, it deletes the two copies in `/tmp/cz-spiflash`.

### Connect a Chip to the 14-Pin Header

Turn off the device and remove the Cap first. A Cap uses the same pins. Then connect the chip:

| Chip | Header |
| :--- | :--- |
| `CS` | `G7` (`CS1`) |
| `CLK` | `G11` |
| `DI` (`MOSI`) | `G10` (`MO`) |
| `DO` (`MISO`) | `G9` (`MI`) |
| `GND` | `G` |
| `VCC`, `WP`, `HOLD` | None. Connect them to a separate 3.3 V supply that shares the ground |

- `14-pin EXT SPI` reads the chip through `/dev/spidev0.1`. The display uses the same SPI bus, with a chip select of its own.
- The app turns on the `EXT 5V Rail` while it reads, because the rail connects the pins to the header. Then it sets the rail back.
- If the app shows `Header in use by`, close the app with that name, then try again. If it names a Cap, or shows `Unknown chip`, make sure that no Cap is on the header.

## Probe Bench

`Probe Bench` helps you connect to a circuit board through the Grove port, the 14-pin header, or a USB serial adapter. It has three views.

> [!CAUTION]
> Check the voltage of the board before you connect it. The power pins of the Grove port and the 14-pin header supply 5 V.

### Rails

Start here if the board uses the Grove port or the header.

- **`Grove 5V`**: the power on the Grove port.
- **`Grove pins`**: `I2C` or `UART`. They need different settings.
- **`14P 5V`**: the power of the 14-pin header. The UART pins of the header also need it.

If an app uses the Cap, the rails are locked. `[?]` means that the app cannot read a rail, because the I2C bus of the keyboard is blocked.

`5` (`Chip`) shows the `M5IOE1` power chip of the CardputerZero: the board version, the battery voltage, and how long the power stays on after you flip the switch off. `Enter` on `0x4f` in `I2C Matrix` opens the same page. It only reads what the kernel driver reports, so it also works in `Passive`. To read the values in a terminal, see [Read the Status of the Power Chip](hardware.md#read-the-status-of-the-power-chip).

### I2C Matrix

`8` (`Scan`) finds the devices on the bus. `[EXT]` is a device that you connected, and `[SYS]` is a part of the CardputerZero. The name is a guess from the address, because many parts share an address. `Enter` shows the map of all addresses. `7` (`Save`) writes a report to `~/captures/probe`.

To scan the Grove port, set `Grove pins` to `I2C` and turn on `Grove 5V` in `Rails`. `Passive` locks the scan.

If something holds a wire of the bus low, the scan stops after a few seconds and names the wire: `SDA held low` or `SCL stuck / timeout`. On `i2c-1`, the keys do not work then. See [14-Pin Header and Caps](hardware.md#14-pin-header-and-caps).

### UART RX

This view finds the speed of a serial port, such as the debug port of a router. It only receives.

1. Connect the ground and the TX pin of the board. For a USB adapter, use the USB-A port. For the header or Grove UART, first set `14P Cap UART` to `ON` and reboot.
2. Press `5` (`Port`) to select the port. The app skips ports that another program uses.
3. Press `8` (`Scan`), and then turn on the board, so that it sends text.
4. The app tries 115200, 57600, 38400, 19200, 9600, 230400, 460800, and 921600 baud. When the text is readable, it shows `LOCKED` and the last lines. If there is too little text, it shows the `best` speed so far.
5. To type commands, connect the RX pin of the board, and press `7` (`Open tio`). [`tio`](https://github.com/tio/tio) opens in a terminal with this port and speed. To close it, press `Ctrl + T`, and then `Q`.

`Enter` shows more lines. There, `5` (`Baud`) sets the speed. `6` (`ToHub`), `7` (`Save`), and `Open tio` then use this speed. `8` stops and starts the scan. After `Stop`, the lines stay on the screen.

The scan of a USB adapter continues while you use `I2C Matrix`. A scan on the header or the Grove port stops, because the I2C bus uses the same connector.

If the board uses another speed, run `tio -b <speed> <port>` in a terminal, for example `tio -b 1500000 /dev/ttyUSB0`.

<p align="center">
  <img src="media/screen-probe-uart.png" width="380" alt="Probe Bench UART view locked at 115200 baud with boot messages from a board" /><br />
  <sub><b>UART RX</b>: the app found 115200 baud, and shows the last lines</sub>
</p>

## Bluetooth & BLE

`8` (`Scan`) looks for Bluetooth devices for five seconds. If Bluetooth is off, the app turns it on. Each line shows the state of the device or the strength of its signal.

- `Enter` opens a device. There, `6` (`Pair`) pairs it, `8` (`Connect` or `Disconn`) connects it or closes the connection, and `7` (`Remove`) deletes the pairing.
- `6` (`PwrOn` or `PwrOff`) turns Bluetooth on or off.
- If the device does not connect or pair, the top line of the list shows the reason.
- `7` (`SaveLog`) writes the list to `~/captures/cz-bt/bt_devices_<number>.txt` (or `/run/user/1000/cz-loot/cz-bt` while the storage vault is locked, and the active session folder during an engagement session).

`Passive` locks `PwrOn`, `Scan`, `Pair`, and `Connect`. The app is also in `Menu -> Network -> Links & Radios -> Bluetooth`.

## IR Arsenal

`IR Arsenal` sends the signals in `.ir` files through the built-in infrared transmitter. The files are in `~/ir`. `tv-universal.ir` is there from the start.

- `6` (`Next.ir`) changes the file. `Enter` or `8` (`Send`) sends the selected signal.
- `5` (`Learn`) waits six seconds for a signal. Point the remote at the device, and press a key. The app adds the signal to `~/ir/learned.ir` (`0600`), with the newest one first, and selects it. While the [storage vault](vault.md) is locked, learned signals go to `/run/user/1000/cz-loot/ir` (`TMP`), and the app lists and transmits both saved and RAM-staged signals until you unlock the vault to adopt them into `~/ir`.
- `7` (`Reload`) reads the files again.

The app cannot send every protocol. A signal that it cannot send, such as `RC5` or `Kaseikyo`, is dimmed.

`Passive` locks `Send`. `Learn` only receives.

## BT/USB HID Pad

With this app, the CardputerZero is a keyboard and mouse for another computer, over USB-C or Bluetooth. The digits are typed, so the buttons are `Fn + 4` to `Fn + 8`.

1. `Fn + 8` (`BT` or `USB`) selects the connection. For USB, [connect the USB-C cable](usb-and-wireless.md#usb-c-otg-gadget--badusb-cz-usb-gadget--cz-badusb) first.
2. Press `Enter` or `Fn + 5` (`Connect`). The app first says what the connection stops. For example, USB pauses the USB network (`10.55.0.1`) and the 5 V power of the Cap. Both come back when you close the app.
3. For Bluetooth, pair with `Kali CZ HID` on the other computer.
4. Type. The computer receives each key, also `Tab` and `Esc`. While you are connected, `Alt+Tab` opens the App Switcher.
5. To close the connection, press `Fn + 5` (`Disconn`).

`Fn + 6` (`Mouse` or `Keys`) changes the mode. In mouse mode, the arrows move the pointer, `Enter` is the left button, `Backspace` is the right button, and `5` and `7` change the volume. `Fn + 4` closes the app. `Esc` also closes it when there is no connection. During a connection, hold `Esc` (see [Hold Esc to Quit](controls.md#hold-esc-to-quit)). `Passive` locks Bluetooth.

To run a prepared script, use [`cz-badusb`](usb-and-wireless.md#usb-c-otg-gadget--badusb-cz-usb-gadget--cz-badusb).

## Engagement Sessions

A session keeps the work of one job in one folder. While it is active, it logs the commands in `cz-term`, and the apps save their files in the session folder. At the end, it writes a report.

1. Open `Menu -> Kali Arsenal -> CLI Toolsets -> Engagement Session`.
2. To choose a name, press `5` (`Name`). Without a name, the session gets the date and time, for example `ops-20261222-1643`.
3. Press `8` (`Start`).
4. Do your work.
5. Press `8` (`Stop`). The session ends, and `REPORT.md` is ready.

To continue an older session, select it in **`Target`** with Left and Right, and press `Start`. A restart of the device ends the session, but keeps its files.

<p align="center">
  <img src="media/screen-session.png" width="380" alt="Engagement Session page with an active session, 14 commands, and 5 files" /><br />
  <sub><b><code>Engagement Session</code></b>: the active session, with its commands and files</sub>
</p>

### What a Session Keeps

The folder is `~/captures/sessions/<name>`:

| File | Contents |
| :--- | :--- |
| `commands.jsonl` | Each finished command in `cz-term`: the time, folder, exit code, duration, and the first 512 bytes of the output |
| `artifacts/` | The files from the apps, and the blocks that you save with `S` in [`DECK` mode](terminal.md#review-command-output) |
| `REPORT.md` | The commands in order, and a list of the files with their size, a bounded one-line summary for RF and NFC captures, and their SHA-256 checksum |

> [!WARNING]
> The log contains your commands exactly as you typed them, and the start of their output. If you type a password in a command, it is in the log and in the report. Read `REPORT.md` before you share it.

These items are not in the session folder:

- Commands that you run over SSH or in a desktop terminal
- Commands in the Web KVM **Terminal** page, unless `Terminal` on the device has the same session open
- Files that the [Cap apps](radio.md#where-the-files-go) save to RAM while the vault is locked

`Net Map` and `Field Camera` show only the scans and photos of the session. To see the older ones, stop the session first.

If the [storage vault](vault.md) is locked, you cannot start a session, and `Stop` ends the session without a report. Unlock the vault, select the session, and press `7` (`Report`).

### In a Terminal

```bash
cz-session start client-a    # Start or continue a session. The name is optional
cz-session status            # Show the active session, and count its commands and files
cz-session stop              # End the session, and write REPORT.md
cz-session report client-a   # Write the report again
cz-session list              # List all sessions
```

A name cannot have spaces, `/`, `..`, or a dot at the start.

To send a small file, such as the report, to a phone without a network, use [`QR Ferry`](camera.md#qr-ferry).

## System Monitor

Press `7` (`SysMon`) on the home screen. The app reads the values one time each second. Left and Right, or the keys, change the page:

- `5` (`CPU`): the load of each core
- `6` (`Mem`): the memory, the swap, and the caches
- `7` (`Graph`): the CPU and the memory over the last five minutes
- `8` (`Procs`): the programs, with the highest CPU use first

`4` (`Close`) closes the app. `Esc` only hides it, and it keeps the graph. It saves no files.
