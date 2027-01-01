//! On-demand `hcxpcapngtool` conversion for saved `.pcapng` handshake captures.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use cz_cap::atomic_write_private;
use cz_cap::loot::{self, read_bounded_nofollow, LootDir, StorageMode};
use cz_hub::{Kind, Target};
use cz_runner::{Collected, Spec};
use serde::Serialize;

use crate::gpx::{self, TrackPoint};
use crate::parse::{freq_to_channel, RadioType, Sighting};
use crate::state::APP;
use crate::wigle;

pub const HCXPCAPNGTOOL_BIN: &str = "/usr/bin/hcxpcapngtool";
pub const CONVERT_TIMEOUT: Duration = Duration::from_secs(15);
pub const QR_FERRY_MAX_BYTES: u64 = 4096;

const TMPFS_PCAP_MAX_BYTES: u64 = 16 * 1024 * 1024;
const DISK_PCAP_MAX_BYTES: u64 = 512 * 1024 * 1024;
const MAX_HASH_READ_BYTES: u64 = 4 * 1024 * 1024;
const MAX_AUX_READ_BYTES: u64 = 8 * 1024 * 1024;

const FALLBACK_FIXTURE_HC22000: &str = include_str!("../../../fixtures/wardrive/sample.hc22000");

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExistingHashes {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub pmkid_count: usize,
    pub eapol_count: usize,
    pub targets: Vec<(String, String)>,
}

impl ExistingHashes {
    pub fn total(&self) -> usize {
        self.pmkid_count + self.eapol_count
    }

    pub fn qr_ferry_ready(&self) -> bool {
        self.size_bytes > 0 && self.size_bytes <= QR_FERRY_MAX_BYTES
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CaptureFile {
    pub file_name: String,
    pub stem: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub modified_secs: u64,
    pub existing_hc22000: Option<ExistingHashes>,
    pub checked_zero: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Hc22000Summary {
    pub pmkid_count: usize,
    pub eapol_count: usize,
    pub valid_lines: Vec<String>,
    pub targets: Vec<(String, String)>,
}

impl Hc22000Summary {
    pub fn total(&self) -> usize {
        self.pmkid_count + self.eapol_count
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConvertReport {
    pub ok: bool,
    pub input_name: String,
    pub stem: String,
    pub storage: String,
    pub pmkid_count: usize,
    pub eapol_count: usize,
    pub total_hashes: usize,
    pub hc22000_path: Option<PathBuf>,
    pub hc22000_bytes: u64,
    pub qr_ferry_ready: bool,
    pub gpx_path: Option<PathBuf>,
    pub gpx_points: usize,
    pub wigle_path: Option<PathBuf>,
    pub wigle_aps: usize,
    pub targets: Vec<(String, String)>,
    pub status: String,
}

pub fn storage_label(mode: StorageMode) -> &'static str {
    match mode {
        StorageMode::TmpfsFallback => "tmpfs",
        StorageMode::Vault => "vault",
        StorageMode::Local => "local",
    }
}

/// Returns the stem of a name that is safe in a path and on a command line.
pub fn validate_capture_filename(name: &str) -> Result<String, String> {
    if name.is_empty() || name.len() > 128 {
        return Err("invalid capture filename length".into());
    }
    if name.starts_with('-') || name.starts_with('.') {
        return Err(format!("refusing capture filename '{name}'"));
    }
    if name.contains(['/', '\\', '\0']) || name.chars().any(char::is_control) {
        return Err(format!("invalid characters in capture filename '{name}'"));
    }
    let p = Path::new(name);
    if p.file_name() != Some(OsStr::new(name)) {
        return Err(format!(
            "capture filename '{name}' must not contain path segments"
        ));
    }
    let Some(ext) = p.extension().and_then(|e| e.to_str()) else {
        return Err(format!("capture '{name}' lacks a pcapng extension"));
    };
    if !matches!(ext.to_ascii_lowercase().as_str(), "pcapng" | "pcap" | "cap") {
        return Err(format!("unsupported capture extension '.{ext}'"));
    }
    let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
        return Err(format!("invalid capture stem in '{name}'"));
    };
    if stem.is_empty() || stem.starts_with('-') || stem.starts_with('.') {
        return Err(format!("invalid capture stem '{stem}'"));
    }
    Ok(stem.to_string())
}

fn verify_regular_single_link(path: &Path, max_bytes: u64) -> Result<u64, String> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let meta = f
        .metadata()
        .map_err(|e| format!("stat {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("'{}' is not a regular file", path.display()));
    }
    if meta.nlink() != 1 {
        return Err(format!("refusing hardlinked file '{}'", path.display()));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "'{}' exceeds {} MiB limit",
            path.display(),
            max_bytes / (1024 * 1024)
        ));
    }
    Ok(meta.len())
}

/// Builds `hcxpcapngtool` arguments with `--` and an anchored input path so a filename
/// can never be interpreted as an option.
pub fn build_hcxpcapngtool_args(
    hc_out: &Path,
    nmea_out: Option<&Path>,
    csv_out: Option<&Path>,
    pcap_in: &Path,
) -> Result<Vec<String>, String> {
    let name = pcap_in
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "invalid capture path".to_string())?;
    validate_capture_filename(name)?;
    let raw_in = pcap_in.display().to_string();
    let safe_in = if pcap_in.is_absolute() || raw_in.starts_with("./") {
        raw_in
    } else {
        format!("./{raw_in}")
    };
    if safe_in.starts_with('-') {
        return Err("refusing option-like input path".into());
    }
    let mut args = vec!["-o".to_string(), hc_out.display().to_string()];
    if let Some(nmea) = nmea_out {
        args.push(format!("--nmea-out={}", nmea.display()));
    }
    if let Some(csv) = csv_out {
        args.push(format!("--csv={}", csv.display()));
    }
    args.push("--".to_string());
    args.push(safe_in);
    Ok(args)
}

