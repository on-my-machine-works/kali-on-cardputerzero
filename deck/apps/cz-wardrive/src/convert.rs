//! Saved `.pcapng` handshake captures and the `.hc22000` hashes next to them.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use cz_cap::loot::read_bounded_nofollow;
use serde::Serialize;

pub const QR_FERRY_MAX_BYTES: u64 = 4096;

const MAX_HASH_READ_BYTES: u64 = 4 * 1024 * 1024;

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

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("../../../fixtures/wardrive/sample.hc22000");

    #[test]
    fn parses_pmkid_and_eapol_hc22000_lines_and_deduplicates() {
        let sample = format!(
            "{SAMPLE}\n\
             {SAMPLE}\n\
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
    }
}
