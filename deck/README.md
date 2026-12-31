# cz-deck app developer guide

This guide is the contract between the shared foundation (`crates/`) and the
apps (`apps/`). Read it before you change an app. Do not edit `crates/`
from an app branch. If the foundation is missing something, write it in
your app crate, or report it to the integrator.

## 1. Budgets (non-negotiable)

| Budget | Limit | How it is enforced |
|---|---|---|
| Frontend RSS | < 18 MiB idle, < 25 MiB under 15 Hz stream load | One runner thread, glyphs embedded at build time, only the visible rows go to Slint |
| CLI worker CPU and memory | `CPUQuota=80%`, `MemoryMax=96M` | `cz_runner::spawn` wraps tools in `systemd-run --user --scope`. The device starts with `cgroup_disable=memory`, so only the CPU limit works there. `earlyoom` stops a program when RAM runs out |
| Startup | < 400 ms on CM0 | No subprocess and no blocking I/O before the first frame. Probes start after `ui.show()` |
| Exit | child groups gone ≤ 300 ms after Esc at root or SIGTERM | `cz_kit::shutdown` + `cz_runner::shutdown` |
| Geometry | exactly 320×170: the shell's 13 px status bar, a breadcrumb at y=15, a 128 px body from y=28, and 14 px soft tabs at y=156 | `DeckScaffold`. The body is clipped |
| Input | keyboard only | `cz_kit::keys::map` |

## 2. Crate layout of an app

For a standard body, enable the `window` feature of `cz-kit`, use
`pub use cz_kit::window::*;` in the library and call `ui.apply_screen(&screen)`.
Only custom canvases need the build script, Slint file and generated bindings below.

```
apps/cz-foo/
├── Cargo.toml        # library only. Deps: cz-kit (hub), cz-hub, cz-runner, slint, serde(_json)
├── build.rs          # cz_kit::build::compile("ui/app.slint");
├── ui/app.slint      # AppWindow inherits DeckScaffold; must `export { FlipperTheme, PanelStatus, DeckChrome, DeckView }`
├── src/lib.rs        # slint::include_modules!(); App::new(); run()
├── src/parse*.rs     # pure parsers: &str -> structs. Unit-tested against fixtures/
└── tests/screens.rs  # headless 320x170 renders of every view (cz_kit::shot)
```

Put the parsers and the state machine in the library, and keep them free of
Slint where possible. Then `cargo test` can cover them without a window.

### One program for every app

`apps/cz-deck/` links all the apps into one program, `/usr/bin/cz-deck`. The image has one copy of Slint, the fonts, and the shared crates, not one for each app. `cz-deck` selects the app from its first argument (`cz-deck --netmap`), or from the name that starts it (the `/usr/bin/cz-nfc` symlink starts `NFC`).

* **Launchers**: each `/usr/share/czctl/apps/<folder>/<app>.fap.sh` is a small script with the name and the icon for the menu. Its last line is, for example, `exec /usr/bin/cz-deck --netmap`. The sources are in [`overlays/apps/`](../overlays/apps/).
* **Apps with a screen** are libraries with no `src/main.rs`. They run only through `cz-deck`. To try one on the build host, use `cargo run -p cz-deck -- --netmap`.
* **`kali-usb-deck`** (also `cz-deck --usb-deck`) is a link to `cz-deck`. It opens `USB Arsenal`, or with a flag `--bt-hid` (`BT/USB HID Pad`), `--bt-deck` (`Bluetooth & BLE`), `--ir-deck` (`IR Arsenal`) or `--sysmon` (`System Monitor`). These apps draw the shell's own pages, from `@cz-kit/pages.slint`. `--badusb` opens no window: it is the program behind `cz-badusb`, and types a DuckyScript payload through `/dev/hidg0`. `--badusb --dry-run <payload.duck>` types nothing, and `--badusb --menu` opens the text menu for payloads, disk images and USB modes.
* **Command only**, separate from `cz-deck`: `cz-timesync` and `cz-mesh-pipe`.

