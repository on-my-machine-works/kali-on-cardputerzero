use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

pub use cz_hub::vault::State;
use flipper_ui::admin::{self, Action, Feed, Zeroizing};
use flipper_ui::xdg::{read_pref, user_home, write_pref};

use super::security::{self, stdin_line, Change, Job};

const HELPER: &str = "/usr/bin/cz-vault";
pub const MIN_PASSPHRASE: usize = 8;
const WRONG_PASSPHRASE: i32 = 3;

const MIB: u64 = 1 << 20;
const KEEP_FREE: u64 = 512 * MIB;
const SIZES: [(u64, &str, &str); 4] = [
    (256, "256", "256 MiB"), // not-a-panel-dimension
    (512, "512", "512 MiB"),
    (1024, "1024", "1 GiB"),
    (2048, "2048", "2 GiB"),
];

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Row {
    Status,
    Size,
    Passphrase,
    Create,
    Unlock,
    Lock,
    LockWithScreen,
    UnlockWithScreen,
    Change,
    UseLogin,
    Remove,
}

impl Row {
    pub fn shown(self, state: State, login: bool) -> bool {
        match self {
            Row::Status => true,
            Row::Size | Row::Passphrase | Row::Create => state == State::Off,
            Row::Unlock => state == State::Locked,
            Row::Lock => state == State::Open,
            Row::UnlockWithScreen => state != State::Off && login,
            Row::UseLogin => state != State::Off && !login,
            Row::LockWithScreen | Row::Change | Row::Remove => state != State::Off,
        }
    }

    pub fn toggles(self) -> bool {
        matches!(self, Row::LockWithScreen | Row::UnlockWithScreen)
    }

    pub fn verb(self) -> &'static str {
        match self {
            Row::Status => "",
            Row::Size | Row::Passphrase | Row::Change | Row::UseLogin => "Change",
            Row::Create => "Create",
            Row::Unlock => "Unlock",
            Row::Lock => "Lock",
            Row::LockWithScreen | Row::UnlockWithScreen => "Toggle",
            Row::Remove => "Remove",
        }
    }
}

static SIZE: AtomicUsize = AtomicUsize::new(1);
static OWN_PASSPHRASE: AtomicBool = AtomicBool::new(false);

pub const PASSPHRASES: [&str; 2] = ["Login password", "Separate"];

fn free_space() -> u64 {
    // SAFETY: the path is a C string and `fs` is a statvfs to be filled in.
    unsafe {
        let mut fs: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c"/var/lib".as_ptr(), &mut fs) != 0 {
            return 0;
        }
        #[allow(clippy::unnecessary_cast)]
        let free = fs.f_bavail as u64 * fs.f_frsize as u64;
        free
    }
}

fn sizes_for(free: u64) -> &'static [(u64, &'static str, &'static str)] {
    &SIZES[..SIZES.iter().take_while(|s| s.0 * MIB + KEEP_FREE <= free).count()]
}

fn sizes() -> &'static [(u64, &'static str, &'static str)] {
    if super::render_demo::on() {
        return &SIZES;
    }
    sizes_for(free_space())
}

pub fn size_labels() -> Vec<String> {
    sizes().iter().map(|s| s.2.to_string()).collect()
}

pub fn size_at() -> Option<usize> {
    sizes().len().checked_sub(1).map(|last| SIZE.load(Ordering::Relaxed).min(last))
}

pub fn set_size(at: usize) {
    SIZE.store(at, Ordering::Relaxed);
}

pub fn size_label() -> &'static str {
    size_at().map_or("No space", |at| SIZES[at].2)
}

pub fn own_passphrase() -> bool {
    OWN_PASSPHRASE.load(Ordering::Relaxed)
}

pub fn set_own_passphrase(own: bool) {
    OWN_PASSPHRASE.store(own, Ordering::Relaxed);
}

pub fn with_login() -> bool {
    super::render_demo::on() || read_pref("vault_key").is_some_and(|v| v.trim() == "login")
}

fn set_with_login(login: bool) {
    let _ = write_pref("vault_key", if login { "login\n" } else { "own\n" });
}

fn locks_with_screen() -> bool {
    read_pref("vault_lock").is_none_or(|v| v.trim() != "off")
}

fn unlocks_with_screen() -> bool {
    with_login() && read_pref("vault_unlock").is_some_and(|v| v.trim() == "on")
}

pub fn toggle(row: Row) {
    let (name, on) = match row {
        Row::LockWithScreen => ("vault_lock", locks_with_screen()),
        Row::UnlockWithScreen => ("vault_unlock", unlocks_with_screen()),
        _ => return,
    };
    let _ = write_pref(name, if on { "off\n" } else { "on\n" });
}

static RUNNING: Mutex<usize> = Mutex::new(0);
static IDLE: Condvar = Condvar::new();

struct Busy;

impl Busy {
    fn new() -> Self {
        *RUNNING.lock().unwrap() += 1;
        Self
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        *RUNNING.lock().unwrap() -= 1;
        IDLE.notify_all();
        security::redraw_status();
    }
}

