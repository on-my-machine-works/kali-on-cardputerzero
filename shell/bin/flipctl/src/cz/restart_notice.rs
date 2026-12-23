//! After an update or a rollback the old drivers run until the device restarts, and so
//! does the old `gpu_mem`. `cz-ota restart-pending` knows whether that is the case: the
//! shell then asks once, and `Update Kali CZ` says so until the restart.

use std::sync::atomic::{AtomicBool, Ordering};

pub const LATER: &str = "Later";
pub const REBOOT: &str = "Reboot";

static PENDING: AtomicBool = AtomicBool::new(false);
#[cfg(any(feature = "device", test))]
static ASK: AtomicBool = AtomicBool::new(false);

pub fn row_status() -> &'static str {
    if PENDING.load(Ordering::Relaxed) {
        "Restart needed"
    } else {
        ""
    }
}

pub fn dialog_lines(version: &str) -> Vec<String> {
    let first = if version.is_empty() {
        "Update installed.".into()
    } else {
        format!("{version} installed.")
    };
    vec![first, "Restart now to finish?".into()]
}

#[cfg(feature = "device")]
pub use device::{take_ask, watch};

#[cfg(feature = "device")]
mod device {
    use super::{Ordering, ASK, PENDING};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    const RESULT: &str = "/run/cz-ota-commit.status";
    /// Written last, after cz-ota has seen the new shell run for 8 seconds. A restart
    /// before that would cut the update short.
    const DONE: &str = "/run/cz-ota-commit.done";
    const WAIT: Duration = Duration::from_secs(30);

    pub fn watch() {
        let _ = std::thread::Builder::new().name("restart-notice".into()).spawn(|| {
            let step = Duration::from_secs(1);
            let mut waited = Duration::ZERO;
            while !Path::new(DONE).exists() && waited < WAIT {
                std::thread::sleep(step);
                waited += step;
            }
            let pending = Command::new(flipper_ui::xdg::cz_bin_str("cz-ota"))
                .arg("restart-pending")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            PENDING.store(pending, Ordering::Relaxed);
            if pending && super::unasked(Path::new(RESULT), Path::new(DONE), &asked_file()) {
                ASK.store(true, Ordering::Relaxed);
            }
        });
    }

    /// True once per update, for the caller that then shows the dialog.
    pub fn take_ask() -> bool {
        if !ASK.swap(false, Ordering::Relaxed) {
            return false;
        }
        super::mark_asked(Path::new(DONE), &asked_file());
        true
    }

    fn asked_file() -> PathBuf {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_else(|| "/run/user/1000".into());
        PathBuf::from(dir).join("czctl/restart-asked")
    }
}

/// An update went well, and nobody was asked about that one yet: the shell can be
/// restarted for other reasons before the device is.
#[cfg(any(feature = "device", test))]
fn unasked(result: &std::path::Path, done: &std::path::Path, asked: &std::path::Path) -> bool {
    let ok = std::fs::read_to_string(result).is_ok_and(|s| s.trim() == "ok");
    ok && stamp(done).is_some_and(|now| std::fs::read_to_string(asked).ok() != Some(now))
}

#[cfg(any(feature = "device", test))]
fn mark_asked(done: &std::path::Path, asked: &std::path::Path) {
    let Some(now) = stamp(done) else { return };
    if let Some(dir) = asked.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(asked, now);
}

#[cfg(any(feature = "device", test))]
fn stamp(done: &std::path::Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(done).ok()?;
    Some(format!("{}.{}", meta.mtime(), meta.mtime_nsec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_good_update_asks_once() {
        let dir = std::env::temp_dir().join(format!("cz-restart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (result, done, asked) = (dir.join("status"), dir.join("done"), dir.join("run/asked"));
        assert!(!unasked(&result, &done, &asked), "no update since the device started");

        std::fs::write(&result, "rolled_back\n").unwrap();
        std::fs::write(&done, "").unwrap();
        assert!(!unasked(&result, &done, &asked), "the update did not hold");

        std::fs::write(&result, "ok\n").unwrap();
        assert!(unasked(&result, &done, &asked));
        mark_asked(&done, &asked);
        assert!(!unasked(&result, &done, &asked), "asked already");

        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options().write(true).open(&done).unwrap().set_modified(later).unwrap();
        assert!(unasked(&result, &done, &asked), "a second update asks again");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dialog_lines_fit_within_modal_text_budget() {
        let budget = (flipper_ui::theme::metric::MODAL_W - 20) as u16;
        for version in ["", "v0.13.0", "weekly-2026.12.21"] {
            for line in dialog_lines(version) {
                assert!(
                    flipper_ui::font::TITLE.text_width(&line) <= budget,
                    "{line:?} is too wide"
                );
            }
        }
    }
}
