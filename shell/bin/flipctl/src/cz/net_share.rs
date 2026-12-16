//! Net Sharing (`cz-share`): the `Network -> Sharing info` page, read from what
//! `cz-share` leaves in `/run/cz-share` and from the routing table.

use std::sync::Mutex;
use std::time::Duration;

use flipper_ui::leds::cz::{self as hw, ShareMode, ShareState};
use flipper_ui::ui::DetailRow;
use flipper_ui::watch::Watch;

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

/// A full-width line with no value column.
fn text(label: &str) -> DetailRow {
    DetailRow { kind: 3, ..row(label, "") }
}

/// `value` on full-width lines, broken between words.
fn wrapped(value: &str) -> Vec<DetailRow> {
    use flipper_ui::font::ROW;
    use flipper_ui::theme::metric::MARGIN_H;
    let room = i32::from(flipper_ui::PANEL_W) - 2 * MARGIN_H;
    let mut lines: Vec<String> = Vec::new();
    for word in value.split_whitespace() {
        match lines.last_mut() {
            Some(line) if i32::from(ROW.text_width(&format!("{line} {word}"))) <= room => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines.iter().map(|l| text(l)).collect()
}

/// What the page shows, polled every two seconds.
#[derive(Clone, Default, PartialEq)]
pub struct Snap {
    pub state: ShareState,
    /// The link the shared side reaches the internet through, if any.
    pub upstream: String,
    /// "address name" for each device on the shared side.
    pub clients: Vec<String>,
    /// The hotspot password, read once while the hotspot is up.
    pub psk: Option<String>,
}

pub fn watch() -> Watch<Snap> {
    // `sudo cz-share psk` once a visit, not every poll: each sudo is a journal entry.
    let psk: Mutex<Option<String>> = Mutex::new(None);
    Watch::spawn("watch-sharing", Duration::from_secs(2), Snap::default(), move || {
        let state = ShareState::read();
        let hotspot = state.active() == Some(ShareMode::Hotspot);
        let mut known = psk.lock().unwrap();
        if hotspot && known.is_none() {
            *known = hw::share_psk();
        }
        let route = std::fs::read_to_string("/proc/net/route").unwrap_or_default();
        Snap {
            upstream: default_iface(&route, &state.iface).unwrap_or_default(),
            clients: hw::share_clients(),
            psk: known.clone().filter(|_| hotspot),
            state,
        }
    })
}

/// The interface of the default route with the lowest metric, leaving out `skip`, from
/// `/proc/net/route`.
pub fn default_iface(route: &str, skip: &str) -> Option<String> {
    route
        .lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            // Iface Destination Gateway Flags RefCnt Use Metric Mask ...
            if f.len() < 8 || f[1] != "00000000" || f[7] != "00000000" || f[0] == skip {
                return None;
            }
            Some((f[6].parse::<u32>().unwrap_or(u32::MAX), f[0]))
        })
        .min()
        .map(|(_, iface)| iface.to_string())
}

pub fn rows(s: &Snap) -> Vec<DetailRow> {
    let st = &s.state;
    let mut out = Vec::new();
    let Some(mode) = st.active() else {
        let starting = st.starting().map(|m| format!("Starting {}", m.label()));
        out.push(row("Mode", starting.as_deref().unwrap_or("OFF")));
        out.push(row("Uplink", &super::tunnel::share_uplink_plain()));
        if let Some(why) = st.reason_long() {
            out.push(divider());
            out.extend(wrapped(&why));
        }
        out.push(divider());
        out.extend(wrapped(
            "Hotspot: a Wi-Fi network that shares this device's Ethernet, USB-C or modem link.",
        ));
        out.extend(wrapped(
            "To LAN: lan0 gives a wired device an address and shares this device's Wi-Fi.",
        ));
        out.extend(wrapped("Choose the mode in Net Sharing."));
        return out;
    };
    out.push(row("Mode", mode.label()));
    out.push(row("Shared on", &st.iface));
    out.push(row("Address", &st.addr));
    out.push(row("Uplink", &super::tunnel::share_uplink_plain()));
    out.push(row("Upstream", if s.upstream.is_empty() { "None yet" } else { &s.upstream }));
    if mode == ShareMode::Hotspot {
        out.push(row("Network", &st.ssid));
        out.push(row("Password", s.psk.as_deref().unwrap_or("-")));
    }
    out.push(divider());
    out.push(row("Clients", &s.clients.len().to_string()));
    for client in &s.clients {
        let (addr, name) = client.split_once(' ').unwrap_or((client, ""));
        out.push(dim(addr, name));
    }
    if s.upstream.is_empty() {
        out.push(divider());
        out.extend(wrapped(if mode == ShareMode::Hotspot {
            "No upstream: plug in Ethernet, USB-C or a modem."
        } else {
            "No upstream: connect Wi-Fi, USB-C or a modem."
        }));
    }
    out
}

