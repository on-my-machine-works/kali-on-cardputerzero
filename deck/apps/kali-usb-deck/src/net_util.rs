use std::path::{Path, PathBuf};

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
    // As the list shows them: by name, from whichever folder.
    out.sort_by(|a, b| (a.file_name(), a).cmp(&(b.file_name(), b)));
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
    fn files_of_two_folders_are_sorted_by_name() {
        let base = std::env::temp_dir().join(format!("cz-scan-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // The system folder has the lower path, and comes second.
        let (home, system) = (base.join("z-home"), base.join("a-system"));
        for (dir, names) in [(&home, ["b.duck", "d.txt"]), (&system, ["a.duck", "b.duck"])] {
            std::fs::create_dir_all(dir).unwrap();
            names.iter().for_each(|name| std::fs::write(dir.join(name), "").unwrap());
        }
        std::fs::write(system.join("c.duck"), "").unwrap();
        let dirs = [home.to_str().unwrap(), system.to_str().unwrap()];
        let found = scan_files(&dirs, &["duck", "txt"]);
        let names: Vec<String> = found.iter().map(|p| file_label(p)).collect();
        assert_eq!(names, ["a.duck", "b.duck", "c.duck", "d.txt"]);
        assert_eq!(found[1], home.join("b.duck"), "the own one wins");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn tunnel_snap_parses_sidekick_and_toggle_args() {
        let off = parse_tunnel_snap("");
        assert!(!off.is_sidekick());
        assert_eq!(off.sidekick_status(), "10.55.0.2");
        assert_eq!(
            toggle_sidekick_args(&off).1,
            vec!["up".to_string(), "--scene".to_string(), "sidekick".to_string()]
        );

        let on = parse_tunnel_snap(
            r#"{"active": true, "scene": "sidekick", "badge": "HPRX", "status": "up"}"#,
        );
        assert!(on.is_sidekick());
        assert_eq!(on.sidekick_status(), "ON [HPRX]");
        assert_eq!(toggle_sidekick_args(&on).1, vec!["down".to_string()]);
    }
}
