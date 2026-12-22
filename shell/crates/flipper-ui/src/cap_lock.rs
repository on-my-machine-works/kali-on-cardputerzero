//! Who has the 14-pin Cap: the reader's side of `cz-cap.lock`.
//!
//! A deck app that uses a Cap (`cz-cap`'s `CapSession`) holds an exclusive `flock` on
//! this file for as long as it needs the header's 5V rail and `/dev/ttyS0`. The kernel
//! drops the lock with its process, so a lock that is taken always has a live owner,
//! and the JSON line in the file only says who. A file left by a process that died is
//! not a lock.

use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

const NAME: &str = "cz-cap.lock";

/// The process that has the Cap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    /// The app's name, or empty when the file does not say.
    pub app: String,
    pub pid: Option<u32>,
}

impl Owner {
    /// What to call it on the panel.
    pub fn name(&self) -> &str {
        if self.app.is_empty() {
            "another app"
        } else {
            &self.app
        }
    }

    fn parse(raw: &str) -> Self {
        let app = value(raw, "app").map(|v| v.trim_matches('"')).unwrap_or_default();
        Self {
            // On the panel and in the journal, so nothing but a plain name.
            app: app
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || "-_. ".contains(*c))
                .take(24)
                .collect(),
            pid: value(raw, "pid").and_then(|v| v.parse().ok()),
        }
    }
}

/// `key`'s value in `{"key":value}`, or in the older `key=value` words.
fn value<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    let json = format!("\"{key}\":");
    if let Some(at) = raw.find(&json) {
        return raw[at + json.len()..].split([',', '}']).next().map(str::trim);
    }
    raw.split_whitespace().find_map(|word| word.strip_prefix(key)?.strip_prefix('='))
}

/// Where the deck apps keep the lock: `$CZ_CAP_LOCK`, or the user's runtime directory.
/// Root is asked to clean up for a user, so it looks in that user's.
pub fn path() -> PathBuf {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(path) = var("CZ_CAP_LOCK") {
        return path;
    }
    if let Some(dir) = var("CZ_RUNTIME_DIR") {
        return dir.join(NAME);
    }
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let for_uid = |uid: u32| PathBuf::from(format!("/run/user/{uid}"));
    if uid == 0 {
        let sudo = std::env::var("SUDO_UID").ok().and_then(|v| v.parse::<u32>().ok());
        let asked = sudo.filter(|&u| u != 0).map(for_uid).filter(|d| d.is_dir());
        // The image's own user, for a call that did not come through sudo.
        let dir = asked.or_else(|| {
            Some(for_uid(1000)).filter(|d| d.is_dir() && !Path::new("/run/user/0").is_dir())
        });
        if let Some(dir) = dir {
            return dir.join(NAME);
        }
    }
    let own = for_uid(uid);
    match var("XDG_RUNTIME_DIR") {
        // A hosted app's own directory is under the user's, and the lock is not in it.
        Some(xdg) if !xdg.starts_with(&own) && !own.is_dir() => xdg.join(NAME),
        _ => own.join(NAME),
    }
}

/// The lock, taken. It is given back by name and not by closing the file: a child that
/// another thread is starting has a copy of the descriptor until its `exec`, and would
/// keep the lock, and so the Cap, from the next app for that long.
struct Held(File);

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: flock on a descriptor that `self.0` keeps open.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// Take the lock at `path` for a moment, or say who has it. `Ok(None)` when there is no
/// lock file, so nothing has used a Cap since the device started.
fn take(path: &Path, how: libc::c_int) -> Result<Option<Held>, Owner> {
    let Ok(mut file) = File::open(path) else { return Ok(None) };
    // SAFETY: flock on a descriptor that `file` keeps open.
    if unsafe { libc::flock(file.as_raw_fd(), how | libc::LOCK_NB) } == 0 {
        return Ok(Some(Held(file)));
    }
    let mut raw = String::new();
    let _ = file.read_to_string(&mut raw);
    Err(Owner::parse(&raw))
}

/// The live process that has the Cap, if one does.
pub fn owner() -> Option<Owner> {
    take(&path(), libc::LOCK_SH).err()
}

/// Run `act` with the Cap kept free, or say who has it. No session can start, and turn
/// the 5V rail on, between the look at the lock and what `act` does to the rail.
pub fn while_free<T>(act: impl FnOnce() -> T) -> Result<T, Owner> {
    while_free_at(&path(), act)
}