/// The hotspot as a Wi-Fi QR code that a phone joins from, while it is up.
pub fn qr_lines(s: &Snap) -> Option<Vec<String>> {
    if s.state.active() != Some(ShareMode::Hotspot) {
        return None;
    }
    let psk = s.psk.as_deref()?;
    Some(vec![flipper_ui::wifi::format_wifi_qr(&s.state.ssid, psk, false)])
}

/// The hotspot's join code, drawn for a phone camera rather than packed full: the
/// smallest code at level H, dark on light whatever the theme, as many pixels a module
/// as the panel holds with the light quiet zone of four modules the standard asks for,
/// and the square in the middle left light for the router icon `root.slint` draws there
/// at twice its size. Level H rebuilds about a third of the codewords, against the
/// square's tenth or so and a blurred photo.
pub fn join_qr_image(payload: &str) -> Option<slint::Image> {
    use qrcodegen::{QrCode, QrCodeEcc, QrSegment, Version};
    let segs = [QrSegment::make_bytes(payload.as_bytes())];
    let code = QrCode::encode_segments_advanced(
        &segs,
        QrCodeEcc::High,
        Version::MIN,
        Version::MAX,
        None,
        true,
    )
    .ok()?;
    let n = code.size();
    let (scale, from, blank) = join_qr_layout(n);
    let (c0, c1) = flipper_ui::theme_choice::ground_and_ink();
    let luma = |(r, g, b): (u8, u8, u8)| 77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b);
    let (rgb0, rgb1) = (c0.to_rgb8(), c1.to_rgb8());
    let (light, dark) = if luma(rgb0) >= luma(rgb1) { (rgb0, rgb1) } else { (rgb1, rgb0) };
    let px = ((n + 2 * QUIET) * scale) as u32;
    let hole = from..from + blank;
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(px, px);
    for (i, p) in buffer.make_mut_slice().iter_mut().enumerate() {
        let x = (i as u32 % px) as i32 / scale - QUIET;
        let y = (i as u32 / px) as i32 / scale - QUIET;
        // get_module is false outside the code, which is the quiet zone.
        let on = code.get_module(x, y) && !(hole.contains(&x) && hole.contains(&y));
        let (r, g, b) = if on { dark } else { light };
        *p = slint::Rgb8Pixel { r, g, b };
    }
    Some(slint::Image::from_rgb8(buffer))
}

/// Modules of light around the join code.
const QUIET: i32 = 4;

/// For a code `n` modules wide: pixels a module, then the first module of the white
/// square and its width in modules. The square holds the icon and sits in the middle,
/// so its width has the parity of `n`.
fn join_qr_layout(n: i32) -> (i32, i32, i32) {
    let room = i32::from(flipper_ui::PANEL_H);
    let scale = (room / (n + 2 * QUIET)).clamp(1, 4);
    let icon = flipper_ui::theme::metric::QR_ICON;
    let mut blank = (icon + scale - 1) / scale;
    if (n - blank) % 2 != 0 {
        blank += 1;
    }
    (scale, (n - blank) / 2, blank)
}

