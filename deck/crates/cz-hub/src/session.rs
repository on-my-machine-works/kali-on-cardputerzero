//! The engagement session that `cz-session` started, and its folder in `~/captures`.

use std::path::{Component, Path, PathBuf};

/// The name becomes a directory name, so it must be one safe path component.
pub fn sanitize_session_name(raw: &str) -> Option<&str> {
    let s = raw.trim();
    if s.is_empty()
        || s.len() > 255
        || s.starts_with('.')
        || s.contains("..")
        || s.contains('/')
        || s.contains('\\')
        || s.chars().any(char::is_control)
    {
        return None;
    }
    let mut comps = Path::new(s).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Some(s),
        _ => None,
    }
}

pub fn active_session_in(targets_json: &Path) -> Option<String> {
    let file = crate::Hub::at(targets_json).read();
    file.active_session
        .as_deref()
        .and_then(sanitize_session_name)
        .map(str::to_owned)
}

pub fn active_session() -> Option<String> {
    active_session_in(&crate::default_path())
}

pub fn captures_path(captures_root: &Path, session: Option<&str>, sub: &str) -> PathBuf {
    match session {
        Some(name) => captures_root
            .join("sessions")
            .join(name)
            .join("artifacts")
            .join(sub),
        None => captures_root.join(sub),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_safe_name_becomes_a_folder() {
        assert_eq!(sanitize_session_name(" ops-1 "), Some("ops-1"));
        for bad in ["", ".", "..", ".x", "a/b", "a\\b", "a..b", "a\nb"] {
            assert_eq!(sanitize_session_name(bad), None, "{bad:?}");
        }
        let root = Path::new("/c");
        assert_eq!(captures_path(root, None, "cz-nfc"), root.join("cz-nfc"));
        assert_eq!(
            captures_path(root, Some("ops-1"), "cz-nfc"),
            root.join("sessions/ops-1/artifacts/cz-nfc")
        );
    }
}
