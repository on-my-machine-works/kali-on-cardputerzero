//! Security: how a locked device unlocks, when it locks by itself, what this device
//! leaves open, and the changes that close some of it (the login password, SSH).
//!
//! The lock settings are read on every turn of the loop, so they live in memory and
//! are written through to the user's prefs. The status checks start programs and
//! one of them costs a password check, so they run on a thread and are kept a while.
//! The changes run as root through `cz-harden`, on a thread, with sudo asking for
//! the password on the panel when it needs one.

use super::vnc_password::{self, Preset};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flipper_ui::xdg::{read_pref, write_pref};

/// What unlocks a locked device.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Unlock {
    /// Tab, Ok or Run, as before: a guard against stray presses.
    Keys,
    /// The login password. The panel stays dark and shows nothing until it is given.
    Password,
}

/// Idle times that lock, in seconds; 0 is never.
pub const AUTO_LOCK_STEPS: [u32; 5] = [0, 60, 300, 900, 1800];

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
struct Settings {
    unlock: Unlock,
    auto_lock: u32,
    at_boot: bool,
}

fn parse_settings(unlock: Option<String>, auto: Option<String>, boot: Option<String>) -> Settings {
    let unlock = match unlock.as_deref().map(str::trim) {
        Some("password") => Unlock::Password,
        _ => Unlock::Keys,
    };
    let auto_lock = auto
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|s| AUTO_LOCK_STEPS.contains(s))
        .unwrap_or(0);
    let at_boot = boot.is_some_and(|s| s.trim() == "on");
    Settings { unlock, auto_lock, at_boot }
}

static SETTINGS: Mutex<Option<Settings>> = Mutex::new(None);

fn read_settings() -> Settings {
    parse_settings(read_pref("lock_unlock"), read_pref("lock_auto"), read_pref("lock_boot"))
}

fn settings() -> Settings {
    *SETTINGS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(read_settings)
}

/// The terminal can run "cz-harden undo" while this panel is running. Use
/// the existing config watcher and check again at the point of locking.
pub fn refresh_settings() -> Unlock {
    let mut cache = SETTINGS.lock().unwrap_or_else(|e| e.into_inner());
    // Only an explicit choice of keys can weaken an existing password lock.
    let unlock = read_pref("lock_unlock");
    if !matches!(unlock.as_deref().map(str::trim), Some("password" | "keys")) {
        return cache.get_or_insert_with(read_settings).unlock;
    }
    let next = parse_settings(unlock, read_pref("lock_auto"), read_pref("lock_boot"));
    if cache.replace(next) != Some(next) {
        AUDIT_DONE.fetch_add(1, Ordering::Relaxed);
    }
    next.unlock
}

fn change(edit: impl FnOnce(&mut Settings)) -> Settings {
    let mut cache = SETTINGS.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = *cache.get_or_insert_with(read_settings);
    edit(&mut next);
    let unlock = if next.unlock == Unlock::Password { "password" } else { "keys" };
    let _ = write_pref("lock_unlock", &format!("{unlock}\n"));
    let auto = if next.auto_lock == 0 { "off".into() } else { next.auto_lock.to_string() };
    let _ = write_pref("lock_auto", &format!("{auto}\n"));
    let _ = write_pref("lock_boot", if next.at_boot { "on\n" } else { "off\n" });
    *cache = Some(next);
    next
}

pub fn unlock() -> Unlock {
    settings().unlock
}

/// Only after the password has been confirmed on the device: see `cz::unlock`.
pub fn set_unlock(unlock: Unlock) {
    change(|s| s.unlock = unlock);
    eprintln!("lock           unlock with {unlock:?}");
}

pub fn auto_lock_secs() -> u32 {
    settings().auto_lock
}

pub(super) fn step_in(steps: &[u32], cur: u32, up: bool) -> u32 {
    if up {
        steps.iter().copied().find(|&s| s > cur).unwrap_or(cur)
    } else {
        steps.iter().rev().copied().find(|&s| s < cur).unwrap_or(cur)
    }
}

pub fn step_auto_lock(up: bool) -> bool {
    let cur = auto_lock_secs();
    let next = step_in(&AUTO_LOCK_STEPS, cur, up);
    if next == cur {
        return false;
    }
    change(|s| s.auto_lock = next);
    true
}

/// Ok on the row: on to the next, and from the last back to Off.
pub fn cycle_auto_lock() -> bool {
    let cur = auto_lock_secs();
    let next = step_in(&AUTO_LOCK_STEPS, cur, true);
    change(|s| s.auto_lock = if next == cur { 0 } else { next });
    true
}

pub fn auto_lock_status() -> String {
    let label = match auto_lock_secs() {
        0 => "OFF".to_string(),
        s if s % 60 == 0 => format!("{}m", s / 60),
        s => format!("{s}s"),
    };
    format!("< {label} >")
}

pub fn auto_lock_ends() -> (bool, bool) {
    let s = auto_lock_secs();
    (s == 0, s == *AUTO_LOCK_STEPS.last().unwrap())
}

pub fn lock_at_boot() -> bool {
    settings().at_boot
}

pub fn toggle_lock_at_boot() {
    change(|s| s.at_boot = !s.at_boot);
}

