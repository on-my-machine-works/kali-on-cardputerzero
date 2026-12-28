//! GPX 1.1 track export alongside WiGLE CSV v1.4.

use std::path::{Path, PathBuf};

use cz_cap::atomic_write_private;
use cz_cap::gpsd::{format_utc_rfc3339, parse_rfc3339_utc};
use cz_cap::loot::{self, LootDir};
use cz_kit::system::{is_vault_locked_error, CapturePathError};
use serde::{Deserialize, Serialize};

use crate::parse::Sighting;

pub const CAPTURES_SUBDIR: &str = "cz-wardrive";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackPoint {
    pub lat: f64,
    pub lon: f64,
    pub ele: Option<f64>,
    pub time: Option<String>,
    pub name: Option<String>,
}

pub fn valid_coord(lat: f64, lon: f64) -> bool {
    lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
}

/// Drops control characters too: XML 1.0 does not allow them.
pub fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_control() {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// UTC timestamps or unix seconds, as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn normalize_gpx_time(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return s.parse::<i64>().ok().map(format_utc_rfc3339);
    }
    parse_rfc3339_utc(s).map(format_utc_rfc3339)
}

pub fn track_points_from_sightings(entries: &[Sighting]) -> Vec<TrackPoint> {
    let mut pts: Vec<(&Sighting, TrackPoint)> = entries
        .iter()
        .filter_map(|s| {
            let (lat, lon) = (s.lat?, s.lon?);
            if !valid_coord(lat, lon) {
                return None;
            }
            let time =
                normalize_gpx_time(&s.first_seen).or_else(|| normalize_gpx_time(&s.last_seen));
            let name = (!s.name.trim().is_empty()).then(|| s.name.clone());
            Some((
                s,
                TrackPoint {
                    lat,
                    lon,
                    ele: s.alt_m.filter(|v| v.is_finite()),
                    time,
                    name,
                },
            ))
        })
        .collect();
    pts.sort_by(|(a, ap), (b, bp)| {
        ap.time
            .as_deref()
            .unwrap_or("")
            .cmp(bp.time.as_deref().unwrap_or(""))
            .then_with(|| a.mac.cmp(&b.mac))
    });
    pts.into_iter().map(|(_, p)| p).collect()
}

pub fn format_gpx_track(track_name: &str, points: &[TrackPoint]) -> String {
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(
        "<gpx version=\"1.1\" creator=\"cz-wardrive\" xmlns=\"http://www.topografix.com/GPX/1/1\">\n",
    );
    out.push_str("  <trk>\n");
    out.push_str(&format!("    <name>{}</name>\n", xml_escape(track_name)));

    let valid: Vec<&TrackPoint> = points
        .iter()
        .filter(|p| valid_coord(p.lat, p.lon))
        .collect();
    if valid.is_empty() {
        out.push_str("    <trkseg></trkseg>\n");
    } else {
        out.push_str("    <trkseg>\n");
        for p in valid {
            out.push_str(&format!(
                "      <trkpt lat=\"{:.6}\" lon=\"{:.6}\">\n",
                p.lat, p.lon
            ));
            if let Some(ele) = p.ele.filter(|v| v.is_finite()) {
                out.push_str(&format!("        <ele>{ele:.1}</ele>\n"));
            }
            if let Some(time) = p.time.as_deref().and_then(normalize_gpx_time) {
                out.push_str(&format!("        <time>{time}</time>\n"));
            }
            if let Some(name) = p.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                out.push_str(&format!("        <name>{}</name>\n", xml_escape(name)));
            }
            out.push_str("      </trkpt>\n");
        }
        out.push_str("    </trkseg>\n");
    }

    out.push_str("  </trk>\n");
    out.push_str("</gpx>\n");
    out
}

fn map_io_err(err: std::io::Error) -> CapturePathError {
    if is_vault_locked_error(&err) {
        CapturePathError::VaultLocked
    } else {
        CapturePathError::Io(err)
    }
}