A new app needs a library with `run()`, a line in `dispatch()` in `apps/cz-deck/src/main.rs`, and a launcher in `overlays/apps/`.

## 3. Foundation API summary

### cz-kit (`use cz_kit::...`)

* Slint: `import { DeckScaffold, DeckTable, DeckDetail, DeckSpark, DeckTabs, DeckBanner, DeckTheme, DeckCol, DeckRow, DeckKv, DeckSoftkey, DeckChip, FlipperTheme, PanelStatus } from "@cz-kit/kit.slint";`. cz-kit is built on the shell's own widget library (`@flipctl`: `StatusBar`, `SoftButton`, `SelectorFrame`, `Scrollbar`, the panel fonts) and its tokens (`FlipperTheme`), so a cz-deck app looks like czctl and the other hosted apps. `DeckTheme` is only a set of names derived from `FlipperTheme`.
  * `DeckScaffold` is the window (inherit it). Its chrome state lives in the `DeckChrome` global, reached from Rust with `ui.global::<DeckChrome>()` (re-export it next to `FlipperTheme` and `PanelStatus`). `DeckChrome` properties: `app-title` (the launcher name, e.g. `Net Map`), `view-title` (the breadcrumb reads `> App > View`, elided), `iface-label` (`[eth0 10.0.1.42]`, right of the breadcrumb), `chips: [DeckChip]` (right of the breadcrumb), `busy` (spinner), `progress` (for example `37%`), `softkeys: [DeckSoftkey]` (5 soft tabs over keys 4 to 8; an empty label leaves the slot clear), `compact-header` (omit the breadcrumb for a 143 px body), `typed-keys` (letters are text), `typing-digits` (Fn+4 through Fn+8 activate the tabs in typed apps, digits enter text, and `Fn` shows beside the tabs), `pressed-slot` (set by the scaffold for the press flash), `toast` (temporary text in place of the chips), `input-active`, `input-prompt`, `input-text`. While the input bar is open, the tabs are `Cancel`, `Clear` and `OK` in apps that get them as function keys, and empty in the others. Callbacks: `deck-key(text, ctrl, shift, input-focused) -> bool`, `input-accepted(string)`, `input-cancelled()`, `input-edited(string)`. Functions: `focus-input()`, `focus-keys()`.
  * `DeckTable`: a 13 px header + rule and either **5 single-line rows of 22 px** (`compact: true`, `ListNav::compact_table()`) or **4 two-line rows of 28 px** (`compact: false`, `ListNav::table()`), using natural 16 px glyph box heights so descenders (`g, p, q, y, j`) never clip. Properties: `columns`, `rows` (**visible window only**), `compact`, `selected`, `total`, `top`, `empty-text`, `header-text`, `badge-x/badge-w`, `bar-x/bar-w`, `header-tone`.
  * `DeckDetail`: a 13 px heading + rule and **9 key/value lines of 12 px** starting at `y = 15px`. Properties: `heading`, `items` (visible window), `selected`, `total`, `top`, `key-w`, `heading-tone`.
  * `DeckSpark` (1 px columns, values 0..1), `DeckTabs` (13 px tab line), `DeckBanner` (one 13 px line, for example a command preview).
  * You can stack small widgets in the body, for example a `DeckSpark` inside the 12 px header band. The total body height must stay at 128 px.
