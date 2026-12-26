//! The time `Esc` is held to quit a full-screen app (Settings > Input & Editor).

use cz_hub::esc_hold::{parse, PREF, STEPS};
use std::time::Duration;

fn ms() -> u32 {
    parse(flipper_ui::xdg::read_pref(PREF).as_deref())
}

pub fn limit() -> Duration {
    Duration::from_millis(ms().into())
}

fn save(ms: u32) -> bool {
    match flipper_ui::xdg::write_pref(PREF, &format!("{ms}\n")) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("esc-hold       not saved: {e}");
            false
        }
    }
}

pub fn step(up: bool) -> bool {
    let cur = ms();
    let next = super::security::step_in(&STEPS, cur, up);
    next != cur && save(next)
}

/// Ok on the row: on to the next, and from the longest back to the shortest.
pub fn cycle() -> bool {
    let cur = ms();
    let next = super::security::step_in(&STEPS, cur, true);
    save(if next == cur { STEPS[0] } else { next })
}

pub fn status() -> String {
    format!("< {:.1}s >", f64::from(ms()) / 1000.0)
}

pub fn ends() -> (bool, bool) {
    let cur = ms();
    (cur <= STEPS[0], cur >= STEPS[STEPS.len() - 1])
}
