//! What czctl and a hosted app tell each other, as empty files in the runtime dir that
//! the hosted apps share, each named for the app's pid:
//!
//! * `hidden-PID`, from czctl: nobody sees the app. One with sound or `active-PID` is
//!   never frozen, so it must put a camera or a microphone down by itself. Any other is
//!   frozen [`DRAIN`] later (or up to [`CAP_DRAIN`] while it holds `cz-cap.lock`).
//! * `active-PID`, from the app: keep running in the background.
//! * `awake-PID`, from the app: keep the panel lit while the app is in front.
//! * `dim-PID`, from the app: dim the panel while the app is in front. The level is
//!   czctl's to restore, so it comes back however the app ends.
//! * `keys-PID`, from an app that reads the keypad itself: `Esc` and `Tab` are typed in
//!   it. `Alt+Tab` still opens the switcher.
//! * `behind-PID`, from czctl to such an app: another screen has the keys, which the app
//!   reads all the same.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long an app that has been told it is hidden runs on before it is frozen.
pub const DRAIN: Duration = Duration::from_millis(90);
pub const CAP_DRAIN: Duration = Duration::from_millis(250);

/// When an app went out of sight, for one that is frozen while it is.
#[derive(Default)]
pub struct Drain(Option<Instant>);

impl Drain {
    pub fn past_initial(&self, hidden: bool, now: Instant) -> bool {
        hidden && self.0.is_some_and(|since| now.duration_since(since) >= DRAIN)
    }

    /// Note whether the app is `hidden`, and say whether it is to be frozen now.
    pub fn freeze(&mut self, hidden: bool, now: Instant) -> bool {
        self.freeze_with_cap(hidden, false, now)
    }

    pub fn freeze_with_cap(&mut self, hidden: bool, holds_cap: bool, now: Instant) -> bool {
        if !hidden {
            self.0 = None;
            return false;
        }
        let elapsed = now.duration_since(*self.0.get_or_insert(now));
        let wait = if holds_cap { CAP_DRAIN } else { DRAIN };
        elapsed >= wait
    }
}

fn note(dir: &Path, name: &str, pid: u32) -> PathBuf {
    dir.join(format!("{name}-{pid}"))
}

/// Tell the app whether it is hidden, if that is not what it was `told` before.
pub fn tell_hidden(dir: &Path, pid: u32, hidden: bool, told: &mut Option<bool>) {
    tell(note(dir, "hidden", pid), hidden, told);
}

/// Tell the app whether another screen has the keys, in the same way.
pub fn tell_behind(dir: &Path, pid: u32, behind: bool, told: &mut Option<bool>) {
    tell(note(dir, "behind", pid), behind, told);
}

fn tell(note: PathBuf, on: bool, told: &mut Option<bool>) {
    if *told == Some(on) {
        return;
    }
    let _ = if on { std::fs::write(note, "") } else { std::fs::remove_file(note) };
    *told = Some(on);
}

pub fn wants_dim(dir: &Path, pid: u32) -> bool {
    note(dir, "dim", pid).exists()
}

pub fn wants_keys(dir: &Path, pid: u32) -> bool {
    note(dir, "keys", pid).exists()
}

pub fn wants_active(dir: &Path, pid: u32) -> bool {
    note(dir, "active", pid).exists()
}

pub fn wants_awake(dir: &Path, pid: u32) -> bool {
    note(dir, "awake", pid).exists()
}

/// Whether the app in front keeps the panel lit: not while a lock, the switcher or a dialog
/// covers it.
pub fn front_awake(covered: bool, front: Option<(&Path, u32)>) -> bool {
    !covered && front.is_some_and(|(dir, pid)| wants_awake(dir, pid))
}

/// The notes of one app, removed with it: a killed app leaves its own, and the kernel gives its
/// pid to another process.
pub struct Notes {
    dir: PathBuf,
    pid: u32,
}

impl Notes {
    pub fn of(dir: &Path, pid: u32) -> Self {
        Self { dir: dir.to_path_buf(), pid }
    }
}

impl Drop for Notes {
    fn drop(&mut self) {
        for name in ["active", "awake", "behind", "dim", "hidden", "keys"] {
            let _ = std::fs::remove_file(note(&self.dir, name, self.pid));
        }
    }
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
    fn cap_holder_gets_up_to_cap_drain_and_freezes_as_soon_as_lock_drops() {
        let start = Instant::now();
        let mut drain = Drain::default();
        assert!(!drain.freeze_with_cap(true, true, start));
        assert!(!drain.past_initial(true, start + DRAIN / 2));
        assert!(drain.past_initial(true, start + DRAIN));
        assert!(!drain.freeze_with_cap(true, true, start + DRAIN));
        assert!(
            drain.freeze_with_cap(true, false, start + Duration::from_millis(130)),
            "freezes immediately once cz-cap.lock drops after initial drain"
        );

        let mut stuck = Drain::default();
        assert!(!stuck.freeze_with_cap(true, true, start));
        assert!(!stuck.freeze_with_cap(true, true, start + Duration::from_millis(200)));
        assert!(stuck.freeze_with_cap(true, true, start + CAP_DRAIN));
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
        std::fs::write(dir.join("active-7"), "").unwrap();
        assert!(wants_active(&dir, 7) && !wants_active(&dir, 70));
        std::fs::write(dir.join("keys-7"), "").unwrap();
        assert!(wants_keys(&dir, 7) && !wants_keys(&dir, 70));
        let mut told = None;
        tell_behind(&dir, 7, true, &mut told);
        assert!(dir.join("behind-7").exists() && dir.join("hidden-7").exists());
        tell_behind(&dir, 7, false, &mut told);
        assert!(!dir.join("behind-7").exists() && dir.join("hidden-7").exists());

        std::fs::write(dir.join("awake-70"), "").unwrap();
        assert!(wants_awake(&dir, 70) && !wants_awake(&dir, 7));
        drop(Notes::of(&dir, 7));
        let left: Vec<_> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["awake-70"], "a gone app leaves nothing, and another keeps its own");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_the_uncovered_app_in_front_keeps_the_panel_lit() {
        let dir = std::env::temp_dir().join(format!("cz-app-awake-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("awake-7"), "").unwrap();
        assert!(front_awake(false, Some((&dir, 7))));
        assert!(!front_awake(true, Some((&dir, 7))), "under a lock, the switcher or a dialog");
        assert!(!front_awake(false, None), "in the background");
        assert!(!front_awake(false, Some((&dir, 8))), "another app is in front");
        std::fs::remove_file(dir.join("awake-7")).unwrap();
        assert!(!front_awake(false, Some((&dir, 7))), "paused");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