pub fn buttons(s: &Snap) -> [&'static str; 5] {
    ["Back", "", "", if qr_lines(s).is_some() { "QR" } else { "" }, ""]
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTE: &str =
        "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
        wlan0\t00000000\tFE00000A\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
        lan0\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
        wlan0\t0000000A\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0\n";

    #[test]
    fn upstream_is_the_best_default_route_off_the_shared_port() {
        assert_eq!(default_iface(ROUTE, "").as_deref(), Some("lan0"));
        assert_eq!(default_iface(ROUTE, "lan0").as_deref(), Some("wlan0"));
        assert_eq!(default_iface(ROUTE, "wlan0").as_deref(), Some("lan0"));
        assert_eq!(default_iface("Iface\tDestination\n", "lan0"), None);
    }

    fn snap(state: &str, psk: Option<&str>) -> Snap {
        Snap {
            state: ShareState::parse(state),
            upstream: "lan0".into(),
            clients: vec!["10.42.0.23 phone".into(), "- aa:bb:cc:dd:ee:ff".into()],
            psk: psk.map(String::from),
        }
    }

    #[test]
    fn hotspot_page_lists_name_password_clients_and_offers_a_join_qr() {
        let s = snap(
            "MODE=hotspot\nIFACE=wlan0\nSSID=CZ-1a2b\nADDR=10.42.0.1/24\n",
            Some("pass word1"),
        );
        let rows = rows(&s);
        let find = |l: &str| rows.iter().find(|r| r.label == l).map(|r| r.value.to_string());
        assert_eq!(find("Mode").as_deref(), Some("Hotspot"));
        assert_eq!(find("Network").as_deref(), Some("CZ-1a2b"));
        assert_eq!(find("Password").as_deref(), Some("pass word1"));
        assert_eq!(find("Upstream").as_deref(), Some("lan0"));
        assert_eq!(find("Clients").as_deref(), Some("2"));
        assert_eq!(find("10.42.0.23").as_deref(), Some("phone"));
        assert_eq!(qr_lines(&s), Some(vec!["WIFI:T:WPA;S:CZ-1a2b;P:pass word1;;".to_string()]));
        assert_eq!(buttons(&s)[3], "QR");
    }

    #[test]
    fn no_qr_without_a_hotspot_or_its_password() {
        let lan = snap("MODE=lan\nIFACE=lan0\nADDR=10.42.0.1/24\n", Some("x"));
        assert!(qr_lines(&lan).is_none());
        assert!(!rows(&lan).iter().any(|r| r.label == "Password"));
        let unread = snap("MODE=hotspot\nIFACE=wlan0\nSSID=CZ\n", None);
        assert!(qr_lines(&unread).is_none());
        assert_eq!(buttons(&unread), ["Back", "", "", "", ""]);
    }

    /// The white square holds the whole icon and sits in the middle, and the code with
    /// its quiet zone fits the panel, for a short name and password up to a long one.
    #[test]
    fn join_qr_leaves_the_icon_a_centred_square_and_fits_the_panel() {
        for n in (21..=57).step_by(4) {
            let (scale, from, blank) = join_qr_layout(n);
            assert!(blank * scale >= flipper_ui::theme::metric::QR_ICON, "n {n}");
            // root.slint draws the 14-pixel router icon at twice its size there.
            assert!(blank * scale >= 2 * 14, "n {n}");
            assert_eq!(from * 2 + blank, n, "centred, n {n}");
            assert!((n + 2 * QUIET) * scale <= i32::from(flipper_ui::PANEL_H), "n {n}");
            assert!(scale >= 2, "a phone needs more than a pixel a module, n {n}");
        }
    }

    #[test]
    fn off_page_says_why_sharing_stopped() {
        let s = snap("MODE=off\nIFACE=lan0\nREASON=no-cable\n", None);
        let rows = rows(&s);
        assert_eq!(rows[0].value.as_str(), "OFF");
        let text: Vec<String> = rows.iter().map(|r| r.label.to_string()).collect();
        assert!(text.join(" ").contains("No cable on lan0."), "{text:?}");
    }
}