pub fn lock_at_boot_status() -> String {
    if lock_at_boot() { "< ON >" } else { "< OFF >" }.into()
}

// ── The password ────────────────────────────────────────────────────────────

/// The login name of the user this runs as, from /etc/passwd.
pub fn user_name() -> Option<String> {
    // SAFETY: getuid cannot fail and touches no memory of ours.
    let uid = unsafe { libc::getuid() }.to_string();
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        (fields.nth(1)? == uid).then(|| name.to_string())
    })
}

/// Whether `secret` is this user's login password. It is cleared either way.
///
/// `unix_chkpwd` is the setgid helper pam_unix itself uses: it reads the shadow
/// file for the calling user only, so no root and no PAM stack is needed here. The
/// password goes over a pipe, never in argv or the environment.
pub fn check_password(secret: &mut String) -> bool {
    use std::io::Write;
    let ok = (|| {
        if secret.is_empty() || secret.len() > flipper_ui::admin::MAX_PASSWORD {
            return false;
        }
        let Some(user) = user_name() else { return false };
        let helper = ["/usr/sbin/unix_chkpwd", "/sbin/unix_chkpwd"]
            .into_iter()
            .find(|p| Path::new(p).exists());
        let Some(helper) = helper else { return false };
        let Ok(mut child) = Command::new(helper)
            .args([user.as_str(), "nonull"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(secret.as_bytes());
            let _ = pipe.write_all(&[0]);
        }
        child.wait().is_ok_and(|s| s.success())
    })();
    flipper_ui::admin::clear(secret);
    ok
}

// ── Wrong passwords ─────────────────────────────────────────────────────────

/// Wrong passwords before any wait.
const FREE_TRIES: u32 = 5;
/// The first wait, doubled for each wrong password after it.
const FIRST_WAIT: u64 = 30;
/// The longest wait.
const LONGEST_WAIT: u64 = 30 * 60;

/// Wrong passwords in a row, and when the last one was, in seconds since the epoch.
/// Kept on disk, so a reboot does not buy more guesses.
#[derive(Copy, Clone, Default, PartialEq, Eq, Debug)]
struct Tries {
    wrong: u32,
    last: u64,
}

impl Tries {
    fn parse(text: &str) -> Self {
        let mut it = text.split_whitespace().map(|w| w.parse::<u64>().ok());
        match (it.next().flatten(), it.next().flatten()) {
            (Some(wrong), Some(last)) => Self { wrong: wrong.min(1000) as u32, last },
            _ => Self::default(),
        }
    }

    fn wait(self) -> u64 {
        if self.wrong < FREE_TRIES {
            return 0;
        }
        let doublings = (self.wrong - FREE_TRIES).min(10);
        (FIRST_WAIT << doublings).min(LONGEST_WAIT)
    }

    /// Seconds still to wait at `now`. A clock that has gone back past the last
    /// try waits no longer than one full wait from now.
    fn left(self, now: u64) -> u64 {
        let wait = self.wait();
        let until = self.last.saturating_add(wait);
        until.saturating_sub(now).min(wait)
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn tries() -> Tries {
    read_pref("lock_tries").map(|t| Tries::parse(&t)).unwrap_or_default()
}

/// Seconds before the next password may be tried.
pub fn wait_secs() -> u64 {
    tries().left(unix_now())
}

pub fn note_wrong() {
    let t = tries();
    let next = Tries { wrong: t.wrong.saturating_add(1), last: unix_now() };
    let _ = write_pref("lock_tries", &format!("{} {}\n", next.wrong, next.last));
    eprintln!("lock           wrong password ({} in a row)", next.wrong);
}

pub fn note_right() {
    if tries().wrong > 0 {
        let _ = write_pref("lock_tries", "0 0\n");
    }
}

// ── Status ──────────────────────────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Ssh {
    /// Stopped, also at boot.
    Off,
    /// Running, and it takes passwords.
    Password,
    /// Running, keys only.
    Keys,
}

/// What a look at the device found. `None` is a check that could not tell.
#[derive(Copy, Clone, Default, PartialEq, Eq, Debug)]
pub struct Audit {
    pub default_password: Option<bool>,
    pub vnc: Option<Preset>,
    pub sudo_open: Option<bool>,
    pub ssh: Option<Ssh>,
}

/// One row of the status part of the Security menu.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Item {
    Password,
    Sudo,
    Ssh,
    WebKvm,
}

/// Summary shown on each submenu row at the top level of `Settings -> Security`.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Summary {
    Lock,
    Access,
    Ports,
    Vault,
    Harden,
}

/// How long a look is good for. Each one is a failed login in the auth log once the
/// password has been changed, so not every time the menu is drawn.
const AUDIT_FRESH: Duration = Duration::from_secs(30);

struct Held {
    audit: Option<Audit>,
    at: Option<Instant>,
    running: bool,
    /// Counts changes: a look that began before the last one is thrown away.
    changes: u64,
}

static AUDIT: Mutex<Held> = Mutex::new(Held { audit: None, at: None, running: false, changes: 0 });
static AUDIT_DONE: AtomicU64 = AtomicU64::new(0);