fn is_exact_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_even_hex(s: &str, min_len: usize, max_len: usize) -> bool {
    s.len() >= min_len
        && s.len() <= max_len
        && s.len().is_multiple_of(2)
        && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn format_mac_colon_upper(hex12: &str) -> String {
    let u = hex12.to_ascii_uppercase();
    format!(
        "{}:{}:{}:{}:{}:{}",
        &u[0..2],
        &u[2..4],
        &u[4..6],
        &u[6..8],
        &u[8..10],
        &u[10..12]
    )
}

fn decode_essid_hex(hex: &str) -> String {
    if hex.is_empty() || !hex.len().is_multiple_of(2) {
        return String::new();
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    let raw = hex.as_bytes();
    let mut i = 0;
    while i + 1 < raw.len() {
        let Ok(s) = std::str::from_utf8(&raw[i..i + 2]) else {
            return String::new();
        };
        let Ok(b) = u8::from_str_radix(s, 16) else {
            return String::new();
        };
        bytes.push(b);
        i += 2;
    }
    String::from_utf8_lossy(&bytes)
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn parse_hc22000(text: &str) -> Hc22000Summary {
    let mut summary = Hc22000Summary::default();
    for raw in text.lines() {
        // `--add-timestamp` adds columns.
        let token = raw.split_whitespace().next().unwrap_or("").trim();
        if token.is_empty() {
            continue;
        }
        let parts: Vec<&str> = token.split('*').collect();
        if parts.len() != 9 || parts[0] != "WPA" {
            continue;
        }
        let kind = parts[1];
        if !matches!(kind, "01" | "02") {
            continue;
        }
        if !is_exact_hex(parts[2], 32)
            || !is_exact_hex(parts[3], 12)
            || !is_exact_hex(parts[4], 12)
            || !is_even_hex(parts[5], 0, 64)
            || !is_exact_hex(parts[8], 2)
        {
            continue;
        }
        if kind == "02" && (!is_exact_hex(parts[6], 64) || !is_even_hex(parts[7], 32, 4096)) {
            continue;
        }
        if kind == "01"
            && (!parts[6].is_empty() && !is_even_hex(parts[6], 2, 128)
                || !parts[7].is_empty() && !is_even_hex(parts[7], 2, 4096))
        {
            continue;
        }
        let line = token.to_string();
        if summary.valid_lines.contains(&line) {
            continue;
        }
        match kind {
            "01" => summary.pmkid_count += 1,
            "02" => summary.eapol_count += 1,
            _ => unreachable!(),
        }
        let bssid = format_mac_colon_upper(parts[3]);
        let essid = decode_essid_hex(parts[5]);
        if !summary.targets.iter().any(|(b, _)| b == &bssid) {
            summary.targets.push((bssid, essid));
        }
        summary.valid_lines.push(line);
    }
    summary
}

fn inspect_existing_hc22000(dir: &Path, stem: &str) -> Option<ExistingHashes> {
    let path = dir.join(format!("{stem}.hc22000"));
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let bytes = read_bounded_nofollow(&path, MAX_HASH_READ_BYTES).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let parsed = parse_hc22000(&text);
    if parsed.total() == 0 {
        return None;
    }
    Some(ExistingHashes {
        path,
        size_bytes: meta.len(),
        pmkid_count: parsed.pmkid_count,
        eapol_count: parsed.eapol_count,
        targets: parsed.targets,
    })
}

/// Newest first.
pub fn list_pcapng_captures(dir: &Path) -> Vec<CaptureFile> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(stem) = validate_capture_filename(&file_name) else {
            continue;
        };
        if !file_name.to_ascii_lowercase().ends_with(".pcapng") {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.nlink() != 1 {
            continue;
        }
        let modified_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let existing_hc22000 = inspect_existing_hc22000(dir, &stem);
        out.push(CaptureFile {
            file_name,
            stem,
            path,
            size_bytes: meta.len(),
            modified_secs,
            existing_hc22000,
            checked_zero: false,
        });
    }
    out.sort_by(|a, b| {
        b.modified_secs
            .cmp(&a.modified_secs)
            .then_with(|| b.file_name.cmp(&a.file_name))
    });
    out
}

fn verify_nmea_checksum(line: &str) -> Option<&str> {
    let s = line.trim();
    let body = s.strip_prefix('$')?;
    if let Some((payload, csum)) = body.rsplit_once('*') {
        if csum.len() != 2 {
            return None;
        }
        let want = u8::from_str_radix(csum, 16).ok()?;
        let got = payload.bytes().fold(0u8, |acc, b| acc ^ b);
        (got == want).then_some(payload)
    } else {
        Some(body)
    }
}

fn parse_nmea_coord(raw: &str, hemi: &str, is_lon: bool) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let val: f64 = s.parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let deg = (val / 100.0).floor();
    let min = val - deg * 100.0;
    if !(0.0..60.0).contains(&min) {
        return None;
    }
    let mut dec = deg + min / 60.0;
    match (is_lon, hemi.trim()) {
        (false, "N") | (true, "E") => {}
        (false, "S") | (true, "W") => dec = -dec,
        _ => return None,
    }
    if is_lon && !(-180.0..=180.0).contains(&dec) {
        return None;
    }
    if !is_lon && !(-90.0..=90.0).contains(&dec) {
        return None;
    }
    Some(dec)
}

fn parse_nmea_hms(raw: &str) -> Option<(u8, u8, u8)> {
    let core = raw.trim().split('.').next().unwrap_or("");
    if core.len() < 6 || !core[..6].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hh: u8 = core[0..2].parse().ok()?;
    let mm: u8 = core[2..4].parse().ok()?;
    let ss: u8 = core[4..6].parse().ok()?;
    (hh < 24 && mm < 60 && ss <= 60).then_some((hh, mm, ss))
}

fn parse_nmea_dmy(raw: &str) -> Option<(u16, u8, u8)> {
    let s = raw.trim();
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let dd: u8 = s[0..2].parse().ok()?;
    let mo: u8 = s[2..4].parse().ok()?;
    let yy: u16 = s[4..6].parse().ok()?;
    if !(1..=31).contains(&dd) || !(1..=12).contains(&mo) {
        return None;
    }
    let year = if yy >= 80 { 1900 + yy } else { 2000 + yy };
    Some((year, mo, dd))
}

pub fn parse_nmea_track_points(nmea: &str) -> Vec<TrackPoint> {
    let mut out: Vec<TrackPoint> = Vec::new();
    let mut active_date: Option<(u16, u8, u8)> = None;

    for raw in nmea.lines() {
        let Some(payload) = verify_nmea_checksum(raw) else {
            continue;
        };
        let cols: Vec<&str> = payload.split(',').collect();
        let Some(&tag) = cols.first() else { continue };
        match tag {
            t if t.ends_with("RMC") && cols.len() >= 10 => {
                if let Some(d) = parse_nmea_dmy(cols[9]) {
                    active_date = Some(d);
                }
                if cols[2].trim() != "A" {
                    continue;
                }
                let (Some(lat), Some(lon)) = (
                    parse_nmea_coord(cols[3], cols[4], false),
                    parse_nmea_coord(cols[5], cols[6], true),
                ) else {
                    continue;
                };
                if !gpx::valid_coord(lat, lon) || (lat.abs() < 1e-6 && lon.abs() < 1e-6) {
                    continue;
                }
                let time =
                    active_date
                        .zip(parse_nmea_hms(cols[1]))
                        .map(|((y, mo, d), (hh, mm, ss))| {
                            format!("{y:04}-{mo:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
                        });
                if let Some(last) = out.last_mut() {
                    if (last.lat - lat).abs() < 1e-6
                        && (last.lon - lon).abs() < 1e-6
                        && (last.time == time || last.time.is_none())
                    {
                        if last.time.is_none() {
                            last.time = time;
                        }
                        continue;
                    }
                }
                out.push(TrackPoint {
                    lat,
                    lon,
                    ele: None,
                    time,
                    name: None,
                });
            }
            t if t.ends_with("GGA") && cols.len() >= 10 => {
                let qual = cols[6].trim();
                if qual.is_empty() || qual == "0" {
                    continue;
                }
                let (Some(lat), Some(lon)) = (
                    parse_nmea_coord(cols[2], cols[3], false),
                    parse_nmea_coord(cols[4], cols[5], true),
                ) else {
                    continue;
                };
                if !gpx::valid_coord(lat, lon) || (lat.abs() < 1e-6 && lon.abs() < 1e-6) {
                    continue;
                }
                let ele = cols[9].trim().parse::<f64>().ok().filter(|v| v.is_finite());
                let time =
                    active_date
                        .zip(parse_nmea_hms(cols[1]))
                        .map(|((y, mo, d), (hh, mm, ss))| {
                            format!("{y:04}-{mo:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
                        });
                if let Some(last) = out.last_mut() {
                    if (last.lat - lat).abs() < 1e-6 && (last.lon - lon).abs() < 1e-6 {
                        if last.ele.is_none() {
                            last.ele = ele;
                        }
                        if last.time.is_none() {
                            last.time = time;
                        }
                        continue;
                    }
                }
                out.push(TrackPoint {
                    lat,
                    lon,
                    ele,
                    time,
                    name: None,
                });
            }
            t if t.ends_with("WPL") && cols.len() >= 6 => {
                let (Some(lat), Some(lon)) = (
                    parse_nmea_coord(cols[1], cols[2], false),
                    parse_nmea_coord(cols[3], cols[4], true),
                ) else {
                    continue;
                };
                if !gpx::valid_coord(lat, lon) || (lat.abs() < 1e-6 && lon.abs() < 1e-6) {
                    continue;
                }
                let name = cols[5].trim();
                let name = (!name.is_empty()).then(|| name.to_string());
                out.push(TrackPoint {
                    lat,
                    lon,
                    ele: None,
                    time: None,
                    name,
                });
            }
            _ => {}
        }
    }
    out
}

fn channel_to_freq_mhz(ch: u16) -> u16 {
    match ch {
        1..=13 => 2407 + 5 * ch,
        14 => 2484,
        32..=177 => 5000 + 5 * ch,
        _ => 0,
    }
}

/// The columns are those of `hcxpcapngtool` 7.
pub fn parse_hcx_csv_sightings(text: &str) -> Vec<Sighting> {
    let mut out: Vec<Sighting> = Vec::new();
    for raw in text.lines() {
        let cols: Vec<&str> = raw.trim_end_matches(['\r', '\n']).split('\t').collect();
        if cols.len() < 10 {
            continue;
        }
        let date = cols[0].trim();
        let time = cols[1].trim();
        let mac = cols[2].trim().to_ascii_uppercase();
        if mac.len() != 17 || mac.split(':').count() != 6 {
            continue;
        }
        let name = cols[3].trim().to_string();
        let enc = cols[4].trim();
        let cipher = cols[5].trim();
        let akm = cols[6].trim();
        let mut auth = String::new();
        if enc.contains("WPA3") || akm.contains("SAE") {
            auth.push_str("[WPA3-SAE-CCMP]");
        }
        if enc.contains("WPA2") {
            if akm.contains("EAP") || akm.contains("802.1X") {
                auth.push_str("[WPA2-EAP-CCMP]");
            } else {
                auth.push_str("[WPA2-PSK-CCMP]");
            }
        } else if enc.contains("WPA") {
            auth.push_str(&format!(
                "[WPA-{}-{}]",
                akm.trim_matches(['[', ']']),
                cipher.trim_matches(['[', ']'])
            ));
        } else if enc.contains("WEP") {
            auth.push_str("[WEP]");
        }
        auth.push_str("[ESS]");

        let channel: u16 = cols[8].trim().parse().unwrap_or(0);
        let freq_mhz = channel_to_freq_mhz(channel);
        let channel = if channel != 0 {
            channel
        } else {
            freq_to_channel(freq_mhz)
        };
        let rssi = cols[9]
            .trim()
            .parse::<i32>()
            .ok()
            .filter(|&v| v != 0)
            .unwrap_or(-80);
        let ts = if !date.is_empty() && !time.is_empty() {
            format!("{date}T{time}Z")
        } else {
            String::new()
        };

        let (mut lat, mut lon, mut alt_m, mut hdop) = (None, None, None, None);
        if cols.len() >= 20 {
            let fix_ok = !matches!(cols[16].trim(), "" | "0");
            if fix_ok {
                let la = cols[14].trim().parse::<f64>().ok();
                let lo = cols[15].trim().parse::<f64>().ok();
                if let (Some(la), Some(lo)) = (la, lo) {
                    if gpx::valid_coord(la, lo) && (la.abs() > 1e-6 || lo.abs() > 1e-6) {
                        lat = Some(la);
                        lon = Some(lo);
                    }
                }
                hdop = cols[18]
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|&v| v > 0.0 && v.is_finite());
                alt_m = cols[19]
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite());
            }
        }

        if let Some(existing) = out.iter_mut().find(|s| s.mac == mac) {
            existing.hits += 1;
            if rssi > existing.rssi {
                existing.rssi = rssi;
            }
            if existing.name.is_empty() && !name.is_empty() {
                existing.name = name;
            }
            if existing.lat.is_none() && lat.is_some() {
                existing.lat = lat;
                existing.lon = lon;
                existing.alt_m = alt_m;
                existing.hdop = hdop;
            }
        } else {
            out.push(Sighting {
                mac,
                name,
                auth_mode: auth,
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
            });
        }
    }
    out
}

fn has_companion_gpx(dir: &Path, stem: &str) -> bool {
    let mut candidates = vec![format!("{stem}.gpx")];
    if let Some(stamp) = stem.strip_prefix("hs_") {
        candidates.push(format!("wardrive_{stamp}.gpx"));
    }
    candidates.into_iter().any(|n| {
        fs::symlink_metadata(dir.join(n))
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && m.len() > 0)
    })
}