fn while_free_at<T>(path: &Path, act: impl FnOnce() -> T) -> Result<T, Owner> {
    let _held = take(path, libc::LOCK_EX)?;
    Ok(act())
}

/// Shell for the root scripts: `ext_5v VALUE` writes the header's 5V rail, but never
/// turns it off while a live process has the Cap, and fails when it did not write.
/// The lock is held across the write, as in [`while_free`]. Without a `flock` that
/// answers, the rail stays as it is.
pub fn rail_script() -> String {
    let lock = path().to_string_lossy().replace('\'', r"'\''");
    format!("CAP_LOCK='{lock}'\n{RAIL_FN}")
}

const RAIL_FN: &str = r#"
EXT_5V=${EXT_5V:-/sys/class/leds/ext_5v_out/brightness}
ext_5v() {
    [ -w "$EXT_5V" ] || return 1
    if [ "$1" = 0 ] && [ -f "$CAP_LOCK" ]; then
        # Opened for reading: this runs as root, and the file is the user's.
        (flock -n 9 && echo 0 > "$EXT_5V") 2>/dev/null 9<"$CAP_LOCK"
    else
        echo "$1" > "$EXT_5V" 2>/dev/null
    fi
}
"#;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A lock file of a test's own, held as a deck app holds it until dropped.
    pub(crate) struct Fixture {
        pub dir: PathBuf,
        pub lock: PathBuf,
        held: Option<Held>,
    }

    impl Fixture {
        pub(crate) fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("cz-cap-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self { lock: dir.join(NAME), dir, held: None }
        }

        pub(crate) fn hold(&mut self) {
            std::fs::write(
                &self.lock,
                "{\"pid\":4242,\"app\":\"cz-wardrive\",\"cap\":\"lora1262-gnss\",\"ts\":1}\n",
            )
            .unwrap();
            let file = File::open(&self.lock).unwrap();
            // SAFETY: flock on a descriptor that `file` keeps open.
            assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
            self.held = Some(Held(file));
        }

        /// The app died: its lock goes, and what it wrote stays.
        pub(crate) fn drop_lock(&mut self) {
            self.held = None;
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn only_a_live_holder_owns_the_cap() {
        let mut cap = Fixture::new("owner");
        assert_eq!(while_free_at(&cap.lock, || 1), Ok(1), "no lock file");
        cap.hold();
        let owner = while_free_at(&cap.lock, || unreachable!("the Cap is held")).unwrap_err();
        assert_eq!((owner.name(), owner.pid), ("cz-wardrive", Some(4242)));
        cap.drop_lock();
        assert_eq!(while_free_at(&cap.lock, || 2), Ok(2), "a dead app's file is not a lock");
    }

    #[test]
    fn an_owner_is_named_from_either_format() {
        assert_eq!(Owner::parse("pid=7 app=cz-nfc"), Owner { app: "cz-nfc".into(), pid: Some(7) });
        assert_eq!(Owner::parse("").name(), "another app");
        assert_eq!(Owner::parse("{\"pid\":1,\"app\":\"a\\u0007;$b\"}").app, "au0007b");
    }

    #[test]
    fn the_scripts_leave_the_rail_on_for_a_live_holder() {
        let mut cap = Fixture::new("rail");
        let rail = cap.dir.join("brightness");
        let run = |value: &str, lock: &Path| {
            let script = format!("{RAIL_FN}ext_5v {value}");
            std::process::Command::new("/bin/sh")
                .args(["-c", &script])
                .env("CAP_LOCK", lock)
                .env("EXT_5V", &rail)
                .status()
                .unwrap()
                .success()
        };
        let read = || std::fs::read_to_string(&rail).unwrap().trim().to_string();
        std::fs::write(&rail, "1").unwrap();
        cap.hold();
        assert!(!run("0", &cap.lock));
        assert_eq!(read(), "1", "power stays on under a session");
        assert!(run("1", &cap.lock), "turning it on takes nothing away");
        cap.drop_lock();
        assert!(run("0", &cap.lock));
        assert_eq!(read(), "0");
        assert!(run("1", &cap.lock));
        assert!(run("0", &cap.dir.join("none")), "no lock file");
        assert_eq!(read(), "0");
    }
}