* Rust:
  * `keys::map(text, ctrl, KeyCtx{input_focused, search_view}) -> Option<DeckKey>`. `DeckKey` values: `Up`, `Down`, `Left`, `Right`, `PageUp`, `PageDown`, `Home`, `End`, `Enter`, `Back`, `Esc`, `Soft(0..=4)`, `Help`, `Search`, `TypeChar(char)`. `Help` is the `?` key, when no input field is open. The Cap apps, `cz-probe`, and `cz-radio` show a help page for it. In a `search_view`, letters and digits are text. The softkeys then arrive as `F1` to `F5`: put `# fn_softkeys = true` in the app's `.fap.sh`, or the physical keys `4` to `8` type letters there.
  * `nav::ListNav`: `table()` (4 two-line rows), `compact_table()` (5 single-line rows), or `detail()` (9 lines). Methods: `set_len`, `key` (all the keys that move in a list: use it as `k if nav.key(k) => ..`), `select`, `visible()`, `window(&items)`, `sel_in_window()`, `selected(&items)`. Lists that change while the user reads them use `pushed_front(len)` for a new first row, and `moved(to, len)` when the selected row has a new place. This is the `ensure-row-visible` contract: always pass `nav.window(..)` rows plus `sel_in_window()`.
  * `model::{Row, Kv, Softkey, Chip, Tone}` and `model::iface_label()`. Softkeys: `Softkey::new`, `::close(back)` (`Back` inside drilldowns, `Close` on root pickers), `::none()` (an empty slot), `::disabled`, `::probe(label, passive)` (shows `[LOCKED]` when Passive is on), `.active(bool)`, and `.usable()` (check this before you act on a key).
  * Macros that convert Rust models to generated Slint types: `slint_rows!(DeckRow, &rows)`, `slint_kvs!(DeckKv, &kvs)`, `slint_softkeys!(DeckSoftkey, &keys)`, `slint_chips!(DeckChip, &chips)`, `slint_cols!(DeckCol, &[("Title", x, w, right)])`, `apply_theme!(ui, FlipperTheme)`, and `attach_panel!(&ui, PanelStatus, FlipperTheme)`, which fills the shell's status bar and follows the palette chosen in czctl (keep the returned timer). Also `model::floats(&[f32])` and `model::strings(&[..])`.
  * `screen::{Screen, Body, Table, Detail}` + `apply_screen!(ui, &screen)`: render the state machine to a plain `Screen` (title, chips, softkeys, busy, progress, toast, and a table or detail body), then push it in one call. The `.slint` only needs `DeckBody {}` in the window, and it must re-export `DeckView` next to `DeckChrome`. `Table::windowed(cols, &nav, |i| row)` builds only the visible rows. `.header_tone(t)` and `.heading_tone(t)` color the top line, for a result or an error. `Screen::text()` flattens the body so tests can assert on what is shown.
  * `geometry::{fit_px, fit_title_px, wrap_px, row_px, title_px, fit, pad, cols, fits, human_bytes, human_rate}`. Rows use the panel font `Busy9px` (proportional) and titles use `HaxrCorp 4090`: call `fit_px(text, col_w_px)` on every cell so text is trimmed to exact pixel widths. The scaffold embeds `Δ → ← ↑ ↓ … × · ✓ ✗` and the long dashes alongside Latin-1.
  * `system::{passive_enabled, stealth_enabled, remote_viewers, ipv4_addrs, iface_ipv4, default_route, interfaces, link, sys_attr, iface_counter, captures_dir, save_error, stamp_now, rfc3339, network_cidr}`.
    * `try_captures_dir(sub)` is `captures_dir` with a `CapturePathError`, so an app can tell a locked vault (`VaultLocked`) from other errors.
    * `link_live(iface)` is true when the interface has a carrier and an IPv4 or global IPv6 address. Ask it before you take a link down.
    * `arp_neighbors()` returns the hosts that the kernel already knows. It sends nothing.
    * `wired_first(names)` sorts interfaces for a wired tool: `lan0`, other Ethernet ports, the USB gadget, Wi-Fi, then the rest.
  * `shutdown::{install, on_exit, quit, cleanup, exiting}`.
  * `picker::TargetPicker` (feature `hub`): the cz-targets.json MRU list, presets, a filter, and typed input. `accept(text)` says what `Enter` in the input bar chose: the selected row, or the text itself when it is a complete target. Also `picker::local_cidr_presets()`.
  * `shot` (dev feature `shot`): `install()`, `capture() -> Frame`, `press(window, DeckKey)`, `type_text`, `press_ctrl`, `Frame::assert_chrome()`, `Frame::save_png(shot_dir().join("cz-foo_view.png"))`.

