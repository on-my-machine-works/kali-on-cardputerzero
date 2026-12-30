//! The idle screen's soft keys: the five keys under the panel, what is drawn over
//! each and what pressing it does. One table holds both, so a label cannot say one
//! thing while its key does another.

use flipper_ui::key::FlipperKey;
use flipper_ui::status::{idle_scroll_max, IdleLine};
use flipper_ui::theme::metric::IDLE_LINE_H;

/// What an idle soft key opens.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Act {
    /// The Wi-Fi screen.
    Wifi,
    /// The main menu.
    Menu,
    /// A terminal, full screen.
    Terminal,
    /// The System Monitor app, or System info without it.
    SysMon,
    /// The Kali Arsenal menu.
    Kali,
}

/// The idle soft row, left to right as [`FlipperKey::SOFT_ROW`]: the label over
/// each key and what it opens.
pub const KEYS: [(&str, Act); 5] = [
    ("WiFi", Act::Wifi),
    ("Menu", Act::Menu),
    ("Term", Act::Terminal),
    ("SysMon", Act::SysMon),
    ("Kali", Act::Kali),
];

/// The labels drawn over the idle soft keys.
pub fn labels() -> [&'static str; 5] {
    KEYS.map(|(label, _)| label)
}

/// What `key` opens from the idle screen. `None` for a key off the soft row.
pub fn act(key: FlipperKey) -> Option<Act> {
    FlipperKey::SOFT_ROW.iter().position(|k| *k == key).map(|i| KEYS[i].1)
}

pub fn jump(lines: &[IdleLine], from: usize, room: i32, key: FlipperKey) -> usize {
    let Some(top) = lines.get(from).map(|l| l.y) else { return from };
    let last = idle_scroll_max(lines, room);
    match key {
        FlipperKey::PageUp => lines.iter().position(|l| top - l.y <= room).unwrap_or(0),
        FlipperKey::PageDown => {
            let below = lines.iter().position(|l| l.y + IDLE_LINE_H - top > room);
            below.unwrap_or(last).min(last)
        }
        FlipperKey::Home => 0,
        FlipperKey::End => last,
        _ => from,
    }
}

