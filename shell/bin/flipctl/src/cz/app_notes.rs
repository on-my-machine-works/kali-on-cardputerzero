//! What czctl and a hosted app tell each other, as empty files in the runtime dir that
//! the hosted apps share, each named for the app's pid:
//!
//! * `hidden-PID`, from czctl: nobody sees the app. One with sound is never frozen, so
//!   it must put a camera or a microphone down by itself.
//! * `dim-PID`, from the app: dim the panel while the app is in front. The level is
//!   czctl's to restore, so it comes back however the app ends.

use std::path::{Path, PathBuf};

fn note(dir: &Path, name: &str, pid: u32) -> PathBuf {
    dir.join(format!("{name}-{pid}"))
}

/// Tell the app whether it is hidden, if that is not what it was `told` before.
pub fn tell_hidden(dir: &Path, pid: u32, hidden: bool, told: &mut Option<bool>) {
    if *told == Some(hidden) {
        return;
    }
    let note = note(dir, "hidden", pid);
    let _ = if hidden { std::fs::write(note, "") } else { std::fs::remove_file(note) };
    *told = Some(hidden);
}

pub fn wants_dim(dir: &Path, pid: u32) -> bool {
    note(dir, "dim", pid).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_app_has_its_own_notes() {
        let dir = std::env::temp_dir().join(format!("cz-app-notes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut told = None;
        std::fs::write(dir.join("hidden-7"), "").unwrap(); // an older app with this pid
        tell_hidden(&dir, 7, false, &mut told);
        assert!(!dir.join("hidden-7").exists());
        tell_hidden(&dir, 7, true, &mut told);
        assert!(dir.join("hidden-7").exists() && !dir.join("hidden-70").exists());
        assert_eq!(told, Some(true));
        std::fs::write(dir.join("dim-7"), "").unwrap();
        assert!(wants_dim(&dir, 7) && !wants_dim(&dir, 70));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
