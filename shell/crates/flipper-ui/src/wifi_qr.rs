//! Wi-Fi `WIFI:...;;` QR code parser, encoder, modal layout, and `nmcli` join helper.

use super::wifi::{place_at, run, saved, saved_match, Layout};
use crate::sysinfo::output;
use crate::theme::metric;

/// Decoded standard `WIFI:S:...;T:...;P:...;H:...;;` QR code payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WifiQr {
    pub ssid: String,
    pub password: String,
    pub auth: String,
    pub hidden: bool,
}

/// Join a network decoded from a `WIFI:` QR code (including hidden or newly beaconed APs).
pub fn connect_qr(qr: &WifiQr) -> Result<(), String> {
    let _ = output(&["nmcli", "radio", "wifi", "on"]);
    if let Some(name) = saved_match(&saved(), &qr.ssid) {
        if !qr.password.is_empty() {
            run(&[
                "nmcli",
                "connection",
                "modify",
                &name,
                "802-11-wireless-security.psk",
                &qr.password,
            ])?;
        }
        if qr.hidden {
            let _ = run(&["nmcli", "connection", "modify", &name, "802-11-wireless.hidden", "yes"]);
        }
        return run(&["nmcli", "connection", "up", &name]);
    }

    let attempt = || -> Result<(), String> {
        let mut args: Vec<&str> = vec!["nmcli", "device", "wifi", "connect", &qr.ssid];
        if !qr.password.is_empty() {
            args.push("password");
            args.push(&qr.password);
        }
        if qr.hidden {
            args.push("hidden");
            args.push("yes");
        }
        run(&args)
    };

    match attempt() {
        Ok(()) => Ok(()),
        // You asked for this join, so it can sweep unless Passive is on.
        Err(first)
            if first.contains("No network with SSID") && !crate::leds::cz::passive_enabled() =>
        {
            let _ = output(&["nmcli", "device", "wifi", "rescan"]);
            attempt()
        }
        Err(e) => Err(e),
    }
}

fn qr_escape(val: &str) -> String {
    let mut out = String::with_capacity(val.len() + 4);
    for ch in val.chars() {
        if matches!(ch, '\\' | ';' | ',' | ':' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Format a standard ZXing / iOS / Android `WIFI:...;;` QR payload.
pub fn format_wifi_qr(ssid: &str, password: &str, hidden: bool) -> String {
    let esc_s = qr_escape(ssid);
    let mut out = if password.is_empty() {
        format!("WIFI:T:nopass;S:{esc_s};")
    } else {
        let esc_p = qr_escape(password);
        format!("WIFI:T:WPA;S:{esc_s};P:{esc_p};")
    };
    if hidden {
        out.push_str("H:true;");
    }
    out.push(';');
    out
}

/// Parse a standard `WIFI:S:<ssid>;T:<auth>;P:<psk>;H:<true|false>;;` QR code payload.
pub fn parse_wifi_qr(raw: &str) -> Option<WifiQr> {
    let trimmed = raw.trim();
    if trimmed.len() < 6 || !trimmed[..5].eq_ignore_ascii_case("wifi:") {
        return None;
    }
    let body = &trimmed[5..];
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    for ch in body.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == ';' {
            tokens.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }

    let mut out = WifiQr::default();
    for tok in tokens {
        if tok.is_empty() {
            continue;
        }
        let Some((k, v)) = tok.split_once(':') else {
            continue;
        };
        match k.trim().to_ascii_uppercase().as_str() {
            "S" => out.ssid = v.to_string(),
            "P" => out.password = v.to_string(),
            "T" => out.auth = v.trim().to_string(),
            "H" => out.hidden = matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1"),
            _ => {}
        }
    }
    if out.ssid.is_empty() {
        return None;
    }
    if out.auth.eq_ignore_ascii_case("nopass") {
        out.password.clear();
    }
    Some(out)
}

/// Keep the entire viewfinder and leave room for the bottom soft keys.
pub fn qr_layout() -> Layout {
    place_at(
        metric::WIFI_MODAL_W,
        metric::WIFI_QR_FRAME_H,
        metric::WIFI_MODAL_PAD,
        metric::WIFI_MODAL_PAD_B,
        metric::STATUS_BAR_H,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wifi::{detail_rows, DetailAct, Details, Family};

    #[test]
    fn scanner_is_centered_between_the_panel_edges_and_clears_both_bars() {
        let layout = qr_layout();
        assert_eq!(2 * layout.frame_x + layout.frame_w, i32::from(crate::PANEL_W));
        assert_eq!(layout.frame_y - metric::WIFI_TAB_H, metric::STATUS_BAR_H);
        assert!(layout.frame_y + layout.frame_h < i32::from(crate::PANEL_H) - metric::BUTTON_H);
        assert!(metric::WIFI_QR_VIEW_Y + metric::WIFI_QR_VIEW_H + 2 < layout.frame_h);
        assert!(metric::WIFI_QR_CODE + 4 < layout.frame_h, "the card clears the border");
        const { assert!(metric::WIFI_QR_CODE < metric::WIFI_QR_SHARE_X) };
    }

    fn sample_details() -> Details {
        Details {
            name: "Home".into(),
            ssid: "Home".into(),
            uuid: "test".into(),
            autoconnect: true,
            power_saving: false,
            unlimited_retries: false,
            hidden: false,
            password: "hunter2".into(),
            ipv4: Family {
                configured: String::new(),
                method: "auto".into(),
                gateway: "192.168.1.1".into(),
                dns: "1.1.1.1".into(),
                addresses: vec!["192.168.1.42/24".into()],
            },
            ipv6: Family::default(),
            known: true,
        }
    }

    #[test]
    fn wifi_qr_roundtrips_escaped_ssids_passphrases_open_and_hidden() {
        let encoded = format_wifi_qr("Cafe:5G;Guest\\1", "p@ss;w:rd,1\"2", true);
        let parsed = parse_wifi_qr(&encoded).expect("valid WIFI QR");
        assert_eq!(parsed.ssid, "Cafe:5G;Guest\\1");
        assert_eq!(parsed.password, "p@ss;w:rd,1\"2");
        assert_eq!(parsed.auth, "WPA");
        assert!(parsed.hidden);

        let open = format_wifi_qr("Airport Free", "", false);
        let open_parsed = parse_wifi_qr(&open).expect("valid open WIFI QR");
        assert_eq!(open_parsed.ssid, "Airport Free");
        assert!(open_parsed.password.is_empty());
        assert!(!open_parsed.hidden);

        // Rejects non-WIFI payloads so random barcodes do not attempt nmcli joins.
        assert!(parse_wifi_qr("https://kali.org").is_none());
        assert!(parse_wifi_qr("WIFI:T:WPA;;").is_none());

        // Known profile exposes Share Wi-Fi QR; unknown/loading profile omits it.
        let known = detail_rows(Some(&sample_details()), false, true, false);
        assert!(known.rows.iter().any(|r| r.act == DetailAct::ShareQr));
        let loading = detail_rows(None, true, false, false);
        assert!(!loading.rows.iter().any(|r| r.act == DetailAct::ShareQr));

        // QR modal clears the 13px status bar (`frame_y - WIFI_TAB_H >= STATUS_BAR_H`).
        let ql = qr_layout();
        assert!(ql.frame_y - metric::WIFI_TAB_H >= metric::STATUS_BAR_H);
    }
}
