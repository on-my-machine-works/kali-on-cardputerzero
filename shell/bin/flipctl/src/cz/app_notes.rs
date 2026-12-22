//! What czctl and a hosted app tell each other, as empty files in the runtime dir that
//! the hosted apps share, each named for the app's pid:
//!
//! * `hidden-PID`, from czctl: nobody sees the app. One with sound is never frozen, so
//!   it must put a camera or a microphone down by itself. Any other is frozen
//!   [`DRAIN`] later, and has that long to close gpsd and release the Cap.
//! * `dim-PID`, from the app: dim the panel while the app is in front. The level is
//!   czctl's to restore, so it comes back however the app ends.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long an app that has been told it is hidden runs on before it is frozen.
pub const DRAIN: Duration = Duration::from_millis(90);

/// When an app went out of sight, for one that is frozen while it is.
#[derive(Default)]
pub struct Drain(Option<Instant>);

impl Drain {
    /// Note whether the app is `hidden`, and say whether it is to be frozen now.
    pub fn freeze(&mut self, hidden: bool, now: Instant) -> bool {
        if !hidden {
            self.0 = None;
            return false;
        }
        now.duration_since(*self.0.get_or_insert(now)) >= DRAIN
    }
}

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
    fn an_app_runs_on_for_the_drain_before_it_is_frozen() {
        let start = Instant::now();
        let mut drain = Drain::default();
        assert!(!drain.freeze(true, start), "told first, frozen later");
        assert!(!drain.freeze(true, start + DRAIN / 2));
        assert!(drain.freeze(true, start + DRAIN));
        assert!(!drain.freeze(false, start + DRAIN * 2), "in sight again at once");
        assert!(!drain.freeze(true, start + DRAIN * 3), "and a new drain after that");
        assert!(drain.freeze(true, start + DRAIN * 4));
    }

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
