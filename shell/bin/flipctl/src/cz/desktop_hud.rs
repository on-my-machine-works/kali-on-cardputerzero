//! Companion 1.9" LCD HUD and `/dev/uinput` keyboard + 60 Hz trackpad bridge
//! for `Kali Desktop` (`Sway` on HDMI / headless VNC).

/// Build the 10-row `Input (Kbd + Mouse)` Companion HUD for the 1.9" LCD.
pub fn desktop_input_hud_rows(
    snap: &flipper_ui::desktop::DesktopSnap,
    trackpad: bool,
    drag_lock: bool,
    mods: (bool, bool, bool),
) -> Vec<flipper_ui::ui::DetailRow> {
    use flipper_ui::ui::DetailRow;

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
    let mk_div = || DetailRow {
        kind: 1,
        label: "".into(),
        value: "".into(),
        percent: 0,
        dim: false,
    };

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
        mode_str.push_str(" [OPT]");
    }
    if mods.2 {
        mode_str.push_str(" [CTL]");
    }

    let ws_str = if snap.active {
        snap.workspace_strip()
    } else {
        String::from("Starting..")
    };

    let focus_str = if !snap.active {
        String::from("Launching Sway..")
    } else if snap.focused_title.is_empty() {
        format!("Empty (WS {})", snap.workspace)
    } else {
        snap.focused_title.clone()
    };

    let vitals_left = match snap.cpu_temp_c {
        Some(c) => format!("{}% {c}C | {}/{}M", snap.cpu_pct, snap.ram_used_mb, snap.ram_total_mb),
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
        DetailRow {
            kind: 5,
            label: mode_str.into(),
            value: ws_str.into(),
            percent: 0,
            dim: false,
        },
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
        rows.push(mk_row("Opt + 1..5", "Switch Workspace", false));
        rows.push(mk_text("Ctrl+Opt: Kbd | Fn+H: Help | Hold ESC", true));
    } else if snap.window_count == 0 {
        rows.push(mk_row("Opt + Enter", "Open Terminal", false));
        rows.push(mk_row("Opt + Space", "App Launcher", false));
        rows.push(mk_row("Opt + W", "Web Browser", false));
        rows.push(mk_row("Opt + 1..5", "Switch Workspace", false));
        rows.push(mk_row("Fn + H", "Tiling Guide", false));
        rows.push(mk_text("Ctrl+Opt: Mouse | Hold ESC: Exit", true));
    } else {
        rows.push(mk_row("Opt + Arrows", "Switch Focus", false));
        rows.push(mk_row("Opt + Shift + Arw", "Move Window", false));
        rows.push(mk_row("Opt + T / E", "Tabs / Split", false));
        rows.push(mk_row("Opt + Shift + F", "Fullscreen", false));
        rows.push(mk_row("Opt + Shift + Q", "Close Window", false));
        rows.push(mk_text("Ctrl+Opt: Mouse | Fn+H: Help | Hold ESC", true));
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
    use flipper_ui::{Frame, PANEL_H, PANEL_W};
    #[cfg(feature = "remote")]
    use flipper_ui::FrameSink;
    use std::process::Command;
    use std::time::{Duration, Instant};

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

    #[test]
    fn hud_rows_reflect_kbd_and_mouse_modes() {
        let snap = flipper_ui::desktop::DesktopSnap::default();
        let kbd_rows = desktop_input_hud_rows(&snap, false, false, (true, false, false));
        assert_eq!(kbd_rows[0].label.as_str(), "KBD [SHF]");
        let mouse_rows = desktop_input_hud_rows(&snap, true, true, (false, true, true));
        assert_eq!(mouse_rows[0].label.as_str(), "MOUSE DRAG [OPT] [CTL]");
    }
}
