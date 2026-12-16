//! Low-battery popup: the level chosen in `Settings -> Power -> Low Battery Warning`, plus a
//! critical warning pinned at 5% when that level is above 5%.

use std::sync::atomic::{AtomicI32, Ordering};

pub const THRESHOLDS: [i32; 5] = [0, 5, 10, 15, 20];
pub const DEFAULT_THRESHOLD: i32 = 15;

pub const LOW_PERCENT: i32 = 15;
pub const CRITICAL_PERCENT: i32 = 5;
#[cfg(any(feature = "device", test))]
pub const LOW_RESET_MARGIN: i32 = 5;
#[cfg(any(feature = "device", test))]
pub const CRITICAL_RESET_PERCENT: i32 = 10;

pub const DISMISS_LABEL: &str = "OK";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Low,
    Critical,
}

#[cfg(any(feature = "device", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    None,
    Close,
}

#[cfg(any(feature = "device", test))]
#[derive(Clone, Debug, Default)]
pub struct LowBattery {
    warned_low: bool,
    warned_critical: bool,
    armed_for: i32,
    pending: Option<(Level, i32)>,
    showing: Option<(Level, i32)>,
}

#[cfg(any(feature = "device", test))]
impl LowBattery {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn observe(&mut self, battery: i32, charging: bool) -> Update {
        self.observe_at(battery, charging, DEFAULT_THRESHOLD)
    }

    pub fn observe_at(&mut self, battery: i32, charging: bool, threshold: i32) -> Update {
        if threshold != self.armed_for {
            self.armed_for = threshold;
            self.warned_low = false;
            if matches!(self.pending, Some((Level::Low, _))) {
                self.pending = None;
            }
        }
        if threshold <= 0 {
            let was_showing = self.showing.take().is_some();
            self.pending = None;
            self.warned_low = false;
            self.warned_critical = false;
            return if was_showing { Update::Close } else { Update::None };
        }
        if battery < 0 {
            return Update::None;
        }
        if charging {
            let was_showing = self.showing.take().is_some();
            self.pending = None;
            self.warned_low = false;
            self.warned_critical = false;
            return if was_showing { Update::Close } else { Update::None };
        }

        let pct = battery.clamp(0, 100);
        if pct >= threshold + LOW_RESET_MARGIN {
            self.warned_low = false;
            if matches!(self.pending, Some((Level::Low, _))) {
                self.pending = None;
            }
        }
        if pct >= CRITICAL_RESET_PERCENT {
            self.warned_critical = false;
            if matches!(self.pending, Some((Level::Critical, _))) {
                self.pending = None;
            }
        }

        if threshold > CRITICAL_PERCENT && pct <= CRITICAL_PERCENT {
            if !self.warned_critical {
                self.warned_critical = true;
                self.warned_low = true;
                self.pending = Some((Level::Critical, pct));
            } else if let Some((_, queued_pct)) = &mut self.pending {
                *queued_pct = pct;
            }
        } else if pct <= threshold {
            if !self.warned_low {
                self.warned_low = true;
                if !matches!(self.pending, Some((Level::Critical, _))) {
                    self.pending = Some((Level::Low, pct));
                }
            } else if let Some((Level::Low, queued_pct)) = &mut self.pending {
                *queued_pct = pct;
            }
        }

        Update::None
    }

    pub fn is_showing(&self) -> bool {
        self.showing.is_some()
    }

    pub fn acknowledge(&mut self) {
        self.showing = None;
    }

    pub fn notify_preempted(&mut self) {
        if let Some((lvl, pct)) = self.showing.take() {
            if self.pending.is_none_or(|(queued_lvl, _)| lvl >= queued_lvl) {
                self.pending = Some((lvl, pct));
            }
        }
    }

    pub fn poll_show(&mut self, can_show: bool) -> Option<(Level, i32)> {
        if !can_show {
            return None;
        }
        let (lvl, pct) = self.pending?;
        let may_open = match self.showing {
            None => true,
            Some((shown_lvl, _)) => lvl > shown_lvl,
        };
        if may_open {
            self.pending = None;
            self.showing = Some((lvl, pct));
            Some((lvl, pct))
        } else {
            None
        }
    }
}

