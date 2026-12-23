# Field Tools and Sessions

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Field Tools and Sessions

These apps help you examine a network or a circuit board, and keep the results of a job together. They are in `Menu -> Kali Arsenal`.

| App | Menu | What it does |
| :--- | :--- | :--- |
| [`Net Map`](#net-map) | `Recon & Mapping` | Lists the devices on a network, and shows what changed since the last scan |
| [`Jack Profiler`](#jack-profiler) | `Recon & Mapping` | Tells you what an Ethernet port reveals, without sending anything |
| [`Packet Lens`](#packet-lens) | `Packets & Tunnels` | Shows live traffic, and records it |
| [`Probe Bench`](#probe-bench) | `USB & Hardware` | Finds I2C devices and the speed of a serial port |
| [`Engagement Session`](#engagement-sessions) | `CLI Toolsets` | Keeps the commands and files of one job in one folder, with a report |

Use these tools only on networks and hardware that you have permission to test. For radio tools, see [Radio SDR and Cap Apps](radio.md).

In each app, keys `4` to `8` press the buttons at the bottom of the screen, and Left and Right change the view. `ToHub` and `Pivot` add a result to the recent values. To paste it in the terminal, `Looking Glass`, or `Net Map`, press `Fn + V`.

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

The results show what changed since the last scan, such as `[+PORT]`, `[-PORT]`, or `[-GONE]`. `7` (`Hist`) lists the older scans. There, `7` (`Mark`) selects one to compare with, and `8` (`Diff`) shows the difference. The history is in `~/captures/netmap/netmap.db`.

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

- **`Listen`** (`8`) starts a capture. A capture stops after 30 seconds or 2,000 packets. To listen again, press `8` again.
- **`Lease`** (`6`) requests an address with DHCP, to show the subnet and gateway that a normal device gets. It sends packets.
- **`Clone`** (`8` in `L2 Neighbors`) gives the port the MAC address of the selected device, and requests an address. It sends packets. **`Restore`** puts your own MAC address back.
- **`Save`** (`7`) writes a report (`.json`) and the packets (`.pcapng`) to `~/captures/jack`.

> [!CAUTION]
> Use `Clone` only with permission. If the other device is on the same network, the two devices with one MAC address can interrupt each other.

Stealth Mode locks `Lease` and `Clone`.

## Packet Lens

`Packet Lens` only reads traffic. Left and Right change between five views:

- `Raw Packets`: one line for each packet
- `Top Talkers`: the connections with the most traffic
- `Name Queries`: the names that devices look up
- `TLS SNI & HTTP`: the names of the websites and servers
- `ARP & Bcast`: ARP and broadcast traffic

`8` (`Run` or `Pause`) starts and stops the view. `5` (`Iface`) changes the interface, and `6` (`Filter`) limits the packets.

To save traffic:

- In `Raw Packets`, `7` (`Record`) writes every packet to `~/captures/pktlens` (`.pcap`) until you press `StopRec`.
- In the other views, `7` (`Freeze`) keeps the last packets, up to 30 MiB. The files go to `~/captures/pcap` (`.pcapng`).

To see the traffic live in Wireshark on your computer, use the [Web KVM](web-kvm.md#capture-traffic-with-wireshark).

## Probe Bench

`Probe Bench` helps you connect to a circuit board through the Grove port, the 14-pin header, or a USB serial adapter. It has three views.

> [!CAUTION]
> Check the voltage of the board before you connect it. The power pins of the Grove port and the 14-pin header supply 5 V.

### Rails

Start here if the board uses the Grove port or the header.

- **`Grove 5V`**: the power on the Grove port.
- **`Grove pins`**: `I2C` or `UART`. They need different settings.
- **`14P 5V`**: the power of the 14-pin header. The UART pins of the header also need it.

If an app uses the Cap, the rails are locked.

### I2C Matrix

`8` (`Scan`) finds the devices on the bus. `[EXT]` is a device that you connected, and `[SYS]` is a part of the CardputerZero. The name is a guess from the address, because many parts share an address. `Enter` shows the map of all addresses. `7` (`Save`) writes a report to `~/captures/probe`.

To scan the Grove port, set `Grove pins` to `I2C` and turn on `Grove 5V` in `Rails`. Stealth Mode locks the scan.

### UART RX

This view finds the speed of a serial port, such as the debug port of a router. It only receives.

1. Connect the ground and the TX pin of the board. For a USB adapter, use the USB-A port. For the header or Grove UART, first set `14P Cap UART` to `ON` and reboot.
2. Press `5` (`Port`) to select the port. The app skips ports that another program uses.
3. Press `8` (`Scan`), and then turn on the board, so that it sends text.
4. The app tries 115200, 57600, 38400, 19200, and 9600 baud. When the text is readable, it shows `LOCKED` and the last lines.
5. To type commands, connect the RX pin of the board, and press `7` (`Open tio`). [`tio`](https://github.com/tio/tio) opens in a terminal with this port and speed. To close it, press `Ctrl + T`, and then `Q`.

If the board uses another speed, run `tio -b <speed> <port>` in a terminal, for example `tio -b 1500000 /dev/ttyUSB0`.

<p align="center">
  <img src="media/screen-probe-uart.png" width="380" alt="Probe Bench UART view locked at 115200 baud with boot messages from a board" /><br />
  <sub><b>UART RX</b>: the app found 115200 baud, and shows the last lines</sub>
</p>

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
| `REPORT.md` | The commands in order, and a list of the files with their size and SHA-256 checksum |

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
