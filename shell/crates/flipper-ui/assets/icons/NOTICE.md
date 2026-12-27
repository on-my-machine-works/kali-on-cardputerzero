# Icon Assets — Provenance and Licenses

All 14x14 and status-bar icons in `shell/crates/flipper-ui/assets/icons/` are alpha-mask PNGs tinted at render time by Slint (`colorize`). Each file ships under its upstream license:

## 1. Flipper One `flipctl` (`MIT`)

- **Upstream**: <https://github.com/flipperdevices/flipctl> (`ceb82ca910dfde87e036ad14f31a4ff5ef318909`)
- **Copyright**: Flipper Devices Inc.
- **License**: `MIT` ([`../../../../LICENSES/MIT.txt`](../../../../LICENSES/MIT.txt))
- **Files**:
  - Core synced `crates/flipper-ui/assets/icons/*`: `about.png`, `airplane_mode.png`, `airplane_mode_animated.png`, `apps_animated.png`, `arrow_down.png`, `arrow_up.png`, `auto_start_heart.png`, `backspace.png`, `battery_statusbar.png`, `battery_vertical.png`, `charging_status_bar_edge.png`, `charging_status_bar_fill.png`, `cpu_15px.png`, `degree_symbol.png`, `desktop.png`, `desktop_8px.png`, `desktop_computer.png`, `display.png`, `ethernet.png`, `ethernet_statusbar.png`, `files_animated.png`, `flipper_os.png`, `folder.png`, `haptics_leds.png`, `info_icon.png`, `keyboard_caps_lock_pressed.png`, `keyboard_down.png`, `keyboard_lang.png`, `keyboard_shift_pressed.png`, `keyboard_shift_unpressed.png`, `keyboard_up.png`, `kill_app.png`, `media.png`, `media_small.png`, `minimal.png`, `minimal_small.png`, `modem_5g.png`, `network_animated.png`, `no_graphics_14px.png`, `no_graphics_boot_menu.png`, `power_settings.png`, `power_usage.png`, `records_status_bar.png`, `router.png`, `router_small.png`, `settings_animated.png`, `small_desktop.png`, `spinner_22x20px.png`, `system.png`, `system_chip.png`, `system_info.png`, `testing_animated.png`, `usb_ethetrnet_status_bar.png`, `wifi.png`, `wifi_0.png`, `wifi_25.png`, `wifi_50.png`, `wifi_75.png`, `wifi_100.png`
  - App bundle icons from `apps/*/icon.png`:
    - `usb.png` (`apps/usb-device-bridge/icon.png`)
    - `keyboard.png` (`apps/usb-keyboard-touchpad/icon.png`)
    - `speaker.png` (`apps/usb-audio-bridge/icon.png`)

## 2. Flipper One MCU Firmware (`CC-BY-SA-4.0`)

- **Upstream**: <https://github.com/flipperdevices/flipperone-mcu-firmware> (`d3422c983e58dd4844bedceeb5579abf234ce6a2`)
- **Copyright**: 2024-2026 Flipper FZCO
- **License**: `CC-BY-SA-4.0` ([`../../../../LICENSES/CC-BY-SA-4.0.txt`](../../../../LICENSES/CC-BY-SA-4.0.txt))
- **Files**:
  - `auto_off.png` — adapted from `assets/desktop/desktop_auto_off_icon.png` (foreground RGB normalized from `#aaaaaa` to `#000000` alpha mask)
  - `power_button.png` — from `assets/ui/popup_menu_power_icon.png`

## 3. Flipper Zero Firmware (`GPL-3.0-only`)

- **Upstream**: <https://github.com/flipperdevices/flipperzero-firmware> (`b5c0f5945306c3852e3d9003c35bbc7d2a6b9242`)
- **Copyright**: Flipper Devices Inc.
- **License**: `GPL-3.0-only` ([`../../../../LICENSES/GPL-3.0-only.txt`](../../../../LICENSES/GPL-3.0-only.txt))
- **Files** (converted from 1-bit white-background PNGs to 14x14 transparent-background alpha masks):
  - `key.png` — adapted from `assets/icons/MainMenu/iButton_14/frame_05.png`
  - `ssh_key.png` — adapted from `assets/icons/Archive/u2f_10px.png` (centered in 14x14)
  - `undo.png` — adapted from `assets/icons/PIN/Pin_back_arrow_10x8.png` (centered in 14x14)
  - `update.png` — adapted from `assets/icons/Archive/update_10px.png` (centered in 14x14)
- **Upstream**: <https://github.com/flipperdevices/flipperzero-good-faps> (`6b838dc6ac03a6675048957063a35a7ed4f41f20`)
- **Copyright**: Flipper Devices Inc.
- **License**: `GPL-3.0-only` ([`../../../../LICENSES/GPL-3.0-only.txt`](../../../../LICENSES/GPL-3.0-only.txt))
- **Files** (converted in the same way):
  - `clock.png` — adapted from `clock/clock.png` (centered in 14x14)

## 4. Pixelarticons (`MIT`)

- **Upstream**: <https://github.com/halfmage/pixelarticons> (`c9ecc2da61afde85dbe539025e3d931c6152ad75`)
- **Copyright**: Copyright (c) 2019 Gerrit Halfmann
- **License**: `MIT` ([`../../../../LICENSES/MIT.txt`](../../../../LICENSES/MIT.txt))
  > Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:
  > The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.
  > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
- **Files** (adapted from 24x24 SVGs onto 14x14 `#000000` alpha masks):
  - `date_time.png` — adapted from `svg/date-time.svg`
  - `earth.png` — adapted from `svg/earth.svg`
  - `mesh_grid.png` — adapted from `svg/grid-3x3.svg`
  - `pencil.png` — adapted from `svg/pencil.svg`
  - `pivot_branch.png` — adapted from `svg/git-branch.svg`
  - `portal_login.png` — adapted from `svg/login.svg`
  - `proxy_box.png` — adapted from `svg/box.svg`
  - `qr_code.png` — adapted from `svg/qr-code.svg`
  - `sliders.png` — adapted from `svg/sliders.svg`
  - `time_sync.png` — adapted from `svg/refresh.svg`
  - `tor_privacy.png` — adapted from `svg/eye-off.svg`
  - `tunnel_link.png` — adapted from `svg/link.svg`
  - `uplink.png` — adapted from `svg/upload.svg`

## 5. First-Party Kali Cyberdeck Shell Icons (`MIT`)

- **License**: `MIT` ([`../../../../../LICENSE`](../../../../../LICENSE))
- **Files**: `bluetooth.png`, `camera.png`, `certificate.png`, `check_9x9px.png`, `die.png`, `globe.png`, `gps_timesync.png`, `infrared.png`, `keypad.png`, `locked.png`, `loramon.png`, `mesh.png`, `nfc.png`, `ram.png`, `repeat.png`, `sdcard.png`, `search.png`, `shield.png`, `shield_check.png`, `spinner_9x9px.png`, `stealth.png`, `subghz.png`, `time_format.png`, `unlocked.png`, `wardrive.png`, `zram.png`