/// The terminal to start: `cz-term`, or by its older name on an image that has
/// only that.
pub fn terminal(exists: impl Fn(&str) -> bool) -> &'static str {
    const TERM: &str = "/usr/bin/cz-term";
    if exists(TERM) {
        TERM
    } else {
        "/usr/bin/cz-flipper-term"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "slint")]
    #[test]
    fn the_address_list_has_a_scrollbar_only_when_it_is_too_long() {
        use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
        use flipper_ui::status::{idle_lines, idle_scroll_max, Idle, Link};
        use flipper_ui::theme::metric::{BUTTON_H, SCROLLBAR_W, SCROLLBAR_X};
        use slint::ComponentHandle;

        let window = FlipperSlintPlatform::install();
        let screen = crate::menus::build();
        screen.show().unwrap();
        let links = |count: usize| -> Vec<Link> {
            (0..count)
                .map(|i| Link {
                    name: format!("LAN{i}"),
                    v4: vec![format!("10.0.{i}.1")],
                    v6: vec!["2001:db8:1234:5678:9abc:def0:1234:5678".into(), "fe80::1".into()],
                })
                .collect()
        };
        // The first and last row of the thumb, the only part as wide as the scrollbar.
        let thumb = |count: usize, scroll: usize| {
            crate::apply_idle(&screen, &Idle { links: links(count), ..Default::default() }, scroll);
            window.request_redraw();
            let frame = render_frame(&window).unwrap();
            let width = usize::from(flipper_ui::PANEL_W);
            let left = SCROLLBAR_X as usize - 1;
            let bottom = usize::from(flipper_ui::PANEL_H) - BUTTON_H as usize;
            let top = bottom - screen.get_links_h() as usize;
            let mut rows = (top..bottom).filter(|y| {
                let row = &frame[y * width..][..width];
                row[left..left + SCROLLBAR_W as usize].iter().all(|p| *p != row[0])
            });
            let first = rows.next()?;
            Some((first - top, rows.next_back().unwrap_or(first) - top))
        };
        assert_eq!(thumb(2, 0), None, "six lines fit");
        let start = thumb(4, 0).expect("twelve lines do not fit");
        let last = idle_scroll_max(&idle_lines(&links(4)), screen.get_links_h() as i32);
        let middle = thumb(4, last / 2).unwrap();
        let end = thumb(4, last).unwrap();
        assert!(start.0 < middle.0 && middle.0 < end.0, "{start:?} {middle:?} {end:?}");
        assert_eq!((start.0, end.1), (1, 86), "from one end of the track to the other");
        assert_eq!(thumb(4, last + 9), Some(end));
    }

    #[cfg(feature = "slint")]
    #[test]
    fn power_flow_and_temperature_switch_units_on_the_idle_screen() {
        use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
        use flipper_ui::status::{Idle, PowerUnit, TempUnit};
        use slint::ComponentHandle;

        let window = FlipperSlintPlatform::install();
        let screen = crate::menus::build();
        screen.show().unwrap();
        let idle = Idle {
            battery_temp: Some(314),
            cpu_temp: Some(408),
            power_mw: Some(-610),
            power_ma: Some(-161),
            ..Default::default()
        };

        crate::apply_idle_with_units(&screen, &idle, 0, PowerUnit::Watts, TempUnit::Celsius);
        assert_eq!(screen.get_battery_temp(), 314);
        assert_eq!(screen.get_cpu_temp(), 408);
        assert_eq!(screen.get_temp_unit(), "C");
        assert_eq!(screen.get_power_text(), "-0.61 W");

        crate::apply_idle_with_units(&screen, &idle, 0, PowerUnit::Milliamps, TempUnit::Fahrenheit);
        assert_eq!(screen.get_battery_temp(), 885);
        assert_eq!(screen.get_cpu_temp(), 1054);
        assert_eq!(screen.get_temp_unit(), "F");
        assert_eq!(screen.get_power_text(), "-161 mA");

        let hot = Idle { battery_temp: Some(400), cpu_temp: Some(580), ..idle };
        crate::apply_idle_with_units(&screen, &hot, 0, PowerUnit::Milliamps, TempUnit::Fahrenheit);
        assert_eq!((screen.get_battery_temp(), screen.get_cpu_temp()), (1040, 1364));
        window.request_redraw();
        assert!(render_frame(&window).is_some());

        crate::apply_idle_with_units(
            &screen,
            &Idle::default(),
            0,
            PowerUnit::Milliamps,
            TempUnit::Fahrenheit,
        );
        assert_eq!(screen.get_battery_temp(), -32768);
        assert_eq!(screen.get_power_text(), "");
    }

    #[test]
    fn a_page_of_addresses_skips_no_line() {
        use FlipperKey::{End, Home, PageDown, PageUp};
        let link = |v4: usize| flipper_ui::status::Link {
            v4: (0..v4).map(|i| i.to_string()).collect(),
            ..Default::default()
        };
        let lines = flipper_ui::status::idle_lines(&[1, 1, 1, 1, 1, 1, 1, 1, 5, 9].map(link));
        for room in [55, 92] {
            let last = idle_scroll_max(&lines, room);
            let shown = |top: usize| {
                let fits = |l: &&IdleLine| l.y + IDLE_LINE_H - lines[top].y <= room;
                top..top + lines[top..].iter().take_while(fits).count()
            };
            let mut at = 0;
            while at != last {
                let next = jump(&lines, at, room, PageDown);
                assert!(at < next && next <= shown(at).end, "{at} to {next}");
                at = next;
            }
            while at != 0 {
                let next = jump(&lines, at, room, PageUp);
                assert!(next < at && at <= shown(next).end, "{at} to {next}");
                at = next;
            }
            assert_eq!(jump(&lines, 3, room, End), last);
            assert_eq!(jump(&lines, 3, room, Home), 0);
        }
        assert_eq!(jump(&[], 0, 92, End), 0);
    }

    #[test]
    fn each_key_does_what_its_label_says() {
        let by_label = |want: &str| {
            let i = KEYS.iter().position(|(l, _)| *l == want).expect(want);
            act(FlipperKey::SOFT_ROW[i])
        };
        assert_eq!(by_label("WiFi"), Some(Act::Wifi));
        assert_eq!(by_label("Menu"), Some(Act::Menu));
        assert_eq!(by_label("Term"), Some(Act::Terminal));
        assert_eq!(by_label("SysMon"), Some(Act::SysMon));
        assert_eq!(by_label("Kali"), Some(Act::Kali));
    }

    /// The physical keys 4 to 8, as the keypad sends them.
    #[test]
    fn the_keys_left_to_right() {
        assert_eq!(act(FlipperKey::Escape), Some(Act::Wifi));
        assert_eq!(act(FlipperKey::View), Some(Act::Menu));
        assert_eq!(act(FlipperKey::Power), Some(Act::Terminal));
        assert_eq!(act(FlipperKey::Edit), Some(Act::SysMon));
        assert_eq!(act(FlipperKey::Run), Some(Act::Kali));
        assert_eq!(labels(), ["WiFi", "Menu", "Term", "SysMon", "Kali"]);
    }

    #[test]
    fn keys_off_the_soft_row_open_nothing() {
        for key in [FlipperKey::Ok, FlipperKey::Up, FlipperKey::Back, FlipperKey::AppSwitch] {
            assert_eq!(act(key), None, "{key:?}");
        }
    }

    #[test]
    fn the_terminal_falls_back_to_its_older_name() {
        assert_eq!(terminal(|_| true), "/usr/bin/cz-term");
        assert_eq!(terminal(|_| false), "/usr/bin/cz-flipper-term");
    }
}
