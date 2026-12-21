use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RadioType {
    Wifi,
    Ble,
}

impl RadioType {
    pub fn wigle_type(self) -> &'static str {
        match self {
            Self::Wifi => "WIFI",
            Self::Ble => "BLE",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Wifi => "Wi-Fi",
            Self::Ble => "BLE",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sighting {
    pub mac: String,
    pub name: String,
    pub auth_mode: String,
    pub channel: u16,
    pub freq_mhz: u16,
    pub rssi: i32,
    pub radio: RadioType,
    pub first_seen: String,
    pub last_seen: String,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub alt_m: Option<f64>,
    pub hdop: Option<f64>,
    pub hits: u32,
    pub watch_hit: bool,
}

impl Sighting {
    pub fn display_name(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        let tail = self.mac.get(9..).unwrap_or(&self.mac);
        match self.radio {
            RadioType::Wifi => format!("Hidden_{tail}"),
            RadioType::Ble => self.mac.clone(),
        }
    }
}

pub fn freq_to_channel(freq_mhz: u16) -> u16 {
    match freq_mhz {
        2484 => 14,
        2412..=2472 => (freq_mhz - 2407) / 5,
        5180..=5885 => (freq_mhz - 5000) / 5,
        5955..=7115 => (freq_mhz - 5950) / 5,
        _ => 0,
    }
}

pub fn short_auth(auth_mode: &str, radio: RadioType) -> &'static str {
    if radio == RadioType::Ble {
        return "BLE";
    }
    if auth_mode.contains("WPA3") && auth_mode.contains("WPA2") {
        "WPA2/3"
    } else if auth_mode.contains("WPA3") {
        "WPA3-SAE"
    } else if auth_mode.contains("EAP") {
        "WPA2-EAP"
    } else if auth_mode.contains("WPA2") {
        "WPA2-PSK"
    } else if auth_mode.contains("WPA") {
        "WPA"
    } else if auth_mode.contains("WEP") {
        "WEP"
    } else {
        "OPEN"
    }
}

pub fn parse_iw_scan(text: &str) -> Vec<Sighting> {
    let mut out = Vec::new();
    let mut cur: Option<Sighting> = None;
    let mut has_rsn = false;
    let mut has_wpa = false;
    let mut has_sae = false;
    let mut has_eap = false;
    let mut has_psk = false;
    let mut has_wps = false;
    let mut has_priv = false;
    let mut in_rsn = false;
    let mut in_wpa = false;

    let flush = |cur: &mut Option<Sighting>,
                 out: &mut Vec<Sighting>,
                 rsn: bool,
                 wpa: bool,
                 sae: bool,
                 eap: bool,
                 psk: bool,
                 wps: bool,
                 prv: bool| {
        let Some(mut s) = cur.take() else { return };
        if s.channel == 0 && s.freq_mhz != 0 {
            s.channel = freq_to_channel(s.freq_mhz);
        }
        let mut auth = String::new();
        if rsn {
            if sae {
                auth.push_str("[WPA3-SAE-CCMP]");
            }
            if psk {
                auth.push_str("[WPA2-PSK-CCMP]");
            } else if eap {
                auth.push_str("[WPA2-EAP-CCMP]");
            } else if !sae {
                auth.push_str("[WPA2-CCMP]");
            }
        } else if wpa {
            if eap {
                auth.push_str("[WPA-EAP-TKIP]");
            } else {
                auth.push_str("[WPA-PSK-TKIP]");
            }
        } else if prv {
            auth.push_str("[WEP]");
        }
        if wps {
            auth.push_str("[WPS]");
        }
        auth.push_str("[ESS]");
        s.auth_mode = auth;
        out.push(s);
    };

    for raw in text.lines() {
        if let Some(rest) = raw.strip_prefix("BSS ") {
            flush(
                &mut cur, &mut out, has_rsn, has_wpa, has_sae, has_eap, has_psk, has_wps, has_priv,
            );
            has_rsn = false;
            has_wpa = false;
            has_sae = false;
            has_eap = false;
            has_psk = false;
            has_wps = false;
            has_priv = false;
            in_rsn = false;
            in_wpa = false;
            let bssid = rest
                .split(['(', ' '])
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_uppercase();
            if bssid.len() == 17 {
                cur = Some(Sighting {
                    mac: bssid,
                    name: String::new(),
                    auth_mode: String::new(),
                    channel: 0,
                    freq_mhz: 0,
                    rssi: -100,
                    radio: RadioType::Wifi,
                    first_seen: String::new(),
                    last_seen: String::new(),
                    lat: None,
                    lon: None,
                    alt_m: None,
                    hdop: None,
                    hits: 1,
                    watch_hit: false,
                });
            }
            continue;
        }
        let Some(s) = cur.as_mut() else { continue };
        let t = raw.trim();
        let indent = raw.len() - raw.trim_start().len();
        if indent <= 1 && !t.starts_with('*') {
            in_rsn = false;
            in_wpa = false;
        }
        if let Some(f) = t.strip_prefix("freq:") {
            s.freq_mhz = f
                .trim()
                .split('.')
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        } else if let Some(sig) = t.strip_prefix("signal:") {
            s.rssi = sig
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<f32>().ok())
                .map(|v| v.round() as i32)
                .unwrap_or(-100);
        } else if let Some(ssid) = t.strip_prefix("SSID:") {
            s.name = ssid.trim().to_string();
        } else if let Some(ch) = t.strip_prefix("DS Parameter set: channel") {
            s.channel = ch.trim().parse().unwrap_or(0);
        } else if t.starts_with("capability:") && t.contains("Privacy") {
            has_priv = true;
        } else if t.starts_with("RSN:") {
            has_rsn = true;
            in_rsn = true;
            in_wpa = false;
        } else if t.starts_with("WPA:") {
            has_wpa = true;
            in_wpa = true;
            in_rsn = false;
        } else if t.starts_with("WPS:") {
            has_wps = true;
        } else if (in_rsn || in_wpa) && t.contains("Authentication suites:") {
            if t.contains("SAE") {
                has_sae = true;
            }
            if t.contains("PSK") {
                has_psk = true;
            }
            if t.contains("802.1X") || t.contains("EAP") {
                has_eap = true;
            }
        }
    }
    flush(
        &mut cur, &mut out, has_rsn, has_wpa, has_sae, has_eap, has_psk, has_wps, has_priv,
    );
    out
}

