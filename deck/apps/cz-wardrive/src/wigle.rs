use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use cz_cap::atomic_write_private;
use serde_json::json;

use crate::parse::Sighting;

pub const WIGLE_HEADER_1: &str = "WigleWifi-1.4,appRelease=cz-wardrive-1.0,model=CardputerZero,release=Kali-CZ,device=CardputerZero,display=320x170,board=RP3A0,brand=M5Stack";
pub const WIGLE_HEADER_2: &str = "MAC,SSID,AuthMode,FirstSeen,Channel,RSSI,CurrentLatitude,CurrentLongitude,AltitudeMeters,AccuracyMeters,Type";

fn sanitize_csv_text(field: &str) -> String {
    field.chars().filter(|&c| !c.is_control()).collect()
}

fn csv_escape(field: &str) -> String {
    let clean = sanitize_csv_text(field);
    if clean.contains([',', '"']) || clean.starts_with(' ') || clean.ends_with(' ') {
        format!("\"{}\"", clean.replace('"', "\"\""))
    } else {
        clean
    }
}

/// Normalize RFC3339 / ISO-8601 (`2026-12-21T10:15:00.000Z`) or unix epoch
/// timestamps to WiGLE CSV v1.4's `YYYY-MM-DD HH:MM:SS` UTC format.
pub fn normalize_wigle_timestamp(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(epoch) = s.parse::<u64>() {
            let (y, mo, d, h, mi, sec) = cz_kit::system::civil(epoch);
            return format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{sec:02}");
        }
    }
    let no_z = s.trim_end_matches('Z').trim_end_matches('z');
    let no_frac = no_z.split('.').next().unwrap_or(no_z);
    if let Some((date, time)) = no_frac.split_once('T') {
        return format!("{date} {time}");
    }
    no_frac.to_string()
}

pub fn format_wigle_csv(entries: &[Sighting]) -> String {
    let mut out = String::new();
    out.push_str(WIGLE_HEADER_1);
    out.push('\n');
    out.push_str(WIGLE_HEADER_2);
    out.push('\n');
    for e in entries {
        let lat = e.lat.map(|v| format!("{v:.6}")).unwrap_or_default();
        let lon = e.lon.map(|v| format!("{v:.6}")).unwrap_or_default();
        let alt = e.alt_m.map(|v| format!("{v:.1}")).unwrap_or_default();
        let acc = e
            .hdop
            .map(|v| format!("{:.1}", v * 3.0))
            .unwrap_or_default();
        let first_seen = normalize_wigle_timestamp(&e.first_seen);
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},{}\n",
            e.mac,
            csv_escape(&e.name),
            csv_escape(&e.auth_mode),
            csv_escape(&first_seen),
            e.channel,
            e.rssi,
            lat,
            lon,
            alt,
            acc,
            e.radio.wigle_type()
        ));
    }
    out
}

pub fn write_wigle_csv(dir: &Path, stamp: &str, entries: &[Sighting]) -> io::Result<PathBuf> {
    let filename = format!("wardrive_{stamp}.wiglecsv");
    let body = format_wigle_csv(entries);
    atomic_write_private(dir, &filename, body.as_bytes())
}

pub fn default_watchlist_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CZ_WARDRIVE_WATCHLIST").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    cz_kit::system::home().join(".config/czctl/wardrive-watchlist.txt")
}

pub fn load_watchlist(path: Option<&Path>) -> Vec<String> {
    let target = path
        .map(PathBuf::from)
        .unwrap_or_else(default_watchlist_path);
    fs::read_to_string(target)
        .ok()
        .map(|text| {
            text.lines()
                .map(|l| l.split('#').next().unwrap_or("").trim())
                .filter(|l| !l.is_empty())
                .map(|l| l.to_ascii_uppercase())
                .collect()
        })
        .unwrap_or_default()
}

pub fn matches_watchlist(watchlist: &[String], mac: &str, name: &str) -> bool {
    let mac_u = mac.to_ascii_uppercase();
    let name_u = name.to_ascii_uppercase();
    watchlist.iter().any(|pat| {
        mac_u == *pat || mac_u.starts_with(pat) || (!name_u.is_empty() && name_u.starts_with(pat))
    })
}

pub fn alerts_log_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CZ_WARDRIVE_ALERTS").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    cz_cap::user_runtime_dir().join("cz-wardrive-alerts.jsonl")
}

pub fn append_alert_event(entry: &Sighting) {
    let path = alerts_log_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let line = json!({
        "ts": entry.last_seen,
        "source": "cz-wardrive",
        "kind": "watchlist",
        "radio": entry.radio.wigle_type(),
        "mac": entry.mac,
        "ssid": entry.name,
        "rssi": entry.rssi,
        "lat": entry.lat,
        "lon": entry.lon,
    });
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
    {
        let _ = writeln!(f, "{line}");
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::RadioType;

    #[test]
    fn formats_wigle_csv_and_quotes_commas() {
        let entry = Sighting {
            mac: "AA:BB:CC:DD:EE:FF".into(),
            name: "Cafe, \"Guest\"".into(),
            auth_mode: "[WPA2-PSK-CCMP][ESS]".into(),
            channel: 6,
            freq_mhz: 2437,
            rssi: -61,
            radio: RadioType::Wifi,
            first_seen: "2026-12-21T10:15:00Z".into(),
            last_seen: "2026-12-21T10:15:00Z".into(),
            lat: Some(37.7749),
            lon: Some(-122.4194),
            alt_m: Some(15.0),
            hdop: Some(1.1),
            hits: 1,
            watch_hit: false,
        };
        let csv = format_wigle_csv(&[entry]);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines[0], WIGLE_HEADER_1);
        assert_eq!(lines[1], WIGLE_HEADER_2);
        assert_eq!(
            lines[2],
            "AA:BB:CC:DD:EE:FF,\"Cafe, \"\"Guest\"\"\",[WPA2-PSK-CCMP][ESS],2026-12-21 10:15:00,6,-61,37.774900,-122.419400,15.0,3.3,WIFI"
        );
    }

    #[test]
    fn sanitizes_control_chars_spaces_and_fractional_timestamps() {
        let entry = Sighting {
            mac: "11:22:33:44:55:66".into(),
            name: "  Weird\x00\r\n,SSID\"Test  ".into(),
            auth_mode: "[OPEN]\n".into(),
            channel: 11,
            freq_mhz: 2462,
            rssi: -70,
            radio: RadioType::Wifi,
            first_seen: "2026-12-21T10:15:00.000Z".into(),
            last_seen: "2026-12-21T10:15:00.000Z".into(),
            lat: None,
            lon: None,
            alt_m: None,
            hdop: None,
            hits: 1,
            watch_hit: false,
        };
        let csv = format_wigle_csv(&[entry]);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[2],
            "11:22:33:44:55:66,\"  Weird,SSID\"\"Test  \",[OPEN],2026-12-21 10:15:00,11,-70,,,,,WIFI"
        );
        assert_eq!(
            normalize_wigle_timestamp("1797848100"),
            "2026-12-21 10:15:00"
        );
    }

    #[test]
    fn watchlist_matches_mac_and_ssid_prefix() {
        let list = vec!["DE:AD:BE:EF:00:01".into(), "CORPNET".into()];
        assert!(matches_watchlist(&list, "de:ad:be:ef:00:01", "Other"));
        assert!(matches_watchlist(
            &list,
            "00:11:22:33:44:55",
            "CorpNet-Guest"
        ));
        assert!(!matches_watchlist(&list, "00:11:22:33:44:55", "HomeWiFi"));
    }
}
