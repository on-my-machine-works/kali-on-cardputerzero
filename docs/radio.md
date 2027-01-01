# Radio SDR and Cap Apps

[Kali Cyberdeck Edition](../README.md) / [Docs](README.md) / Radio SDR and Cap Apps

These apps receive radio signals with a USB dongle or with a Cap on the 14-pin header. Open them from `Menu -> Kali Arsenal -> Wireless & RF`. The Cap apps are in its `Cap Expansion` submenu.

| App | Hardware | What it does |
| :--- | :--- | :--- |
| [`Radio SDR`](#radio-sdr) (experimental) | RTL-SDR USB dongle | Reads wireless sensors, sweeps a band, plays FM, airband, and NBFM audio in headphones or speaker, and streams radio samples to a computer |
| [`NFC`](#nfc) | Cap CC1101 + NFC | Reads and inspects NTAG, MIFARE Classic (Mini, 1K, 4K), and Type 4 tags, formats NDEF and writes safe M1 blocks with known keys, compares dumps, emulates NTAG, Ultralight, Type 4 tags, and card UIDs, and connects [`libnfc` tools](#libnfc-tools) to the Cap |
| [`Sub-GHz Scout`](#sub-ghz-scout) | Cap CC1101 + NFC, with an antenna | Shows live spectrum, FSK packets, and ASK/OOK pulse profiles with offline `rtl_433` decoding at 315, 433, 868, and 915 MHz, and replays captures |
| [`GNSS & Time`](#gnss--time) | Cap LoRa-1262 | Shows your position and satellites, and sets the clock |
| [`Mesh`](#mesh) | Cap LoRa-1262, or a USB Meshtastic node | Sends and receives Meshtastic messages, and saves node and chat logs |
| [`Wardrive`](#wardrive) | Built-in Wi-Fi and Bluetooth. GPS from the Cap LoRa-1262 is optional | Records the Wi-Fi networks and Bluetooth LE devices near you, with positions |
| [`LoRa Inspector`](#lora-inspector) | Cap LoRa-1262, with an antenna | Shows raw LoRa, Meshtastic, MeshCore, and LoRaWAN packets, hops across the channels of a region, and saves Wireshark `.pcap` files |

> [!CAUTION]
> Transmit only where you have permission, and only on frequencies that your country allows. Connect the correct antenna first. A transmitter without an antenna can be damaged.

<table>
  <tr>
    <td width="50%" align="center">
      <img src="media/screen-radio-sweep.png" width="380" alt="Radio SDR sweep of 433 to 435 MHz with a peak at 433.925 MHz" /><br />
      <sub><b><code>Radio SDR</code></b>: a sweep of 433 to 435 MHz, with the strongest signal marked</sub>
    </td>
    <td width="50%" align="center">
      <img src="media/screen-subghz.png" width="380" alt="Sub-GHz Scout live spectrum at 433 MHz with demo data" /><br />
      <sub><b><code>Sub-GHz Scout</code></b>: the live spectrum at 433 MHz (demo data)</sub>
    </td>
  </tr>
</table>

## Before You Start

1. For a Cap, turn off the device before you attach or remove it. Caps are [not hot-swappable](hardware.md#14-pin-header-and-caps).
2. Set the Cap options in `Menu -> Cardputer HW`. [14-Pin Header and Caps](hardware.md#14-pin-header-and-caps) lists them.
   - For GPS (`GNSS & Time`, `Wardrive`), set `14P Cap UART` to `ON`, and reboot.
   - For `Sub-GHz Scout`, set `14P Cap UART` to `OFF`, and reboot. The two use the same pins.
3. Open the app. If the hardware is not ready, the `Setup` page shows what it needs, what it found, and the next step. Then press `8` (`Retry`). If the Cap is missing, turn off the device before you attach it.

The `Setup` page also has a `Demo` key. It opens the app with sample data, so you can look at it without the hardware.

Press **`?`** in any of these apps for a short help page. To check the Cap from a terminal, run `cz-cap probe`.

Only one app at a time can use the radio of a Cap. If another app holds it, the `Setup` page tells you to close that app.

## See a Long Row in Full

A long value ends at the edge of the screen. Select its row, and press `Enter` to see all of it in a window. The window shows bytes as hex and as text, with `??` for bytes that were not read.

| App | Where `Enter` opens the window |
| :--- | :--- |
| `Radio SDR` | An open `ISM Sniff` event, and the rows of `IQ Server` |
| `NFC` | The rows of `Raw`, `M1 Sectors`, `M1 Diff`, `Confirm Write`, and `Bridge`, and `Content` and `Security` on the tag page |
| `Sub-GHz Scout` | An open packet or pulse burst, and the rows of `Adv` below `Preset` |
| `Mesh` | An open node, and the rows of `Adv` |
| `LoRa Inspector` | An open packet, and the rows of `Adv` without `< >` |

Up and Down move one line. Left and Right, or Page Up and Page Down, move seven lines. `Enter` or `Esc` closes the window.

## Radio SDR

> [!NOTE]
> `Radio SDR` is experimental. Its screens, keys, and saved files can change in later updates.

`Radio SDR` works with RTL-SDR dongles that have the USB ID `0bda:2832` or `0bda:2838`. It only receives.

1. Set the switch on the left side to `HOST`.
2. Connect the dongle to the USB-A port, and connect its antenna.
3. Open `Menu -> Kali Arsenal -> Wireless & RF -> Radio SDR`.

A `udev` rule keeps USB autosuspend off for RTL2832U dongles (`0bda:2832` and `0bda:2838`) so live streams do not drop. If a dongle stays plugged in during an OTA update, unplug it and connect it again once so the rule takes effect.

Press `5` (`Mode`) to change between four modes. Left and Right change the frequency, the band, the bar cursor, or the address.

| Mode | Press `8` to | Result |
| :--- | :--- | :--- |
| `ISM Sniff` | `Sniff` | A list of the wireless sensors, remote controls, and tire sensors that `rtl_433` decodes, at 433.92, 315, 868, or 915 MHz. Press `Enter` for the details, where `5` (`QR`) shows the event as a QR code |
| `Sweep Bar` | `Sweep` | A 48-bar graph of one band for 30 seconds: 433, 315, 868, or 915 MHz, FM radio, or the aircraft band. Press `Enter` for the numbers, where `5` (`Jump`) opens the peak or cursor frequency in `Audio RX`, `ISM Sniff`, or `Terminal` |
| `Audio RX` | `Listen` | Live WBFM broadcast (88.0 to 108.0 MHz), Airband AM (118.0 to 137.0 MHz), VHF NBFM (144.0 to 148.0 MHz), or UHF NBFM (446.0 MHz) at 48 kHz with native `librtlsdr` (if `librtlsdr` is absent, the `rtl_fm` fallback plays WBFM at 48 kHz and AM or NBFM at 24 kHz). Up and Down select frequency, volume (10% to 100%), squelch, output, preset, or tuner gain (`Auto` to `48.0 dB`), Left and Right adjust the selected row live, `6` (`Demod`) changes the band, and `7` (`Spk:ON` or `Spk:OFF`) turns the speaker on or off |
| `IQ Server` | `Stream` | An `rtl_tcp` server that sends the radio samples to a program on your computer. Press `7` (`QR`) to show an `rtltcp://host:port` QR code |

`Audio RX` plays in the headphones. Without headphones, it plays on the speaker if [`Speaker`](controls.md#speaker) is on. Key `7` changes the same setting, so it is for all apps. The headphones start at `80%` volume and the speaker at `50%`.

If you remove the headphones, the sound stops and does not continue on the speaker. In `Stealth` and `Passive`, the app plays only in headphones (`Stealth/Passive: headphones only`). The sound also stops when you leave the app.

`7` (`Save`) keeps the sensor events (`.jsonl`) or the sweep (`.csv`) in `~/captures/cz-radio` (or `/run/user/1000/cz-loot/cz-radio` while the vault is locked). Before `5` (`Jump`) opens `Audio RX`, `ISM Sniff`, or `Terminal`, the app stops and reaps `rtl_power` so the destination tool can claim the USB dongle right away. `ToHub` adds the result to the recent values, which you can paste with `Fn + V` in the terminal.

### Stream to a Computer

1. In `IQ Server` mode, press `6` (`LAN IP`) until **Bind** shows the Wi-Fi or Ethernet address that your computer can reach.
2. Press `8` (`Stream`).
3. In your SDR program, such as SDR++ or GQRX, add an `rtl_tcp` source. Enter the address from **Connect**. The port is `1234`.
4. Change the frequency in the SDR program.

The server listens on one address only. It has no password, so anyone who can reach that address can use it. Stop it when you are done.

- **USB address**: the app starts with the USB-C address (`10.55.0.1`). A dongle in the USB-A port cannot use it. The USB-C network needs the `SLAVE` position of the switch, and that position turns the USB-A port off.
- **Slow Wi-Fi**: the default 2.048 MS/s needs about 4 MB/s, which can be more than Wi-Fi carries. If the sound has gaps, select 1.024 MS/s in the SDR program, or use Ethernet.
- **`Stealth` and `Passive`**: `Stealth` lets clients connect to TCP port `1234` while the `IQ Server` listens on a LAN address. `Passive` locks the LAN address, closes port `1234`, and stops a running stream.

## NFC

`NFC` reads NTAG, Ultralight, MIFARE Classic, ISO-DEP Type 4, FeliCa, and ISO 15693 tags at 13.56 MHz.

1. Select `Read Tag`, and hold the tag flat and steady against the top of the Cap until the read progress finishes. Large NTAGs and multi-sector MIFARE Classic cards show live page or sector progress while they read. Press `8` (`Pause`) to stop scanning or cancel a slow read, and press `8` (`Scan`) to start scanning again.
2. The `Tag Found` page shows the type, the UID, the protection state, and the decoded NDEF records.
   - **NTAG and Ultralight**: the app reads all pages (up to 231 pages on NTAG216) with `FAST_READ` and falls back to 4-page `READ` when needed. It reads `READ_SIG` and `READ_CNT` when supported, and summarizes lock bytes and `AUTH0` configuration as `Open`, `Locked/RO`, `Write-Pwd`, or `R+W-Pwd`. It never sends guessed `PWD_AUTH` commands, so tag retry counters stay untouched.
   - **MIFARE Classic**: the app tests built-in public keys and user-supplied known keys across Mini (320 B, 5 sectors), 1K (1024 B, 16 sectors), and 4K (4096 B, 40 sectors, with 16-block upper sectors `32` to `39`). It reports readable sector coverage (`N/M sectors`) and decodes MAD v1 and MAD v2 NDEF data when present. Locked bytes save as `??`. If you press `8` (`Pause`), the reader stops within one sector step.
   - **ISO-DEP Type 4**: the app selects the NFC Forum NDEF application (`D2760000850101`), reads the Capability Container and NDEF file (up to 4 KB), and falls back to ATS and UID details on non-NDEF smartcards.
   - **NDEF records**: the app decodes URL, text, and Wi-Fi Simple Configuration (`application/vnd.wfa.wsc`) records. Left and Right step through all records on the tag.
   - **Content summaries**: when a tag has no NDEF record, `Content` shows `No data` only after the app reads all user pages or sectors and finds them empty. Non-NDEF user bytes show `Page data (no NDEF)` or `Sector data (no NDEF)`. Tags with unread or locked areas show `Partial / locked (no NDEF)`, `Locked (custom keys)`, `Header only (no user pages)`, or `UID only (0 sectors read)`.
3. On the tag page, press `Enter` on `Content` or `Security` to open the full text and raw bytes in a window. If the tag is MIFARE Classic, select `Inspect` and press `Enter` (or press `7` `Sectors` in `Raw`) to open `M1 Sectors`. Press `Enter` on any other row (or `5` `QR` in `Raw` or `Saved`) to show the selected NDEF record (including `WIFI:` credentials from a WSC tag) or the UID as a QR code. There, Up and Down change the record, Left and Right step through the parts of a long QR code, and `6` (`ToHub`) sends the shown record to the target list. Press `7` (`Raw`) to scroll through every captured page or block, where `Enter` opens the full hex and text view of the selected row.
4. Press `8` (`Save`) to write a `.nfc` dump.

`Saved` lists `.nfc`, `.mfd`, and `.ndef` files from `~/captures/cz-nfc` (or `/run/user/1000/cz-loot/cz-nfc` while the vault is locked). To convert dumps in a terminal, run `cz-cap nfc-convert <input> <output>` between `.nfc`, `.mfd`, and `.ndef`. If an input `.nfc` dump has unread or locked `??` bytes, exporting to raw `.mfd` prints a warning with the unknown block and byte counts. Pass `--strict` to refuse incomplete `.mfd` exports instead of writing zero bytes.

### Inspect MIFARE Classic Sectors and Known Keys

`M1 Sectors` inspects captured MIFARE Classic tags and opened `.nfc` or `.mfd` dumps:

- `Hygiene` summarizes sectors opened by built-in public keys, user known keys, or left locked. Press `Enter` to list the sector numbers in each group, including corrupted trailers.
- `MAD` decodes MIFARE Application Directory v1 (sector 0) and v2 (sector 0 and sector 16 on 4K). It checks the MAD CRC-8 byte and marks NFC Forum NDEF sectors (`0xE103`) and custom application IDs.
- Each sector row (`S00` to `S39`) decodes trailer bytes `6` to `8` and GPB byte `9`. It checks the `~C1`, `~C2`, and `~C3` complement bits first and flags corrupted access bits instead of guessing permissions. Press `Enter` on a sector to view data-block permissions (or 4K groups `0..4`, `5..9`, and `10..14`) and trailer rules. That window also decodes valid MIFARE Value Blocks into a signed 32-bit value and backup address byte alongside raw hex.

Select `M1 Keyring` on `Home` (or press `5` `Keys` in `M1 Sectors` or `7` `Keys` in `M1 Write`) to manage explicit user-supplied known keys. The app does not run cryptanalytic key-cracking attacks:

- Press `8` (`Add Key`) to type a 12-hex-digit (6-byte) known key on the keyboard. Keys appear masked on the screen and never print to system logs or error messages.
- Place `known_keys.txt` or `*.keys` files in `~/captures/cz-nfc`, with one 12-hex-digit key on each line. The parser ignores blank lines and `#` comments, and loads up to 64 deduplicated user keys alongside the built-in public keys.
- While the vault is locked, added keys stage in `/run/user/1000/cz-loot/cz-nfc` in RAM. When you unlock the vault, the device moves them into `~/captures/cz-nfc`.

### Format NDEF and Write Safe M1 Blocks

Select `Format / Write M1` on `Home`, or press `7` (`Write`) in `M1 Sectors`, to write to a MIFARE Classic tag with known keys. Press `5` (`Mode`) to choose between two modes:

- `Format NDEF (MAD)`: composes a URL, plain text, or Wi-Fi (`application/vnd.wfa.wsc`) record on the device, or takes a loaded NDEF message. Press `Fn + V` to paste a recent value into the URL, text, or Wi-Fi prompt. The formatter writes the NDEF TLV (`0x03 ... 0xFE`) with NDEF Key A (`D3 F7 D3 F7 D3 F7`), access bits `7F 07 88`, and GPB `0x40`. It updates MAD v1 (and MAD v2 in sector 16 on 4K when needed) with a valid CRC-8 last.
- `Safe Block Write`: writes 16 raw hex bytes or an encoded signed 32-bit MIFARE Value Block to one non-zero data block. Use Left and Right on `Target` to lock the write to the UID of the selected M1 tag.

All MIFARE Classic writes enforce these anti-brick guards:

- If `Passive` mode is on, all write controls lock and any running write stops at once.
- Pressing `8` (`Next`) opens `Confirm Write` without turning on the RF field. You must press `8` (`Confirm`) to transmit.
- Sector 0 Block 0 (manufacturer and UID block) is banned unconditionally in both the UI and the `cz-cap` driver.
- `Safe Block Write` rejects all sector trailer blocks, including 4K trailers `143` to `255`. Only the NDEF formatter can write a trailer, after making sure that `C1`, `C2`, and `C3` complements are valid and recovery writes remain enabled.
- Every written block runs an immediate Read-After-Write check. If the tag leaves the field mid-write, the screen reports the exact sector, block, and completed block count.

### Compare Saved M1 Dumps

Select `M1 Dump Diff` on `Home`, press `6` (`Diff`) in `M1 Sectors`, or press `7` (`Diff`) on an M1 dump in `Saved` to compare two M1 dumps of matching size:

- The header reports `X blocks differ across Y sectors` and lists locked sectors separately instead of treating unknown `??` bytes as zeros.
- Use Up, Down, Page Up, and Page Down to step through changed blocks. Press `Enter` on a row to compare old and new hex bytes and see the numeric delta for valid Value Blocks.

### Emulate a Tag

Press `6` (`Emulate`) on a tag page or in `Saved`, or select `Quick Emulate` on the first page. The line below `Quick Emulate` shows which tag it takes. Then hold a reader or a phone against the top of the Cap. `Mode` tells what the reader gets:

| `Mode` | Tags | What the reader gets |
| :--- | :--- | :--- |
| `Full Type 2 Memory` | NTAG, Ultralight | All pages, the version, the signature, and the counter |
| `Type 4A NDEF` | Type 4 tags with an NDEF message, `.ndef` files | The NDEF message, read-only |
| `Type 4A ID + ATS (no NDEF)` | Other smart cards | Only the UID and the ATS |
| `UID Badge Only (no Crypto1 sectors)` | MIFARE Classic | Only the UID. The NFC chip has no Crypto1, so a reader that checks the sectors refuses it. |
| `FeliCa ID Only` | FeliCa | Only the ID |

- If a MIFARE Classic tag has an NDEF message, `6` (`As Type4`) shows that message as a Type 4 tag. Phones can read it then.
- `Data` shows where the tag comes from: `Saved dump`, `Last read tag`, or `Made-up demo tag`. For NTAG and Ultralight tags, it also shows how many pages are in the dump. If the dump is not complete, you see for example `8/135 pages (padded)`. The other pages are like on a new tag: empty, and without a password.
- A reader can write to an emulated NTAG or Ultralight tag. The writes stay in RAM until you stop, and the saved file does not change. If the dump has no password, each password is accepted.
- `Taps` counts how often a reader came. `Served` counts what it read and wrote. The numbers change when the reader is quiet, because the LCD and the NFC chip share one bus, and a reader does not wait for the LCD.
- ISO 15693 and NFC-B tags are read-only: `Saved` marks them, and `Emulate` is off.

If a reader does not get the whole tag, close `NFC`, and run this command in a terminal. Then hold the reader against the Cap:

```bash
cz-cap nfc-emulate-trace ~/captures/cz-nfc/tag.nfc --seconds 20
```

It emulates the tag like the app does. At the end it prints what the reader sent, what the card answered, and how long each answer took. A Flipper Zero waits 4.4 ms for an answer. A frame that the card did not use has a `drop:` note with the reason.

`Passive` stops the emulation. For the same Cap in the Unleashed emulator, see [CC1101 + NFC Cap](flipper-zero-unleashed.md#cc1101--nfc-cap-partial).

### `libnfc` Tools

Terminal tools that use [`libnfc`](https://github.com/nfc-tools/libnfc), such as `nfc-list`, can use the NFC chip of the Cap. A bridge makes the chip look like a PN532 reader at `/run/cz-nfc/pn532`. It runs only while you use it. After it closes, nothing stays in memory, and the 14-pin header has no power.

To run one command, put `cz-nfc-cli` before it:

```bash
cz-nfc-cli nfc-scan-device -v                  # Show the reader
cz-nfc-cli nfc-list                            # Find a tag
cz-nfc-cli nfc-mfultralight r tag.mfd          # Save an Ultralight or NTAG tag
cz-nfc-cli nfc-mfclassic r a u dump.mfd keys.mfd # Read a MIFARE Classic tag with known keys
cz-nfc-cli nfc-emulate-forum-tag4 in.ndef      # Emulate an NFC Forum Type 4 tag
cz-nfc-cli mifare-desfire-info                 # From NFC Freefare Tools
```

`mifare-desfire-info`, `mifare-ultralight-info`, `mifare-classic-format`, and the other `libfreefare` commands come with `NFC Freefare Tools` in [`Extra Packages`](controls.md#text-editor-and-extra-packages). Python scripts that use `nfcpy` or `pynfc` can open `/run/cz-nfc/pn532` while the bridge runs.

To run more than one command, keep the bridge open, and start the tools without `cz-nfc-cli`:

- **On the screen**: open `NFC`, and press `5` (`Bridge`). The page shows client status, RF state (`Stopped`, `Idle`, `Active`, or `Emulating`), active target UID with `ATQA` and `SAK` (cleared when the target is released), host TX/RX and RF frame counts, the last PN532 command status, and notices when a tool requests unsupported Crypto1 PRNG timing, Layer-3 non-Type-4 emulation, or NFC-DEP peer-to-peer mode. Press `Tab`, select `Terminal`, and run the tools there, or use SSH. If `Terminal` is not open yet, press `Tab`, then `Esc` until the home screen comes up, then `6` (`Term`). The bridge also works while another app is in front and while the LCD is off. It has the Cap until you go back to `NFC` and press `4` (`Back`) or `8` (`Stop`). Until then, other Cap apps say that `cz-nfc` uses the Cap. The bridge stops by itself in `Passive` mode, or when the NFC chip no longer answers.
- **In a terminal**: run `cz-cap nfc-bridge`. It logs state changes and unsupported-feature hints, and ends with `Ctrl+C` or after 5 minutes without a command. `--idle-timeout` changes this time in seconds, and `0` turns it off.

| Function | With the bridge |
| :--- | :--- |
| Find and inspect | NFC-A, NFC-B, and NFC-F (FeliCa) with `nfc-scan-device`, `nfc-list`, `nfc-poll`, and `nfc-anticol` |
| Read and write | NFC Forum Type 2 (`nfc-mfultralight`, `mifare-ultralight-*`), Type 3 (`nfc-read-forum-tag3`), Type 4 over ISO-DEP (`mifare-desfire-*`), MIFARE Classic with known keys (`nfc-mfclassic`, `mifare-classic-*`), and Gen1a magic UID cards (`nfc-mfsetuid`, `nfc-mfultralight`) |
| Emulate | NFC Forum Type 4 over ISO-DEP (`nfc-emulate-forum-tag4`) |
| Hardware limits | `mfoc` and `mfcuk` (the onboard I2C-to-PTY bridge cannot supply microsecond hardware Crypto1 PRNG timing), `nfc-anticol -t` (needs a PN532 cycle counter), non-ISO-DEP card emulation such as `nfc-emulate-forum-tag2`, and ISO 15693 (NFC-V) |

For `mfoc` or `mfcuk`, connect an external USB `PN532` reader in USB `HOST` mode and run `libnfc` directly against it (without `cz-nfc-cli`). A USB `Proxmark3` uses its own `pm3` client rather than `libnfc`.

To emulate a saved NTAG or Ultralight tag or a card UID, use [`Emulate`](#emulate-a-tag) in `NFC`. To read an ISO 15693 tag, use `Read Tag` in `NFC`. Unsupported `libnfc` target modes return an I/O error right away and do not hang. Only one program can use the Cap at a time. If `Passive` is on, the bridge does not start, and a running bridge stops its radio field and card emulation at once.

## Sub-GHz Scout

The app opens on the live spectrum.

- Left and Right (or `6` `Band`) change the band. **Whip** under the graph names the antenna to connect: 315, 433, or 868/915 MHz.
- Up and Down move the squelch line. The app ignores weaker signals. It starts at -78 dBm.
- `5` (`Packets`) lists captured FSK packets or ASK/OOK pulse bursts. `Enter` opens one, `5` (`QR`) shows a compact summary QR code, and `8` (`Save`) keeps the capture. On the QR page, `6` (`ToHub`) sends the capture to the target list.
- In `Packets`, `6` (`Saved`) opens [saved captures](#replay-a-capture), and Left and Right change the band.
- `7` (`Adv`) shows the radio values. `8` (`Preset`) selects `2FSK 4.8k`, `GFSK 38k`, `2FSK 100k`, or `OOK Async` (you can also press `5` `OOK` in `Packets`).

In `OOK Async` mode, the CC1101 captures asynchronous pulse timings on `GPIO15` (`GDO0`) while `14P Cap UART` is `OFF`. A burst starts when the signal is above the squelch line and at least 9 dB above the noise, and it includes up to 25 ms from before that. It ends after 35 ms without a signal, so the repeated frames of a remote or a weather sensor stay in one capture. One burst is at most 650 ms long. For each burst, the app computes pulse count, burst duration, base short pulse `Te` in microseconds, encoding (`PWM ~1:3`, `PWM ~1:2`, `Manchester`, or `Raw OOK`), 24-bit fixed-code hex words, and a logic timing strip. It also runs `/usr/bin/rtl_433 -r` offline with a 2-second timeout to decode weather sensors, tire sensors, door sensors, and remotes without a USB SDR dongle. Saving an OOK burst writes both `.ook` and `.sub` files.

The app keeps only bursts with a clear pulse pattern, because noise also makes pulses. To see every burst, open `Adv`, and press `5` (`OOK Gate`) until it shows `Raw All`. In a terminal, `cz-deck --subghz --ook-once --raw` does the same.

The app only receives until you confirm the antenna. If you change the band or switch to `OOK Async`, the transmitter is off again.

### Replay a Capture

1. Open a packet or a pulse burst in `Packets`. To use a file, press `6` (`Saved`) there, and open the file.
2. Press `6` (`Replay`).
3. If the app asks for the antenna, connect the one on the screen, and press `8` (`Confirm`).

The app sends the capture one time, on the frequency of the capture, and then receives again. The top of the screen shows the result. If something stops the transmission, `Adv` shows why in its log.

- **FSK packets**: the app sends packets of up to 61 bytes with their own preset.
- **Pulse bursts**: the app sends the pulses in steps of 25 microseconds, so shorter details are lost. It sends at most 1.5 seconds, and tells you if it left out the rest.
- **Files**: `Saved` lists `.ook`, `.sub`, and `.json` files of up to 256 KB from the folder of the app. A `.sub` file must have the type `RAW` and an OOK preset. The app skips the FSK parts of an `.ook` file.
- `Passive` locks `Replay` and stops a running transmission.

Many remote controls use a code that changes each time. A replay does not work with them.

### Send a Test Packet

`Test Ping` sends one short packet, so that you can check the radio and the antenna with a second receiver. It does not use your captures. Open `Adv`, press `6` (`TX Gate`), connect the antenna on the screen, and press `8` (`Confirm`). Then press `6` (`Test Ping`).

## GNSS & Time

The first page shows your position, altitude, satellites, and the difference between the GPS time and the system clock. The first fix can take some minutes. Go outdoors or near a window.

- `8` (`Sync`) sets the system clock from the GPS time. It works only with a recent and exact fix. If the fix is `(stale)` or has a `(high HDOP)`, the first line tells you.
- `6` (`Sky`), or Left and Right, shows the satellites of GPS, BeiDou, Galileo, and GLONASS.
- `7` (`Adv`) shows the raw data. There, `8` (`Restart`) starts the GPS service again, and leaves the demo mode.

`GNSS & Time`, `Mesh`, and `Wardrive` share the receiver through `gpsd`, and can use it at the same time. They release it when you leave them, to save battery. A `Wardrive` recording keeps it on.

## Mesh

`Mesh` is a client for [Meshtastic](https://meshtastic.org/). The Meshtastic service (`meshtasticd`) is not part of the image. Install it one time:

1. If [`Passive`](security.md#what-passive-locks) is on, turn it off. Then connect to the internet.
2. Open `Mesh`, and press `8` (`Setup`). A terminal opens and runs `sudo cz-cap setup meshtastic`. It adds the Meshtastic package source, installs the service, and configures it for the Cap LoRa-1262. `Meshtastic Daemon` in [`Extra Packages`](controls.md#text-editor-and-extra-packages) does the same.
3. Connect the 868/915 MHz antenna to the Cap.
4. Open `Mesh`, press `8` (`Start`), and confirm the antenna.

The service does not start at boot, so the Cap does not transmit before you connect the antenna.

Meshtastic does not transmit until you set your region:

1. In `Mesh`, press `5` (`Region`) in `Chat`, or press `7` (`Adv`) and then `5`. The page shows the region that the radio uses now, or `UNSET`.
2. Select the region for the country that you are in: `US`, `EU_868`, `EU_433`, `CN`, `JP`, `ANZ`, `KR`, `TW`, or `IN`. In the UK, select `EU_868` (`EU / UK 868 MHz`): Meshtastic has no separate code for the UK.
3. Press `8` (`Apply`), and confirm the antenna if the app asks. The app goes back to the chat, and the top shows `SET:` with the region while the radio starts again. This can take a minute. After that, the top shows the new region.

`EU_433` and `CN` need another antenna: the 868/915 MHz Cap and its antenna are not made for these bands.

For a region that is not in the list, use a Meshtastic client, as in the [Meshtastic LoRa settings](https://meshtastic.org/docs/configuration/radio/lora/).

`Passive` locks `Setup` and `Apply`. You can still see the region.

- Left and Right change between `Chat`, `Nodes`, and `Alert Pipe`.
- `Enter` on a message shows its full text, the sender, the time, and the signal. `5` (`QR`) shows it as a QR code.
- `8` (`Msg`) sends a message that you type, a check-in, or your GPS position. Press `Fn + V` to open `Msg>` and paste a recent value.
- `5` (`Save`) in `Nodes` (or `6` `Save` on a node page, `7` `Save` on `Adv`) writes the active region, heard nodes, and recent chat messages to a `.jsonl` file in `~/captures/cz-mesh` (or `/run/user/1000/cz-loot/cz-mesh` while the vault is locked). On a node page, `5` (`QR`) shows a summary QR code.
- `6` (`Stop Svc`) in `Adv` stops the Meshtastic service, so that another app can use the radio. This also works in `Passive`. The app then shows the `Setup` page, where `8` (`Start`) starts the service again.
- The app keeps up to the last 64 messages and 128 nodes in `mesh_history.jsonl` (within a 64 KiB file cap), and shows them again when you open it. While the vault is locked, this file is only in RAM. When you unlock the vault, the app adds it to the history in `~/captures/cz-mesh`. An engagement session does not change this place.
- Messages continue to arrive when you open another app or quit `Mesh`, as long as the Meshtastic service runs. This includes direct messages. The [badge](controls.md#physical-keymap--gestures) on the home screen shows how many you have not read. Open `Chat` to read them. To save battery, use `Stop Svc` when you do not need it.
- `Alert Pipe` sends a mesh message when `Wardrive` finds a device from your [watchlist](#wardrive). It sends at most one message each minute, and it does not repeat the same alert for five minutes.

**Alerts from scripts**: `cz-mesh-pipe --send "text"` sends one message. `cz-mesh-pipe --daemon` sends the watchlist alerts without the app. While `Mesh` is open, both commands send through it, so `Mesh` stays connected.

`meshtasticd` accepts one program at a time. When `Mesh` is closed, `cz-mesh-listen.service` has the connection: it counts the messages and keeps the last 64 in RAM until you open `Mesh`. It waits while another program, such as a Meshtastic client on your phone or computer, is connected. That program then gets the messages, and `Mesh` does not show them. `cz-mesh-listen.service` starts and stops with `meshtasticd`.

## Wardrive

`Wardrive` starts a survey when you open it. It scans for Wi-Fi networks every few seconds. With a GPS fix, each network gets a position.

The app also scans for Bluetooth LE devices. If Bluetooth is off, the app turns it on, and turns it off again when you leave. If a Bluetooth device is connected at that time, Bluetooth stays on. Many phones and tags change their address often, so one device can be in the list more than once.

In [`Stealth`](security.md#stealth-passive-and-web-kvm), the survey only listens for Wi-Fi and does not use Bluetooth. To start the normal scans, press `6` (`Chan`), then `8` (`Scan`). `Passive` locks them.

<p align="center">
  <img src="media/screen-wardrive.png" width="380" alt="Wardrive survey list with one watchlist alert" /><br />
  <sub><b><code>Wardrive</code></b>: the survey, with one device from the watchlist</sub>
</p>

- `8` (`Record`) starts a recording. It continues when you open another app. `Stop` saves it.
- `5` (`List`) shows everything that the app found. `Enter` opens the details. New scans change the order, but the cursor stays on its device.
- `6` (`Chan`) shows how many access points use each channel, with the free 2.4 GHz channels.
- `7` (`Sync`) sets the system clock from a GPS fix.

**Files**: a recording writes a WiGLE file (`wardrive_<time>.wiglecsv`) and, when GPS fixes exist, a track (`wardrive_<time>.gpx`) in `~/captures/cz-wardrive`. While the vault is locked, both files go to `/run/user/1000/cz-loot/cz-wardrive`.

**Watchlist**: add names or MAC addresses to `~/.config/czctl/wardrive-watchlist.txt`, one on each line. Text after `#` is a comment. The app reads the file when it starts, and shows `ALERT` when it finds a match.

**Handshakes**: with a [USB Wi-Fi adapter that supports monitor mode](usb-and-wireless.md#wireless-monitor-mode--kali-toolsets), the `Chan` page also shows `Mode`. It captures handshakes with `hcxdumptool` into an `hs_<time>.pcapng` file.

**Offline conversion**: press `5` (`Convert`) on `Chan` or `List` to open saved `.pcapng` captures, then press `8` (`Convert`) or `Enter` to run `hcxpcapngtool` on demand:

- Valid PMKID (`WPA*01*`) and EAPOL (`WPA*02*`) hashes save to `<stem>.hc22000` (`0600`) in the active `Wardrive` folder (session folder, `~/captures/cz-wardrive`, or `/run/user/1000/cz-loot/cz-wardrive` while the vault is locked), and the screen shows the exact PMKID and EAPOL counts.
- If a capture contains zero handshakes or PMKIDs, `Wardrive` removes any empty `.hc22000` file and reports `0 handshakes in <stem>.pcapng`.
- When valid hashes exist and companion `.gpx` or `.wiglecsv` files are missing, `Wardrive` also converts embedded or sidecar NMEA sentences into `<stem>.gpx` and access point rows into `<stem>.wiglecsv`.
- Converted `.hc22000` files of 4 KB or less show `[QR]` for [`QR Ferry`](camera.md#qr-ferry) export, and `6` (`ToHub`) pushes the `.hc22000` path and BSSIDs to the recent values for `Fn + V` in `cz-term`. In a terminal, `cz-deck --wardrive --convert [<file.pcapng>] [--json]` runs the same conversion.

> [!CAUTION]
> Use the handshake mode only on networks that you have permission to test. `hcxdumptool` sends packets to the networks near you. It also does this in `Stealth`. `Passive` locks this mode, and stops a capture that is running.

## LoRa Inspector

`LoRa Inspector` shows LoRa packets as they arrive. For messages, use [`Mesh`](#mesh).

- Left and Right (or `6` `Preset`) select what to listen for:

  | Preset | Frequency | Spreading factor | Bandwidth |
  | :--- | :--- | :--- | :--- |
  | `Meshtastic Band` | 906.875 MHz | SF11 | 250 kHz |
  | `MeshCore US` | 910.525 MHz | SF8 | 62.5 kHz |
  | `MeshCore EU Narrow` | 869.618 MHz | SF8 | 62.5 kHz |
  | `Meshtastic US Hop` | 906.875 to 920.625 MHz (5 channels) | SF7 to SF11 | 250 kHz |
  | `Meshtastic EU Hop` | 869.525 MHz | SF7 to SF11 | 250 kHz |
  | `LoRaWAN Public` | 903.9 MHz | SF7 | 125 kHz |
  | `LoRaWAN US915 Hop` | 903.9 to 905.3 MHz (8 channels) | SF7 | 125 kHz |
  | `LoRaWAN EU868 Hop` | 867.1 to 868.5 MHz (8 channels) | SF7 | 125 kHz |

  The `Link Ping Test` preset is for a test between two devices.
- The `Hop` presets listen on each channel for a moment, and stay when they hear the start of a packet. The Meshtastic ones use the default channels of `LongFast`, `MediumSlow`, `MediumFast`, `ShortSlow`, and `ShortFast`. The radio has one receiver, so a hop preset misses packets that a fixed channel gets.
- `Enter` opens a packet, where `5` (`QR`) shows a compact frame summary QR code and `8` (`Save`) saves it. On the packet list, `5` (`Save`) saves all captured frames.
- Saving writes both a Wireshark `DLT_LORATAP` (`.pcap`) file and a `.jsonl` log, so Wireshark and `tshark` dissect `0x34` frames automatically with the built-in `lorawan` dissector.
- `7` (`Adv`) shows the radio values and raw bytes, where `7` (`Hop`) changes the hop plan (`Off`, `Mesh US915`, `Mesh EU868`, `LoRaWAN US915`, `LoRaWAN EU868`). A hop plan automatically disarms `Link Ping Test` TX.

If `meshtasticd` uses the radio, the `Setup` page gives you two choices:

- `8` (`Takeover`) stops the service while you use `LoRa Inspector`. The top of the screen shows `[MESH PAUSED]`, and the service starts again when you leave the app. If `Passive` is on at that time, the service stays off.
- `5` (`StopMesh`) stops the service, and it stays off after you leave.

The app only receives until you confirm the antenna with `Arm TX` on the `Adv` page.

## Where the Files Go

| App | Folder |
| :--- | :--- |
| `Radio SDR` | `~/captures/cz-radio` |
| `NFC` | `~/captures/cz-nfc` |
| `Sub-GHz Scout` | `~/captures/cz-subghz` |
| `LoRa Inspector` | `~/captures/cz-loramon` |
| `Mesh` | `~/captures/cz-mesh` |
| `Wardrive` | `~/captures/cz-wardrive` |

> [!IMPORTANT]
> While the [storage vault](vault.md) is locked, `Radio SDR`, `NFC`, `Sub-GHz Scout`, `LoRa Inspector`, `Mesh`, `Wardrive`, `Bluetooth & BLE`, `IR Arsenal`, and [`Net Map`](field-tools.md) save to RAM in `/run/user/1000/cz-loot`. The top of the screen shows `TMP`. These files are gone after a restart. To keep them, unlock the vault: the device then [moves them](vault.md#lock-and-unlock-the-vault) into `~/captures` (and `~/ir` for learned infrared signals).

The label at the top of these apps shows where the files go: `VAULT` (encrypted), `SD` (not encrypted, because there is no vault), or `TMP` (RAM).

During an [engagement session](field-tools.md#engagement-sessions), the files go to the session folder. `NFC` also lists the tags that you saved before.
