use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) fn scan_files(dirs: &[&str], exts: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ok_ext = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| exts.iter().any(|want| e.eq_ignore_ascii_case(want)));
            if ok_ext && !out.iter().any(|p: &PathBuf| p.file_name() == path.file_name()) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

pub(crate) fn file_label(path: &Path) -> String {
    path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

pub(crate) fn human_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1}G", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{}M", bytes / (1024 * 1024))
    } else if bytes >= 1024 {
        format!("{}K", bytes / 1024)
    } else {
        format!("{bytes}B")
    }
}

pub(crate) fn ipv4_of(iface: &str) -> String {
    let Ok(out) = Command::new("ip").args(["-4", "-br", "addr", "show", iface]).output() else {
        return String::new();
    };
    if !out.status.success() {
        return String::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .nth(2)
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn default_gateway() -> String {
    let Ok(text) = std::fs::read_to_string("/proc/net/route") else { return String::new() };
    for line in text.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let (Some(iface), Some(dest), Some(gw)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        if dest == "00000000" {
            if let Ok(raw) = u32::from_str_radix(gw, 16) {
                let b = raw.to_le_bytes();
                return format!("{}.{}.{}.{} ({iface})", b[0], b[1], b[2], b[3]);
            }
        }
    }
    String::new()
}

pub(crate) fn arp_neighbors() -> usize {
    std::fs::read_to_string("/proc/net/arp")
        .map(|s| s.lines().skip(1).filter(|l| !l.contains("0x0")).count())
        .unwrap_or(0)
}

pub(crate) fn tcp_listening_count() -> usize {
    std::fs::read_to_string("/proc/net/tcp")
        .map(|s| s.lines().skip(1).filter(|l| l.split_whitespace().nth(3) == Some("0A")).count())
        .unwrap_or(0)
}

pub(crate) unsafe fn libc_euid() -> u32 {
    extern "C" {
        fn geteuid() -> u32;
    }
    geteuid()
}