/// Counts finished looks, so the menu can be drawn again when one comes in.
pub fn audit_generation() -> u64 {
    AUDIT_DONE.load(Ordering::Relaxed)
}

pub(crate) fn redraw_status() {
    AUDIT_DONE.fetch_add(1, Ordering::Relaxed);
}

/// Look again on the next ask: something was just changed. Until then nothing is
/// known, so nothing is shown or picked against the state from before the change.
pub fn audit_again() {
    let mut held = AUDIT.lock().unwrap_or_else(|e| e.into_inner());
    held.audit = None;
    held.at = None;
    held.changes += 1;
}

/// The last look, and a new one started on a thread when that one is old.
pub fn audit() -> Option<Audit> {
    let mut held = AUDIT.lock().unwrap_or_else(|e| e.into_inner());
    let stale = held.at.is_none_or(|at| at.elapsed() >= AUDIT_FRESH);
    if stale && !held.running {
        held.running = true;
        let since = held.changes;
        std::thread::spawn(move || {
            let found = look();
            let mut held = AUDIT.lock().unwrap_or_else(|e| e.into_inner());
            // Begun before a change: what it found may be gone. The next ask looks
            // again.
            if held.changes == since {
                held.audit = Some(found);
                held.at = Some(Instant::now());
            }
            held.running = false;
            AUDIT_DONE.fetch_add(1, Ordering::Relaxed);
        });
    }
    held.audit
}

