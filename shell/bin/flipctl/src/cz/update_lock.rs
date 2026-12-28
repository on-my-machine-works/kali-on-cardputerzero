//! While an update or a rollback runs, and until the shell restarts onto it, its page
//! stays in front: leaving it hides the warning not to switch the power off, and lets a
//! second run start.

use flipper_ui::FlipperKey;

use crate::detail::Live;

/// Whether `open` keeps `key` for itself. Only the keys that scroll still act.
pub fn holds(open: Option<&Live>, key: FlipperKey) -> bool {
    use FlipperKey::{Down, End, Home, PageDown, PageUp, Up};
    is_locked(open) && !matches!(key, Up | Down | PageUp | PageDown | Home | End)
}

pub fn is_locked(open: Option<&Live>) -> bool {
    matches!(open, Some(Live::Update(page)) if page.locked())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cz::menus::Detail;

    #[test]
    fn nothing_leaves_a_running_update() {
        use FlipperKey::{AppSwitch, Back, Edit, Escape, Left, Ok, Power, Ptt, Right, Run, View};
        let open = Live::open(Detail::Update);
        let leaves = [Escape, Back, AppSwitch, View, Power, Edit, Run, Ok, Ptt, Left, Right];
        for key in leaves {
            assert!(!holds(Some(&open), key), "{key:?} before a run");
        }
        for state in ["update-run1", "update-run5", "update-done"] {
            let Live::Update(page) = &open else { panic!("the update page") };
            page.sample_run(state);
            for key in leaves {
                assert!(holds(Some(&open), key), "{key:?} in {state}");
            }
            for key in [FlipperKey::Up, FlipperKey::Down, FlipperKey::PageDown, FlipperKey::End] {
                assert!(!holds(Some(&open), key), "{key:?} scrolls in {state}");
            }
        }
        assert!(!holds(None, Escape));
        assert!(!holds(Some(&Live::open(Detail::About)), Escape));
    }
}
