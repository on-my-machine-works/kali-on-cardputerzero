// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::Write;
use std::path::Path;

use crate::assets::*;
use crate::protocol::PanelState;

pub const PANEL_W: usize = 320;
pub const PANEL_H: usize = 170;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InfoConfirm {
    None,
    ReinstallKeepData,
    FactoryReset,
    Uninstall,
}

pub enum SetupCard<'a> {
    None,
    PromptInstall {
        status_line: &'a str,
        sub_line: &'a str,
        can_install: bool,
    },
    Progress {
        header: &'a str,
        title: &'a str,
        detail: &'a str,
        percent: u8,
        clean_wipe: bool,
    },
}

pub struct CzUiState<'a> {
    pub fw_badge: &'a str,    // e.g. "097e" (or "setup" before first install)
    pub fw_full: &'a str,     // e.g. "unlshd-097e"
    pub update_hint: &'a str, // shown inside Key 8 Info modal
    pub can_trigger_upgrade: bool,
    pub info_confirm: InfoConfirm,
    pub guest_fault: bool,
    pub setup_card: SetupCard<'a>,
    pub paused: bool,
    pub muted: bool,
    pub ir_active: bool,
    pub show_info: bool,
    pub lcd_mode: usize,
    pub os_theme: usize,
    pub pressed_slot: Option<usize>,
    pub battery: i32,
    pub charging: bool,
    pub wifi_connected: bool,
    pub wifi_quality: i32,
    pub ethernet: i32,
    pub ble_state: &'a str,
    pub cap_state: &'a str, // `cap.status`: the Cap bridge's CC1101 (Sub-GHz)
    pub nfc_state: &'a str, // `nfc.status`: the Cap bridge's ST25R3916 (NFC)
    pub ir_tx_node: &'a str,
    pub ir_rx_node: &'a str,
}

pub struct Framebuffer {
    pub pixels: [u32; PANEL_W * PANEL_H],
}

impl Default for Framebuffer {
    fn default() -> Self {
        Self {
            pixels: [0xff00_0000; PANEL_W * PANEL_H],
        }
    }
}

