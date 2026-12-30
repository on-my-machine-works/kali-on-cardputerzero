//! Companion 1.9" LCD HUD and `/dev/uinput` keyboard + 60 Hz trackpad bridge
//! for `Kali Desktop` (`Sway` on HDMI / headless VNC).

use flipper_ui::ui::DetailRow;

// The rows of a detail page, built as `mod detail` builds its own.
fn row(label: &str, value: &str) -> DetailRow {
    DetailRow { kind: 0, label: label.into(), value: value.into(), percent: 0, dim: false }
}

fn dim(label: &str, value: &str) -> DetailRow {
    DetailRow { dim: true, ..row(label, value) }
}

fn divider() -> DetailRow {
    DetailRow { kind: 1, ..row("", "") }
}

fn gauge(label: &str, percent: i32) -> DetailRow {
    DetailRow { kind: 2, percent: percent.clamp(0, 100), ..row(label, "") }
}

/// Passive HDMI companion. The handheld keeps its usual idle keys and lock.
pub fn hdmi_info(
    snap: &flipper_ui::desktop::DesktopSnap,
    posture: flipper_ui::leds::cz::Posture,
) -> flipper_ui::ui::HdmiInfo {
    use flipper_ui::leds::cz::Posture;
    let zram = snap.zram_used_mb.saturating_mul(100).checked_div(snap.zram_total_mb).unwrap_or(0);
    // Empty until Sway first answers.
    let output = if snap.output_label.is_empty() { "HDMI" } else { &snap.output_label };
    flipper_ui::ui::HdmiInfo {
        shown: true,
        output: if snap.vnc == "off" { output.into() } else { format!("{output}+VNC").into() },
        workspace: snap.workspace.max(1).to_string().into(),
        cpu: snap.cpu_pct.clamp(0, 100),
        ram: snap.ram_pct.clamp(0, 100),
        zram: zram.min(100) as i32,
        posture: match posture {
            Posture::Off => "".into(),
            on => on.label().into(),
        },
    }
}

/// Live Kali Sway Desktop overview (`Kali Desktop -> Desktop info`).
pub fn desktop_info_rows(snap: &flipper_ui::desktop::DesktopSnap) -> Vec<DetailRow> {
    let state_str = if snap.active {
        if snap.output_label.is_empty() {
            "Active".to_string()
        } else {
            format!("Active ({})", snap.output_label)
        }
    } else {
        "Stopped".to_string()
    };
    let out_str = if snap.active && !snap.output_mode.is_empty() {
        snap.output_mode.clone()
    } else if snap.active && !snap.output_label.is_empty() {
        snap.output_label.clone()
    } else {
        "--".to_string()
    };
    let focus_str = if !snap.active {
        "--".to_string()
    } else if snap.focused_title.is_empty() {
        format!("Empty ({} win)", snap.window_count)
    } else {
        snap.focused_title.clone()
    };
    let vnc_addr = match snap.vnc {
        "usb" => "10.55.0.1:5900".to_string(),
        "lan" => {
            if snap.primary_ip.is_empty() {
                "0.0.0.0:5900".to_string()
            } else {
                format!("{}:5900", snap.primary_ip)
            }
        }
        _ => "OFF".to_string(),
    };
    let vnc_creds = if snap.vnc == "off" { "Enable in menu" } else { "VNC Password menu" };
    let audio_str = if snap.audio_hdmi { "HDMI Audio" } else { "Speaker / 3.5mm" };
    let mem_detail = if snap.zram_used_mb > 0 {
        format!("{}/{}M (+{}M zram)", snap.ram_used_mb, snap.ram_total_mb, snap.zram_used_mb)
    } else {
        format!("{}/{}M", snap.ram_used_mb, snap.ram_total_mb)
    };

    vec![
        row("State", &state_str),
        row("Display", &out_str),
        row("Workspaces", &snap.workspace_strip()),
        row("Focused", &focus_str),
        divider(),
        row("Remote VNC", &vnc_addr),
        dim("VNC Login", vnc_creds),
        row("Audio Out", audio_str),
        divider(),
        gauge("CPU", snap.cpu_pct),
        gauge("RAM", snap.ram_pct),
        dim("Memory", &mem_detail),
    ]
}