fn look() -> Audit {
    let mut kali = String::from("kali");
    let default_password =
        Some(user_name().as_deref() == Some("kali") && check_password(&mut kali));
    // Exactly the question: may this user run anything as root without a password.
    // `-k`: an answer sudo still holds from a terminal does not count.
    let sudo_open = Command::new("/usr/bin/sudo")
        .args(["-n", "-k", "--", "/usr/bin/true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()
        .map(|s| s.success());
    Audit { default_password, sudo_open, ssh: Some(ssh_state()), vnc: vnc_password::preset() }
}

fn ssh_state() -> Ssh {
    let running = ["ssh", "sshd"].iter().any(|unit| {
        Command::new("systemctl")
            .args(["is-active", "--quiet", unit])
            .status()
            .is_ok_and(|s| s.success())
    });
    if !running {
        return Ssh::Off;
    }
    match sshd_setting(Path::new("/etc/ssh/sshd_config"), "passwordauthentication", 0) {
        Some(v) if v.eq_ignore_ascii_case("no") => Ssh::Keys,
        _ => Ssh::Password,
    }
}

/// The first value sshd would take for `key`, following `Include` in place as sshd
/// does. A `Match` block ends the search: what follows it depends on who connects.
fn sshd_setting(path: &Path, key: &str, depth: u32) -> Option<String> {
    if depth > 4 {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    first_setting(&text, key, &mut |pattern| {
        include_paths(pattern).into_iter().find_map(|p| sshd_setting(&p, key, depth + 1))
    })
}

fn first_setting(
    text: &str,
    key: &str,
    include: &mut dyn FnMut(&str) -> Option<String>,
) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words =
            line.split(|c: char| c.is_whitespace() || c == '=').filter(|w| !w.is_empty());
        let Some(word) = words.next() else { continue };
        let word = word.to_ascii_lowercase();
        if word == "match" {
            return None;
        }
        if word == "include" {
            for pattern in words {
                if let Some(found) = include(pattern) {
                    return Some(found);
                }
            }
            continue;
        }
        if word == key {
            return words.next().map(str::to_string);
        }
    }
    None
}

/// The files an `Include` names: a path, or `dir/*.suffix`, sorted as sshd sorts them.
fn include_paths(pattern: &str) -> Vec<std::path::PathBuf> {
    let pattern =
        if pattern.starts_with('/') { pattern.to_string() } else { format!("/etc/ssh/{pattern}") };
    let path = Path::new(&pattern);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let Some(suffix) = name.strip_prefix('*') else { return vec![path.to_path_buf()] };
    let Some(dir) = path.parent() else { return Vec::new() };
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .map(|it| {
            it.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(suffix))
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

// ── Changes ──────────────────────────────────────────────────────────────────

/// The helper that makes the changes, as root.
const HARDEN: &str = "/usr/bin/cz-harden";

/// A change running on its thread: what to say when it worked, or why it did not.
/// One line closes by itself; more of them stay up to be read.
pub type Job = std::sync::mpsc::Receiver<Result<Vec<String>, Refused>>;

/// Why a change did not go through: a heading that says what that left, and the
/// reason.
#[derive(Debug)]
pub struct Refused {
    pub heading: &'static str,
    pub why: String,
}

/// What most refusals leave: the helper checks before it changes anything.
const UNCHANGED: &str = "Nothing was changed.";

pub(super) fn spawn_job(
    action: flipper_ui::admin::Action,
    args: impl AsRef<[&'static str]> + Send + 'static,
    feed: flipper_ui::admin::Feed,
    done: &'static str,
    heading: &'static str,
    then: impl FnOnce() -> Vec<String> + Send + 'static,
) -> Job {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut last = String::new();
        let result = flipper_ui::admin::run_fed(action, args.as_ref(), feed, |line| last = line);
        // The helper's own words name what was wrong; sudo's are already put plainly.
        let result = result
            .map(|()| std::iter::once(done.to_string()).chain(then()).collect())
            .map_err(|why| Refused {
                heading,
                why: if last.starts_with("cz-") { helper_words(&last) } else { why },
            });
        audit_again();
        let _ = tx.send(result);
    });
    rx
}

pub(super) fn helper_words(output: &str) -> String {
    let last = output.trim().lines().last().unwrap_or("No answer");
    sentence(
        last.split_once(": ").filter(|(name, _)| name.starts_with("cz-")).map_or(last, |p| p.1),
    )
}

/// `text` with a capital and a full stop, as the panel's messages are.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.next().into_iter().flat_map(char::to_uppercase).collect();
    out.push_str(chars.as_str());
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

/// Set a new login password. `current` is the one checked on the panel: sudo gets
/// it, when it asks, so it is not typed twice.
pub fn change_password(
    current: flipper_ui::admin::Zeroizing<String>,
    new: flipper_ui::admin::Zeroizing<String>,
) -> Job {
    let line = stdin_line(&new);
    let feed = flipper_ui::admin::Feed { answer: Some(current.clone()), stdin: Some(line) };
    let change = Change { current, new };
    spawn_job(
        flipper_ui::admin::Action::Password,
        [HARDEN, "password"],
        feed,
        "Password changed.",
        UNCHANGED,
        move || super::vault::follow_login(change),
    )
}

/// The 32 symbols are unambiguous on the small panel.
pub fn random_password() -> std::io::Result<flipper_ui::admin::Zeroizing<String>> {
    use flipper_ui::admin::Zeroizing;
    use std::io::Read;
    const ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut bytes = Zeroizing::new([0u8; 12]);
    std::fs::File::open("/dev/urandom")?.read_exact(&mut *bytes)?;
    let mut password = Zeroizing::new(String::with_capacity(bytes.len()));
    for byte in bytes.iter() {
        password.push(ALPHABET[usize::from(byte & 31)] as char);
    }
    Ok(password)
}

/// The new key as an SSH client shows it, to compare on the next connection.
/// Nothing when it cannot be read: the keys were still replaced.
fn new_key_lines(public: &Path) -> Vec<String> {
    let key = std::fs::read_to_string(public).unwrap_or_default();
    super::qr_clipboard::fingerprint(&key).map_or_else(
        |_| Vec::new(),
        |print| vec!["ED25519 key, SHA256:".into(), print[..22].into(), print[22..].into()],
    )
}

pub fn rotate_host_keys(password: flipper_ui::admin::Zeroizing<String>) -> Job {
    spawn_job(
        flipper_ui::admin::Action::Ssh,
        [HARDEN, "ssh", "rotate"],
        flipper_ui::admin::Feed { answer: Some(password), stdin: None },
        "SSH host keys replaced.",
        "SSH key rotation failed.",
        || new_key_lines(Path::new("/etc/ssh/ssh_host_ed25519_key.pub")),
    )
}

/// Change how SSH logs in. Keys only is refused by the helper when no key is there.
pub fn set_ssh(to: Ssh) -> Job {
    let (args, done): (&'static [&'static str], _) = match to {
        Ssh::Keys => (&[HARDEN, "ssh", "keys"], "SSH takes keys only."),
        Ssh::Password => (&[HARDEN, "ssh", "password"], "SSH takes passwords too."),
        Ssh::Off => (&[HARDEN, "ssh", "off"], "SSH is off."),
    };
    let feed = flipper_ui::admin::Feed::default();
    spawn_job(flipper_ui::admin::Action::Ssh, args, feed, done, UNCHANGED, Vec::new)
}

/// Whether sudo asks for the login password. `password` is the one just confirmed
/// on the panel, for sudo when it already asks; with none, sudo asks on the panel.
pub fn set_sudo(ask: bool, password: Option<flipper_ui::admin::Zeroizing<String>>) -> Job {
    let (args, done): (&'static [&'static str], _) = if ask {
        (&[HARDEN, "sudo", "ask"], "sudo asks for the password.")
    } else {
        (&[HARDEN, "sudo", "open"], "sudo needs no password.")
    };
    let feed = flipper_ui::admin::Feed { answer: password, stdin: None };
    spawn_job(flipper_ui::admin::Action::Sudo, args, feed, done, UNCHANGED, Vec::new)
}

/// What the Harden preset will do on this device, as found now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The password is still the image's own: a new one is set first.
    pub new_password: bool,
    /// Remote VNC is on, has the default password, or does not require encryption.
    pub vnc: bool,
    /// The VNC password is still the image's own: a random one replaces it.
    pub vnc_password: bool,
    /// The lock does not yet ask for the password, or not at boot.
    pub lock: bool,
    /// The device does not lock by itself when unused: after 5 minutes, then.
    pub auto_lock: bool,
    /// sudo needs no password now.
    pub sudo: bool,
    /// The keys SSH will take, when it goes to keys only; empty when there are
    /// none, and SSH stays as it is.
    pub keys: Vec<String>,
    /// SSH takes passwords now.
    pub ssh: bool,
}