fn has_companion_wigle(dir: &Path, stem: &str) -> bool {
    let mut candidates = vec![format!("{stem}.wiglecsv"), format!("{stem}.wigle.csv")];
    if let Some(stamp) = stem.strip_prefix("hs_") {
        candidates.push(format!("wardrive_{stamp}.wiglecsv"));
        candidates.push(format!("wardrive_{stamp}.wigle.csv"));
    }
    candidates.into_iter().any(|n| {
        fs::symlink_metadata(dir.join(n))
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && m.len() > 0)
    })
}

fn remove_empty_or_zero_hash_hc22000(dir: &Path, stem: &str) {
    let path = dir.join(format!("{stem}.hc22000"));
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.len() == 0 {
        let _ = fs::remove_file(&path);
        return;
    }
    if let Ok(bytes) = read_bounded_nofollow(&path, MAX_HASH_READ_BYTES) {
        if parse_hc22000(&String::from_utf8_lossy(&bytes)).total() == 0 {
            let _ = fs::remove_file(&path);
        }
    }
}

struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn create_in(parent: &Path) -> Result<Self, String> {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        loot::ensure_private_dir(parent)
            .map_err(|e| format!("prepare loot dir {}: {e}", parent.display()))?;
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".conv-{}-{id}", std::process::id()));
        if fs::symlink_metadata(&path).is_ok() {
            return Err("scratch collision in loot directory".into());
        }
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| format!("create scratch dir: {e}"))?;
        let meta = fs::symlink_metadata(&path).map_err(|e| format!("verify scratch dir: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            let _ = fs::remove_dir_all(&path);
            return Err("invalid scratch directory".into());
        }
        Ok(Self { path })
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        if let Ok(rd) = fs::read_dir(&self.path) {
            for entry in rd.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
        let _ = fs::remove_dir(&self.path);
    }
}