/// Build the 10-row `Input (Kbd + Mouse)` Companion HUD for the 1.9" LCD.
pub fn desktop_input_hud_rows(
    snap: &flipper_ui::desktop::DesktopSnap,
    trackpad: bool,
    drag_lock: bool,
    mods: (bool, bool, bool),
) -> Vec<flipper_ui::ui::DetailRow> {
    desktop_input_hud_rows_in(snap, trackpad, drag_lock, mods, flipper_ui::status::temp_unit())
}

fn desktop_input_hud_rows_in(
    snap: &flipper_ui::desktop::DesktopSnap,
    trackpad: bool,
    drag_lock: bool,
    mods: (bool, bool, bool),
    temp_unit: flipper_ui::status::TempUnit,
) -> Vec<flipper_ui::ui::DetailRow> {
    let mk_row = |label: &str, value: &str, dim: bool| DetailRow {
        kind: 0,
        label: label.into(),
        value: value.into(),
        percent: 0,
        dim,
    };
    let mk_text = |line: &str, dim: bool| DetailRow {
        kind: 3,
        label: line.into(),
        value: "".into(),
        percent: 0,
        dim,
    };
    let mk_div =
        || DetailRow { kind: 1, label: "".into(), value: "".into(), percent: 0, dim: false };

    let mut mode_str = if !trackpad {
        String::from("KBD")
    } else if drag_lock {
        String::from("MOUSE DRAG")
    } else {
        String::from("MOUSE")
    };
    if mods.0 {
        mode_str.push_str(" [SHF]");
    }
    if mods.1 {
        mode_str.push_str(" [ALT]");
    }
    if mods.2 {
        mode_str.push_str(" [CTL]");
    }

    let ws_str = if snap.active { snap.workspace_strip() } else { String::from("Starting..") };

    let focus_str = if !snap.active {
        String::from("Launching Sway..")
    } else if snap.focused_title.is_empty() {
        format!("Empty (WS {})", snap.workspace)
    } else {
        snap.focused_title.clone()
    };

    let vitals_left = match snap.cpu_temp_c {
        Some(c) => format!(
            "{}% {}{} | {}/{}M",
            snap.cpu_pct,
            temp_unit.whole(c),
            temp_unit.label(),
            snap.ram_used_mb,
            snap.ram_total_mb
        ),
        None => format!("{}% | {}/{}M", snap.cpu_pct, snap.ram_used_mb, snap.ram_total_mb),
    };
    let net_str = if !snap.primary_ip.is_empty() {
        snap.primary_ip.clone()
    } else if snap.net_line.is_empty() {
        "--".to_string()
    } else {
        snap.net_line.clone()
    };

    let mut rows = vec![
        DetailRow { kind: 5, label: mode_str.into(), value: ws_str.into(), percent: 0, dim: false },
        mk_row("Focus", &focus_str, false),
        DetailRow {
            kind: 2,
            label: "CPU".into(),
            value: "".into(),
            percent: snap.cpu_pct,
            dim: false,
        },
        DetailRow {
            kind: 2,
            label: "RAM".into(),
            value: "".into(),
            percent: snap.ram_pct,
            dim: false,
        },
        mk_row(&vitals_left, &net_str, true),
        mk_div(),
    ];

    if trackpad {
        rows.push(mk_row("F / Z X C", "Move Cursor", false));
        rows.push(mk_row("Enter / Bksp", "Left / Right Click", false));
        rows.push(mk_row("Tab", "Drag Lock", false));
        rows.push(mk_row("W / S", "Scroll Up / Down", false));
        rows.push(mk_row("Alt + 1-5", "Switch Workspace", false));
        rows.push(mk_text("Ctrl+Alt: Kbd | Fn+H: Help | Hold ESC", true));
    } else if snap.window_count == 0 {
        rows.push(mk_row("Alt + Enter", "Open Terminal", false));
        rows.push(mk_row("Alt + Space", "App Launcher", false));
        rows.push(mk_row("Alt + W", "Web Browser", false));
        rows.push(mk_row("Alt + 1-5", "Switch Workspace", false));
        rows.push(mk_row("Fn + H", "Tiling Guide", false));
        rows.push(mk_text("Ctrl+Alt: Mouse | Hold ESC: Exit", true));
    } else {
        rows.push(mk_row("Alt + Arrows", "Switch Focus", false));
        rows.push(mk_row("Alt + Shift + Arw", "Move Window", false));
        rows.push(mk_row("Alt + T / E", "Tabs / Split", false));
        rows.push(mk_row("Alt + Shift + F", "Fullscreen", false));
        rows.push(mk_row("Alt + Shift + Q", "Close Window", false));
        rows.push(mk_text("Ctrl+Alt: Mouse | Fn+H: Help | Hold ESC", true));
    }

    rows
}

