//! The 512 MB guard: which hosted app to close when memory runs low. Past a point
//! the kernel swaps to zram so hard that nothing moves, the panel included, so apps
//! are closed before that: the ones in the background first, the one in front only
//! when it is the one eating everything.

/// Below this, a launch first closes background apps.
pub const LAUNCH_FLOOR_MIB: u64 = 130;
/// A launch keeps fewer than this many silent apps in the background.
pub const LAUNCH_MAX_BACKGROUND: usize = 2;
/// Below this, the watchdog closes a background app each second.
pub const BACKGROUND_FLOOR_MIB: u64 = 100;
/// Below this, with nothing left behind it, the app in front is closed.
pub const RUNAWAY_FLOOR_MIB: u64 = 32;
/// Or below this while swap is nearly full too ([`SWAP_LOW_MIB`]).
pub const RUNAWAY_SWAP_FLOOR_MIB: u64 = 55;
pub const SWAP_LOW_MIB: u64 = 64;

/// `MemAvailable` and `SwapFree` from `/proc/meminfo`, in MiB. A value that cannot be
/// read is `u64::MAX`: plenty, so a read that fails never closes an app.
pub fn read() -> (u64, u64) {
    std::fs::read_to_string("/proc/meminfo").map_or((u64::MAX, u64::MAX), |t| parse(&t))
}

fn parse(meminfo: &str) -> (u64, u64) {
    let field = |name: &str| {
        meminfo
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
            .map_or(u64::MAX, |kib| kib / 1024)
    };
    (field("MemAvailable:"), field("SwapFree:"))
}

/// Whether an app needs all the memory there is: one that runs Chromium.
pub fn heavy(apt: &[String]) -> bool {
    apt.iter().any(|p| p == "chromium")
}

/// Before a launch: the running app to close next, by its place in `audio` (whether
/// each plays sound), or `None` when there is room. Asked again after each close,
/// with the memory read again.
///
/// A heavy app has every other app closed, sound or not. Otherwise silent apps go,
/// oldest first, while memory is short or too many are kept; one playing sound is
/// kept.
pub fn launch_evicts(avail_mib: u64, audio: &[bool], heavy: bool) -> Option<usize> {
    let silent = audio.iter().filter(|a| !**a).count();
    if !heavy && avail_mib >= LAUNCH_FLOOR_MIB && silent < LAUNCH_MAX_BACKGROUND {
        return None;
    }
    audio.iter().position(|a| !a).or_else(|| (heavy && !audio.is_empty()).then_some(0))
}

/// A hosted app, as the watchdog sees it.
#[derive(Copy, Clone, Debug)]
pub struct Running {
    pub front: bool,
    pub audio: bool,
}

/// What the watchdog closes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Close {
    /// A silent app in the background, at this place.
    Background(usize),
    /// The app in front, at this place: it is what is eating the memory.
    Front(usize),
}

/// Once a second while apps run: what to close, if anything.
pub fn watchdog(avail_mib: u64, swap_free_mib: u64, apps: &[Running]) -> Option<Close> {
    if avail_mib >= BACKGROUND_FLOOR_MIB {
        return None;
    }
    if let Some(i) = apps.iter().position(|a| !a.front && !a.audio) {
        return Some(Close::Background(i));
    }
    let runaway = avail_mib < RUNAWAY_FLOOR_MIB
        || (avail_mib < RUNAWAY_SWAP_FLOOR_MIB && swap_free_mib < SWAP_LOW_MIB);
    apps.iter().position(|a| a.front).filter(|_| runaway).map(Close::Front)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo_is_read_in_mib() {
        let text = "MemTotal:  480000 kB\nMemFree: 1000 kB\nMemAvailable:  153600 kB\n\
                    SwapTotal: 240000 kB\nSwapFree:   65536 kB\n";
        assert_eq!(parse(text), (150, 64));
    }

    #[test]
    fn what_cannot_be_read_counts_as_plenty() {
        assert_eq!(parse(""), (u64::MAX, u64::MAX));
        assert_eq!(parse("MemAvailable: lots kB\n"), (u64::MAX, u64::MAX));
        assert_eq!(watchdog(u64::MAX, u64::MAX, &[Running { front: false, audio: false }]), None);
    }

    #[test]
    fn only_chromium_is_heavy() {
        assert!(heavy(&["libnss3".into(), "chromium".into()]));
        assert!(!heavy(&["chromium-common".into()]));
        assert!(!heavy(&[]));
    }

    #[test]
    fn a_launch_with_room_closes_nothing() {
        assert_eq!(launch_evicts(200, &[false], false), None);
        assert_eq!(launch_evicts(200, &[true, true, false], false), None, "sound is kept");
    }

    #[test]
    fn a_launch_short_of_memory_closes_the_oldest_silent_app() {
        assert_eq!(launch_evicts(129, &[true, false, false], false), Some(1));
        assert_eq!(launch_evicts(129, &[true], false), None, "one playing sound stays");
    }

    #[test]
    fn a_launch_keeps_at_most_one_silent_app_behind() {
        assert_eq!(launch_evicts(400, &[false, false], false), Some(0));
        assert_eq!(launch_evicts(400, &[false], false), None);
    }

    #[test]
    fn a_heavy_launch_closes_everything_sound_included() {
        assert_eq!(launch_evicts(400, &[true, false], true), Some(1));
        assert_eq!(launch_evicts(400, &[true], true), Some(0));
        assert_eq!(launch_evicts(400, &[], true), None, "and stops when none are left");
    }

    /// Asked again after each close, it always ends: nothing is asked of an empty
    /// list, and every answer is a place in it.
    #[test]
    fn the_launch_loop_ends() {
        for heavy in [false, true] {
            for avail in [0, 129, 400] {
                let mut apps = vec![true, false, true, false, false];
                let mut rounds = 0;
                while let Some(i) = launch_evicts(avail, &apps, heavy) {
                    apps.remove(i);
                    rounds += 1;
                    assert!(rounds <= 5);
                }
            }
        }
    }

    const BG: Running = Running { front: false, audio: false };
    const MUSIC: Running = Running { front: false, audio: true };
    const FRONT: Running = Running { front: true, audio: false };

    #[test]
    fn the_watchdog_leaves_apps_alone_with_room() {
        assert_eq!(watchdog(100, 0, &[BG, FRONT]), None);
    }

    #[test]
    fn short_of_memory_a_background_app_goes_first() {
        assert_eq!(watchdog(99, 1000, &[FRONT, MUSIC, BG]), Some(Close::Background(2)));
        assert_eq!(watchdog(10, 0, &[FRONT, BG]), Some(Close::Background(1)), "before the front");
    }

    #[test]
    fn the_front_app_goes_only_when_it_is_running_away() {
        assert_eq!(watchdog(99, 0, &[FRONT, MUSIC]), None, "short, not runaway");
        assert_eq!(watchdog(31, 1000, &[FRONT, MUSIC]), Some(Close::Front(0)));
        assert_eq!(watchdog(54, 63, &[MUSIC, FRONT]), Some(Close::Front(1)), "swap nearly full");
        assert_eq!(watchdog(54, 64, &[FRONT]), None, "swap left");
        assert_eq!(watchdog(10, 0, &[MUSIC]), None, "sound in the background is kept");
    }
}
