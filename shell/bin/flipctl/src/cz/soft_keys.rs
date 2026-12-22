//! Which soft keys may act: the ones the screen showing has a word over. A soft key
//! whose slot is empty is not passed on, so no key acts without the screen saying it
//! would.

use flipper_ui::ui::{Root, Screen};
use flipper_ui::FlipperKey;

pub const QR_BACK: [&str; 5] = ["Back", "", "", "", ""];

/// The soft bars the panel draws, each from a model of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar {
    Idle,
    Menu,
    App,
    Detail,
    Modem,
    Wifi,
}

/// Text prompts display their own key hints.
pub fn bar_for(screen: Screen) -> Option<Bar> {
    match screen {
        Screen::Idle => Some(Bar::Idle),
        Screen::Menu => Some(Bar::Menu),
        Screen::Apps | Screen::Manager | Screen::AppLog => Some(Bar::App),
        Screen::Detail | Screen::ManagerInfo => Some(Bar::Detail),
        Screen::Modem => Some(Bar::Modem),
        Screen::Wifi => Some(Bar::Wifi),
        Screen::Ethernet | Screen::Switcher | Screen::TextInput => None,
    }
}

/// The soft keys the screen showing has on it, as drawn. `None` as [`bar_for`].
pub fn shown(screen: &Root) -> Option<[String; 5]> {
    use slint::Model as _;
    let model = match bar_for(screen.get_screen())? {
        Bar::Idle => screen.get_idle_buttons(),
        Bar::Menu if screen.get_qr_modal_open() => screen.get_qr_modal_buttons(),
        Bar::Menu => screen.get_menu_buttons(),
        Bar::App => screen.get_app_buttons(),
        Bar::Detail if screen.get_detail_qr().size().width == u32::from(flipper_ui::PANEL_W) => {
            return None;
        }
        Bar::Detail => screen.get_detail_buttons(),
        Bar::Modem => screen.get_modem_buttons(),
        // Both the live scanner and the static share code have a softkey bar.
        Bar::Wifi if screen.get_wifi_overlay() == 3 => screen.get_wifi_buttons(),
        Bar::Wifi if screen.get_wifi_overlay() != 0 => return None,
        Bar::Wifi => screen.get_wifi_buttons(),
    };
    Some(std::array::from_fn(|i| model.row_data(i).map(|l| l.to_string()).unwrap_or_default()))
}

/// The slot of a key that must not act because the bar has no word over it: a soft
/// key's own slot, and Back's, which is the first slot's key. With nothing there, as
/// while an update runs, there is no way back either. `None` when the key may act, or
/// the screen has no bar to ask.
pub fn unlabelled(shown: Option<&[String; 5]>, key: FlipperKey) -> Option<usize> {
    let slot = FlipperKey::SOFT_ROW.iter().position(|k| *k == key);
    let slot = slot.or((key == FlipperKey::Back).then_some(0))?;
    shown?[slot].is_empty().then_some(slot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(labels: [&str; 5]) -> [String; 5] {
        labels.map(String::from)
    }

    #[test]
    fn a_soft_key_under_a_word_acts() {
        let shown = bar(["Back", "", "", "", "Open"]);
        assert_eq!(unlabelled(Some(&shown), FlipperKey::Escape), None);
        assert_eq!(unlabelled(Some(&shown), FlipperKey::Run), None);
    }

    #[test]
    fn a_soft_key_under_nothing_does_not() {
        let shown = bar(["Back", "", "", "", "Open"]);
        assert_eq!(unlabelled(Some(&shown), FlipperKey::View), Some(1));
        assert_eq!(unlabelled(Some(&shown), FlipperKey::Edit), Some(3));
    }

    #[test]
    fn back_goes_with_the_first_slot() {
        // While an update runs, the bar is empty: neither key leaves the screen.
        let running = bar(["", "", "", "", ""]);
        assert_eq!(unlabelled(Some(&running), FlipperKey::Back), Some(0));
        assert_eq!(unlabelled(Some(&running), FlipperKey::Escape), Some(0));
        let offering = bar(["Back", "", "", "", "Update"]);
        assert_eq!(unlabelled(Some(&offering), FlipperKey::Back), None);
    }

    #[test]
    fn other_keys_and_screens_without_a_bar_pass() {
        let empty = bar(["", "", "", "", ""]);
        assert_eq!(unlabelled(Some(&empty), FlipperKey::Ok), None);
        assert_eq!(unlabelled(Some(&empty), FlipperKey::Down), None);
        assert_eq!(unlabelled(None, FlipperKey::View), None);
    }

    #[test]
    fn back_tab_clears_even_a_full_height_qr_code() {
        use flipper_ui::{theme::metric, PANEL_H, PANEL_W};
        let left = i32::from(PANEL_W - PANEL_H) / 2;
        assert!(metric::SOFT_BAR_X + metric::BUTTON_W <= left);
        assert_eq!(bar_for(Screen::Detail), Some(Bar::Detail));
        assert_eq!(bar_for(Screen::ManagerInfo), Some(Bar::Detail));
    }

    #[test]
    fn screens_that_label_keys_their_own_way_have_no_bar() {
        for s in [Screen::Ethernet, Screen::Switcher, Screen::TextInput] {
            assert_eq!(bar_for(s), None, "{s:?}");
        }
        assert_eq!(bar_for(Screen::Apps), Some(Bar::App));
        assert_eq!(bar_for(Screen::AppLog), Some(Bar::App));
    }
}
