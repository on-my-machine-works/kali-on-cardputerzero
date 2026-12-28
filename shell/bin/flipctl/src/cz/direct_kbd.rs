//! Physical 46-key TCA8418 keyboard bridges for `Screen::TextInput` and Wayland
//! `Ctrl+K` Direct Keyboard mode (`KBD` badge + `TypedEvent` translation).

#[cfg(feature = "wayland")]
use flipper_ui::evdev::ExtNav;
use flipper_ui::evdev::TypedEvent;
use flipper_ui::FlipperKey;

#[cfg(all(feature = "device", feature = "wayland"))]
pub fn paint_direct_kbd_badge(buf: &mut [flipper_ui::pixel::Gray8]) {
    use flipper_ui::font::TITLE;
    let w = usize::from(flipper_ui::PANEL_W);
    let h = usize::from(flipper_ui::PANEL_H);
    let pal = flipper_ui::theme_choice::current().palette();
    let bg = flipper_ui::pixel::Gray8::from_rgb(pal.accent.0, pal.accent.1, pal.accent.2);
    let fg = flipper_ui::pixel::Gray8::from_rgb(pal.press_fg.0, pal.press_fg.1, pal.press_fg.2);
    let label = "KBD";
    let text_w = usize::from(TITLE.text_width(label)).max(1);
    let box_w = text_w + 6;
    let box_h = 11usize;
    let x0 = (w.saturating_sub(box_w)) / 2;
    for y in 1..1 + box_h {
        for x in x0..x0 + box_w {
            buf[y * w + x] = bg;
        }
    }
    TITLE.for_each_pixel(label, (x0 + 3) as i32, 2, |px, py| {
        if px >= 0 && py >= 0 && (px as usize) < w && (py as usize) < h {
            buf[py as usize * w + px as usize] = fg;
        }
    });
}

/// Where an external keyboard's keys go with an app in front. `None` when the app reads
/// the keyboards itself, or shows an on-screen keyboard that the shell types into.
#[cfg(feature = "wayland")]
pub fn ext_nav(
    reads_itself: bool,
    own_keyboard: bool,
    typed: bool,
    direct: bool,
) -> Option<ExtNav> {
    match (reads_itself || own_keyboard, typed, direct) {
        (true, ..) => None,
        (_, true, _) => Some(ExtNav::TypedWithEsc),
        (_, _, true) => Some(ExtNav::Typed),
        _ => Some(ExtNav::Buttons),
    }
}

/// Whether `Tab` or `Esc` takes an app that reads the keypad itself out of the front.
/// One that sends keys on to a computer needs both there.
#[cfg(feature = "wayland")]
pub fn leaves_raw(key: FlipperKey, app_keeps: bool, with_alt: bool) -> bool {
    match key {
        FlipperKey::AppSwitch => !app_keeps || with_alt,
        FlipperKey::Back => !app_keeps,
        _ => false,
    }
}

/// What a button does while the keypad types into the app in front. All others reach
/// the app as typing.
#[cfg(feature = "wayland")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhileTyping {
    /// Open the app switcher.
    Switch,
    /// `Ctrl+K` typing ends, and the app stays in front.
    EndTyping,
}

#[cfg(feature = "wayland")]
pub fn while_typing(key: FlipperKey, down: bool, typed_app: bool) -> Option<WhileTyping> {
    match key {
        FlipperKey::AppSwitch if down => Some(WhileTyping::Switch),
        FlipperKey::Back if down && !typed_app => Some(WhileTyping::EndTyping),
        _ => None,
    }
}

/// Drain physical 46-key `EvdevSource` typing and `:8899` Web Remote raw key events
/// into a unified `TypedEvent` batch for `Screen::TextInput`.
#[cfg(feature = "device")]
pub fn collect_typed_batch(
    input: &mut Option<flipper_ui::evdev::EvdevSource>,
    #[cfg(feature = "remote")] pending_remote_raw: &mut Vec<flipper_ui::remote::RawKeyEvent>,
) -> (Vec<TypedEvent>, bool) {
    let mut typed_batch = Vec::new();
    let mut had_phys_typed = false;
    if let Some(ev_src) = input.as_mut() {
        while let Some(tev) = ev_src.poll_typed() {
            had_phys_typed = true;
            typed_batch.push(tev);
        }
    }
    #[cfg(feature = "remote")]
    for raw in pending_remote_raw.drain(..) {
        if let Some(tev) = remote_raw_to_typed(&raw) {
            typed_batch.push(tev);
        }
    }
    (typed_batch, had_phys_typed)
}

/// The page sends no repeats for a held key.
#[cfg(feature = "remote")]
pub fn repeat_remote(
    repeat: &mut flipper_ui::evdev::KeyRepeat<flipper_ui::remote::RawKeyEvent>,
    new: &[flipper_ui::remote::RawKeyEvent],
    typing: bool,
) -> Option<flipper_ui::remote::RawKeyEvent> {
    let now = std::time::Instant::now();
    for raw in new {
        repeat.edge(raw.evdev, raw.down, *raw, typing, now);
    }
    let (raw, typed) = repeat.due(now)?;
    let menu = FlipperKey::from_evdev(raw.evdev).is_some_and(flipper_ui::evdev::repeats_in_menus);
    (if typing { typed } else { menu }).then_some(raw)
}