impl Framebuffer {
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(self.pixels.as_ptr() as *const u8, PANEL_W * PANEL_H * 4)
        }
    }

    #[cfg(test)]
    #[inline]
    pub fn get(&self, x: usize, y: usize) -> u32 {
        self.pixels[y * PANEL_W + x]
    }

    #[inline]
    fn put_px(&mut self, x: i32, y: i32, c: u32) {
        if (x as u32) < (PANEL_W as u32) && (y as u32) < (PANEL_H as u32) {
            self.pixels[(y as usize) * PANEL_W + (x as usize)] = (c & 0x00ff_ffff) | 0xff00_0000;
        }
    }

    #[inline]
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0) as usize;
        let y0 = y.max(0) as usize;
        let x1 = (x + w).min(PANEL_W as i32).max(0) as usize;
        let y1 = (y + h).min(PANEL_H as i32).max(0) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let argb = (c & 0x00ff_ffff) | 0xff00_0000;
        for row in y0..y1 {
            self.pixels[row * PANEL_W + x0..row * PANEL_W + x1].fill(argb);
        }
    }

    fn scrim_band(&mut self, y0: i32, y1: i32, over: u32, alpha: u8) {
        let r0 = y0.clamp(0, PANEL_H as i32) as usize;
        let r1 = y1.clamp(0, PANEL_H as i32) as usize;
        for y in r0..r1 {
            let row = &mut self.pixels[y * PANEL_W..(y + 1) * PANEL_W];
            for px in row.iter_mut() {
                *px = blend_rgb(*px, over, alpha) | 0xff00_0000;
            }
        }
    }

    fn blit_alpha(&mut self, x: i32, y: i32, w: usize, h: usize, mask: &[u8], fg: u32) {
        for dy in 0..h {
            let py = y + dy as i32;
            if (py as u32) >= (PANEL_H as u32) {
                continue;
            }
            for dx in 0..w {
                let px = x + dx as i32;
                if (px as u32) >= (PANEL_W as u32) {
                    continue;
                }
                let a = mask[dy * w + dx];
                if a != 0 {
                    let idx = (py as usize) * PANEL_W + (px as usize);
                    self.pixels[idx] = blend_rgb(self.pixels[idx], fg, a) | 0xff00_0000;
                }
            }
        }
    }

    fn text(&mut self, x: i32, y: i32, s: &str, c: u32) {
        let mut cx = x;
        for b in s.bytes() {
            let idx = if (32..=126).contains(&b) {
                (b - 32) as usize
            } else {
                (b'?' - 32) as usize
            };
            let g = &CZ_FONT_TITLE[idx];
            for (row, &bits) in g.rows.iter().enumerate() {
                if bits == 0 {
                    continue;
                }
                for col in 0..16 {
                    if (bits & (1u16 << (15 - col))) != 0 {
                        self.put_px(cx + col, y + row as i32, c);
                    }
                }
            }
            cx += g.advance as i32;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn chamfer_frame(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        mut r: i32,
        has_fill: bool,
        fill: u32,
        stroke: u32,
        shadow: bool,
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        if r < 0 || w <= 2 * r || h <= 2 * r {
            r = 0;
        }
        if has_fill {
            for dy in 0..h {
                let inset = if dy < r {
                    r - 1 - dy
                } else if dy >= h - r {
                    dy - (h - r)
                } else {
                    0
                };
                self.rect(x + inset, y + dy, w - 2 * inset, 1, fill);
            }
        }
        self.rect(x + r, y, w - 2 * r, 1, stroke);
        self.rect(x + r, y + h - 1, w - 2 * r, 1, stroke);
        self.rect(x, y + r, 1, h - 2 * r, stroke);
        self.rect(x + w - 1, y + r, 1, h - 2 * r, stroke);
        for i in 0..r {
            self.put_px(x + i, y + r - 1 - i, stroke);
            self.put_px(x + w - r + i, y + i, stroke);
            self.put_px(x + i, y + h - r + i, stroke);
            self.put_px(x + w - r + i, y + h - 1 - i, stroke);
        }
        if shadow && r > 0 {
            self.rect(x + r, y + h, w - 2 * r + 1, 1, stroke);
            self.rect(x + w, y + r, 1, h - 2 * r + 1, stroke);
            self.put_px(x + w - 2, y + h - 1, stroke);
            self.put_px(x + w - 1, y + h - 2, stroke);
        }
    }

    fn draw_soft_button(&mut self, slot: usize, label_txt: &str, pressed: bool, th: &CzTheme) {
        if label_txt.is_empty() {
            return;
        }
        let x = 22 + (slot as i32) * 56;
        let y = 156;
        let w = 52;
        let h = 14;
        let ground = if pressed { th.press_bg } else { th.soft_bg };
        let ink = if pressed { th.press_fg } else { th.black };
        let edge = if pressed { th.press_bg } else { th.soft_edge };

        self.rect(x + 3, y, w - 6, 1, ground);
        self.rect(x + 2, y + 1, w - 4, 1, ground);
        self.rect(x + 1, y + 2, w - 2, 1, ground);
        self.rect(x, y + 3, w, h - 3, ground);

        self.rect(x + 3, y, w - 6, 1, edge);
        self.put_px(x + 2, y + 1, edge);
        self.put_px(x + 1, y + 2, edge);
        self.rect(x, y + 3, 1, h - 3, edge);

        self.put_px(x + w - 3, y + 1, edge);
        self.put_px(x + w - 2, y + 2, edge);
        self.rect(x + w - 1, y + 3, 1, h - 3, edge);

        let tw = text_width(label_txt);
        let tx = x + (w - tw) / 2;
        self.text(tx, y + 2, label_txt, ink);
    }

    fn draw_status_bar(&mut self, p: &PanelState, ui: &CzUiState<'_>, th: &CzTheme) {
        self.rect(0, 0, 320, 13, th.bar_bg);
        let mut lx = 2;
        if ui.wifi_connected {
            let bucket = if ui.wifi_quality >= 80 {
                4
            } else if ui.wifi_quality >= 60 {
                3
            } else if ui.wifi_quality >= 40 {
                2
            } else if ui.wifi_quality >= 20 {
                1
            } else {
                0
            };
            self.blit_alpha(lx, 3, 7, 7, &CZ_ICON_WIFI[bucket], th.bar_fg);
            lx += 9;
        }
        if ui.ethernet != 0 {
            let icon = if ui.ethernet == 2 {
                &CZ_ICON_USB_ETH
            } else {
                &CZ_ICON_ETH
            };
            self.blit_alpha(lx, 3, 13, 7, icon, th.bar_fg);
            lx += 15;
        }
        if lx > 2 {
            lx += 2;
        } else {
            lx = 4;
        }

        self.text(lx, 1, "Unleashed", th.bar_fg);
        lx += text_width("Unleashed") + 4;
        let ver_c = if is_dark(th) { th.accent } else { th.bar_fg };
        let badge = if ui.fw_badge.is_empty() {
            "F7"
        } else {
            ui.fw_badge
        };
        self.text(lx, 1, badge, ver_c);
        lx += text_width(badge) + 6;

        if ui.ble_state.starts_with("PIN ") {
            let pw = text_width(ui.ble_state) + 6;
            self.chamfer_frame(lx, 1, pw, 11, 2, true, th.press_bg, th.press_bg, false);
            self.text(lx + 3, 1, ui.ble_state, th.press_fg);
        } else {
            let st = match ui.setup_card {
                SetupCard::PromptInstall { .. } => "First-Run Setup",
                SetupCard::Progress { .. } => "Updating...",
                SetupCard::None => {
                    if p.halted {
                        "Halted"
                    } else if ui.paused {
                        "Paused"
                    } else if !p.lit {
                        "Booting..."
                    } else if ui.show_info {
                        "Bridge & Update"
                    } else {
                        ""
                    }
                }
            };
            if !st.is_empty() {
                let sc = if p.halted {
                    th.status_low
                } else if is_dark(th) {
                    th.status_dim
                } else {
                    th.bar_fg
                };
                self.text(lx, 1, st, sc);
            }
        }

        if ui.battery >= 0 {
            let bat_x = 320 - 2 - 16;
            let low = !ui.charging && ui.battery <= 15;
            let bat_tone = if low && is_dark(th) {
                th.status_low
            } else {
                th.bar_fg
            };
            let clamped = ui.battery.clamp(0, 100);
            let pct_buf = format!("{clamped}%");
            let pw = text_width(&pct_buf);
            self.text(bat_x - 2 - pw, 1, &pct_buf, bat_tone);
            self.blit_alpha(bat_x, 2, 16, 9, &CZ_ICON_BATTERY, th.bar_fg);
            let fill_w = (10 * clamped + 50) / 100;
            if fill_w > 0 {
                self.rect(bat_x + 2, 4, fill_w, 5, bat_tone);
            }
            if ui.charging {
                for dy in 0..9 {
                    for dx in 0..16 {
                        match CZ_ICON_CHARGING[dy * 16 + dx] {
                            1 => self.put_px(bat_x + dx as i32, 2 + dy as i32, th.bar_bg),
                            2 => self.put_px(bat_x + dx as i32, 2 + dy as i32, th.bar_fg),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_side_pill(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        tag: &str,
        active: bool,
        highlight: bool,
        active_col: u32,
        th: &CzTheme,
    ) {
        let dark = is_dark(th);
        let fill = if active {
            if dark {
                th.pill
            } else {
                th.sel_bg
            }
        } else {
            th.disabled_bg
        };
        let edge = if active {
            if dark {
                active_col
            } else {
                th.black
            }
        } else {
            th.divider
        };
        let ink = if active {
            if dark {
                if highlight {
                    active_col
                } else {
                    th.black
                }
            } else {
                th.black
            }
        } else {
            th.disabled_fg
        };
        self.chamfer_frame(x, y, w, h, 3, true, fill, edge, false);
        let tw = text_width(tag);
        self.text(x + (w - tw) / 2, y + 3, tag, ink);
        let bar_c = if active { active_col } else { th.divider };
        self.rect(x + 5, y + h - 6, w - 10, 2, bar_c);
    }

    fn draw_side_rails(&mut self, p: &PanelState, ui: &CzUiState<'_>, th: &CzTheme) {
        let dark = is_dark(th);

        self.chamfer_frame(3, 20, 24, 30, 3, true, th.disabled_bg, th.divider, false);
        let lw = text_width("LED");
        self.text(
            3 + (24 - lw) / 2,
            23,
            "LED",
            if p.led != 0 { th.black } else { th.disabled_fg },
        );
        let led_rgb = if p.led != 0 {
            p.led
        } else if dark {
            0x131d30
        } else {
            th.divider
        };
        let led_ring = if p.led != 0 {
            if dark {
                th.black
            } else {
                0x000000
            }
        } else {
            th.divider
        };
        self.chamfer_frame(8, 38, 14, 8, 2, true, led_rgb, led_ring, false);
        if p.led != 0 {
            self.rect(10, 40, 2, 2, 0xffffff);
        }

        let vib_on = p.vibro && !ui.paused;
        self.draw_side_pill(
            3,
            54,
            24,
            30,
            "VIB",
            vib_on,
            true,
            if dark { th.warn_yellow } else { th.black },
            th,
        );

        let (sub_on, sub_hi, sub_c) = cap_pill(ui.cap_state, th);
        self.draw_side_pill(
            3,
            88,
            24,
            30,
            "SUB",
            sub_on,
            sub_hi,
            if dark { sub_c } else { th.black },
            th,
        );
        let (nfc_on, nfc_hi, nfc_c) = nfc_pill(ui.nfc_state, th);
        self.draw_side_pill(
            3,
            121,
            24,
            29,
            "NFC",
            nfc_on,
            nfc_hi,
            if dark { nfc_c } else { th.black },
            th,
        );

        let bs = if ui.ble_state.is_empty() {
            "OFF"
        } else {
            ui.ble_state
        };
        let ble_pin = bs.starts_with("PIN ");
        let ble_conn = bs == "BLE ON" || ble_pin;
        let ble_adv = !ble_conn && bs != "OFF";
        let ble_col = if !dark {
            th.black
        } else if ble_pin {
            th.warn_yellow
        } else if ble_conn {
            th.ok_green
        } else {
            th.accent
        };
        self.draw_side_pill(
            293,
            20,
            24,
            30,
            "BLE",
            ble_conn || ble_adv,
            ble_conn,
            ble_col,
            th,
        );

        let ir_ready = !ui.ir_tx_node.is_empty() || !ui.ir_rx_node.is_empty();
        let ir_col = if !dark {
            th.black
        } else if ui.ir_active {
            th.warn_yellow
        } else {
            th.accent
        };
        self.draw_side_pill(
            293,
            54,
            24,
            30,
            "IR",
            ui.ir_active || ir_ready,
            ui.ir_active,
            ir_col,
            th,
        );

        let is_hid = p.usb_dev.contains("HID") || p.usb_dev == "usbip";
        let usb_col = if !dark {
            th.black
        } else if is_hid {
            th.ok_green
        } else {
            th.accent
        };
        self.draw_side_pill(
            293,
            88,
            24,
            30,
            if is_hid { "HID" } else { "USB" },
            p.usb_attached,
            is_hid,
            usb_col,
            th,
        );

        let spk_playing =
            !ui.muted && !ui.paused && p.speaker_duty_ppm > 0 && p.speaker_freq_mhz >= 20_000;
        let spk_tag = if ui.muted { "MUT" } else { "SPK" };
        let spk_col = if !dark {
            th.black
        } else if ui.muted {
            th.status_low
        } else if spk_playing {
            th.warn_yellow
        } else {
            th.accent
        };
        self.draw_side_pill(
            293,
            121,
            24,
            29,
            spk_tag,
            spk_playing || ui.muted,
            spk_playing,
            spk_col,
            th,
        );
    }

    fn draw_setup_or_progress_modal(&mut self, card: &SetupCard<'_>, th: &CzTheme) {
        let dark = is_dark(th);
        self.scrim_band(13, 155, th.overlay, 210);
        let (mx, my, mw, mh) = (16, 26, 288, 116);
        self.chamfer_frame(mx, my, mw, mh, 4, true, th.white, th.sel_edge, true);
        self.rect(mx + 3, my + 1, mw - 6, 1, th.header_bg);
        self.rect(mx + 2, my + 2, mw - 4, 1, th.header_bg);
        self.rect(mx + 1, my + 3, mw - 2, 13, th.header_bg);
        self.rect(mx + 1, my + 16, mw - 2, 1, th.rule_light);

        match card {
            SetupCard::None => {}
            SetupCard::PromptInstall {
                status_line,
                sub_line,
                can_install,
            } => {
                self.text(
                    mx + 8,
                    my + 3,
                    "Flipper Zero Unleashed  -  Extra Setup",
                    th.bar_fg,
                );
                self.text(
                    mx + 10,
                    my + 24,
                    "No firmware installed in local profile.",
                    th.status_dim,
                );
                self.text(
                    mx + 10,
                    my + 40,
                    status_line,
                    if dark { th.accent } else { th.black },
                );
                self.text(mx + 10, my + 55, sub_line, th.black);

                let cta = if *can_install {
                    "Ready to download & install"
                } else {
                    "Check network connection to continue"
                };
                let cw = text_width(cta);
                self.chamfer_frame(
                    mx + 10,
                    my + 78,
                    mw - 20,
                    24,
                    3,
                    true,
                    if *can_install {
                        th.sel_bg
                    } else {
                        th.disabled_bg
                    },
                    if *can_install {
                        th.sel_edge
                    } else {
                        th.divider
                    },
                    false,
                );
                self.text(mx + (mw - cw) / 2, my + 84, cta, th.black);
            }
            SetupCard::Progress {
                header,
                title,
                detail,
                percent,
                clean_wipe,
            } => {
                self.text(mx + 8, my + 3, header, th.bar_fg);
                self.text(mx + 10, my + 24, title, th.black);
                self.text(mx + 10, my + 39, detail, th.status_dim);

                // Chamfered progress bar
                let bx = mx + 12;
                let by = my + 62;
                let bw = mw - 24;
                let bh = 18;
                self.chamfer_frame(bx, by, bw, bh, 3, true, th.disabled_bg, th.divider, false);
                let clamped = (*percent).min(100) as i32;
                let fill_w = ((bw - 6) * clamped) / 100;
                if fill_w > 0 {
                    let bar_c = if dark { th.press_bg } else { th.black };
                    self.rect(bx + 3, by + 3, fill_w, bh - 6, bar_c);
                }
                let pct_txt = format!("{clamped}%");
                let pw = text_width(&pct_txt);
                self.text(
                    bx + (bw - pw) / 2,
                    by + 3,
                    &pct_txt,
                    if clamped > 52 { th.press_fg } else { th.black },
                );

                let note = if *clean_wipe {
                    "Clean factory reset: formatting fresh STM32 flash & FAT32 SD"
                } else {
                    "User SD files & BLE bonds are preserved automatically"
                };
                let nw = text_width(note);
                self.text(mx + (mw - nw) / 2, my + 91, note, th.status_dim);
            }
        }
    }

    /// The Cap's fault that stops every key, over the lower part of the LCD: it
    /// comes up by itself, as no key can ask for it.
    fn draw_bus_notice(&mut self, fault: &str, th: &CzTheme) {
        self.chamfer_frame(31, 97, 258, 53, 3, true, th.white, th.status_low, false);
        let warn = if is_dark(th) { th.status_low } else { th.black };
        let title = format!("{fault}: keys do not work");
        for (i, line) in std::iter::once(title.as_str())
            .chain(BUS_NOTICE)
            .enumerate()
        {
            let col = if i == 0 { warn } else { th.black };
            self.text(38, 100 + 12 * i as i32, line, col);
        }
    }

    fn draw_info_modal(&mut self, p: &PanelState, ui: &CzUiState<'_>, th: &CzTheme) {
        let dark = is_dark(th);
        self.scrim_band(13, 155, th.overlay, 204);

        let (mx, my, mw, mh) = (12, 16, 296, 136);
        self.chamfer_frame(mx, my, mw, mh, 4, true, th.white, th.sel_edge, true);

        self.rect(mx + 3, my + 1, mw - 6, 1, th.header_bg);
        self.rect(mx + 2, my + 2, mw - 4, 1, th.header_bg);
        self.rect(mx + 1, my + 3, mw - 2, 13, th.header_bg);
        self.rect(mx + 1, my + 16, mw - 2, 1, th.rule_light);

        let hdr = format!("Flipper Zero Unleashed  ({})", ui.fw_badge);
        self.text(mx + 7, my + 3, &hdr, th.bar_fg);

        let k_col = if dark { th.accent } else { th.status_dim };
        let v_col = th.black;
        let lx = mx + 8;
        let vx = mx + 72;
        let mut ry = my + 19;

        // Row 1: Installed Firmware + GitHub status
        let fw_line = if ui.update_hint.is_empty() {
            ui.fw_full.to_string()
        } else {
            format!("{}  -  {}", ui.fw_full, ui.update_hint)
        };
        let fw_val_col = if ui.can_trigger_upgrade && dark {
            th.ok_green
        } else {
            v_col
        };
        self.text(lx, ry, "Firmware", k_col);
        self.text(vx, ry, &fw_line, fw_val_col);
        ry += 13;

        let bs = if ui.ble_state.is_empty() {
            "OFF"
        } else {
            ui.ble_state
        };
        let ble_desc = if bs.starts_with("PIN ") {
            bs
        } else if bs == "BLE ON" {
            "Connected"
        } else if bs != "OFF" {
            "Advertising"
        } else {
            "Off"
        };
        self.text(lx, ry, "Bluetooth", k_col);
        self.text(vx, ry, ble_desc, v_col);
        ry += 12;

        let tx_short = ui
            .ir_tx_node
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("none");
        let rx_short = ui
            .ir_rx_node
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("none");
        let ir_desc = format!("TX: {tx_short}   /   RX: {rx_short}");
        self.text(lx, ry, "Infrared", k_col);
        self.text(vx, ry, &ir_desc, v_col);
        ry += 12;

        let aud_desc = if ui.muted {
            "Muted"
        } else if p.speaker_duty_ppm > 0 && p.speaker_freq_mhz >= 20_000 {
            "ES8389 active (48 kHz)"
        } else {
            "ES8389 idle"
        };
        self.text(lx, ry, "Audio", k_col);
        self.text(vx, ry, aud_desc, v_col);
        ry += 12;

        let is_hid = p.usb_dev.contains("HID") || p.usb_dev == "usbip";
        let usb_desc = if !p.usb_attached {
            "Detached"
        } else if is_hid {
            "HID Keyboard (/dev/hidg0)"
        } else {
            "CDC Serial (/dev/ttyGS0)"
        };
        self.text(lx, ry, "USB Port", k_col);
        self.text(vx, ry, usb_desc, v_col);
        ry += 12;

        self.text(lx, ry, "Sub-GHz", k_col);
        self.text(vx, ry, &cap_state_desc(ui.cap_state), v_col);
        ry += 12;
        self.text(lx, ry, "NFC", k_col);
        self.text(vx, ry, nfc_state_desc(ui.nfc_state), v_col);
        ry += 13;

        self.rect(mx + 6, ry, mw - 12, 1, th.rule_light);
        ry += 4;

        match ui.info_confirm {
            InfoConfirm::None => {
                let src_line = "Source: DarkFlippers/unleashed-firmware (Extra)";
                self.text(lx, ry + 4, src_line, th.status_dim);
            }
            InfoConfirm::ReinstallKeepData => {
                self.rect(mx + 6, ry - 2, mw - 12, 24, th.sel_bg);
                self.text(
                    lx,
                    ry - 1,
                    "Reinstall latest Unleashed Extra release?",
                    if dark { th.accent } else { th.black },
                );
                self.text(
                    lx,
                    ry + 10,
                    "Keeps user SD card files and Bluetooth bonds.",
                    th.black,
                );
            }
            InfoConfirm::FactoryReset => {
                self.rect(mx + 6, ry - 2, mw - 12, 24, th.sel_bg);
                self.text(
                    lx,
                    ry - 1,
                    "Factory reset and clean-reinstall?",
                    if dark { th.warn_yellow } else { th.black },
                );
                self.text(
                    lx,
                    ry + 10,
                    "Wipes all SD files, settings, and Bluetooth bonds.",
                    th.black,
                );
            }
            InfoConfirm::Uninstall => {
                self.rect(mx + 6, ry - 2, mw - 12, 24, th.sel_bg);
                self.text(
                    lx,
                    ry - 1,
                    "Uninstall Unleashed firmware (~257 MiB)?",
                    if dark { th.status_low } else { th.black },
                );
                self.text(
                    lx,
                    ry + 10,
                    "Removes firmware and SD card images from disk.",
                    th.black,
                );
            }
        }
    }

    fn draw_pause_modal(&mut self, halted: bool, th: &CzTheme) {
        self.scrim_band(13, 155, th.overlay, 196);
        let (mx, my, mw, mh) = (44, 56, 232, 52);
        self.chamfer_frame(
            mx,
            my,
            mw,
            mh,
            4,
            true,
            th.white,
            if halted { th.status_low } else { th.sel_edge },
            true,
        );
        self.rect(mx + 3, my + 1, mw - 6, 1, th.header_bg);
        self.rect(mx + 2, my + 2, mw - 4, 1, th.header_bg);
        self.rect(mx + 1, my + 3, mw - 2, 13, th.header_bg);
        self.rect(mx + 1, my + 16, mw - 2, 1, th.rule_light);

        let hdr = if halted {
            "Firmware Halted"
        } else {
            "Emulator Paused"
        };
        let hw = text_width(hdr);
        self.text(mx + (mw - hw) / 2, my + 3, hdr, th.bar_fg);

        let sub1 = if halted {
            "Open Recover to reinstall, reset, or uninstall"
        } else {
            "Virtual STM32WB55 suspended"
        };
        let sw1 = text_width(sub1);
        self.text(mx + (mw - sw1) / 2, my + 26, sub1, th.black);
    }

    pub fn draw_cyberdeck(&mut self, p: &PanelState, ui: &CzUiState<'_>) {
        let th = CZ_THEMES
            .get(ui.os_theme)
            .unwrap_or(&CZ_THEMES[CZ_THEME_KALI_DARK]);

        self.rect(0, 13, 320, 157, th.white);
        self.draw_status_bar(p, ui, th);
        self.draw_side_rails(p, ui, th);

        let bezel_edge = if is_dark(th) { th.divider } else { th.black };
        self.chamfer_frame(
            30,
            19,
            260,
            132,
            3,
            true,
            if is_dark(th) { th.overlay } else { 0x000000 },
            bezel_edge,
            true,
        );

        if p.lit {
            let (paper, ink) = lcd_colors(ui.lcd_mode, p.light);
            let paper_argb = (paper & 0x00ff_ffff) | 0xff00_0000;
            let ink_argb = (ink & 0x00ff_ffff) | 0xff00_0000;
            // a 1 px ring of paper inside the bezel: ink on the LCD's edge
            // would otherwise touch the bezel's dark fill (its chamfered
            // corner pixels are kept)
            self.rect(32, 20, 256, 1, paper);
            self.rect(32, 149, 256, 1, paper);
            self.rect(31, 21, 1, 128, paper);
            self.rect(288, 21, 1, 128, paper);
            for y in 0..64usize {
                let r0 = 21 + 2 * y;
                let r1 = r0 + 1;
                for x in 0..128usize {
                    let black = (p.lcd[y * 16 + x / 8] & (128u8 >> (x % 8))) != 0;
                    let c = if black { ink_argb } else { paper_argb };
                    let c0 = 32 + 2 * x;
                    self.pixels[r0 * PANEL_W + c0] = c;
                    self.pixels[r0 * PANEL_W + c0 + 1] = c;
                    self.pixels[r1 * PANEL_W + c0] = c;
                    self.pixels[r1 * PANEL_W + c0 + 1] = c;
                }
            }
        } else {
            self.rect(32, 21, 256, 128, th.disabled_bg);
            let boot_msg = format!("Starting Flipper Zero Unleashed {}...", ui.fw_badge);
            let bw = text_width(&boot_msg);
            self.text(32 + (256 - bw) / 2, 78, &boot_msg, th.black);
        }

        let faulted = p.halted || ui.guest_fault;
        match &ui.setup_card {
            SetupCard::None => {
                if ui.show_info {
                    self.draw_info_modal(p, ui, th);
                } else {
                    if ui.paused || faulted {
                        self.draw_pause_modal(faulted, th);
                    }
                    if let Some(fault) = bus_fault(ui.cap_state).or(bus_fault(ui.nfc_state)) {
                        self.draw_bus_notice(fault, th);
                    }
                }
            }
            card => {
                self.draw_setup_or_progress_modal(card, th);
            }
        }

        let lcd_lbl = match ui.lcd_mode {
            CZ_LCD_KALI => "LCD:Kali",
            CZ_LCD_MONO => "LCD:Mono",
            CZ_LCD_MOCHA => "LCD:Mocha",
            _ => "LCD:OG",
        };
        let btns: [&str; 5] = match &ui.setup_card {
            SetupCard::PromptInstall { can_install, .. } => [
                "Exit",
                if *can_install { "Install" } else { "Retry" },
                "",
                "",
                "",
            ],
            SetupCard::Progress { .. } => ["Cancel", "", "", "", ""],
            SetupCard::None => {
                if ui.show_info {
                    match ui.info_confirm {
                        InfoConfirm::None => [
                            "Exit",
                            if ui.can_trigger_upgrade {
                                "Update"
                            } else {
                                "Reinstall"
                            },
                            "Reset",
                            "Uninstall",
                            "Close",
                        ],
                        InfoConfirm::ReinstallKeepData => ["Cancel", "Confirm", "", "", "Cancel"],
                        InfoConfirm::FactoryReset => ["Cancel", "", "Confirm", "", "Cancel"],
                        InfoConfirm::Uninstall => ["Cancel", "", "", "Confirm", "Cancel"],
                    }
                } else {
                    [
                        "Exit",
                        lcd_lbl,
                        if faulted {
                            ""
                        } else if ui.paused {
                            "Resume"
                        } else {
                            "Pause"
                        },
                        if ui.muted { "Unmute" } else { "Mute" },
                        if faulted { "Recover" } else { "Info" },
                    ]
                }
            }
        };
        for (i, label) in btns.iter().enumerate() {
            self.draw_soft_button(i, label, ui.pressed_slot == Some(i), th);
        }
    }

    pub fn save_bmp(&self, path: &Path) -> std::io::Result<()> {
        let mut f = File::create(path)?;
        let img_bytes = (PANEL_W * PANEL_H * 4) as u32;
        let file_size = 54 + img_bytes;
        let mut hdr = [0u8; 54];
        hdr[0] = b'B';
        hdr[1] = b'M';
        hdr[2..6].copy_from_slice(&file_size.to_le_bytes());
        hdr[10..14].copy_from_slice(&54u32.to_le_bytes());
        hdr[14..18].copy_from_slice(&40u32.to_le_bytes());
        hdr[18..22].copy_from_slice(&(PANEL_W as i32).to_le_bytes());
        hdr[22..26].copy_from_slice(&(-(PANEL_H as i32)).to_le_bytes());
        hdr[26..28].copy_from_slice(&1u16.to_le_bytes());
        hdr[28..30].copy_from_slice(&32u16.to_le_bytes());
        hdr[34..38].copy_from_slice(&img_bytes.to_le_bytes());
        f.write_all(&hdr)?;
        f.write_all(self.as_bytes())?;
        Ok(())
    }
}

#[inline]
pub fn blend_rgb(bg: u32, fg: u32, alpha: u8) -> u32 {
    if alpha == 0 {
        return bg & 0x00ff_ffff;
    }
    if alpha == 255 {
        return fg & 0x00ff_ffff;
    }
    let a = alpha as u32;
    let inv = 255 - a;
    let r = ((((fg >> 16) & 0xff) * a) + (((bg >> 16) & 0xff) * inv) + 127) / 255;
    let g = ((((fg >> 8) & 0xff) * a) + (((bg >> 8) & 0xff) * inv) + 127) / 255;
    let b = (((fg & 0xff) * a) + ((bg & 0xff) * inv) + 127) / 255;
    (r << 16) | (g << 8) | b
}

#[inline]
pub fn text_width(s: &str) -> i32 {
    if s.is_empty() {
        return 0;
    }
    let mut sum = 0i32;
    for b in s.bytes() {
        let idx = if (32..=126).contains(&b) {
            (b - 32) as usize
        } else {
            (b'?' - 32) as usize
        };
        sum += CZ_FONT_TITLE[idx].advance as i32;
    }
    (sum - 1).max(0)
}

/// Kali Dark and Catppuccin Mocha: light ink on a dark ground, with colour accents.
/// OG Flipper and Flipper Mono are two-tone.
fn is_dark(th: &CzTheme) -> bool {
    let sum = |c: u32| ((c >> 16) & 0xff) + ((c >> 8) & 0xff) + (c & 0xff);
    sum(th.white) < sum(th.black)
}

#[inline]
pub fn lcd_colors(lcd_mode: usize, light: u32) -> (u32, u32) {
    let l = light.min(255);
    if lcd_mode == CZ_LCD_KALI {
        let bg_r = 38 + (l * 18) / 255;
        let bg_g = 138 + (l * 50) / 255;
        let bg_b = 194 + (l * 61) / 255;
        ((bg_r << 16) | (bg_g << 8) | bg_b, 0x080c16)
    } else if lcd_mode == CZ_LCD_MONO {
        let v_r = 182 + (l * 44) / 255;
        let v_g = 196 + (l * 42) / 255;
        let v_b = 192 + (l * 42) / 255;
        ((v_r << 16) | (v_g << 8) | v_b, 0x181811)
    } else if lcd_mode == CZ_LCD_MOCHA {
        // Catppuccin Mocha: Base ink on a Mauve (#cba6f7) backlight at full light.
        let m_r = 152 + (l * 51) / 255;
        let m_g = 124 + (l * 42) / 255;
        let m_b = 185 + (l * 62) / 255;
        ((m_r << 16) | (m_g << 8) | m_b, 0x1e1e2e)
    } else {
        let r = 198 + (l * 57) / 255;
        let g = 102 + (l * 28) / 255;
        let b = if l > 220 { 0 } else { 12 - (l * 12) / 220 };
        ((r << 16) | (g << 8) | b, 0x181811)
    }
}

const BUS_NOTICE: [&str; 3] = [
    "Power off with the switch. Do not pull the Cap.",
    "Then check the Cap's Grove port and seating.",
    "Web KVM or SSH can still close the app.",
];

/// The keyboard's bus is blocked (`cap.status`, `nfc.status`), and by which line.
fn bus_fault(st: &str) -> Option<&'static str> {
    match st {
        "SCL" => Some("i2c-1 SCL stuck / timeout"),
        "SDA" => Some("i2c-1 SDA held low"),
        _ => None,
    }
}

/// The libnfc bridge or `cz-cap` works with the Cap.
const HELD: &str = "Another app uses the Cap: close it";

/// The Info modal's Sub-GHz line, from the Cap bridge's `cap.status`.
pub fn cap_state_desc(st: &str) -> String {
    match st {
        "SCL" | "SDA" => bus_fault(st).unwrap_or_default().to_string(),
        "" => "Not connected".to_string(),
        "IDLE" => "CC1101 idle".to_string(),
        "PAUSED" => "CC1101 asleep while paused".to_string(),
        "USB" => "No power: USB-C is in device mode".to_string(),
        "NONE" => "None: power off before attaching a Cap".to_string(),
        "BUSY" => "GDO0 (GPIO15) busy: Cap UART on?".to_string(),
        "HELD" => HELD.to_string(),
        "ERR" => "CC1101 did not enter RX/TX".to_string(),
        s => {
            if let Some(mhz) = s.strip_prefix("RX ") {
                format!("Receiving  {mhz} MHz (CC1101)")
            } else if let Some(mhz) = s.strip_prefix("TX ") {
                format!("Transmitting  {mhz} MHz (CC1101)")
            } else {
                s.to_string()
            }
        }
    }
}

/// The Info modal's NFC line, from the Cap bridge's `nfc.status`.
pub fn nfc_state_desc(st: &str) -> &str {
    match st {
        "SCL" | "SDA" => bus_fault(st).unwrap_or_default(),
        "" => "Not connected",
        "IDLE" => "ST25R3916 idle",
        "PAUSED" => "ST25R3916 off while paused",
        "USB" => "No power: USB-C is in device mode",
        "NONE" => "No ST25R3916 answers",
        "HELD" => HELD,
        "FIELD" => "Reading: field on, no card yet",
        "FIELD?" => "No field: another reader nearby?",
        "CARD" => "Reading a card (ST25R3916)",
        "LISTEN" => "Emulating a card, no reader yet",
        "READER" => "Emulating a card to a reader",
        s => s,
    }
}

/// The SUB pill (`cap.status`): (lit, highlighted, its colour). Grey when
/// no Cap answers or it has no power; lit while the CC1101 is there;
/// green receiving, yellow transmitting, red when it fails.
pub fn cap_pill(st: &str, th: &CzTheme) -> (bool, bool, u32) {
    match st {
        "" | "NONE" | "USB" => (false, false, th.accent),
        "BUSY" | "HELD" | "ERR" | "SCL" | "SDA" => (true, true, th.status_low),
        s if s.starts_with("RX ") => (true, true, th.ok_green),
        s if s.starts_with("TX ") => (true, true, th.warn_yellow),
        _ => (true, false, th.accent),
    }
}

/// The NFC pill (`nfc.status`): grey without the chip; lit while it is
/// there; yellow with the field on, green with a card read or a reader
/// talking to the emulated card, highlighted while emulating.
pub fn nfc_pill(st: &str, th: &CzTheme) -> (bool, bool, u32) {
    match st {
        "" | "NONE" | "USB" => (false, false, th.accent),
        "HELD" | "SCL" | "SDA" => (true, true, th.status_low),
        "FIELD" => (true, true, th.warn_yellow),
        "CARD" | "READER" => (true, true, th.ok_green),
        "LISTEN" => (true, true, th.accent),
        _ => (true, false, th.accent),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui_for(theme: usize, lcd_mode: usize) -> CzUiState<'static> {
        CzUiState {
            fw_badge: "097e",
            fw_full: "unlshd-097e",
            update_hint: "",
            can_trigger_upgrade: false,
            info_confirm: InfoConfirm::None,
            guest_fault: false,
            setup_card: SetupCard::None,
            paused: false,
            muted: false,
            ir_active: false,
            show_info: false,
            lcd_mode,
            os_theme: theme,
            pressed_slot: None,
            battery: -1,
            charging: false,
            wifi_connected: false,
            wifi_quality: 0,
            ethernet: 0,
            ble_state: "OFF",
            cap_state: "",
            nfc_state: "",
            ir_tx_node: "",
            ir_rx_node: "",
        }
    }

    #[test]
    fn lcd_has_a_paper_ring_inside_the_bezel() {
        let p = PanelState {
            lit: true,
            light: 255,
            lcd: [0xff; 1024], // all ink, its edges included
            ..Default::default()
        };
        let mut fb = Framebuffer::default();
        for th in 0..CZ_THEMES.len() {
            for lm in 0..CZ_LCD_MODES {
                fb.draw_cyberdeck(&p, &ui_for(th, lm));
                let (paper, ink) = lcd_colors(lm, 255);
                let px = |x, y| fb.get(x, y) & 0x00ff_ffff;
                for (x, y) in [
                    (31, 21),
                    (31, 148),
                    (288, 21),
                    (288, 148),
                    (32, 20),
                    (287, 20),
                    (32, 149),
                    (287, 149),
                    (160, 20),
                    (31, 85),
                ] {
                    assert_eq!(px(x, y), paper, "ring at ({x},{y})");
                }
                for (x, y) in [(32, 21), (287, 148)] {
                    assert_eq!(px(x, y), ink, "LCD at ({x},{y})");
                }
                // the bezel's chamfered corners are kept
                for (x, y) in [(31, 20), (288, 20), (31, 149), (288, 149)] {
                    assert_ne!(px(x, y), paper, "corner at ({x},{y})");
                }
            }
        }
    }

    #[test]
    fn side_pills_follow_cap_and_nfc_status() {
        let p = PanelState::default();
        let th = &CZ_THEMES[CZ_THEME_KALI_DARK];
        let cases = [
            ("", "", th.divider, th.divider),
            ("NONE", "USB", th.divider, th.divider),
            ("IDLE", "IDLE", th.accent, th.accent),
            ("RX 433.92", "CARD", th.ok_green, th.ok_green),
            ("TX 433.92", "FIELD", th.warn_yellow, th.warn_yellow),
            ("ERR", "READER", th.status_low, th.ok_green),
            ("SCL", "SDA", th.status_low, th.status_low),
        ];
        let mut fb = Framebuffer::default();
        for (cap, nfc, sub_bar, nfc_bar) in cases {
            let ui = CzUiState {
                fw_badge: "097e",
                fw_full: "unlshd-097e",
                update_hint: "",
                can_trigger_upgrade: false,
                info_confirm: InfoConfirm::None,
                guest_fault: false,
                setup_card: SetupCard::None,
                paused: false,
                muted: false,
                ir_active: false,
                show_info: false,
                lcd_mode: CZ_LCD_KALI,
                os_theme: CZ_THEME_KALI_DARK,
                pressed_slot: None,
                battery: -1,
                charging: false,
                wifi_connected: false,
                wifi_quality: 0,
                ethernet: 0,
                ble_state: "OFF",
                cap_state: cap,
                nfc_state: nfc,
                ir_tx_node: "",
                ir_rx_node: "",
            };
            fb.draw_cyberdeck(&p, &ui);
            // each pill's bar: 6 px above its bottom edge
            assert_eq!(
                fb.get(15, 88 + 30 - 6) & 0x00ff_ffff,
                sub_bar,
                "SUB for {cap:?}"
            );
            assert_eq!(
                fb.get(15, 121 + 29 - 6) & 0x00ff_ffff,
                nfc_bar,
                "NFC for {nfc:?}"
            );
        }
        // the frame of the notice, which comes up by itself, and its text
        assert_eq!(fb.get(160, 97) & 0x00ff_ffff, th.status_low);
        for fault in ["SCL", "SDA"].map(|st| bus_fault(st).unwrap()) {
            assert!(text_width(&format!("{fault}: keys do not work")) <= 244);
        }
        assert!(BUS_NOTICE.iter().all(|line| text_width(line) <= 244));
        for st in ["NONE", "SCL", "SDA", "USB", "HELD"] {
            assert!(text_width(&cap_state_desc(st)) <= 220, "{st}");
        }
        if let Some(dir) = std::env::var_os("CZ_SHOT_DIR") {
            fb.save_bmp(&Path::new(&dir).join("unleashed_bus_fault.bmp"))
                .unwrap();
        }
        assert_eq!(nfc_state_desc("LISTEN"), "Emulating a card, no reader yet");
        assert_eq!(
            cap_state_desc("RX 433.92"),
            "Receiving  433.92 MHz (CC1101)"
        );
    }
}