impl Plan {
    /// Nothing left to do.
    pub fn done(&self) -> bool {
        !self.new_password
            && !self.vnc
            && !self.lock
            && !self.auto_lock
            && !self.sudo
            && (!self.ssh || self.keys.is_empty())
    }
}

/// How long unused before the lock, once hardened, when no time is set.
const HARDEN_AUTO_LOCK: u32 = 300;

/// The look at the device, waited for up to 20 s; all unknown when it takes longer.
/// Blocking: for [`plan`] and [`undo_plan`], which run on a thread.
fn audit_waiting() -> Audit {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(found) = audit() {
            return found;
        }
        if Instant::now() >= deadline {
            return Audit::default();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A new password as the helper reads it on stdin: one line, kept zeroized.
pub(super) fn stdin_line(password: &str) -> flipper_ui::admin::Zeroizing<Vec<u8>> {
    let mut line = flipper_ui::admin::Zeroizing::new(Vec::with_capacity(password.len() + 1));
    line.extend_from_slice(password.as_bytes());
    line.push(b'\n');
    line
}

/// The Harden preset as it stands. Blocking: it waits for the look at the device,
/// and asks the helper for the keys, so callers run it on a thread.
pub fn plan() -> Plan {
    // Unknown counts as not hardened yet.
    let audit = audit_waiting();
    let settings = settings();
    Plan {
        new_password: audit.default_password != Some(false),
        vnc: vnc_password::preset() != Some(Preset::Harden),
        vnc_password: vnc_password::has_default_password(),
        lock: settings.unlock != Unlock::Password || !settings.at_boot,
        auto_lock: settings.auto_lock == 0,
        sudo: audit.sudo_open != Some(false),
        keys: ssh_keys().unwrap_or_default(),
        ssh: audit.ssh == Some(Ssh::Password),
    }
}

/// What Undo Harden will put back to the image defaults, as found now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undo {
    /// The password is not `kali`.
    pub password: bool,
    /// Remote VNC is on, or its password or encryption is not the default.
    pub vnc: bool,
    /// The lock asks for the password, locks at boot, or locks when unused.
    pub lock: bool,
    /// sudo asks for the password.
    pub sudo: bool,
    /// SSH is off, or takes keys only.
    pub ssh: bool,
}

impl Undo {
    /// Everything is as the image has it.
    pub fn done(&self) -> bool {
        !self.password && !self.vnc && !self.lock && !self.sudo && !self.ssh
    }
}

/// Undo Harden as it stands. Blocking, as [`plan`] is.
pub fn undo_plan() -> Undo {
    let audit = audit_waiting();
    let settings = settings();
    // Unknown counts as changed: putting it back does no harm.
    Undo {
        password: audit.default_password != Some(true),
        vnc: vnc_password::preset() != Some(Preset::Undo),
        lock: settings.unlock != Unlock::Keys || settings.at_boot || settings.auto_lock != 0,
        sudo: audit.sudo_open != Some(true),
        ssh: audit.ssh != Some(Ssh::Password),
    }
}

/// Undo Harden: the image defaults again, for testing. SSH on with passwords, the
/// password `kali`, sudo with no password, and the lock as it was: Tab or Enter
/// unlocks, not at boot, never when unused. `password` is the one just confirmed on
/// the panel, for sudo when it asks.
pub fn undo(password: Option<flipper_ui::admin::Zeroizing<String>>) -> Job {
    let feed = flipper_ui::admin::Feed { answer: password, stdin: None };
    // The helper stops at the first step that fails, and the steps before it stay.
    spawn_job(
        flipper_ui::admin::Action::Harden,
        [HARDEN, "undo"],
        feed,
        "Settings back to default.",
        "Undo stopped.",
        || {
            // The same helper writes the defaults for the CLI and the panel.
            refresh_settings();
            eprintln!("lock           back to default: keys, not at boot, no auto-lock");
            super::vault::keep_passphrase()
        },
    )
}

/// A change of password, as typed: the current one and the new one.
pub struct Change {
    pub current: flipper_ui::admin::Zeroizing<String>,
    pub new: flipper_ui::admin::Zeroizing<String>,
}

/// The Harden preset: sudo asks, SSH takes keys only when a key is there, and the
/// lock asks for the password, at boot and after 5 minutes unused when no time is
/// set. With `new_password`, that is set first; otherwise `password` is the
/// one just confirmed on the panel.
pub fn harden(
    new_password: Option<Change>,
    password: Option<flipper_ui::admin::Zeroizing<String>>,
) -> Job {
    let (args, feed): (&'static [&'static str], _) = match &new_password {
        Some(change) => {
            let line = stdin_line(&change.new);
            let answer = Some(change.current.clone());
            let feed = flipper_ui::admin::Feed { answer, stdin: Some(line) };
            (&[HARDEN, "harden", "password"], feed)
        }
        None => (&[HARDEN, "harden"], flipper_ui::admin::Feed { answer: password, stdin: None }),
    };
    // The helper stops at the first step that fails, and the steps before it stay.
    spawn_job(
        flipper_ui::admin::Action::Harden,
        args,
        feed,
        "Device hardened.",
        "Hardening stopped.",
        move || {
            change(|s| {
                s.unlock = Unlock::Password;
                s.at_boot = true;
                if s.auto_lock == 0 {
                    s.auto_lock = HARDEN_AUTO_LOCK;
                }
            });
            eprintln!("lock           hardened: password, at boot, auto-lock");
            new_password.map_or_else(Vec::new, super::vault::follow_login)
        },
    )
}

