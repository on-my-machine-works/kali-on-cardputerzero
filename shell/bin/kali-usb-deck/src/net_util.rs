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
    String::from_utf8_lossy(&out.stdout).split_whitespace().nth(2).unwrap_or_default().to_string()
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TunnelSnap {
    pub active: bool,
    pub scene: String,
    pub badge: String,
}

impl TunnelSnap {
    pub(crate) fn is_sidekick(&self) -> bool {
        self.active && self.scene == "sidekick"
    }

    pub(crate) fn sidekick_status(&self) -> String {
        if self.is_sidekick() {
            let tag = if self.badge.is_empty() { "HPRX" } else { self.badge.as_str() };
            format!("ON [{tag}]")
        } else {
            "10.55.0.2".into()
        }
    }

    pub(crate) fn matrix_summary(&self) -> String {
        if self.active {
            let tag = if self.badge.is_empty() { "UP" } else { self.badge.as_str() };
            let sc = if self.scene.is_empty() { "active" } else { self.scene.as_str() };
            format!("[{tag}] {sc}")
        } else if self.badge == "KILL" {
            "[KILL] strict".into()
        } else {
            "OFF".into()
        }
    }
}

fn json_str_field(raw: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let at = raw.find(&needle)? + needle.len();
    let rest = raw[at..].trim_start().strip_prefix(':')?.trim_start();
    if rest.starts_with("null") {
        return None;
    }
    let inner = rest.strip_prefix('"')?;
    let end = inner.find('"')?;
    Some(inner[..end].to_string())
}

fn json_bool_field(raw: &str, key: &str) -> bool {
    let needle = format!("\"{key}\"");
    let Some(at) = raw.find(&needle) else {
        return false;
    };
    let Some(val) = raw[at + needle.len()..].trim_start().strip_prefix(':') else {
        return false;
    };
    val.trim_start().starts_with("true")
}

pub(crate) fn parse_tunnel_snap(raw: &str) -> TunnelSnap {
    let raw = raw.trim();
    if !raw.starts_with('{') {
        return TunnelSnap::default();
    }
    TunnelSnap {
        active: json_bool_field(raw, "active"),
        scene: json_str_field(raw, "scene").unwrap_or_default(),
        badge: json_str_field(raw, "badge").unwrap_or_default(),
    }
}

pub(crate) fn read_tunnel_snap() -> TunnelSnap {
    let dir = std::env::var_os("CZ_TUNNEL_RUN_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/cz-tunnel"));
    let raw = std::fs::read_to_string(dir.join("state.json")).unwrap_or_default();
    parse_tunnel_snap(&raw)
}

pub(crate) fn toggle_sidekick_args(snap: &TunnelSnap) -> (&'static str, Vec<String>) {
    if snap.is_sidekick() {
        ("Stop Host Proxy", vec!["down".into()])
    } else {
        ("Borrow Host Proxy (10.55.0.2)", vec!["up".into(), "--scene".into(), "sidekick".into()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_snap_parses_sidekick_and_toggle_args() {
        let off = parse_tunnel_snap("");
        assert!(!off.is_sidekick());
        assert_eq!(off.sidekick_status(), "10.55.0.2");
        assert_eq!(off.matrix_summary(), "OFF");
        assert_eq!(
            toggle_sidekick_args(&off).1,
            vec!["up".to_string(), "--scene".to_string(), "sidekick".to_string()]
        );

        let on = parse_tunnel_snap(
            r#"{"active": true, "scene": "sidekick", "badge": "HPRX", "status": "up"}"#,
        );
        assert!(on.is_sidekick());
        assert_eq!(on.sidekick_status(), "ON [HPRX]");
        assert_eq!(on.matrix_summary(), "[HPRX] sidekick");
        assert_eq!(toggle_sidekick_args(&on).1, vec!["down".to_string()]);
    }
}