fn parse_rssi_value(text: &str) -> Option<i32> {
    if let Some(idx) = text.find('(') {
        let end = text[idx + 1..].find(')')?;
        return text[idx + 1..idx + 1 + end].trim().parse::<i32>().ok();
    }
    text.split_whitespace().next()?.parse::<i32>().ok()
}

pub fn parse_bt_devices(text: &str) -> Vec<Sighting> {
    let mut out: Vec<Sighting> = Vec::new();
    let mut last_idx: Option<usize> = None;

    let upsert = |out: &mut Vec<Sighting>, mac: &str, name: &str, rssi: Option<i32>| -> usize {
        let norm = mac.trim().to_ascii_uppercase();
        if let Some(idx) = out.iter().position(|e| e.mac == norm) {
            if !name.is_empty() && name != norm && out[idx].name.is_empty() {
                out[idx].name = name.to_string();
            }
            if let Some(r) = rssi {
                out[idx].rssi = r;
            }
            idx
        } else {
            let clean_name = if name.eq_ignore_ascii_case(&norm)
                || name.replace(':', "-") == norm.replace(':', "-")
            {
                String::new()
            } else {
                name.to_string()
            };
            out.push(Sighting {
                mac: norm,
                name: clean_name,
                auth_mode: "[BTLE]".into(),
                channel: 0,
                freq_mhz: 2402,
                rssi: rssi.unwrap_or(-90),
                radio: RadioType::Ble,
                first_seen: String::new(),
                last_seen: String::new(),
                lat: None,
                lon: None,
                alt_m: None,
                hdop: None,
                hits: 1,
                watch_hit: false,
            });
            out.len() - 1
        }
    };

    for raw in text.lines() {
        let t = raw.trim();
        let body = t
            .strip_prefix("[NEW] ")
            .or_else(|| t.strip_prefix("[CHG] "))
            .unwrap_or(t);
        if let Some(rest) = body.strip_prefix("Device ") {
            let Some((mac, tail)) = rest.split_once(' ') else {
                continue;
            };
            if mac.len() != 17 {
                continue;
            }
            if let Some(rssi_part) = tail.strip_prefix("RSSI:") {
                let idx = upsert(&mut out, mac, "", parse_rssi_value(rssi_part));
                last_idx = Some(idx);
            } else {
                let idx = upsert(&mut out, mac, tail.trim(), None);
                last_idx = Some(idx);
            }
        } else if let Some(rssi_part) = t.strip_prefix("RSSI:") {
            if let (Some(idx), Some(r)) = (last_idx, parse_rssi_value(rssi_part)) {
                out[idx].rssi = r;
            }
        }
    }
    out
}