/// The SSH keys that can log in as this user, by name: what the helper accepts for
/// keys only. Blocking: it runs the helper, so callers run it on a thread. None when there is no key at all; why not, when sshd would ignore them.
pub fn ssh_keys() -> Result<Vec<String>, String> {
    let user = user_name().ok_or("No name for this user.")?;
    let out = Command::new(HARDEN)
        .args(["ssh-keys", &user])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Cannot start cz-harden: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        if why.contains("no SSH key for") || why.contains("no usable SSH key") {
            return Ok(Vec::new());
        }
        let why = why.lines().last().unwrap_or("No SSH key found.");
        return Err(sentence(why.strip_prefix("cz-harden: ").unwrap_or(why)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().filter_map(key_name).collect())
}

/// A key's name from a line of `ssh-keygen -l`: `256 SHA256:… comment (ED25519)`.
/// Its comment, or the start of its fingerprint when it has none.
fn key_name(line: &str) -> Option<String> {
    let mut words = line.split_whitespace();
    let _bits = words.next()?;
    let print = words.next()?;
    let rest: Vec<&str> = words.collect();
    let comment = match rest.split_last() {
        Some((kind, comment)) if kind.starts_with('(') => comment.join(" "),
        _ => rest.join(" "),
    };
    Some(if comment.is_empty() || comment == "no comment" {
        print.chars().take(19).collect()
    } else {
        comment
    })
}

/// What a status row says.
pub fn item_status(item: Item) -> String {
    use flipper_ui::leds::cz;
    let audit = match item {
        Item::Password | Item::Sudo | Item::Ssh => audit(),
        _ => None,
    };
    let checking = || "Checking".to_string();
    match item {
        Item::Password => match audit.and_then(|a| a.default_password) {
            Some(true) => "Default".into(),
            Some(false) => "Changed".into(),
            None => checking(),
        },
        Item::Sudo => match audit.and_then(|a| a.sudo_open) {
            Some(true) => "No password".into(),
            Some(false) => "Asks password".into(),
            None => checking(),
        },
        Item::Ssh => match audit.and_then(|a| a.ssh) {
            Some(Ssh::Off) => "OFF".into(),
            Some(Ssh::Password) => "Password login".into(),
            Some(Ssh::Keys) => "Keys only".into(),
            None => checking(),
        },
        Item::WebKvm => match cz::web_kvm_status() {
            off if off.starts_with("OFF") => "OFF".into(),
            mode => format!("{} + PIN", super::menus::kvm_summary(mode)),
        },
    }
}

fn lock_summary_of(s: Settings) -> String {
    let mode = match s.unlock {
        Unlock::Password => "Password",
        Unlock::Keys if s.auto_lock == 0 && !s.at_boot => return "TAB or ENTER".into(),
        Unlock::Keys => "Keys",
    };
    match (s.auto_lock, s.at_boot) {
        (0, false) => mode.into(),
        (0, true) => format!("{mode}, boot"),
        (secs, _) if secs % 60 == 0 => format!("{mode}, {}m", secs / 60),
        (secs, _) => format!("{mode}, {secs}s"),
    }
}

fn access_summary_of(audit: Option<Audit>) -> String {
    let Some(a) = audit else { return "Checking".into() };
    if a.default_password == Some(true) {
        return "Default password".into();
    }
    if a.sudo_open == Some(true) {
        return "sudo open".into();
    }
    if a.ssh == Some(Ssh::Password) {
        return "SSH password".into();
    }
    if a.default_password == Some(false)
        && a.sudo_open == Some(false)
        && matches!(a.ssh, Some(Ssh::Keys | Ssh::Off))
        && a.vnc == Some(Preset::Harden)
    {
        return "Hardened".into();
    }
    if a.vnc != Some(Preset::Harden) && a.ssh.is_some() {
        return "Custom".into();
    }
    "Checking".into()
}

fn ports_summary_of(posture: flipper_ui::leds::cz::Posture, kvm_on: bool, usb_on: bool) -> String {
    if posture != flipper_ui::leds::cz::Posture::Off {
        let open = match (kvm_on, usb_on) {
            (false, false) => "",
            (true, false) => ", KVM",
            (false, true) => ", USB",
            (true, true) => ", KVM+USB",
        };
        return format!("{}{open}", posture.label());
    }
    match (kvm_on, usb_on) {
        (false, false) => "All OFF".into(),
        (true, false) => "Web KVM".into(),
        (false, true) => "USB on".into(),
        (true, true) => "Web KVM + USB".into(),
    }
}

fn harden_summary_of(s: Settings, audit: Option<Audit>) -> String {
    let Some(a) = audit else { return "Checking".into() };
    let is_default = a.default_password == Some(true)
        && a.vnc == Some(Preset::Undo)
        && s.unlock == Unlock::Keys
        && !s.at_boot
        && s.auto_lock == 0
        && a.sudo_open == Some(true)
        && a.ssh == Some(Ssh::Password);
    if is_default {
        return "Default".into();
    }
    let is_hardened = a.default_password == Some(false)
        && a.vnc == Some(Preset::Harden)
        && s.unlock == Unlock::Password
        && s.at_boot
        && s.auto_lock > 0
        && a.sudo_open == Some(false)
        && matches!(a.ssh, Some(Ssh::Keys | Ssh::Off));
    if is_hardened {
        return "Hardened".into();
    }
    "Custom".into()
}

/// What a top-level category row in `Settings -> Security` shows at a glance.
pub fn summary_status(summary: Summary) -> String {
    use flipper_ui::leds::cz;
    match summary {
        Summary::Lock => lock_summary_of(settings()),
        Summary::Access => access_summary_of(audit()),
        Summary::Ports => {
            let kvm_on = !cz::web_kvm_status().starts_with("OFF");
            let usb_on = cz::usb_gadget_mode() != "off";
            ports_summary_of(cz::posture(), kvm_on, usb_on)
        }
        Summary::Vault => super::vault::summary().into(),
        Summary::Harden => harden_summary_of(settings(), audit()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaced_keys_show_the_fingerprint_a_client_shows() {
        let file = std::env::temp_dir().join(format!("cz-host-key-{}.pub", std::process::id()));
        let key =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f";
        std::fs::write(&file, format!("{key} root@device\n")).unwrap();
        let lines = new_key_lines(&file);
        std::fs::remove_file(&file).unwrap();
        assert_eq!(lines[1..].concat(), super::super::qr_clipboard::fingerprint(key).unwrap());
        // With the line before them, all the dialog has room for.
        assert_eq!(lines.len(), 3);
        assert!(new_key_lines(&file).is_empty());
    }

    #[test]
    fn settings_default_to_todays_behaviour() {
        let s = parse_settings(None, None, None);
        assert_eq!(s, Settings { unlock: Unlock::Keys, auto_lock: 0, at_boot: false });
        let s = parse_settings(Some("password\n".into()), Some("300\n".into()), Some("on".into()));
        assert_eq!(s, Settings { unlock: Unlock::Password, auto_lock: 300, at_boot: true });
        // A time the menu cannot show is no time at all.
        assert_eq!(parse_settings(None, Some("17".into()), None).auto_lock, 0);
        assert_eq!(parse_settings(Some("PASSWORD".into()), None, None).unlock, Unlock::Keys);
    }

    #[test]
    fn auto_lock_steps_stop_at_the_ends() {
        assert_eq!(step_in(&AUTO_LOCK_STEPS, 0, false), 0);
        assert_eq!(step_in(&AUTO_LOCK_STEPS, 0, true), 60);
        assert_eq!(step_in(&AUTO_LOCK_STEPS, 900, true), 1800);
        assert_eq!(step_in(&AUTO_LOCK_STEPS, 1800, true), 1800);
        assert_eq!(step_in(&AUTO_LOCK_STEPS, 300, false), 60);
    }

    #[test]
    fn waits_start_after_five_and_double_to_half_an_hour() {
        let at = |wrong| Tries { wrong, last: 1000 };
        assert_eq!(at(4).left(1000), 0);
        assert_eq!(at(5).left(1000), 30);
        assert_eq!(at(5).left(1020), 10);
        assert_eq!(at(5).left(1030), 0);
        assert_eq!(at(6).left(1000), 60);
        assert_eq!(at(9).left(1000), 480);
        assert_eq!(at(20).left(1000), LONGEST_WAIT);
        // A clock set back does not lock anyone out for years.
        assert_eq!(at(5).left(0), 30);
    }

    #[test]
    fn tries_survive_a_round_trip_and_junk_reads_as_none() {
        assert_eq!(Tries::parse("7 1700000000\n"), Tries { wrong: 7, last: 1_700_000_000 });
        assert_eq!(Tries::parse("seven"), Tries::default());
        assert_eq!(Tries::parse(""), Tries::default());
    }

    #[test]
    fn sshd_takes_the_first_value_and_follows_includes_in_place() {
        let mut none = |_: &str| None;
        let text =
            "# PasswordAuthentication no\nPasswordAuthentication yes\nPasswordAuthentication no\n";
        assert_eq!(
            first_setting(text, "passwordauthentication", &mut none).as_deref(),
            Some("yes")
        );
        let text = "Include /etc/ssh/sshd_config.d/*.conf\nPasswordAuthentication yes\n";
        let mut dropin = |_: &str| Some("no".to_string());
        assert_eq!(
            first_setting(text, "passwordauthentication", &mut dropin).as_deref(),
            Some("no")
        );
        assert_eq!(
            first_setting(text, "passwordauthentication", &mut none).as_deref(),
            Some("yes")
        );
        let text = "Match User guest\n  PasswordAuthentication no\n";
        assert_eq!(first_setting(text, "passwordauthentication", &mut none), None);
        let text = "passwordauthentication=no";
        assert_eq!(first_setting(text, "passwordauthentication", &mut none).as_deref(), Some("no"));
    }

    #[test]
    fn a_key_is_named_by_its_comment_or_else_its_fingerprint() {
        let named = "256 SHA256:AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcdefg me@laptop (ED25519)"; // not-a-panel-dimension
        assert_eq!(key_name(named).as_deref(), Some("me@laptop"));
        let spaced = "3072 SHA256:xyz my work key (RSA)";
        assert_eq!(key_name(spaced).as_deref(), Some("my work key"));
        let bare = "256 SHA256:AbCdEfGhIjKlMnOpQrStUvWxYz no comment (ED25519)"; // not-a-panel-dimension
        assert_eq!(key_name(bare).as_deref(), Some("SHA256:AbCdEfGhIjKl"));
        assert_eq!(key_name(""), None);
    }

    #[test]
    fn harden_is_done_when_ssh_without_a_key_is_all_that_is_left() {
        let hardened = Plan {
            new_password: false,
            vnc: false,
            vnc_password: false,
            lock: false,
            auto_lock: false,
            sudo: false,
            keys: vec![],
            ssh: true,
        };
        assert!(!Plan { vnc: true, ..hardened.clone() }.done());
        assert!(hardened.done(), "SSH stays as it is without a key");
        let key = Plan { keys: vec!["laptop".into()], ..hardened.clone() };
        assert!(!key.done(), "a key is there: SSH goes to keys only");
        assert!(!Plan { sudo: true, ..hardened.clone() }.done());
        assert!(!Plan { new_password: true, ..hardened.clone() }.done());
        assert!(!Plan { auto_lock: true, ..hardened.clone() }.done());
        assert!(!Plan { lock: true, ..hardened }.done());
    }

    #[test]
    fn undo_is_done_only_when_everything_is_the_default() {
        let default = Undo { password: false, vnc: false, lock: false, sudo: false, ssh: false };
        assert!(default.done());
        assert!(!Undo { vnc: true, ..default.clone() }.done());
        assert!(!Undo { password: true, ..default.clone() }.done());
        assert!(!Undo { lock: true, ..default.clone() }.done());
        assert!(!Undo { sudo: true, ..default.clone() }.done());
        assert!(!Undo { ssh: true, ..default }.done());
    }

    #[test]
    fn helper_messages_read_as_sentences() {
        assert_eq!(sentence("no usable SSH key"), "No usable SSH key.");
        assert_eq!(sentence("done."), "Done.");
    }

    #[test]
    fn an_empty_or_oversize_password_is_never_checked() {
        let mut empty = String::new();
        assert!(!check_password(&mut empty));
        let mut long = "x".repeat(flipper_ui::admin::MAX_PASSWORD + 1);
        assert!(!check_password(&mut long));
        assert!(long.is_empty(), "cleared after the check");
    }

    #[test]
    fn category_summaries_describe_lock_access_ports_and_hardening() {
        let def_s = Settings { unlock: Unlock::Keys, auto_lock: 0, at_boot: false };
        let hard_s = Settings { unlock: Unlock::Password, auto_lock: 300, at_boot: true };
        assert_eq!(lock_summary_of(def_s), "TAB or ENTER");
        assert_eq!(lock_summary_of(Settings { at_boot: true, ..def_s }), "Keys, boot");
        assert_eq!(lock_summary_of(hard_s), "Password, 5m");

        let def_a = Audit {
            vnc: Some(Preset::Undo),
            default_password: Some(true),
            sudo_open: Some(true),
            ssh: Some(Ssh::Password),
        };
        let hard_a = Audit {
            vnc: Some(Preset::Harden),
            default_password: Some(false),
            sudo_open: Some(false),
            ssh: Some(Ssh::Keys),
        };
        assert_eq!(access_summary_of(None), "Checking");
        assert_eq!(access_summary_of(Some(def_a)), "Default password");
        assert_eq!(
            access_summary_of(Some(Audit { default_password: Some(false), ..def_a })),
            "sudo open"
        );
        assert_eq!(
            access_summary_of(Some(Audit {
                vnc: None,
                default_password: Some(false),
                sudo_open: Some(false),
                ssh: Some(Ssh::Password),
            })),
            "SSH password"
        );
        assert_eq!(access_summary_of(Some(hard_a)), "Hardened");

        use flipper_ui::leds::cz::Posture;
        assert_eq!(ports_summary_of(Posture::Off, false, false), "All OFF");
        assert_eq!(ports_summary_of(Posture::Off, true, true), "Web KVM + USB");
        assert_eq!(ports_summary_of(Posture::Stealth, false, true), "Stealth, USB");
        assert_eq!(ports_summary_of(Posture::Passive, false, false), "Passive");

        assert_eq!(harden_summary_of(def_s, None), "Checking");
        assert_eq!(harden_summary_of(def_s, Some(def_a)), "Default");
        assert_eq!(harden_summary_of(hard_s, Some(hard_a)), "Hardened");
        assert_eq!(harden_summary_of(hard_s, Some(def_a)), "Custom");
        assert_eq!(harden_summary_of(hard_s, Some(Audit { vnc: None, ..hard_a })), "Custom");
        assert_eq!(harden_summary_of(def_s, Some(Audit { vnc: None, ..def_a })), "Custom");
    }
}