### cz-hub

* `Hub::open()`: opens the bus at `$CZ_HUB_PATH`, then `/run/user/<uid>/cz-targets.json` (the login session, shared by every hosted app even though each runs with a private `$XDG_RUNTIME_DIR`), then `$XDG_RUNTIME_DIR/cz-targets.json`. Methods: `read()`, `push(Target)`, `push_many(Vec<Target>)`, `set_active_interface`, `watch(cb) -> Watcher` (keep the Watcher alive).
* `Target::new(kind, value, source_app, label)` makes a target of a known kind. `Target::parse(text, source, label)` finds the kind of a network identifier.
* The bus file is JSON, version 1. It has `schema_version`, `updated_at`, `active_session`, `targets` (a maximum of 32), and an optional `active_interface`. Each target has `kind`, `value`, `src`, `meta`, and `ts`. Times are Unix seconds. The kinds are `host` (an IP address or a domain name), `cidr`, `mac`, `bssid`, `port`, `uri`, `serial`, and `text`. The reader also accepts the older Deck format.
* If an app has an input field, call `cz_kit::attach_recent!(ui, DeckChrome)`. Then Fn+V (Ctrl+Shift+V on an external keyboard) opens the recent values. If no input field is open, Fn+V first opens the field of the view. Enter puts the value in the field, but does not submit it.
* `classify(&str)` returns the kind of a string. `extract(&str)` returns every IP, CIDR, MAC, and FQDN token in a piece of text, which feeds `[7] Pivot`.
* Use `loot::resolve` for each operation and `loot::atomic_write_private` for snapshots. Closing files between operations lets the vault lock while an app is idle.

