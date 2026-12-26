#![cfg(feature = "screens")]

use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
use flipper_ui::theme::metric::STATUS_BAR_H;
use flipper_ui::ui::{PanelStatus, Root};
use flipper_ui::{Gray8, PANEL_H, PANEL_W};
use slint::ComponentHandle;

/// The first and last column that differ in the bar with its top at row `y`.
fn changed(a: &[Gray8], b: &[Gray8], y: usize, width: u16) -> Option<(usize, usize)> {
    let mut columns = (0..usize::from(width)).filter(|x| {
        (y..y + STATUS_BAR_H as usize).any(|y| {
            let at = y * usize::from(PANEL_W) + x;
            a[at] != b[at]
        })
    });
    let first = columns.next()?;
    Some((first, columns.next_back().unwrap_or(first)))
}

#[test]
fn the_clock_is_in_the_middle_and_gives_way_to_the_icons() {
    let window = FlipperSlintPlatform::install();
    let screen = Root::new().unwrap();
    screen.show().unwrap();
    screen.set_battery(100);
    screen.set_portrait_strip(true);
    let bar = screen.global::<PanelStatus>();
    let render = |time: &str| {
        bar.set_clock(time.into());
        window.request_redraw();
        render_frame(&window).unwrap()
    };
    let clock = |time: &str| {
        let (without, with) = (render(""), render(time));
        let turned = usize::from(PANEL_H) - STATUS_BAR_H as usize;
        [(0, PANEL_W), (turned, PANEL_H)].map(|(y, width)| changed(&without, &with, y, width))
    };

    for time in ["00:00", "11:11", "23:59"] {
        for (at, width) in clock(time).into_iter().zip([PANEL_W, PANEL_H]) {
            let (first, last) = at.expect("drawn");
            let off = (first + last + 1).abs_diff(usize::from(width));
            assert!(off <= 2, "{time} is at {first} to {last} of {width}");
        }
    }
    assert_eq!(clock(""), [None, None]);

    screen.set_modem_available(true);
    screen.set_access_tech("LTE".into());
    screen.set_wifi_connected(true);
    screen.set_ethernet(1);
    screen.global::<PanelStatus>().set_tunnel_badge("WAIT-LAN".into());
    screen.global::<PanelStatus>().set_tunnel_tone(2);
    let [wide, turned] = clock("23:59");
    assert!(wide.is_some(), "the panel has room for all of them");
    assert_eq!(turned, None, "a turned page has not");
}