#[cfg(feature = "remote")]
pub fn remote_raw_to_typed(raw: &flipper_ui::remote::RawKeyEvent) -> Option<TypedEvent> {
    if !raw.down {
        return None;
    }
    match raw.evdev {
        flipper_ui::key::code::KEY_ESC => Some(TypedEvent::Esc),
        flipper_ui::key::code::KEY_BACKSPACE => Some(TypedEvent::Backspace),
        111 => Some(TypedEvent::Delete),
        flipper_ui::key::code::KEY_ENTER | flipper_ui::key::code::KEY_KPENTER => {
            Some(TypedEvent::Enter)
        }
        flipper_ui::key::code::KEY_LEFT => Some(TypedEvent::Left),
        flipper_ui::key::code::KEY_RIGHT => Some(TypedEvent::Right),
        flipper_ui::key::code::KEY_UP => Some(TypedEvent::Up),
        flipper_ui::key::code::KEY_DOWN => Some(TypedEvent::Down),
        flipper_ui::key::code::KEY_PAGEUP => Some(TypedEvent::PageUp),
        flipper_ui::key::code::KEY_PAGEDOWN => Some(TypedEvent::PageDown),
        102 => Some(TypedEvent::Home),
        107 => Some(TypedEvent::End),
        flipper_ui::key::code::KEY_F8 => Some(TypedEvent::F8),
        _ => raw.ch.filter(|c| !c.is_control()).map(TypedEvent::Char),
    }
}

/// Apply one physical or Web-KVM `TypedEvent` to a `TextInput` buffer.
pub fn apply_typed_to_text_input(
    kb_in: &mut flipper_ui::keyboard::TextInput,
    tev: TypedEvent,
    saveable: bool,
) -> Option<flipper_ui::keyboard::Exit> {
    match tev {
        TypedEvent::Char(ch) => {
            kb_in.type_char(ch);
            None
        }
        TypedEvent::CtrlChar('u') => {
            kb_in.clear_line();
            None
        }
        TypedEvent::CtrlChar('a') | TypedEvent::Home => {
            kb_in.move_home();
            None
        }
        TypedEvent::CtrlChar('e') | TypedEvent::End => {
            kb_in.move_end();
            None
        }
        TypedEvent::Backspace => {
            kb_in.type_backspace();
            None
        }
        TypedEvent::Delete => {
            kb_in.type_delete();
            None
        }
        TypedEvent::Left => {
            kb_in.move_left();
            None
        }
        TypedEvent::Right => {
            kb_in.move_right();
            None
        }
        TypedEvent::Up | TypedEvent::Down | TypedEvent::PageUp | TypedEvent::PageDown => {
            kb_in.toggle_discard();
            None
        }
        TypedEvent::Enter | TypedEvent::F8 => kb_in.type_enter(saveable),
        TypedEvent::Esc => kb_in.key(FlipperKey::Back, saveable),
        TypedEvent::CtrlChar(_)
        | TypedEvent::F4
        | TypedEvent::F5
        | TypedEvent::F6
        | TypedEvent::F7
        | TypedEvent::Tab { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "wayland")]
    #[test]
    fn external_arrows_go_where_the_app_in_front_wants_them() {
        // The camera, which reads letters and Esc itself.
        assert_eq!(ext_nav(false, false, true, true), Some(ExtNav::TypedWithEsc));
        // Any other app, before and after Ctrl+K.
        assert_eq!(ext_nav(false, false, false, false), Some(ExtNav::Buttons));
        assert_eq!(ext_nav(false, false, false, true), Some(ExtNav::Typed));
        for (reads_itself, own_keyboard) in [(true, false), (false, true)] {
            assert_eq!(ext_nav(reads_itself, own_keyboard, false, true), None);
        }
    }

    #[cfg(feature = "wayland")]
    #[test]
    fn esc_ends_typing_and_goes_no_further() {
        use FlipperKey::{AppSwitch, Back, Down, Escape, Ok};
        assert_eq!(while_typing(Back, true, false), Some(WhileTyping::EndTyping));
        assert_eq!(while_typing(Back, true, true), None, "the camera gets it typed");
        assert_eq!(while_typing(AppSwitch, true, true), Some(WhileTyping::Switch));
        for (key, down) in
            [(Back, false), (AppSwitch, false), (Down, true), (Ok, true), (Escape, true)]
        {
            assert_eq!(while_typing(key, down, false), None);
        }
    }

    #[cfg(feature = "wayland")]
    #[test]
    fn esc_and_tab_stay_in_an_app_that_sends_them_on() {
        for (key, app_keeps, with_alt, leaves) in [
            (FlipperKey::Back, false, false, true),
            (FlipperKey::AppSwitch, false, false, true),
            (FlipperKey::Back, true, false, false),
            (FlipperKey::AppSwitch, true, false, false),
            (FlipperKey::AppSwitch, true, true, true),
            (FlipperKey::Ok, false, false, false),
        ] {
            assert_eq!(leaves_raw(key, app_keeps, with_alt), leaves, "{key:?} {app_keeps}");
        }
    }

    #[test]
    fn typed_events_edit_and_submit_text_input_including_softkey_digits() {
        let mut kb = flipper_ui::keyboard::TextInput::new("Password", "");
        for c in "kali45678".chars() {
            assert!(apply_typed_to_text_input(&mut kb, TypedEvent::Char(c), true).is_none());
        }
        assert_eq!(kb.text, "kali45678");
        assert_eq!(
            apply_typed_to_text_input(&mut kb, TypedEvent::Enter, true),
            Some(flipper_ui::keyboard::Exit::Save("kali45678".into()))
        );
    }
}