fn busy() -> bool {
    *RUNNING.lock().unwrap() > 0
}

pub fn state() -> State {
    if super::render_demo::on() {
        return State::Locked;
    }
    cz_hub::vault::state()
}

pub fn summary() -> &'static str {
    match state() {
        State::Off => "Not set up",
        State::Locked => "Locked",
        State::Open => "Unlocked",
    }
}

fn used() -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(user_home().join("captures").as_os_str().as_bytes()).ok()?;
    // SAFETY: the path is a C string and `fs` is a statvfs to be filled in.
    let fs = unsafe {
        let mut fs: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(path.as_ptr(), &mut fs) == 0).then_some(fs)?
    };
    #[allow(clippy::unnecessary_cast)]
    let mib = |blocks| blocks as u64 * fs.f_frsize as u64 / MIB;
    Some(format!("{} of {} MiB", mib(fs.f_blocks - fs.f_bfree), mib(fs.f_blocks)))
}

pub fn row_status(row: Row) -> String {
    let on_off = |on| if on { "< ON >" } else { "< OFF >" }.to_string();
    match row {
        Row::Status if busy() => "Working...".into(),
        Row::Status => match state() {
            State::Off => "Not encrypted".into(),
            State::Locked => "Locked".into(),
            State::Open => used().unwrap_or_else(|| "Unlocked".into()),
        },
        Row::Size => size_label().into(),
        Row::Passphrase => PASSPHRASES[usize::from(own_passphrase())].into(),
        Row::LockWithScreen => on_off(locks_with_screen()),
        Row::UnlockWithScreen => on_off(unlocks_with_screen()),
        Row::Create | Row::Unlock | Row::Lock | Row::Change | Row::UseLogin | Row::Remove => {
            String::new()
        }
    }
}

pub fn create(passphrase: Zeroizing<String>, login: bool) -> Option<Job> {
    let args = [HELPER, "init", "--size-mb", SIZES[size_at()?].1];
    let stdin = Some(stdin_line(&passphrase));
    let answer = login.then_some(passphrase);
    let busy = Busy::new();
    Some(security::spawn_job(
        Action::Vault,
        args,
        Feed { answer, stdin },
        "Vault created.",
        "The vault was not created.",
        move || {
            let _busy = busy;
            set_with_login(login);
            Vec::new()
        },
    ))
}

pub fn lock_now() -> Job {
    let busy = Busy::new();
    security::spawn_job(
        Action::Vault,
        [HELPER, "lock", "--force"],
        Feed::default(),
        "Vault locked.",
        "The vault did not lock.",
        move || {
            let _busy = busy;
            Vec::new()
        },
    )
}

fn two_lines(change: &Change) -> Zeroizing<Vec<u8>> {
    let mut lines = Zeroizing::new(Vec::with_capacity(change.current.len() + change.new.len() + 2));
    for secret in [&change.current, &change.new] {
        lines.extend_from_slice(secret.as_bytes());
        lines.push(b'\n');
    }
    lines
}

/// Whether the login password can open a vault: not the image's, and long enough.
pub fn login_fits(password: &str) -> bool {
    password != "kali" && password.chars().count() >= MIN_PASSPHRASE
}

/// `login`: the new passphrase is the login password, and follows it from now on.
pub fn change_passphrase(change: Change, login: bool) -> Job {
    let busy = Busy::new();
    let stdin = Some(two_lines(&change));
    security::spawn_job(
        Action::Vault,
        [HELPER, "passwd"],
        Feed { answer: login.then_some(change.new), stdin },
        if login { "Vault uses the login password." } else { "Vault passphrase changed." },
        "Nothing was changed.",
        move || {
            let _busy = busy;
            set_with_login(login);
            Vec::new()
        },
    )
}

pub fn remove() -> Job {
    let busy = Busy::new();
    security::spawn_job(
        Action::Vault,
        [HELPER, "reset", "--delete-data"],
        Feed { answer: None, stdin: Some(stdin_line("DELETE")) },
        "Vault deleted.",
        "The vault was not deleted.",
        move || {
            let _busy = busy;
            set_with_login(false);
            Vec::new()
        },
    )
}

const TOO_SHORT: [&str; 2] = ["The vault needs 8 characters,", "so it keeps the old password."];

pub fn follow_login(change: Change) -> Vec<String> {
    if state() == State::Off || !with_login() {
        return Vec::new();
    }
    if !login_fits(&change.new) {
        eprintln!("vault          keeps its passphrase: the login password is too short");
        set_with_login(false);
        return TOO_SHORT.map(String::from).into();
    }
    let _busy = Busy::new();
    let stdin = Some(two_lines(&change));
    let feed = Feed { answer: Some(change.new), stdin };
    match admin::run_fed(Action::Vault, &[HELPER, "passwd"], feed, |_| {}) {
        Ok(()) => Vec::new(),
        Err(why) => {
            eprintln!("vault          keeps its passphrase: {why}");
            keep_passphrase()
        }
    }
}