* `session` finds the active [engagement session](../docs/field-tools.md#engagement-sessions). `session::active_session()` returns its name, and `session::captures_path(root, session, sub)` returns the folder for a file. `cz_kit::system::captures_dir` calls these for you, so most apps do not need them.
* `posture::current()` returns `Off`, `Stealth`, or `Passive`. The file is small, so read it each time that you need the value.

### cz-cap

`cz-cap` controls the Cap on the 14-pin header: the 5 V rail, the lock, the setup checks, and the transmit lock. It has no UI. The `cz-cap` command uses the same code (`cz-cap status`, `cz-cap probe`).

* `CapSession::acquire_for(app, cap)` takes the Cap lock. Only one app can hold it. `power_ext_5v(settle)` turns on the 5 V rail. When the session drops, it restores the rail and releases the lock. After `power_off_at_end()` the rail goes off also if it was on before. Keep the session while the app uses the radio.
* **CAUTION**: do not write to the 5 V rail or `GPIO26` directly. The CC1101 + NFC Cap shares the SPI bus of the screen. With the rail on and `GPIO26` low, it can stop the screen. Thus the rail goes off first, and `GPIO26` is released after it. Use `CapSession`, or `set_rail(app, rail, on)` for a manual switch.
* The rail also connects the I2C pins of the header to `i2c-1`, the bus of the keyboard. `check_bus()` reads one register of the keyboard controller and returns the `BusFault`, if any. A session does this check when it turns on the power. `BusFault::of(&err)` finds the fault in its error. With SCL held low the check takes a second, so call it from a background thread.
* `check_preflight(hardware, mock)` returns a `PreflightCheck` for the `Setup` page. `passive_preflight(hardware)` reads the state only, and does not touch the bus.
* `open_gnss(app, hardware)` does the check for GPS and returns the session that it used. The rail stays on, so the receiver keeps its fix. `GnssLink` then streams the positions from `gpsd`. A dropped `GnssLink` ends in the background. Call `finish_links()` at the end of the app to wait for it.
* `BackgroundWork` keeps a hidden app running for as long as the value lives. `czctl` freezes the other hidden apps. Hold it only while work goes on, and drop it after the Cap session. An app that is frozen before that leaves the 5V rail on.
* `Worker` is the one background thread of a Cap app. A check can take more than a second, so do not wait for it on the UI thread. `stop()` and `start(|stop| ..)` return immediately, and the new thread waits for the old one. In the thread, use `check_preflight_until(hardware, mock, Some(stop))`, because this check ends early. Call `finish(EXIT_WAIT)` only at the end of the app.
* `TxInterlock` keeps the transmitter off. Call `confirm_antenna(band)` after the user confirms the antenna. Call `check_tx(band, passive_enabled())` before each transmission. `select_band` with a different band turns the transmitter off again.
* `loot::resolve(app)` returns the folder for the files of a Cap app. While the vault is locked, this folder is in RAM. `atomic_write_private(dir, name, bytes)` writes a file that only the user can read.
* `st25::open_st25_session(app)` does the full start of the NFC chip: the lock, the rail, the CC1101 check, `/dev/spidev0.2`, and the chip setup. Drop the `St25` before the session. `cz-nfc` and the bridge below share this driver.
* `pn532` makes the NFC chip look like a PN532 on a serial port, for `libnfc`. `Pn532Pty::bind(path)` makes the PTY and its link, `/run/cz-nfc/pn532`. `serve_loop` answers the client until `stop`, and returns an error when the chip no longer answers. `BridgeTelemetry` has the numbers for a UI. When a client closes the port or is killed, the loop turns the field off and clears the claim that `libnfc` leaves on the port.
* `cz-cap nfc-bridge` runs that bridge until `Ctrl+C`, or for `--idle-timeout <seconds>` without a command (300 by default). `cz-cap nfc-exec -- <cmd>` runs one command with it, and returns the exit code of the command. `cz-nfc-cli <cmd>` is the short form. `--mock` answers with a made-up NTAG215, and `--pty <path>` changes the link. [`libnfc` Tools](../docs/radio.md#libnfc-tools) lists the supported tags.
* `emulate::Card` plays a saved tag for a reader: `Card::new(&tag)`, then `run(&mut st25, go, report)`. The LCD and the NFC chip share the SPI bus. One full redraw takes 32 ms, and a Type 2 reader waits about 5 ms. So do not animate the screen while a card runs. `run` calls `report` only when the reader is quiet. `attach_panel!(.., wait: || emulate::reader_is_here())` lets the status bar wait too, for three seconds at most.
* `cz-cap nfc-emulate-trace <file.nfc>` does the same without a screen, for `--seconds <n>` (20 by default). `St25::start_trace()` keeps the last 256 events in RAM, and the command prints them at the end.
* `cz-cap gpspipe` prints what `gpsd` sends: JSON (`-w`), NMEA (`-r`), or raw data (`-R`). `-n <count>` and `-x <seconds>` stop it, and `-o <file>` writes to a file. `/usr/local/bin/gpspipe` starts it. If `gpsd-clients` is installed, its own `gpspipe` runs instead.
* To test without a Cap, set `CZ_MOCK_CAP` to `lora1262`, `lora868`, `cc1101`, or `none`.

### cz-sys

`cz-sys` is one program for the system commands. In `/usr/bin`, `cz-boot-config`, `cz-ota`, `cz-share`, `cz-stealth`, `cz-tunnel`, `cz-usb-gadget`, `cz-vault`, and the old name of `cz-usb-gadget` are links to it, and the name that starts it selects the command. One program is smaller than many, because the commands share the standard library and `cz-os`.

* `cz-sys vault ...` and `cz-sys tunnel ...` do the same without the links. Another name or argument prints the usage, with exit status `2`.
* `cz-sys backlight-off-level` has no link. It makes the LCD dark at brightness 0. On a card from the installer, a drop-in of `czctl.service` runs it before the shell starts.
* `sudo` has rules for the links and none for `cz-sys`. A command that starts itself again must use the path of its link, because `std::env::current_exe()` returns `/usr/bin/cz-sys`.
* `cz-os` has the code that several commands use: signals, programs and their output, settings files, safe file writes, firewall tables, and SHA-256. Do not put code for only one command in it.
* The firewall rules are `nftables` tables: `inet cz_stealth`, `inet cz_share`, and those of `cz-tunnel`. Each command changes its own table in one step. `cz-share` also names its port in the set `shared` of `inet cz_stealth`, so that Stealth keeps that port open.
* A new command needs its link in the build, update, and deployment scripts. `scripts/tests/test_sys_links.py` checks that their lists agree.

### cz-ota

`cz-ota` installs [updates](../docs/updates.md) and goes back to the version before. It depends only on `std`, `libc`, `serde_json`, and `cz-os`. `curl`, `openssl`, `tar`, and `systemd-run` do the rest.

* An update replaces the program that installs it, so nothing writes into an installed file. `tree::install` moves each new file over the old one with `rename()`: first the files, then the links, and the files that the release no longer has come last.
* `scripts/lib/known-stock-conffiles.tsv` has the hashes of the config files that we ship. It is part of the program, and the scripts that build an update read the same file. When you change such a config file, add its new hash there.
* Set `CZ_OTA_ROOT` to a folder to use it in place of `/`, without root. `scripts/tests/ota_device.py` makes such a folder for the tests.

### cz-vault

`cz-vault` is the [storage vault](../docs/vault.md). It depends only on `std`, `libc`, and `cz-os`, and `cryptsetup` does the encryption.

* `cz_vault::run(args)` is the whole command. It returns the exit status.
* The usual tests need no root. To test a mounted vault, first lock the vault of your computer. Then run `cargo test -p cz-sys --test vault_cli --no-run`, and start the test program that it names with `sudo <program> --ignored`.

### cz-tunnel

`cz-tunnel` starts and stops the [tunnel scenes](../docs/tunnel.md). It depends only on `std`, `libc`, `serde`, and `cz-os`.

* `switches`, `profile`, `state`, `nft`, and `workers` only turn text into other text. They do not change the system.
* `scenes` starts a tunnel. The `State` always lists the changes until then. If a step fails, or a signal stops the command, `session` uses this list to undo them.
* Use `Device::locked` for each command that changes the system. It holds signals until the work is done, and runs the hooks after it releases the lock.
* The feature `test-faults` makes commands, programs, and disks fail when a test asks for it. Do not use it in a release.
* `python3 -m unittest scripts/tests/test_cz_tunnel.py scripts/tests/test_cz_tunnel_golden.py` builds the program with this feature and tests whole commands. To test another program, set `CZ_TUNNEL_BIN` to its path.
* `state.json` keeps the order of its keys, because the panel searches it as text. Keys that this version does not know stay in the file.
* The unit tests compare this text with `scripts/tests/data/cz-tunnel`. After a change to a rule or a format, record these files again with `CZ_TUNNEL_WRITE_GOLDEN=1 python3 -m unittest scripts/tests/test_cz_tunnel_golden.py`, and read the diff. Change `switches.txt` by hand.

### cz-runner

* `Spec::new("dig").args([..]).fixture("lookglass/dig_kali.org_A.txt")`. Set a fixture on **every** spec. In fixture mode, a spec without a fixture fails with exit code 127.
* `spawn(spec, |Event| ..) -> Job`. Events: `Started{pid,scoped}`, `Line`, `Stderr`, `Exit(code)`. Callbacks run on the runner thread, never on the UI thread. Job methods: `.kill()` (300 ms budget), `.signal(sig)`, `.is_running()`, `.command()`. Dropping a `Job` kills it.
* `job.end()` kills a job without the wait, for example on a key press. It returns an `Ending`. If the next job uses the same device, give the `Ending` to `Spec::after`. That job then starts after the first one is gone.
* `collect(spec, |Collected| ..)` collects all output of a short command. `job::collect_blocking` exists for tests only.
* `JsonLinesReader<T>`, `XmlIncrementalReader::new(&["host","taskprogress"])` (`feed_line` returns complete fragments), and `XmlNode::parse(fragment)` (`attr`, `child`, `children_named`, `descendants`).
* `Throttle::to_event_loop(move |batch: Vec<T>| { /* on the UI thread */ })` delivers batches at no more than 15 Hz. Use it for any stream that can burst, such as tshark, mtr --raw, or nmap.
* `register_temp(path)` deletes the path at shutdown. `rt::spawn`/`rt::after` run async work or timers on the runner thread.
* `fixture::read_fixture(name)` reads a fixture file in parser unit tests.

To get an update from the runner thread to the UI, call
`slint::invoke_from_event_loop(move || { let ui = weak.upgrade()?; ... })`
with a `slint::Weak<AppWindow>`, or use a `Throttle`. Keep app state in
`Rc<RefCell<State>>` on the UI thread. Runner callbacks send owned data over,
and they never touch the state directly.

## 4. Behaviour rules

1. **Keys**: route everything through `on_deck_key`. Esc at root depth calls `cz_kit::shutdown::quit()`. Otherwise Esc does the same as Backspace (up one level). The scaffold handles the first Esc while the input bar is focused (`input-cancelled`). Keys 4 to 8 (`z x c v b` / `F1..F5` in standard apps, `F4..F8` with Fn in typed apps) trigger the 5 softkey slots directly without moving focus; view/tab/lens/step cycling works via both `[6]` and `Left/Right`. Space is OK (Enter), Q is Back.
2. **Passive by default**: an app that touches interfaces starts in observation mode and transmits nothing. Active probes run only when the user presses a softkey. Build the softkeys of these probes with `Softkey::probe(label, cz_kit::system::passive_enabled())`. In `Passive`, they render `[LOCKED]` and do nothing. `Stealth` (`stealth_enabled()`, also true in `Passive`) only stops what an app sends on its own. Read the state again about once a second (a cheap file read).
3. **No modals or overlays**: a picker, a pivot sheet, or a confirmation replaces the body view (as a drilldown level). It never draws over the body.
4. **Every cell is fit to its column** with `geometry::fit`. Do not use horizontal scrollbars. Show long values in full in a detail drilldown (Enter).
5. **Hub**: publish findings with `Target` values that set `source` to the app name and a short label. Watch the hub so the picker refreshes when another app writes to it.
6. **Files**: write to `~/captures/<app>/` (`system::captures_dir`, which fails while the [storage vault](../docs/vault.md) is locked). Show a failed save with `system::save_error`. Write temp files to `/tmp/cz-<app>*`, and `register_temp` them.
7. **Errors**: show a tool failure on screen (empty-text or toast), for example `dig: not installed`. Do not panic.

## 5. Tests you must ship

* Parser unit tests against `fixtures/` (`cz_runner::fixture::read_fixture`).
* A state-machine test that drives `DeckKey`s through the controller.
* `tests/screens.rs`: for every view, set `CZ_FIXTURE_DIR`, a temp `CZ_HUB_PATH`, and a temp `CZ_CAPTURES_DIR`. Build `App`, drive keys with `shot::press`, then pump the event loop until the data arrives (see `cz_kit::shot` and the reference tests). Then call `capture()`, `assert_chrome()`, and `save_png(shot_dir().join("<app>_<view>.png"))`. Look at the PNGs to confirm that no text overlaps and no glyph is clipped.
* Everything must pass offline: `cargo test -p <app>`.

### Pumping the event loop in headless tests

Runner callbacks use `slint::invoke_from_event_loop`. Under the headless
`shot` platform, nothing runs those closures until the test drives the loop.
Call `cz_kit::shot::pump_until(|| condition, timeout)`. It processes queued
closures and timers until the condition holds.