fn hcx_binary() -> String {
    if let Some(ov) = std::env::var_os("CZ_HCXPCAPNGTOOL_BIN").filter(|s| !s.is_empty()) {
        if cfg!(debug_assertions) || cz_runner::fixture_mode() {
            return PathBuf::from(ov).display().to_string();
        }
    }
    HCXPCAPNGTOOL_BIN.to_string()
}

pub fn convert_pcapng_in_dir(
    loot_dir: &LootDir,
    pcap_path: &Path,
    demo: bool,
) -> Result<ConvertReport, String> {
    convert_pcapng_full(loot_dir, pcap_path, &hcx_binary(), CONVERT_TIMEOUT, demo)
}

pub fn convert_pcapng_with_bin(
    loot_dir: &LootDir,
    pcap_path: &Path,
    bin: &str,
    timeout: Duration,
) -> Result<ConvertReport, String> {
    convert_pcapng_full(loot_dir, pcap_path, bin, timeout, false)
}

fn convert_pcapng_full(
    loot_dir: &LootDir,
    pcap_path: &Path,
    bin: &str,
    timeout: Duration,
    demo: bool,
) -> Result<ConvertReport, String> {
    let input_name = pcap_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "invalid capture path".to_string())?
        .to_string();
    let stem = validate_capture_filename(&input_name)?;
    let max_in = if loot_dir.mode == StorageMode::TmpfsFallback {
        TMPFS_PCAP_MAX_BYTES
    } else {
        DISK_PCAP_MAX_BYTES
    };
    let in_size = verify_regular_single_link(pcap_path, max_in)?;

    let scratch = ScratchDir::create_in(&loot_dir.path)?;
    let tmp_hc = scratch.path.join("out.hc22000");
    let want_gpx = !has_companion_gpx(&loot_dir.path, &stem);
    let want_wigle = !has_companion_wigle(&loot_dir.path, &stem);
    let tmp_nmea = want_gpx.then(|| scratch.path.join("out.nmea"));
    let tmp_csv = want_wigle.then(|| scratch.path.join("out.csv"));

    let args =
        build_hcxpcapngtool_args(&tmp_hc, tmp_nmea.as_deref(), tmp_csv.as_deref(), pcap_path)?;

    let (hc_text, nmea_text, csv_text) =
        if (demo || cz_runner::fixture_mode()) && bin == HCXPCAPNGTOOL_BIN {
            let raw_in = read_bounded_nofollow(pcap_path, 4096).unwrap_or_default();
            let marker = String::from_utf8_lossy(&raw_in);
            if in_size == 0 || marker.contains("NO_HANDSHAKES") || marker.starts_with("EMPTY") {
                (String::new(), String::new(), String::new())
            } else {
                let hc = cz_runner::fixture::read_fixture("wardrive/sample.hc22000")
                    .unwrap_or_else(|_| FALLBACK_FIXTURE_HC22000.to_string());
                (hc, String::new(), String::new())
            }
        } else {
            let spec = Spec::new(bin).args(args);
            let collected: Collected =
                cz_runner::job::collect_blocking(spec, timeout).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::TimedOut {
                        "hcxpcapngtool timed out".to_string()
                    } else {
                        format!("hcxpcapngtool failed: {e}")
                    }
                })?;
            if !collected.ok() && !tmp_hc.exists() {
                let reason = collected
                    .stderr
                    .lines()
                    .chain(collected.stdout.lines())
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("hcxpcapngtool failed");
                if reason.contains("No such file") || collected.code == Some(127) {
                    return Err("hcxpcapngtool not installed".into());
                }
                return Err(cz_kit::fit(reason, 64));
            }
            let read_opt = |p: &Path, limit: u64| -> String {
                if !p.exists() {
                    return String::new();
                }
                read_bounded_nofollow(p, limit)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default()
            };
            (
                read_opt(&tmp_hc, MAX_HASH_READ_BYTES),
                tmp_nmea
                    .as_deref()
                    .map(|p| read_opt(p, MAX_AUX_READ_BYTES))
                    .unwrap_or_default(),
                tmp_csv
                    .as_deref()
                    .map(|p| read_opt(p, MAX_AUX_READ_BYTES))
                    .unwrap_or_default(),
            )
        };

    let summary = parse_hc22000(&hc_text);
    let storage = storage_label(loot_dir.mode).to_string();

    if summary.total() == 0 {
        remove_empty_or_zero_hash_hc22000(&loot_dir.path, &stem);
        let status = format!("0 handshakes in {input_name}");
        return Ok(ConvertReport {
            ok: true,
            input_name,
            stem,
            storage,
            pmkid_count: 0,
            eapol_count: 0,
            total_hashes: 0,
            hc22000_path: None,
            hc22000_bytes: 0,
            qr_ferry_ready: false,
            gpx_path: None,
            gpx_points: 0,
            wigle_path: None,
            wigle_aps: 0,
            targets: Vec::new(),
            status,
        });
    }

    let mut body = summary.valid_lines.join("\n");
    body.push('\n');
    let hc_name = format!("{stem}.hc22000");
    let hc_bytes = body.len() as u64;
    let hc_path = atomic_write_private(&loot_dir.path, &hc_name, body.as_bytes())
        .map_err(|e| format!("write {hc_name}: {e}"))?;

    let mut gpx_path = None;
    let mut gpx_points = 0usize;
    if want_gpx {
        let mut points = parse_nmea_track_points(&nmea_text);
        if points.is_empty() {
            if let Some(stamp) = stem.strip_prefix("hs_") {
                let sidecar = loot_dir.path.join(format!("ext_{stamp}.nmea"));
                if let Ok(raw) = read_bounded_nofollow(&sidecar, MAX_AUX_READ_BYTES) {
                    points = parse_nmea_track_points(&String::from_utf8_lossy(&raw));
                }
            }
        }
        if !points.is_empty() {
            let xml = gpx::format_gpx_track(&stem, &points);
            if let Ok(p) =
                atomic_write_private(&loot_dir.path, &format!("{stem}.gpx"), xml.as_bytes())
            {
                gpx_points = points.len();
                gpx_path = Some(p);
            }
        }
    }

    let mut wigle_path = None;
    let mut wigle_aps = 0usize;
    if want_wigle && !csv_text.is_empty() {
        let sightings = parse_hcx_csv_sightings(&csv_text);
        if !sightings.is_empty() {
            let csv = wigle::format_wigle_csv(&sightings);
            if let Ok(p) =
                atomic_write_private(&loot_dir.path, &format!("{stem}.wiglecsv"), csv.as_bytes())
            {
                wigle_aps = sightings.len();
                wigle_path = Some(p);
            }
        }
    }

    let mut status = format!(
        "{} PMKID, {} EAPOL -> {hc_name}",
        summary.pmkid_count, summary.eapol_count
    );
    if gpx_path.is_some() {
        status.push_str(" +GPX");
    }
    if wigle_path.is_some() {
        status.push_str(" +CSV");
    }

    Ok(ConvertReport {
        ok: true,
        input_name,
        stem,
        storage,
        pmkid_count: summary.pmkid_count,
        eapol_count: summary.eapol_count,
        total_hashes: summary.total(),
        hc22000_path: Some(hc_path),
        hc22000_bytes: hc_bytes,
        qr_ferry_ready: hc_bytes > 0 && hc_bytes <= QR_FERRY_MAX_BYTES,
        gpx_path,
        gpx_points,
        wigle_path,
        wigle_aps,
        targets: summary.targets,
        status,
    })
}

