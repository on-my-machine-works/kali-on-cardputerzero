//! The lock screen and the wake from a dark backlight: which keys unlock, and which
//! key presses were spent waking the panel and must not reach anything else.
//!
//! A key on the device itself is the input reader's to swallow: it sees every
//! release, including the ones it drains while clearing. The list here is for keys
//! from the Web KVM, which the reader never sees. Both owning the same key left its
//! release with the reader, so the list here kept the key and ate its next press.
//!
//! A lock that wants the password is sealed: the panel stays dark, a key on the
//! device shows the same lock screen a plain lock does with nothing behind it, the
//! keys that unlock a plain lock ask for the password instead, and no app that reads
//! the keyboard or the framebuffer itself may start. Web KVM, which has its own PIN,
//! goes on working the shell.

use std::cell::Cell;
use std::fs::File;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use flipper_ui::{FlipperKey, KeyEvent};

/// How long Tab is held to lock.
pub const TAB_LOCK_HOLD: Duration = Duration::from_millis(1200);
/// How long the lock banner stays lit after locking.
pub const LOCK_BANNER: Duration = Duration::from_secs(3);
/// How long the panel stays lit for a key that does not unlock.
pub const LOCK_AWAKE: Duration = Duration::from_secs(4);
/// After a wake, how long every key is still spent on it.
const WAKE_GRACE: Duration = Duration::from_millis(140);

/// What the lock screen says, over the soft key Unlock.
pub const BANNER: [&str; 3] = ["Device Locked", "Press TAB or ENTER", "to unlock"];

/// The keys that unlock, as the lock screen says: Tab, or Enter (Ok). Run is the
/// soft key under the banner's Unlock. Sealed, they ask for the password instead.
pub fn unlocks(key: FlipperKey) -> bool {
    matches!(key, FlipperKey::AppSwitch | FlipperKey::Ok | FlipperKey::Run)
}

/// A key pressed or let go on the lock screen.
#[derive(Clone, Copy, Debug)]
pub struct LockKey {
    /// None for a Web KVM key the shell has no name for.
    pub key: Option<FlipperKey>,
    pub down: bool,
    /// From the Web KVM rather than the device.
    pub remote: bool,
}

#[derive(Default)]
pub struct Lock {
    pub locked: bool,
    /// Lock on the next turn of the loop, as asked from a menu.
    pub want_now: bool,
    /// Locked by holding Tab: that hold's release is not an unlock.
    wait_tab_release: bool,
    /// When a locked panel goes dark again.
    pub awake_until: Option<Instant>,
    /// Unlocked: when Tab went down, while it is down. Held long enough, it locks.
    pub tab_down_since: Option<Instant>,
    /// Web KVM keys whose press woke the panel or unlocked it: they and their
    /// releases are dropped, so waking does not also act.
    swallow: Vec<FlipperKey>,
    /// Just woken: every key in this window is spent on the wake.
    wake_grace_until: Option<Instant>,
    /// Locked until the password is given. See [`sealed`].
    pub sealed: bool,
    /// A key on the device, or the seal itself, asked for the lock screen.
    pub prompt_wanted: bool,
    // Only the physical panel grants MTP access. Closing the descriptor
    // also withdraws permission if the panel process dies.
    mtp_permit: Option<File>,
}

/// Whether the lock is sealed, for code that has no `Lock` to look at: the app
/// launchers, which must not hand the keyboard or the panel to anything.
static SEALED: AtomicBool = AtomicBool::new(false);

pub fn sealed() -> bool {
    SEALED.load(Ordering::Relaxed)
}

/// What an app that may not start says.
pub const SEALED_REFUSAL: &str = "Unlock the device first.";

thread_local! {
    /// The last key pressed on the device itself. Web KVM keys do not count: the
    /// device locks for want of someone at it, whoever is working it from afar.
    static LAST_LOCAL: Cell<Option<Instant>> = const { Cell::new(None) };
    /// A loop that cannot lock by itself, a terminal's, gave the panel back to lock.
    static ASKED: Cell<bool> = const { Cell::new(false) };
}