pub fn write_gpx_track(
    dir: &Path,
    stamp: &str,
    track_name: &str,
    points: &[TrackPoint],
) -> Result<PathBuf, CapturePathError> {
    let filename = format!("wardrive_{stamp}.gpx");
    let body = format_gpx_track(track_name, points);
    atomic_write_private(dir, &filename, body.as_bytes()).map_err(map_io_err)
}

pub fn export_gpx_track(
    stamp: &str,
    track_name: &str,
    points: &[TrackPoint],
) -> Result<(PathBuf, LootDir), CapturePathError> {
    let dir = loot::resolve(CAPTURES_SUBDIR).map_err(map_io_err)?;
    let path = write_gpx_track(&dir.path, stamp, track_name, points)?;
    Ok((path, dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::RadioType;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn serializes_valid_gpx_11_with_elevation_and_utc_time() {
        let points = vec![
            TrackPoint {
                lat: 37.774929,
                lon: -122.419416,
                ele: Some(18.4),
                time: Some("2026-12-21T10:15:00.250Z".into()),
                name: Some("Start".into()),
            },
            TrackPoint {
                lat: 37.775500,
                lon: -122.418800,
                ele: None,
                time: Some("1797848160".into()),
                name: None,
            },
        ];
        let xml = format_gpx_track("cz-wardrive demo", &points);
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
        assert!(xml.contains("xmlns=\"http://www.topografix.com/GPX/1/1\""));
        assert!(xml.contains("<trk>\n    <name>cz-wardrive demo</name>\n    <trkseg>\n"));
        assert!(xml.contains("<trkpt lat=\"37.774929\" lon=\"-122.419416\">"));
        assert!(xml.contains("<ele>18.4</ele>"));
        assert!(xml.contains("<time>2026-12-21T10:15:00Z</time>"));
        assert!(xml.contains("<name>Start</name>"));
        assert!(xml.contains("<trkpt lat=\"37.775500\" lon=\"-122.418800\">"));
        assert!(xml.contains("<time>2026-12-21T10:16:00Z</time>"));
        assert!(xml.ends_with("    </trkseg>\n  </trk>\n</gpx>\n"));
    }

    #[test]
    fn handles_empty_and_invalid_fixes_cleanly() {
        let empty = format_gpx_track("Empty Run", &[]);
        assert!(empty.contains("<trkseg></trkseg>"));
        assert!(!empty.contains("<trkpt"));

        let bad = vec![
            TrackPoint {
                lat: f64::NAN,
                lon: -122.0,
                ele: None,
                time: None,
                name: None,
            },
            TrackPoint {
                lat: 91.0,
                lon: 0.0,
                ele: None,
                time: None,
                name: None,
            },
            TrackPoint {
                lat: 0.0,
                lon: f64::INFINITY,
                ele: Some(f64::NAN),
                time: Some("not-a-timestamp".into()),
                name: None,
            },
        ];
        let xml = format_gpx_track("Invalid Only", &bad);
        assert!(xml.contains("<trkseg></trkseg>"));
        assert!(!xml.contains("<trkpt"));
    }

    #[test]
    fn escapes_special_xml_characters_and_strips_controls() {
        let points = vec![TrackPoint {
            lat: 37.7749,
            lon: -122.4194,
            ele: Some(f64::NAN),
            time: Some("bad-time".into()),
            name: Some("A&B <\"C\"> 'D'\x00\x07\n".into()),
        }];
        let xml = format_gpx_track("Ops <1> & \"2\" '3'\x00", &points);
        assert!(xml.contains("<name>Ops &lt;1&gt; &amp; &quot;2&quot; &apos;3&apos;</name>"));
        assert!(xml.contains("<name>A&amp;B &lt;&quot;C&quot;&gt; &apos;D&apos;</name>"));
        assert!(!xml.contains("<ele>"));
        assert!(!xml.contains("<time>"));
        assert!(!xml.contains('\x00'));
    }

    #[test]
    fn writes_atomically_with_private_modes_and_session_routing() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _g = ENV_LOCK.lock().unwrap();

        let base = std::env::temp_dir().join(format!("cz-wardrive-gpx-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let cap_root = base.join("captures");
        let tmp_root = base.join("tmp-loot");
        let hub_path = base.join("cz-targets.json");
        fs::create_dir_all(&base).unwrap();
        fs::write(&hub_path, r#"{"active_session":"field-gpx"}"#).unwrap();

        let prev_cap = std::env::var_os("CZ_CAPTURES_DIR");
        let prev_tmp = std::env::var_os("CZ_LOOT_TMPFS_DIR");
        let prev_hub = std::env::var_os("CZ_HUB_PATH");
        let prev_vault = std::env::var_os("CZ_MOCK_VAULT");
        std::env::set_var("CZ_CAPTURES_DIR", &cap_root);
        std::env::set_var("CZ_LOOT_TMPFS_DIR", &tmp_root);
        std::env::set_var("CZ_HUB_PATH", &hub_path);
        std::env::set_var("CZ_MOCK_VAULT", "open");

        let points = vec![TrackPoint {
            lat: 37.7749,
            lon: -122.4194,
            ele: Some(12.0),
            time: Some("2026-12-21T10:15:00Z".into()),
            name: None,
        }];
        let (path, loot_dir) = export_gpx_track("20261221-101500", "session-track", &points).unwrap();
        assert_eq!(loot_dir.mode, cz_cap::StorageMode::Vault);
        assert_eq!(
            path,
            cap_root.join("sessions/field-gpx/artifacts/cz-wardrive/wardrive_20261221-101500.gpx")
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let files: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(
            files.len(),
            1,
            "no temporary file should remain after rename"
        );

        std::env::set_var("CZ_MOCK_VAULT", "locked");
        let (locked_path, locked_dir) =
            export_gpx_track("20261221-101600", "locked-track", &points).unwrap();
        assert_eq!(locked_dir.mode, cz_cap::StorageMode::TmpfsFallback);
        assert_eq!(
            locked_path,
            tmp_root.join("cz-wardrive/wardrive_20261221-101600.gpx")
        );
        assert_eq!(
            fs::metadata(&locked_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        match prev_cap {
            Some(v) => std::env::set_var("CZ_CAPTURES_DIR", v),
            None => std::env::remove_var("CZ_CAPTURES_DIR"),
        }
        match prev_tmp {
            Some(v) => std::env::set_var("CZ_LOOT_TMPFS_DIR", v),
            None => std::env::remove_var("CZ_LOOT_TMPFS_DIR"),
        }
        match prev_hub {
            Some(v) => std::env::set_var("CZ_HUB_PATH", v),
            None => std::env::remove_var("CZ_HUB_PATH"),
        }
        match prev_vault {
            Some(v) => std::env::set_var("CZ_MOCK_VAULT", v),
            None => std::env::remove_var("CZ_MOCK_VAULT"),
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn synthesizes_sorted_track_points_from_sightings() {
        let mk = |mac: &str, ts: &str, lat: Option<f64>, lon: Option<f64>| Sighting {
            mac: mac.into(),
            name: "AP & <1>".into(),
            auth_mode: "[OPEN]".into(),
            channel: 1,
            freq_mhz: 2412,
            rssi: -60,
            radio: RadioType::Wifi,
            first_seen: ts.into(),
            last_seen: ts.into(),
            lat,
            lon,
            alt_m: Some(5.0),
            hdop: Some(1.0),
            hits: 1,
            watch_hit: false,
        };
        let pts = track_points_from_sightings(&[
            mk(
                "AA:AA:AA:AA:AA:02",
                "2026-12-21T10:16:00Z",
                Some(37.2),
                Some(-122.2),
            ),
            mk("AA:AA:AA:AA:AA:03", "2026-12-21T10:14:00Z", None, None),
            mk(
                "AA:AA:AA:AA:AA:01",
                "2026-12-21T10:15:00Z",
                Some(37.1),
                Some(-122.1),
            ),
        ]);
        assert_eq!(pts.len(), 2);
        assert_eq!(pts[0].lat, 37.1);
        assert_eq!(pts[1].lat, 37.2);
    }

    #[test]
    fn maps_eperm_to_vault_locked() {
        let err = map_io_err(std::io::Error::from_raw_os_error(libc::EPERM));
        assert!(err.is_vault_locked());
    }
}