static LEVEL: AtomicI32 = AtomicI32::new(-1);

pub fn threshold() -> i32 {
    let held = LEVEL.load(Ordering::Relaxed);
    if held >= 0 {
        return held;
    }
    let read = flipper_ui::xdg::read_pref("low_battery")
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|v| THRESHOLDS.contains(v))
        .unwrap_or(DEFAULT_THRESHOLD);
    LEVEL.store(read, Ordering::Relaxed);
    read
}

#[cfg(any(feature = "device", test))]
pub fn set_threshold(v: i32) {
    LEVEL.store(v, Ordering::Relaxed);
    let _ = flipper_ui::xdg::write_pref("low_battery", &format!("{v}\n"));
}

pub fn dialog_lines(level: Level, percent: i32) -> Vec<String> {
    let pct = percent.clamp(0, 100);
    match level {
        Level::Low => vec![format!("Low battery ({pct}%)"), "Plug in USB-C2 to charge.".into()],
        Level::Critical => vec![
            format!("Critical battery ({pct}%)"),
            "Plug in USB-C2 soon.".into(),
            "Save open work now.".into(),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fires_once_at_low_and_once_at_critical_with_hysteresis() {
        let mut lb = LowBattery::new();
        assert_eq!(lb.observe(-1, false), Update::None);
        assert_eq!(lb.poll_show(true), None);

        assert_eq!(lb.observe(45, false), Update::None);
        assert_eq!(lb.poll_show(true), None);

        // Crosses 15%: fires once.
        assert_eq!(lb.observe(15, false), Update::None);
        assert_eq!(lb.poll_show(true), Some((Level::Low, 15)));
        assert!(lb.is_showing());
        lb.acknowledge();
        assert!(!lb.is_showing());

        // 1% ADC bounce to 16% and back to 15% does not re-fire below 20% hysteresis.
        lb.observe(16, false);
        lb.observe(15, false);
        assert_eq!(lb.poll_show(true), None);

        // Continues draining to 6%: still silent.
        lb.observe(6, false);
        assert_eq!(lb.poll_show(true), None);

        // Crosses 5%: fires critical warning once.
        lb.observe(5, false);
        assert_eq!(lb.poll_show(true), Some((Level::Critical, 5)));
        lb.acknowledge();
        lb.observe(4, false);
        assert_eq!(lb.poll_show(true), None);
    }

    #[test]
    fn starting_already_critical_does_not_queue_duplicate_low_alert() {
        let mut lb = LowBattery::new();
        lb.observe(4, false);
        assert_eq!(lb.poll_show(true), Some((Level::Critical, 4)));
        lb.acknowledge();
        lb.observe(3, false);
        assert_eq!(lb.poll_show(true), None);
    }

    #[test]
    fn defers_while_locked_or_popup_busy_and_keeps_percentage_fresh() {
        let mut lb = LowBattery::new();
        lb.observe(15, false);
        // Locked or another popup open -> stays queued.
        assert_eq!(lb.poll_show(false), None);
        // Drains to 12% while still locked -> updates queued reading to 12%.
        lb.observe(12, false);
        assert_eq!(lb.poll_show(false), None);
        // Unlocked and clear -> shows current 12%.
        assert_eq!(lb.poll_show(true), Some((Level::Low, 12)));
    }

    #[test]
    fn plugging_in_charger_closes_active_popup_and_rearms_tiers() {
        let mut lb = LowBattery::new();
        lb.observe(14, false);
        assert_eq!(lb.poll_show(true), Some((Level::Low, 14)));
        assert!(lb.is_showing());

        // Plugging in USB-C2 auto-closes the open popup and resets state.
        assert_eq!(lb.observe(14, true), Update::Close);
        assert!(!lb.is_showing());

        // Unplugging again while still at 14% warns again for the new discharge cycle.
        assert_eq!(lb.observe(14, false), Update::None);
        assert_eq!(lb.poll_show(true), Some((Level::Low, 14)));
    }

    #[test]
    fn plugging_in_while_locked_cancels_deferred_alert() {
        let mut lb = LowBattery::new();
        lb.observe(10, false);
        assert_eq!(lb.poll_show(false), None);
        assert_eq!(lb.observe(10, true), Update::None);
        // Unlocking after charger connected shows nothing stale.
        assert_eq!(lb.poll_show(true), None);
    }

    #[test]
    fn preemption_by_normal_popup_or_lock_requeues_until_free() {
        let mut lb = LowBattery::new();
        lb.observe(15, false);
        assert_eq!(lb.poll_show(true), Some((Level::Low, 15)));

        // Preempted by a normal dialog or screen lock before user dismissed it.
        lb.notify_preempted();
        assert!(!lb.is_showing());
        // While the preempting popup owns the screen, stays queued.
        assert_eq!(lb.poll_show(false), None);
        // Once the preempting popup closes, re-appears cleanly.
        assert_eq!(lb.poll_show(true), Some((Level::Low, 15)));
    }

    #[test]
    fn upgrades_undismissed_low_popup_to_critical_in_place() {
        let mut lb = LowBattery::new();
        lb.observe(15, false);
        assert_eq!(lb.poll_show(true), Some((Level::Low, 15)));
        assert!(lb.is_showing());

        // Unattended device drains from 15% down to 5% with Low still on screen.
        lb.observe(5, false);
        assert_eq!(lb.poll_show(true), Some((Level::Critical, 5)));
        assert!(lb.is_showing());
    }

    #[test]
    fn dialog_lines_fit_within_modal_text_budget() {
        let budget = (flipper_ui::theme::metric::MODAL_W - 20) as u16;
        for (lvl, pct) in [(Level::Low, 15), (Level::Low, 100), (Level::Critical, 5)] {
            let lines = dialog_lines(lvl, pct);
            assert!(lines.len() <= 3);
            for line in &lines {
                assert!(
                    flipper_ui::font::TITLE.text_width(line) <= budget,
                    "line {line:?} exceeds modal width budget {budget}px"
                );
            }
        }
    }

    #[test]
    fn a_chosen_level_sets_when_the_first_warning_fires() {
        let mut lb = LowBattery::new();
        lb.observe_at(25, false, 20);
        assert_eq!(lb.poll_show(true), None);
        lb.observe_at(20, false, 20);
        assert_eq!(lb.poll_show(true), Some((Level::Low, 20)));
        lb.acknowledge();

        let mut lb = LowBattery::new();
        lb.observe_at(10, false, 10);
        assert_eq!(lb.poll_show(true), Some((Level::Low, 10)));
        lb.acknowledge();
        lb.observe_at(5, false, 10);
        assert_eq!(lb.poll_show(true), Some((Level::Critical, 5)));
    }

    #[test]
    fn choosing_five_percent_gives_one_plain_warning() {
        let mut lb = LowBattery::new();
        lb.observe_at(9, false, 5);
        assert_eq!(lb.poll_show(true), None);
        lb.observe_at(5, false, 5);
        assert_eq!(lb.poll_show(true), Some((Level::Low, 5)));
        lb.acknowledge();
        lb.observe_at(4, false, 5);
        assert_eq!(lb.poll_show(true), None);
    }

    #[test]
    fn off_never_warns_and_closes_an_open_popup() {
        let mut lb = LowBattery::new();
        lb.observe_at(3, false, 0);
        assert_eq!(lb.poll_show(true), None);

        let mut lb = LowBattery::new();
        lb.observe_at(14, false, 15);
        assert_eq!(lb.poll_show(true), Some((Level::Low, 14)));
        assert_eq!(lb.observe_at(14, false, 0), Update::Close);
        assert!(!lb.is_showing());
        assert_eq!(lb.poll_show(true), None);
    }

    #[test]
    fn raising_the_level_warns_at_once_when_already_below_it() {
        let mut lb = LowBattery::new();
        lb.observe_at(18, false, 15);
        assert_eq!(lb.poll_show(true), None);
        lb.observe_at(18, false, 20);
        assert_eq!(lb.poll_show(true), Some((Level::Low, 18)));
    }
}