/// A key went down on the device.
pub fn note_local_input(now: Instant) {
    LAST_LOCAL.with(|c| c.set(Some(now)));
}

/// The device has gone unused for the auto-lock time.
pub fn auto_lock_due(now: Instant) -> bool {
    let last = LAST_LOCAL.with(|c| match c.get() {
        Some(last) => last,
        None => {
            c.set(Some(now));
            now
        }
    });
    idle_for(last, now, super::security::auto_lock_secs())
}

/// Unused since `last` for `secs` or longer; never with `secs` 0.
fn idle_for(last: Instant, now: Instant, secs: u32) -> bool {
    secs > 0 && now.saturating_duration_since(last) >= Duration::from_secs(u64::from(secs))
}

/// Ask the main loop to lock as soon as it runs again.
pub fn ask() {
    ASKED.with(|c| c.set(true));
}

pub fn asked() -> bool {
    ASKED.with(|c| c.get())
}

pub fn take_asked() -> bool {
    ASKED.with(|c| c.replace(false))
}

/// Take `file`'s lock, past the moments another process holds it to see whether the
/// panel does.
fn try_lock_soon(file: &File) -> bool {
    (0..50).any(|_| {
        file.try_lock().is_ok() || {
            std::thread::sleep(Duration::from_millis(1));
            false
        }
    })
}

impl Lock {
    /// Publish the panel's permission to use MTP. While it is withdrawn, the file
    /// responder waits between transfers (`src/libcz_mtp_gate.c`), so no copy is cut
    /// short and the composite USB network and serial stay up.
    pub fn sync_mtp(&mut self, allow: bool) {
        self.mtp_permit = None;
        if allow {
            let path = flipper_ui::xdg::czctl_runtime_dir().join("mtp-permit");
            match File::options().write(true).create(true).truncate(false).open(path) {
                Ok(file) if try_lock_soon(&file) => self.mtp_permit = Some(file),
                _ => eprintln!("lock           MTP permission unavailable"),
            }
        }
    }

    /// Still inside the window after a wake where every key is spent on it.
    pub fn in_wake_grace(&self, now: Instant) -> bool {
        self.wake_grace_until.is_some_and(|u| now < u)
    }

    /// The panel was just woken: keys for a short while are spent on that, and a
    /// locked panel stays lit a while.
    pub fn woke(&mut self, now: Instant) {
        self.wake_grace_until = Some(now + WAKE_GRACE);
        self.tab_down_since = None;
        if self.locked {
            self.awake_until = Some(now + LOCK_AWAKE);
        }
    }

    /// Spend these keys on a wake. The device's are only dropped: the input reader
    /// swallows what is left of them. The Web KVM's are remembered until their
    /// releases go by.
    pub fn spend_on_wake(&mut self, device: &mut Vec<KeyEvent>, remote: &mut Vec<KeyEvent>) {
        device.clear();
        for ev in remote.drain(..) {
            if ev.down {
                if !self.swallow.contains(&ev.key) {
                    self.swallow.push(ev.key);
                }
            } else if let Some(pos) = self.swallow.iter().position(|k| *k == ev.key) {
                self.swallow.swap_remove(pos);
            }
        }
        self.tab_down_since = None;
    }

    /// Drop the Web KVM keys that were spent on a wake or an unlock. A key's release
    /// is the last of it.
    pub fn drop_spent(&mut self, remote: &mut Vec<KeyEvent>) {
        if self.swallow.is_empty() {
            return;
        }
        remote.retain(|ev| {
            let Some(pos) = self.swallow.iter().position(|k| *k == ev.key) else { return true };
            if !ev.down {
                self.swallow.swap_remove(pos);
            }
            false
        });
    }

    /// Lock now. `from_tab`: by holding Tab, whose release is then not an unlock.
    pub fn lock(&mut self, from_tab: bool, now: Instant) {
        self.want_now = false;
        self.locked = true;
        self.wait_tab_release = from_tab;
        self.tab_down_since = None;
        self.awake_until = Some(now + LOCK_BANNER);
    }