pub fn hub_targets_for_hashes(
    hc_path: &Path,
    pmkid_count: usize,
    eapol_count: usize,
    targets: &[(String, String)],
) -> Vec<Target> {
    if pmkid_count + eapol_count == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    out.push(Target::new(
        Kind::Text,
        hc_path.display().to_string(),
        APP,
        format!("{pmkid_count} PMKID, {eapol_count} EAPOL"),
    ));
    for (bssid, essid) in targets.iter().take(4) {
        let label = if essid.is_empty() {
            "hc22000".to_string()
        } else {
            format!("{essid} (hc22000)")
        };
        out.push(Target::new(Kind::Bssid, bssid, APP, label));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn parses_pmkid_and_eapol_hc22000_lines_and_deduplicates() {
        let sample = format!(
            "{FALLBACK_FIXTURE_HC22000}\n\
             {FALLBACK_FIXTURE_HC22000}\n\
             not-a-hash-line\n\
             WPA*03*14eb4960a2d7b312e70d76499180e8a2*aabbcc112233*112233445566*41***01\n\
             WPA*02*14eb4960a2d7b312e70d76499180e8a2*aabbcc112233*112233445566*41*short*short*80\n"
        );
        let parsed = parse_hc22000(&sample);
        assert_eq!(parsed.pmkid_count, 1);
        assert_eq!(parsed.eapol_count, 1);
        assert_eq!(parsed.total(), 2);
        assert_eq!(parsed.valid_lines.len(), 2);
        assert_eq!(
            parsed.targets,
            vec![("AA:BB:CC:11:22:33".into(), "KaliDeckLab".into())]
        );
    }

    #[test]
    fn rejects_flag_like_or_traversing_capture_filenames() {
        assert_eq!(
            validate_capture_filename("hs_20261221-101500.pcapng").unwrap(),
            "hs_20261221-101500"
        );
        for bad in [
            "",
            "-o.pcapng",
            "--all.pcapng",
            ".hidden.pcapng",
            "../hs_1.pcapng",
            "sub/hs_1.pcapng",
            "hs_1.txt",
            "hs_1\n.pcapng",
        ] {
            assert!(
                validate_capture_filename(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }

        let args = build_hcxpcapngtool_args(
            Path::new("/tmp/out.hc22000"),
            Some(Path::new("/tmp/out.nmea")),
            Some(Path::new("/tmp/out.csv")),
            Path::new("hs_20261221-101500.pcapng"),
        )
        .unwrap();
        assert_eq!(
            args,
            vec![
                "-o",
                "/tmp/out.hc22000",
                "--nmea-out=/tmp/out.nmea",
                "--csv=/tmp/out.csv",
                "--",
                "./hs_20261221-101500.pcapng",
            ]
        );
    }

    fn nmea_with_csum(body: &str) -> String {
        let x = body.bytes().fold(0u8, |a, b| a ^ b);
        format!("${body}*{x:02X}")
    }

    #[test]
    fn parses_nmea_rmc_gga_and_wpl_into_valid_gpx_points() {
        let rmc = nmea_with_csum("GPRMC,101500.00,A,3746.4957,N,12225.1650,W,1.2,90.0,211226,,,A");
        let gga =
            nmea_with_csum("GPGGA,101500.00,3746.4957,N,12225.1650,W,1,09,1.1,18.4,M,-30.0,M,,");
        let void_rmc =
            nmea_with_csum("GPRMC,101505.00,V,0000.0000,N,00000.0000,E,0.0,0.0,211226,,,N");
        let wpl = nmea_with_csum("GPWPL,3746.8000,N,12225.0000,W,KaliDeckLab");
        let bad_csum = "$GPRMC,101600.00,A,3747.0000,N,12225.0000,W,1.2,90.0,211226,,,A*00";
        let input = format!("{rmc}\n{gga}\n{void_rmc}\n{wpl}\n{bad_csum}\n");

        let pts = parse_nmea_track_points(&input);
        assert_eq!(pts.len(), 2);
        assert!((pts[0].lat - 37.774928).abs() < 0.0001);
        assert!((pts[0].lon - (-122.419417)).abs() < 0.0001);
        assert_eq!(pts[0].ele, Some(18.4));
        assert_eq!(pts[0].time.as_deref(), Some("2026-12-21T10:15:00Z"));
        assert_eq!(pts[1].name.as_deref(), Some("KaliDeckLab"));

        let xml = gpx::format_gpx_track("hs_20261221-101500", &pts);
        assert!(xml.contains("<ele>18.4</ele>"));
        assert!(xml.contains("<time>2026-12-21T10:15:00Z</time>"));
        assert!(xml.contains("<name>KaliDeckLab</name>"));
    }

    #[test]
    fn converts_with_standin_tool_cleans_zero_handshakes_and_routes_locked_vault_ram() {
        let _g = ENV_LOCK.lock().unwrap();
        let base = std::env::temp_dir().join(format!("cz-wardrive-conv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let cap_root = base.join("captures");
        let tmp_root = base.join("tmp-loot");
        let hub_path = base.join("cz-targets.json");
        fs::create_dir_all(&base).unwrap();
        fs::write(&hub_path, r#"{"active_session":"ops-hcx"}"#).unwrap();

        let tool = base.join("mock-hcxpcapngtool");
        let rmc = nmea_with_csum("GPRMC,101500.00,A,3746.4957,N,12225.1650,W,1.2,90.0,211226,,,A");
        let gga =
            nmea_with_csum("GPGGA,101500.00,3746.4957,N,12225.1650,W,1,09,1.1,18.4,M,-30.0,M,,");
        let script = format!(
            "#!/bin/sh\n\
             hc=\"\"; nmea=\"\"; csv=\"\"; in_file=\"\"\n\
             while [ $# -gt 0 ]; do\n\
               case \"$1\" in\n\
                 -o) hc=\"$2\"; shift 2 ;;\n\
                 --nmea-out=*) nmea=\"${{1#*=}}\"; shift ;;\n\
                 --csv=*) csv=\"${{1#*=}}\"; shift ;;\n\
                 --) shift; in_file=\"$1\"; break ;;\n\
                 *) in_file=\"$1\"; shift ;;\n\
               esac\n\
             done\n\
             if grep -q 'HAS_EAPOL' \"$in_file\"; then\n\
               cat <<'EOF' >> \"$hc\"\n\
{FALLBACK_FIXTURE_HC22000}\
EOF\n\
               if [ -n \"$nmea\" ]; then\n\
                 printf '%s\\n%s\\n' '{rmc}' '{gga}' >> \"$nmea\"\n\
               fi\n\
               if [ -n \"$csv\" ]; then\n\
                 printf '2026-12-21\\t10:15:00\\taa:bb:cc:11:22:33\\tKaliDeckLab\\t[WPA2]\\t[CCMP]\\t[PSK]\\t00\\t6\\t-54\\t0\\tE\\t0\\tS\\t37.774928\\t-122.419417\\t1\\t9\\t1.1\\t18.4\\tM\\n' >> \"$csv\"\n\
               fi\n\
             else\n\
               : > \"$hc\"\n\
             fi\n"
        );
        fs::write(&tool, script).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();

        let prev_cap = std::env::var_os("CZ_CAPTURES_DIR");
        let prev_tmp = std::env::var_os("CZ_LOOT_TMPFS_DIR");
        let prev_hub = std::env::var_os("CZ_HUB_PATH");
        let prev_vault = std::env::var_os("CZ_MOCK_VAULT");
        let prev_fix = std::env::var_os("CZ_FIXTURE_DIR");
        std::env::remove_var("CZ_FIXTURE_DIR");
        std::env::set_var("CZ_CAPTURES_DIR", &cap_root);
        std::env::set_var("CZ_LOOT_TMPFS_DIR", &tmp_root);
        std::env::set_var("CZ_HUB_PATH", &hub_path);

        std::env::set_var("CZ_MOCK_VAULT", "open");
        let session_loot = loot::resolve(APP).unwrap();
        assert_eq!(
            session_loot.path,
            cap_root.join("sessions/ops-hcx/artifacts/cz-wardrive")
        );
        let empty_pcap = atomic_write_private(
            &session_loot.path,
            "hs_20261221-101400.pcapng",
            b"BEACONS_ONLY",
        )
        .unwrap();
        let stale_hc = session_loot.path.join("hs_20261221-101400.hc22000");
        fs::write(&stale_hc, b"").unwrap();

        let rep0 = convert_pcapng_with_bin(
            &session_loot,
            &empty_pcap,
            tool.to_str().unwrap(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(rep0.total_hashes, 0);
        assert!(rep0.hc22000_path.is_none());
        assert_eq!(rep0.status, "0 handshakes in hs_20261221-101400.pcapng");
        assert!(!stale_hc.exists(), "empty .hc22000 must be cleaned up");
        assert!(hub_targets_for_hashes(
            &stale_hc,
            rep0.pmkid_count,
            rep0.eapol_count,
            &rep0.targets
        )
        .is_empty());

        let good_pcap = atomic_write_private(
            &session_loot.path,
            "hs_20261221-101500.pcapng",
            b"HAS_EAPOL",
        )
        .unwrap();
        let rep1 = convert_pcapng_with_bin(
            &session_loot,
            &good_pcap,
            tool.to_str().unwrap(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(
            (rep1.pmkid_count, rep1.eapol_count, rep1.total_hashes),
            (1, 1, 2)
        );
        assert!(rep1.qr_ferry_ready);
        let hc_path = rep1.hc22000_path.as_ref().unwrap();
        assert_eq!(
            fs::metadata(hc_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let gpx_path = rep1.gpx_path.as_ref().unwrap();
        assert_eq!(rep1.gpx_points, 1);
        assert_eq!(
            fs::metadata(gpx_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let wigle_path = rep1.wigle_path.as_ref().unwrap();
        assert_eq!(rep1.wigle_aps, 1);
        assert_eq!(
            fs::metadata(wigle_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let rep1_again = convert_pcapng_with_bin(
            &session_loot,
            &good_pcap,
            tool.to_str().unwrap(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(rep1_again.hc22000_bytes, rep1.hc22000_bytes);
        assert!(
            rep1_again.gpx_path.is_none(),
            "companion GPX already existed"
        );
        assert!(
            rep1_again.wigle_path.is_none(),
            "companion CSV already existed"
        );

        assert!(fs::read_dir(&session_loot.path)
            .unwrap()
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().starts_with(".conv-")));

        std::env::set_var("CZ_MOCK_VAULT", "locked");
        let forbidden = base.join("forbidden-disk");
        std::env::set_var("CZ_CAPTURES_DIR", &forbidden);
        let ram_loot = loot::resolve(APP).unwrap();
        assert_eq!(ram_loot.mode, StorageMode::TmpfsFallback);
        assert_eq!(ram_loot.path, tmp_root.join("cz-wardrive"));
        let ram_pcap =
            atomic_write_private(&ram_loot.path, "hs_20261221-102000.pcapng", b"HAS_EAPOL")
                .unwrap();
        let rep_ram = convert_pcapng_with_bin(
            &ram_loot,
            &ram_pcap,
            tool.to_str().unwrap(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(rep_ram.storage, "tmpfs");
        assert_eq!(rep_ram.total_hashes, 2);
        assert!(
            !forbidden.exists(),
            "locked vault conversion must never touch disk"
        );
        let ram_hc = rep_ram.hc22000_path.unwrap();
        assert_eq!(
            ram_hc,
            tmp_root.join("cz-wardrive/hs_20261221-102000.hc22000")
        );
        assert_eq!(
            fs::metadata(&ram_hc).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let link_pcap = ram_loot.path.join("hs_link.pcapng");
        symlink(&ram_pcap, &link_pcap).unwrap();
        assert!(convert_pcapng_with_bin(
            &ram_loot,
            &link_pcap,
            tool.to_str().unwrap(),
            Duration::from_secs(5),
        )
        .is_err());

        let listed = list_pcapng_captures(&ram_loot.path);
        assert_eq!(listed.len(), 1, "symlinked pcapng must be skipped");
        assert_eq!(listed[0].existing_hc22000.as_ref().unwrap().total(), 2);

        let restore = |k: &str, v: Option<std::ffi::OsString>| match v {
            Some(val) => std::env::set_var(k, val),
            None => std::env::remove_var(k),
        };
        restore("CZ_CAPTURES_DIR", prev_cap);
        restore("CZ_LOOT_TMPFS_DIR", prev_tmp);
        restore("CZ_HUB_PATH", prev_hub);
        restore("CZ_MOCK_VAULT", prev_vault);
        restore("CZ_FIXTURE_DIR", prev_fix);
        let _ = fs::remove_dir_all(&base);
    }
}
