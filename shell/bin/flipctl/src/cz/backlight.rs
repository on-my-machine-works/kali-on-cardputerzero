//! The LCD backlight: when the panel goes dark for want of use, and what lights it
//! again. A dark panel still runs; it only stops drawing and polling so much.

use std::time::{Duration, Instant};

/// The backlight itself. [`Lcd`] on the device; a test counts the calls instead.
pub trait Panel {
    /// Light the panel. True when it was dark and now is not.
    fn wake(&mut self) -> bool;
    /// Turn the light off.
    fn sleep(&mut self);
    /// The idle timeout set in Settings, in seconds; 0 for never.
    fn timeout_secs(&self) -> u32;
}

/// The CardputerZero's ST7789 backlight, through sysfs.
pub struct Lcd;

impl Panel for Lcd {
    fn wake(&mut self) -> bool {
        flipper_ui::leds::cz::wake_backlight()
    }

    fn sleep(&mut self) {
        let _ = flipper_ui::leds::cz::sleep_backlight();
    }

    fn timeout_secs(&self) -> u32 {
        flipper_ui::leds::cz::lcd_timeout_secs()
    }
}

pub struct Backlight<P: Panel = Lcd> {
    panel: P,
    asleep: bool,
    /// What `asleep` was when [`Backlight::take_just_woke`] last looked.
    was_asleep: bool,
    /// The last key, launch or anything else that counts as use: the idle timeout
    /// runs from here.
    last_activity: Instant,
    /// Kept dark by a sealed lock: nothing lights the panel but the password prompt.
    held_dark: bool,
    /// The app in front kept the panel lit when [`Backlight::keep_awake`] was last told.
    kept_awake: bool,
}

impl<P: Panel> Backlight<P> {
    pub fn new(panel: P, now: Instant) -> Self {
        Self {
            panel,
            asleep: false,
            was_asleep: false,
            last_activity: now,
            held_dark: false,
            kept_awake: false,
        }
    }

    /// Keep the panel dark until released, whatever else asks for the light.
    pub fn hold_dark(&mut self, on: bool) {
        self.held_dark = on;
        if on {
            self.sleep();
        }
    }

    /// Light the panel through a hold: only for the password prompt itself.
    pub fn light_for_prompt(&mut self, now: Instant) {
        self.touch(now);
        self.asleep = false;
        let _ = self.panel.wake();
    }

    /// The panel is dark.
    pub fn asleep(&self) -> bool {
        self.asleep
    }

    /// Not under a sealed lock, which stays dark and lets the Web KVM's keys through.
    pub fn key_only_wakes(&self) -> bool {
        self.asleep && !self.held_dark
    }

    /// Something was used: the idle timeout starts again.
    pub fn touch(&mut self, now: Instant) {
        self.last_activity = now;
    }

    /// Light the panel and count it as use, whatever it was: after an app had the
    /// panel, or on an unlock, the light is asked for again in case something else
    /// turned it off.
    pub fn wake(&mut self, now: Instant) {
        self.touch(now);
        if self.held_dark {
            return;
        }
        self.asleep = false;
        // A lock that was asked for turns the light off again.
        if !super::lock::asked() {
            let _ = self.panel.wake();
        }
    }

    /// Count this as use, and light the panel only if it is dark. True when it was.
    pub fn wake_if_asleep(&mut self, now: Instant) -> bool {
        self.touch(now);
        if !self.asleep || self.held_dark {
            return false;
        }
        let _ = self.panel.wake();
        self.asleep = false;
        true
    }

    /// A key went down: true when it lit the panel, and so was spent on that. The
    /// light is asked for on every key, as something outside the shell may have
    /// turned it off; on the bench there is no light to ask.
    pub fn wake_for_key(&mut self, now: Instant, bench: bool) -> bool {
        if self.held_dark {
            return false;
        }
        let lit = !bench && self.panel.wake();
        if !self.asleep && !lit {
            return false;
        }
        self.asleep = false;
        self.touch(now);
        true
    }

    /// Turn the panel dark.
    pub fn sleep(&mut self) {
        self.panel.sleep();
        self.asleep = true;
    }

    /// Note whether the app in front keeps the panel lit. When it stops, the timeout runs from
    /// then: the last key can be hours ago.
    pub fn keep_awake(&mut self, on: bool, now: Instant) {
        if std::mem::replace(&mut self.kept_awake, on) && !on {
            self.touch(now);
        }
    }

    /// The idle timeout, in seconds, when it has run out and the panel should go
    /// dark: not on the bench, not while `busy` (an update running, which is the
    /// only place its progress shows, or an app in front that keeps the panel lit),
    /// and never with the timeout set to 0.
    pub fn idle_due(&self, now: Instant, bench: bool, busy: bool) -> Option<u32> {
        if self.asleep || bench || busy {
            return None;
        }
        let secs = self.panel.timeout_secs();
        let idle = now.saturating_duration_since(self.last_activity);
        (secs > 0 && idle >= Duration::from_secs(u64::from(secs))).then_some(secs)
    }

    /// True once after the panel was lit again, since the last look.
    pub fn take_just_woke(&mut self) -> bool {
        let woke = self.was_asleep && !self.asleep;
        self.was_asleep = self.asleep;
        woke
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        wakes: u32,
        sleeps: u32,
        /// What the next wake says: the light was off and is on now.
        was_dark: bool,
        timeout: u32,
    }

    impl Panel for Fake {
        fn wake(&mut self) -> bool {
            self.wakes += 1;
            std::mem::take(&mut self.was_dark)
        }
        fn sleep(&mut self) {
            self.sleeps += 1;
            self.was_dark = true;
        }
        fn timeout_secs(&self) -> u32 {
            self.timeout
        }
    }