    /// Lock until the password is given.
    pub fn seal(&mut self) {
        self.want_now = false;
        self.locked = true;
        self.sealed = true;
        self.prompt_wanted = false;
        self.wait_tab_release = false;
        self.tab_down_since = None;
        self.awake_until = None;
        SEALED.store(true, Ordering::Relaxed);
    }

    /// The password was given.
    pub fn unseal(&mut self, now: Instant) {
        self.locked = false;
        self.sealed = false;
        self.prompt_wanted = false;
        self.awake_until = None;
        self.tab_down_since = None;
        SEALED.store(false, Ordering::Relaxed);
        note_local_input(now);
    }

    /// Whether Tab has been held long enough to lock.
    pub fn tab_held(&self, now: Instant) -> bool {
        self.tab_down_since.is_some_and(|t| now.duration_since(t) >= TAB_LOCK_HOLD)
    }

    /// The keys pressed on the lock screen. Tab, Ok or Run unlock as they go down,
    /// as the lock screen says; any other key only lights the panel again for a
    /// while. True when it unlocks. The Web KVM keys still held then are spent: their releases belong
    /// to nobody.
    pub fn feed(&mut self, events: Vec<LockKey>, now: Instant) -> bool {
        let mut held: Vec<FlipperKey> = Vec::new();
        for ev in events.iter().filter(|ev| ev.remote) {
            if let Some(k) = ev.key {
                if ev.down {
                    if !held.contains(&k) {
                        held.push(k);
                    }
                } else {
                    held.retain(|&x| x != k);
                }
            }
        }
        let mut unlock = false;
        for LockKey { key, down, .. } in events {
            if self.wait_tab_release {
                if key == Some(FlipperKey::AppSwitch) && !down {
                    self.wait_tab_release = false;
                    self.tab_down_since = None;
                }
                continue;
            }
            if down {
                if key.is_some_and(unlocks) {
                    unlock = true;
                    break;
                }
                self.awake_until = Some(now + LOCK_AWAKE);
            }
        }
        if !unlock {
            return false;
        }
        self.locked = false;
        self.wait_tab_release = false;
        self.awake_until = None;
        self.tab_down_since = None;
        for k in held {
            if !self.swallow.contains(&k) {
                self.swallow.push(k);
            }
        }
        true
    }