/// Interactive `Kali Desktop` Keyboard + Trackpad input bridge on the 1.9" LCD.
#[cfg(feature = "device")]
#[allow(clippy::too_many_arguments)]
pub fn run_desktop_input(
    screen: &flipper_ui::ui::Root,
    window: &std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
    frame: &mut Vec<flipper_ui::pixel::Gray8>,
    sink: &mut Option<crate::cz::fb_handoff::PanelOut>,
    input: &mut Option<flipper_ui::evdev::EvdevSource>,
    desktop_hid: &mut Option<flipper_ui::uinput::DesktopHidInjector>,
    #[cfg(feature = "remote")] web: &mut Option<flipper_ui::remote::RemoteView>,
) -> Result<(), String> {
    use flipper_ui::ui::Screen;
    use flipper_ui::uinput::{BTN_LEFT, BTN_RIGHT};
    #[cfg(feature = "remote")]
    use flipper_ui::FrameSink;
    use flipper_ui::{Frame, PANEL_H, PANEL_W};
    use std::process::Command;
    use std::time::{Duration, Instant};

    // Sealed, the device's keyboard goes nowhere but the lock.
    if crate::cz::lock::sealed() {
        return Err(crate::cz::lock::SEALED_REFUSAL.into());
    }
    if desktop_hid.is_none() {
        *desktop_hid = flipper_ui::uinput::DesktopHidInjector::open()
            .map_err(|e| format!("uinput unavailable: {e}"))
            .ok();
    }
    let Some(hid) = desktop_hid.as_mut() else {
        return Err("Desktop /dev/uinput injector unavailable".into());
    };
    let Some(inp) = input.as_mut() else {
        return Err("Keypad input unavailable".into());
    };

    if !flipper_ui::desktop::socket_live() {
        if let Some(hotplug_bin) = flipper_ui::xdg::cz_bin("cz-hdmi-hotplug") {
            std::thread::spawn(move || {
                let _ = Command::new("sudo").arg("-n").arg(&hotplug_bin).arg("always").status();
            });
        }
    }

    inp.clear_queues();
    inp.set_raw_mode(true);
    hid.release_all();

    let mut trackpad = false;
    let mut drag_lock = false;
    let mut chord_latched = false;
    let mut esc_down_at: Option<Instant> = None;
    let mut dir_up = false;
    let mut dir_down = false;
    let mut dir_left = false;
    let mut dir_right = false;
    let mut move_ticks: u32 = 0;
    let mut last_move = Instant::now();
    let mut last_hud = Instant::now() - Duration::from_secs(5);
    let mut prev_mods = (false, false, false);
    let mut prev_sig: Vec<(i32, String, String, i32, bool)> = Vec::new();
    let mut force_redraw = true;

    screen.set_breadcrumb("".into());
    screen.set_detail_qr(slint::Image::default());
    screen.set_detail_asides(slint::ModelRc::new(slint::VecModel::from(
        Vec::<slint::SharedString>::new(),
    )));
    screen.set_detail_offset(0);
    screen.set_detail_at_start(false);
    screen.set_detail_at_end(false);
    screen.set_detail_buttons(crate::cz::menus::labels(&["", "", "", "", ""]));
    screen.set_screen(Screen::Detail);

    loop {
        if esc_down_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(650)) {
            break;
        }

        while let Some(ev) = inp.poll_raw_key() {
            let down = ev.value != 0;
            let is_edge = ev.value == 0 || ev.value == 1;

            if inp.ctrl_alt_held() {
                if !chord_latched && ev.value == 1 && matches!(ev.code, 29 | 97 | 56 | 100) {
                    chord_latched = true;
                    hid.release_all();
                    trackpad = !trackpad;
                    drag_lock = false;
                    dir_up = false;
                    dir_down = false;
                    dir_left = false;
                    dir_right = false;
                    move_ticks = 0;
                    force_redraw = true;
                    continue;
                }
            } else {
                chord_latched = false;
            }

            if ev.code == 1 {
                if ev.value == 1 {
                    esc_down_at = Some(Instant::now());
                } else if ev.value == 0 {
                    if let Some(t) = esc_down_at.take() {
                        if t.elapsed() < Duration::from_millis(650) {
                            hid.send_code(1, true);
                            hid.send_code(1, false);
                        }
                    }
                }
                continue;
            }

            if trackpad && !inp.alt_held() {
                match ev.code {
                    103 | 33 => {
                        if is_edge {
                            dir_up = down;
                        }
                        continue;
                    }
                    108 | 45 => {
                        if is_edge {
                            dir_down = down;
                        }
                        continue;
                    }
                    105 | 44 => {
                        if is_edge {
                            dir_left = down;
                        }
                        continue;
                    }
                    106 | 46 => {
                        if is_edge {
                            dir_right = down;
                        }
                        continue;
                    }
                    28 | 96 => {
                        if is_edge {
                            if !down && drag_lock {
                                drag_lock = false;
                                force_redraw = true;
                            }
                            hid.send_code(BTN_LEFT, down);
                        }
                        continue;
                    }
                    14 => {
                        if is_edge {
                            hid.send_code(BTN_RIGHT, down);
                        }
                        continue;
                    }
                    15 => {
                        if ev.value == 1 {
                            drag_lock = !drag_lock;
                            hid.send_code(BTN_LEFT, drag_lock);
                            force_redraw = true;
                        }
                        continue;
                    }
                    17 | 104 => {
                        if ev.value == 1 || ev.value == 2 {
                            hid.scroll(1);
                        }
                        continue;
                    }
                    31 | 109 => {
                        if ev.value == 1 || ev.value == 2 {
                            hid.scroll(-1);
                        }
                        continue;
                    }
                    _ => {}
                }
            }

            if is_edge {
                if let Some(ascii) = ev.sym_ascii {
                    hid.send_sym(ev.code, ascii, down, inp.shift_held());
                } else {
                    hid.send_code(ev.code, down);
                }
            }
        }
        inp.discard_cooked();

        #[cfg(feature = "remote")]
        if let Some(view) = web.as_mut() {
            use flipper_ui::InputSource;
            while let Some(ev) = view.poll() {
                if ev.key == flipper_ui::FlipperKey::Back && ev.down {
                    esc_down_at.get_or_insert_with(Instant::now);
                } else if ev.key == flipper_ui::FlipperKey::Back && !ev.down {
                    esc_down_at = None;
                } else {
                    hid.send_code(flipper_ui::uinput::fb_evdev_for_flipper(ev.key), ev.down);
                }
            }
            while let Some(raw) = view.poll_raw() {
                if raw.evdev == 1 {
                    esc_down_at = raw.down.then(Instant::now);
                } else {
                    hid.send_code(raw.evdev, raw.down);
                }
            }
        }

        if trackpad && last_move.elapsed() >= Duration::from_millis(16) {
            last_move = Instant::now();
            let vx = i32::from(dir_right) - i32::from(dir_left);
            let vy = i32::from(dir_down) - i32::from(dir_up);
            if vx != 0 || vy != 0 {
                move_ticks = move_ticks.saturating_add(1);
                let speed = match move_ticks {
                    1..=4 => 3,
                    5..=12 => 6,
                    13..=24 => 10,
                    _ => 15,
                };
                hid.move_rel(vx * speed, vy * speed);
            } else {
                move_ticks = 0;
            }
        }

        let cur_mods = (inp.shift_held(), inp.alt_held(), inp.ctrl_held());
        if cur_mods != prev_mods {
            prev_mods = cur_mods;
            force_redraw = true;
        }

        if force_redraw || last_hud.elapsed() >= Duration::from_millis(1500) {
            let must_paint = force_redraw;
            force_redraw = false;
            last_hud = Instant::now();
            let snap = flipper_ui::desktop::snapshot();
            let rows = desktop_input_hud_rows(&snap, trackpad, drag_lock, cur_mods);
            let sig: Vec<(i32, String, String, i32, bool)> = rows
                .iter()
                .map(|r| (r.kind, r.label.to_string(), r.value.to_string(), r.percent, r.dim))
                .collect();
            if must_paint || sig != prev_sig {
                prev_sig = sig;
                screen.set_detail_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
                window.request_redraw();
                slint::platform::update_timers_and_animations();
                if flipper_ui::slint_render::render_into(window, frame).is_some() {
                    let full = flipper_ui::Rect::new(0, 0, PANEL_W, PANEL_H);
                    let composed = Frame::new(frame, PANEL_W, PANEL_H);
                    if let Some(s) = sink.as_mut() {
                        let _ = s.commit(composed, full);
                    }
                    #[cfg(feature = "remote")]
                    if let Some(view) = web.as_mut() {
                        let _ = view.commit(composed, full);
                    }
                }
            }
        }

        let wait_ms = if trackpad && (dir_up || dir_down || dir_left || dir_right) {
            8
        } else if esc_down_at.is_some() {
            20
        } else {
            40
        };
        inp.wait(Duration::from_millis(wait_ms));
    }

    hid.release_all();
    let settle_until = Instant::now() + Duration::from_millis(120);
    while Instant::now() < settle_until {
        inp.clear_queues();
        std::thread::sleep(Duration::from_millis(15));
    }
    inp.set_raw_mode(false);
    inp.clear_queues();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(rows: &[DetailRow]) -> Vec<(String, String)> {
        rows.iter().map(|r| (r.label.to_string(), r.value.to_string())).collect()
    }

    fn value(rows: &[DetailRow], label: &str) -> String {
        let r = rows.iter().find(|r| r.label == label).unwrap_or_else(|| panic!("{label}"));
        r.value.to_string()
    }

    #[test]
    fn a_stopped_desktop_shows_dashes() {
        let rows = desktop_info_rows(&flipper_ui::desktop::DesktopSnap::default());
        assert_eq!(value(&rows, "State"), "Stopped");
        assert_eq!(value(&rows, "Display"), "--");
        assert_eq!(value(&rows, "Focused"), "--");
        assert_eq!(rows.len(), 12, "{:?}", shown(&rows));
    }

    #[test]
    fn a_running_desktop_names_its_output_and_window() {
        let snap = flipper_ui::desktop::DesktopSnap {
            active: true,
            output_label: "HDMI-A-1".into(),
            output_mode: "1920x1080".into(),
            window_count: 2,
            ..Default::default()
        };
        let rows = desktop_info_rows(&snap);
        assert_eq!(value(&rows, "State"), "Active (HDMI-A-1)");
        assert_eq!(value(&rows, "Display"), "1920x1080");
        assert_eq!(value(&rows, "Focused"), "Empty (2 win)");
        let named = flipper_ui::desktop::DesktopSnap { focused_title: "zsh".into(), ..snap };
        assert_eq!(value(&desktop_info_rows(&named), "Focused"), "zsh");
    }

    #[test]
    fn vnc_shows_where_to_connect() {
        let with = |vnc: &'static str, ip: &str| {
            let snap = flipper_ui::desktop::DesktopSnap {
                vnc,
                primary_ip: ip.into(),
                ..Default::default()
            };
            let rows = desktop_info_rows(&snap);
            (value(&rows, "Remote VNC"), value(&rows, "VNC Login"))
        };
        assert_eq!(with("usb", ""), ("10.55.0.1:5900".into(), "VNC Password menu".into()));
        assert_eq!(
            with("lan", "192.168.1.9"),
            ("192.168.1.9:5900".into(), "VNC Password menu".into())
        );
        assert_eq!(with("lan", ""), ("0.0.0.0:5900".into(), "VNC Password menu".into()));
        assert_eq!(with("off", ""), ("OFF".into(), "Enable in menu".into()));
    }

    #[test]
    fn memory_counts_zram_only_when_used() {
        let mut snap = flipper_ui::desktop::DesktopSnap {
            ram_used_mb: 300,
            ram_total_mb: 455,
            ram_pct: 140,
            ..Default::default()
        };
        assert_eq!(value(&desktop_info_rows(&snap), "Memory"), "300/455M");
        snap.zram_used_mb = 80;
        let rows = desktop_info_rows(&snap);
        assert_eq!(value(&rows, "Memory"), "300/455M (+80M zram)");
        assert_eq!(rows.iter().find(|r| r.label == "RAM").unwrap().percent, 100, "clamped");
    }

    #[test]
    fn companion_names_the_output_and_handles_no_swap() {
        let mut snap = flipper_ui::desktop::DesktopSnap { vnc: "off", ..Default::default() };
        use flipper_ui::leds::cz::Posture;
        let info = hdmi_info(&snap, Posture::Off);
        assert!(info.shown && info.posture.is_empty());
        assert_eq!(info.zram, 0, "no swap is not a division by zero");
        assert_eq!(info.output.as_str(), "HDMI", "before Sway has answered");

        snap.zram_used_mb = 50;
        snap.zram_total_mb = 200;
        snap.cpu_pct = 140;
        snap.workspace = 3;
        snap.occupied_mask = 0b0111;
        snap.output_label = "HDMI".into();
        snap.vnc = "lan";
        let info = hdmi_info(&snap, Posture::Passive);
        assert_eq!((info.cpu, info.zram, info.posture.as_str()), (100, 25, "Passive"));
        assert_eq!(info.workspace.as_str(), "3", "only the active one");
        assert_eq!(info.output.as_str(), "HDMI+VNC");
    }

    #[test]
    fn hud_rows_reflect_kbd_and_mouse_modes() {
        use flipper_ui::status::TempUnit;
        let snap = flipper_ui::desktop::DesktopSnap { cpu_temp_c: Some(41), ..Default::default() };
        let kbd_rows =
            desktop_input_hud_rows_in(&snap, false, false, (true, false, false), TempUnit::Celsius);
        assert_eq!(kbd_rows[0].label.as_str(), "KBD [SHF]");
        assert!(kbd_rows[4].label.as_str().contains("41C"));
        let mouse_rows =
            desktop_input_hud_rows_in(&snap, true, true, (false, true, true), TempUnit::Fahrenheit);
        assert_eq!(mouse_rows[0].label.as_str(), "MOUSE DRAG [ALT] [CTL]");
        assert!(mouse_rows[4].label.as_str().contains("106F"));
    }
}