    fn lit(timeout: u32, now: Instant) -> Backlight<Fake> {
        Backlight::new(Fake { timeout, ..Default::default() }, now)
    }

    #[test]
    fn the_panel_goes_dark_once_idle_for_the_timeout() {
        let t = Instant::now();
        let mut bl = lit(30, t);
        assert_eq!(bl.idle_due(t + Duration::from_secs(29), false, false), None);
        assert_eq!(bl.idle_due(t + Duration::from_secs(30), false, false), Some(30));
        bl.sleep();
        assert!(bl.asleep());
        assert_eq!(bl.panel.sleeps, 1);
        assert_eq!(bl.idle_due(t + Duration::from_secs(60), false, false), None, "already dark");
    }

    #[test]
    fn use_starts_the_timeout_again() {
        let t = Instant::now();
        let mut bl = lit(30, t);
        bl.touch(t + Duration::from_secs(20));
        assert_eq!(bl.idle_due(t + Duration::from_secs(30), false, false), None);
        assert_eq!(bl.idle_due(t + Duration::from_secs(50), false, false), Some(30));
    }

    #[test]
    fn never_dark_on_the_bench_during_an_update_or_with_no_timeout() {
        let t = Instant::now();
        let late = t + Duration::from_secs(3600);
        assert_eq!(lit(30, t).idle_due(late, true, false), None, "bench");
        assert_eq!(lit(30, t).idle_due(late, false, true), None, "update running");
        assert_eq!(lit(0, t).idle_due(late, false, false), None, "timeout off");
    }

    #[test]
    fn a_full_timeout_runs_after_the_app_in_front_stops_keeping_the_panel_lit() {
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        let mut bl = lit(30, t);
        let mut due = |awake: bool, s: u64| {
            bl.keep_awake(awake, at(s));
            bl.idle_due(at(s), false, awake)
        };
        assert_eq!(due(true, 5), None);
        assert_eq!(due(true, 3600), None);
        assert_eq!(due(false, 3601), None, "paused, sent back or covered");
        assert_eq!(due(false, 3630), None);
        assert_eq!(due(false, 3631), Some(30));
        assert_eq!(due(true, 3632), None);
        assert_eq!(due(true, 3633), None);
        assert_eq!(due(false, 3634), None);
    }

    #[test]
    fn a_key_on_a_dark_panel_lights_it_and_is_spent() {
        let t = Instant::now();
        let mut bl = lit(30, t);
        bl.sleep();
        assert!(bl.wake_for_key(t, false));
        assert!(!bl.asleep());
        assert!(!bl.wake_for_key(t, false), "lit: the next key acts");
    }

    #[test]
    fn a_key_relights_a_light_turned_off_elsewhere() {
        let t = Instant::now();
        let mut bl = lit(30, t);
        bl.panel.was_dark = true;
        assert!(bl.wake_for_key(t, false), "the shell thought it lit; the light was off");
    }

    #[test]
    fn the_bench_has_no_light_to_ask() {
        let t = Instant::now();
        let mut bl = lit(30, t);
        assert!(!bl.wake_for_key(t, true));
        assert_eq!(bl.panel.wakes, 0);
    }

    #[test]
    fn wake_if_asleep_asks_the_light_only_when_dark() {
        let t = Instant::now();
        let mut bl = lit(30, t);
        assert!(!bl.wake_if_asleep(t));
        assert_eq!(bl.panel.wakes, 0);
        bl.sleep();
        let later = t + Duration::from_secs(40);
        assert!(bl.key_only_wakes());
        assert!(bl.wake_if_asleep(later));
        assert!(!bl.key_only_wakes());
        assert_eq!(bl.panel.wakes, 1);
        assert_eq!(
            bl.idle_due(later + Duration::from_secs(29), false, false),
            None,
            "counted as use"
        );
    }

    #[test]
    fn a_hold_keeps_the_panel_dark_until_the_prompt_or_release() {
        let t = Instant::now();
        let mut bl = lit(30, t);
        bl.hold_dark(true);
        assert!(bl.asleep());
        assert!(!bl.key_only_wakes(), "the Web KVM's keys still work the shell");
        bl.wake(t);
        assert!(!bl.wake_if_asleep(t));
        assert!(!bl.wake_for_key(t, false), "the key is left for the lock");
        assert!(bl.asleep());
        assert_eq!(bl.panel.wakes, 0, "the light was never asked for");
        bl.light_for_prompt(t);
        assert!(!bl.asleep());
        bl.sleep();
        bl.hold_dark(false);
        bl.wake(t);
        assert!(!bl.asleep());
    }

    #[test]
    fn a_dark_panel_does_not_flash_on_the_way_to_a_lock() {
        let t = Instant::now();
        let mut bl = lit(30, t);
        bl.sleep();
        super::super::lock::ask();
        bl.wake(t);
        assert_eq!(bl.panel.wakes, 0);
        assert!(!bl.asleep(), "the lock turns off a light that is still on");
        super::super::lock::take_asked();
        bl.wake(t);
        assert_eq!(bl.panel.wakes, 1);
    }

    #[test]
    fn just_woke_is_said_once() {
        let t = Instant::now();
        let mut bl = lit(30, t);
        assert!(!bl.take_just_woke());
        bl.sleep();
        assert!(!bl.take_just_woke());
        bl.wake(t);
        assert!(bl.take_just_woke());
        assert!(!bl.take_just_woke());
    }
}