    /// A locked panel's time lit is up: it goes dark again.
    pub fn dark_due(&self, now: Instant) -> bool {
        self.awake_until.is_some_and(|until| now >= until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locked() -> Lock {
        Lock { locked: true, ..Default::default() }
    }

    fn pad(key: FlipperKey, down: bool) -> LockKey {
        LockKey { key: Some(key), down, remote: false }
    }

    fn web(key: FlipperKey, down: bool) -> LockKey {
        LockKey { key: Some(key), down, remote: true }
    }

    fn ev(key: FlipperKey, down: bool) -> KeyEvent {
        KeyEvent { key, down }
    }

    #[test]
    fn a_web_ok_unlocks_and_its_release_is_swallowed() {
        let mut lock = locked();
        assert!(lock.feed(vec![web(FlipperKey::Ok, true)], Instant::now()));
        assert!(!lock.locked);
        let mut remote = vec![ev(FlipperKey::Ok, false), ev(FlipperKey::Ok, true)];
        lock.drop_spent(&mut remote);
        assert_eq!(
            remote,
            vec![ev(FlipperKey::Ok, true)],
            "the release goes, the next press stays"
        );
    }

    #[test]
    fn a_device_ok_unlocks_and_leaves_its_release_to_the_reader() {
        // The reader swallows the release. Held here as well, the release never came
        // and the next Ok was eaten in its place.
        let mut lock = locked();
        assert!(lock.feed(vec![pad(FlipperKey::Ok, true)], Instant::now()));
        assert!(!lock.locked);
        let mut remote = vec![ev(FlipperKey::Ok, true)];
        lock.drop_spent(&mut remote);
        assert_eq!(remote.len(), 1, "nothing of the device's Ok is held here");
    }

    #[test]
    fn a_device_key_spent_on_a_wake_does_not_eat_the_next_press() {
        let mut lock = Lock::default();
        lock.woke(Instant::now());
        let mut device = vec![ev(FlipperKey::Ok, true)];
        let mut remote = vec![ev(FlipperKey::Down, true)];
        lock.spend_on_wake(&mut device, &mut remote);
        assert!(device.is_empty() && remote.is_empty(), "both are spent on the wake");
        // The device's release went to the reader. Its next press reaches the shell;
        // the Web KVM's Down is still spent until its release.
        let mut remote = vec![ev(FlipperKey::Ok, true), ev(FlipperKey::Down, false)];
        lock.drop_spent(&mut remote);
        assert_eq!(remote, vec![ev(FlipperKey::Ok, true)]);
    }

    #[test]
    fn a_wake_lights_a_locked_panel_for_a_while() {
        let mut lock = locked();
        let now = Instant::now();
        lock.woke(now);
        assert!(lock.in_wake_grace(now));
        assert!(!lock.in_wake_grace(now + WAKE_GRACE));
        assert!(!lock.dark_due(now + LOCK_AWAKE / 2));
        assert!(lock.dark_due(now + LOCK_AWAKE));
    }

    #[test]
    fn another_key_only_lights_the_panel() {
        let mut lock = locked();
        let now = Instant::now();
        assert!(!lock.feed(vec![pad(FlipperKey::Down, true)], now));
        assert!(lock.locked);
        assert_eq!(lock.awake_until, Some(now + LOCK_AWAKE));
    }

    #[test]
    fn the_tab_hold_that_locked_does_not_unlock_on_release() {
        let mut lock = Lock::default();
        let now = Instant::now();
        lock.lock(true, now);
        assert_eq!(lock.awake_until, Some(now + LOCK_BANNER));
        assert!(!lock.feed(vec![pad(FlipperKey::AppSwitch, false)], now));
        assert!(lock.locked);
        assert!(lock.feed(vec![pad(FlipperKey::AppSwitch, true)], now));
    }

    #[test]
    fn a_seal_is_held_until_the_password_and_no_key_unlocks_it() {
        let mut lock = Lock::default();
        let now = Instant::now();
        lock.seal();
        assert!(lock.locked && lock.sealed && sealed());
        assert_eq!(lock.awake_until, None, "nothing is shown");
        lock.unseal(now);
        assert!(!lock.locked && !lock.sealed && !sealed());
    }

    #[test]
    fn the_auto_lock_counts_from_the_last_key_and_zero_is_never() {
        let now = Instant::now();
        let later = |s| now + Duration::from_secs(s);
        assert!(!idle_for(now, later(59), 60));
        assert!(idle_for(now, later(60), 60));
        assert!(!idle_for(now, later(100_000), 0));
        ask();
        assert!(take_asked());
        assert!(!take_asked(), "taken once");
    }

    /// Tab or Enter, and Run under the banner's Unlock: the keys a plain lock
    /// unlocks with, and the ones a sealed lock asks for the password on.
    #[test]
    fn only_tab_enter_and_run_unlock() {
        assert!(unlocks(FlipperKey::AppSwitch));
        assert!(unlocks(FlipperKey::Ok));
        assert!(unlocks(FlipperKey::Run));
        for k in [FlipperKey::Up, FlipperKey::Down, FlipperKey::Escape, FlipperKey::Back] {
            assert!(!unlocks(k), "{k:?}");
        }
    }

    /// Tab unlocks as it goes down, so no hold is started: still held, it does not
    /// count towards locking again.
    #[test]
    fn a_tab_press_unlocks_at_once_and_starts_no_hold() {
        let mut lock = locked();
        let now = Instant::now();
        assert!(lock.feed(vec![pad(FlipperKey::AppSwitch, true)], now));
        assert!(!lock.locked);
        assert_eq!(lock.tab_down_since, None);
        assert!(!lock.tab_held(now + TAB_LOCK_HOLD * 2));
    }
}
