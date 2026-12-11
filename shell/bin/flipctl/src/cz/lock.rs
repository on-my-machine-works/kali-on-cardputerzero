//! The lock screen and the wake from a dark backlight: which keys unlock, and which
//! key presses were spent waking the panel and must not reach anything else.
//!
//! A key on the device itself is the input reader's to swallow: it sees every
//! release, including the ones it drains while clearing. The list here is for keys
//! from the Web KVM, which the reader never sees. Both owning the same key left its
//! release with the reader, so the list here kept the key and ate its next press.

use std::time::{Duration, Instant};

use flipper_ui::{FlipperKey, KeyEvent};

/// How long Tab is held to lock.
pub const TAB_LOCK_HOLD: Duration = Duration::from_millis(1200);
/// How long the lock banner stays lit after locking.
pub const LOCK_BANNER: Duration = Duration::from_secs(3);
/// How long the panel stays lit for a key that does not unlock.
const LOCK_AWAKE: Duration = Duration::from_secs(4);
/// After a wake, how long every key is still spent on it.
const WAKE_GRACE: Duration = Duration::from_millis(140);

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
    /// When Tab went down, while it is down.
    pub tab_down_since: Option<Instant>,
    /// Whether that Tab is the Web KVM's rather than the device's.
    tab_remote: bool,
    /// Web KVM keys whose press woke the panel or unlocked it: they and their
    /// releases are dropped, so waking does not also act.
    swallow: Vec<FlipperKey>,
    /// Just woken: every key in this window is spent on the wake.
    wake_grace_until: Option<Instant>,
}

impl Lock {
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

    /// Whether Tab has been held long enough to lock or unlock.
    pub fn tab_held(&self, now: Instant) -> bool {
        self.tab_down_since.is_some_and(|t| now.duration_since(t) >= TAB_LOCK_HOLD)
    }

    /// The keys pressed on the lock screen. Tab, Ok or Run unlock, and so does
    /// holding Tab; any other key only lights the panel again for a while. True when
    /// it unlocks. The Web KVM keys still held then are spent: their releases belong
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
        for LockKey { key, down, remote } in events {
            if self.wait_tab_release {
                if key == Some(FlipperKey::AppSwitch) && !down {
                    self.wait_tab_release = false;
                    self.tab_down_since = None;
                }
                continue;
            }
            if key == Some(FlipperKey::AppSwitch) {
                self.tab_down_since = down.then_some(now);
                self.tab_remote = remote;
            }
            if down {
                if matches!(key, Some(FlipperKey::AppSwitch | FlipperKey::Ok | FlipperKey::Run)) {
                    unlock = true;
                    break;
                }
                self.awake_until = Some(now + LOCK_AWAKE);
            }
        }
        if !unlock && !self.wait_tab_release && self.tab_held(now) {
            if self.tab_remote && !held.contains(&FlipperKey::AppSwitch) {
                held.push(FlipperKey::AppSwitch);
            }
            unlock = true;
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
    fn holding_tab_unlocks() {
        let then = Instant::now();
        let mut lock = Lock { tab_down_since: Some(then), tab_remote: true, ..locked() };
        assert!(!lock.feed(Vec::new(), then + TAB_LOCK_HOLD / 2));
        assert!(lock.feed(Vec::new(), then + TAB_LOCK_HOLD));
        let mut remote = vec![ev(FlipperKey::AppSwitch, false)];
        lock.drop_spent(&mut remote);
        assert!(remote.is_empty(), "the Web KVM's Tab was still down: its release is spent");

        let mut lock = Lock { tab_down_since: Some(then), ..locked() };
        assert!(lock.feed(Vec::new(), then + TAB_LOCK_HOLD));
        let mut remote = vec![ev(FlipperKey::AppSwitch, false)];
        lock.drop_spent(&mut remote);
        assert_eq!(remote.len(), 1, "the device's Tab is the reader's to swallow");
    }
}