pub fn keep_passphrase() -> Vec<String> {
    if state() == State::Off || !with_login() {
        return Vec::new();
    }
    set_with_login(false);
    vec!["The vault still opens with".into(), "the old password.".into()]
}

#[derive(Debug, PartialEq)]
pub enum Answer {
    Right,
    Wrong,
    Failed(String),
}

pub fn open(secret: &mut String) -> Answer {
    let _busy = Busy::new();
    let line = stdin_line(secret);
    admin::clear(secret);
    let run = || {
        let mut child = Command::new("/usr/bin/sudo")
            .args(["-n", "--", HELPER, "open"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(&line);
        }
        child.wait_with_output()
    };
    let out = match run() {
        Ok(out) => out,
        Err(e) => return Answer::Failed(e.to_string()),
    };
    match out.status.code() {
        Some(0) => Answer::Right,
        Some(WRONG_PASSPHRASE) => Answer::Wrong,
        _ => Answer::Failed(security::helper_words(&String::from_utf8_lossy(&out.stderr))),
    }
}

static SCREEN_LOCKED: AtomicBool = AtomicBool::new(false);
static CLOSED: Condvar = Condvar::new();
static CLOSING: Mutex<bool> = Mutex::new(false);

fn close() -> Result<(), String> {
    let out = Command::new("/usr/bin/sudo")
        .args(["-n", "--", HELPER, "lock", "--force"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    Err(security::helper_words(&String::from_utf8_lossy(&out.stderr)))
}

pub fn screen_locked() {
    SCREEN_LOCKED.store(true, Ordering::SeqCst);
    if !locks_with_screen() || (!busy() && state() != State::Open) {
        return;
    }
    if std::mem::replace(&mut *CLOSING.lock().unwrap(), true) {
        return;
    }
    std::thread::spawn(|| {
        let idle = IDLE.wait_while(RUNNING.lock().unwrap(), |n| *n != 0).unwrap();
        drop(idle);
        if let Err(why) = close() {
            eprintln!("vault          still open: {why}");
        }
        *CLOSING.lock().unwrap() = false;
        CLOSED.notify_all();
        security::redraw_status();
    });
}

pub fn screen_unlocked(password: Option<Zeroizing<String>>) {
    SCREEN_LOCKED.store(false, Ordering::SeqCst);
    let Some(mut password) = password else { return };
    if !unlocks_with_screen() {
        return;
    }
    std::thread::spawn(move || {
        let ready = CLOSED.wait_while(CLOSING.lock().unwrap(), |closing| *closing).unwrap();
        let _busy = Busy::new();
        drop(ready);
        if !SCREEN_LOCKED.load(Ordering::SeqCst) && state() == State::Locked {
            if let Answer::Failed(why) = open(&mut password) {
                eprintln!("vault          not opened with the screen: {why}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_fits_on_one_screen() {
        use Row::*;
        let all = [
            Status,
            Size,
            Passphrase,
            Create,
            Unlock,
            Lock,
            LockWithScreen,
            UnlockWithScreen,
            Change,
            UseLogin,
            Remove,
        ];
        let shown =
            |state, login| all.into_iter().filter(|r| r.shown(state, login)).collect::<Vec<_>>();
        assert_eq!(shown(State::Off, false), [Status, Size, Passphrase, Create]);
        assert_eq!(shown(State::Off, true), [Status, Size, Passphrase, Create]);
        assert_eq!(
            shown(State::Locked, false),
            [Status, Unlock, LockWithScreen, Change, UseLogin, Remove]
        );
        assert_eq!(
            shown(State::Open, true),
            [Status, Lock, LockWithScreen, UnlockWithScreen, Change, Remove]
        );
        for state in [State::Off, State::Locked, State::Open] {
            let rows = flipper_ui::theme::count::LIST_VISIBLE_ROWS as usize;
            assert!(shown(state, true).len() <= rows);
            assert!(shown(state, false).len() <= rows);
        }
    }

    #[test]
    fn sizes_leave_half_a_gibibyte_free() {
        let labels = |mib: u64| sizes_for(mib * MIB).iter().map(|s| s.0).collect::<Vec<_>>();
        assert!(labels(0).is_empty());
        assert!(labels(767).is_empty());
        assert_eq!(labels(768), [256]); // not-a-panel-dimension
        assert_eq!(labels(1024), [256, 512]); // not-a-panel-dimension
        assert_eq!(labels(64 * 1024).len(), SIZES.len());
    }

    #[test]
    fn the_vault_takes_a_login_password_of_8_characters() {
        for (password, fits) in [("kali", false), ("seven77", false), ("eight888", true)] {
            assert_eq!(login_fits(password), fits, "{password}");
        }
    }

    #[test]
    fn both_passphrases_go_on_one_line_each() {
        let secret = |s: &str| Zeroizing::new(s.to_string());
        let change = Change { current: secret("old one"), new: secret("new one") };
        assert_eq!(two_lines(&change).as_slice(), b"old one\nnew one\n");
    }
}