fn format_bssid(raw: &str) -> String {
    let hex: String = raw
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if hex.len() != 12 {
        return raw.trim().to_ascii_uppercase();
    }
    format!(
        "{}:{}:{}:{}:{}:{}",
        &hex[0..2],
        &hex[2..4],
        &hex[4..6],
        &hex[6..8],
        &hex[8..10],
        &hex[10..12]
    )
}

pub fn parse_hcxnmealog_tsv(line: &str) -> Option<Sighting> {
    let cols: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
    if cols.len() < 16 {
        return None;
    }
    let epoch: i64 = cols[0].trim().parse().ok()?;
    let mac = format_bssid(cols[1]);
    if mac.len() != 17 {
        return None;
    }
    let name = cols[2].trim().to_string();
    let enc = cols[4].trim().to_ascii_lowercase();
    let rsn = cols[5].trim();
    let wpa = cols[6].trim();
    let auth_mode = if rsn != "0" && !rsn.is_empty() {
        "[WPA2-PSK-CCMP][ESS]"
    } else if wpa != "0" && !wpa.is_empty() {
        "[WPA-PSK-TKIP][ESS]"
    } else if enc.contains("open") {
        "[ESS]"
    } else {
        "[WPA2-CCMP][ESS]"
    }
    .to_string();
    let freq_mhz: u16 = cols[7].trim().parse().unwrap_or(0);
    let channel: u16 = cols[8]
        .trim()
        .parse()
        .unwrap_or_else(|_| freq_to_channel(freq_mhz));
    let rssi: i32 = cols[9].trim().parse().unwrap_or(-100);
    let lat: Option<f64> = cols[10]
        .trim()
        .parse()
        .ok()
        .filter(|&v: &f64| v.abs() > 0.0001);
    let lon: Option<f64> = cols[11]
        .trim()
        .parse()
        .ok()
        .filter(|&v: &f64| v.abs() > 0.0001);
    let alt_m: Option<f64> = cols[12].trim().parse().ok();
    let hdop: Option<f64> = cols[15].trim().parse().ok();
    let ts = cz_cap::gpsd::format_utc_rfc3339(epoch);
    Some(Sighting {
        mac,
        name,
        auth_mode,
        channel,
        freq_mhz,
        rssi,
        radio: RadioType::Wifi,
        first_seen: ts.clone(),
        last_seen: ts,
        lat,
        lon,
        alt_m,
        hdop,
        hits: 1,
        watch_hit: false,
    })
}

pub fn detect_external_wifi_ifaces() -> Vec<String> {
    if let Ok(ov) = std::env::var("CZ_WARDRIVE_EXT_IFACE") {
        let trimmed = ov.trim();
        if trimmed.is_empty() || trimmed == "none" {
            return Vec::new();
        }
        return trimmed
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
    }
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(Path::new("/sys/class/net")) else {
        return out;
    };
    for entry in rd.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name == "wlan0" || name == "lo" {
            continue;
        }
        let p = entry.path();
        if p.join("wireless").exists() || p.join("phy80211").exists() {
            out.push(name);
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_iw_scan_fixture() {
        let text = cz_runner::fixture::read_fixture("wardrive/iw_scan.txt").unwrap();
        let aps = parse_iw_scan(&text);
        assert_eq!(aps.len(), 6);
        assert_eq!(aps[0].name, "CorpNet-Guest");
        assert_eq!(aps[0].channel, 6);
        assert_eq!(aps[0].rssi, -54);
        assert!(aps[0].auth_mode.contains("WPA2-PSK"));
        assert!(aps.iter().any(|a| a.auth_mode.contains("WPA3-SAE")));
        assert!(aps.iter().any(|a| a.auth_mode.contains("WPA2-EAP")));
        assert!(aps.iter().any(|a| a.name.is_empty()));
    }

    #[test]
    fn parses_bt_and_tsv_fixtures() {
        let bt = cz_runner::fixture::read_fixture("wardrive/bt_devices.txt").unwrap();
        let devs = parse_bt_devices(&bt);
        assert_eq!(devs.len(), 4);
        assert_eq!(devs[0].rssi, -58);

        let tsv = cz_runner::fixture::read_fixture("wardrive/hcxnmealog.tsv").unwrap();
        let rows: Vec<Sighting> = tsv.lines().filter_map(parse_hcxnmealog_tsv).collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].mac, "AA:BB:CC:11:22:33");
        assert!(rows[0].lat.is_some() && rows[0].lon.is_some());
    }
}
