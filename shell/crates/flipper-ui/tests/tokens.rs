//! Invariants on the generated Kali x CardputerZero theme (320x170 RGB565).

use flipper_ui::pixel::Gray8;
use flipper_ui::theme;

#[test]
fn colours_round_trip_through_rgb565_and_xrgb8888() {
    for (name, hex, r, g, b) in theme::ALL_COLORS {
        let px = Gray8::from_rgb(r, g, b);
        let word = px.to_xrgb8888();
        let back = Gray8::from_rgb(
            ((word >> 16) & 0xff) as u8,
            ((word >> 8) & 0xff) as u8,
            (word & 0xff) as u8,
        );
        assert_eq!(back, px, "token `{name}` = {hex} does not round-trip through XRGB8888");
    }
}

#[test]
fn metrics_are_sane_pixel_counts() {
    for (name, value) in theme::ALL_METRIC {
        assert!(
            value > -32 && value < 512,
            "metric `{name}` = {value} is not a plausible pixel count for a 320x170 panel"
        );
    }
    for (name, value) in theme::ALL_RADIUS {
        let allowed: &[i32] = if name == "popup" { &[5] } else { &[0, 2, 3, 4] };
        assert!(allowed.contains(&value), "radius `{name}` = {value}, expected one of {allowed:?}");
    }
    for (name, value) in theme::ALL_TIMING {
        assert!(value > 0, "timing `{name}` = {value} must be positive");
    }
}

#[test]
fn rust_and_slint_themes_declare_the_same_tokens() {
    let slint = include_str!(concat!(env!("OUT_DIR"), "/theme.slint"));

    for (name, ..) in theme::ALL_COLORS {
        assert!(
            slint.contains(&format!(" {name}: ")),
            "colour `{name}` is in the Rust theme but not the Slint theme"
        );
    }
    for (name, _) in theme::ALL_METRIC {
        assert!(
            slint.contains(&format!(" {name}: ")),
            "metric `{name}` is in the Rust theme but not the Slint theme"
        );
    }
    for (name, _) in theme::ALL_TIMING {
        assert!(
            slint.contains(&format!(" {name}: ")),
            "timing `{name}` is in the Rust theme but not the Slint theme"
        );
    }
}

#[test]
fn panel_geometry_matches_cardputerzero_st7789v3() {
    assert_eq!((theme::PANEL_W, theme::PANEL_H), (320, 170));
}

#[test]
fn soft_key_row_matches_cardputerzero_keys_4_to_8() {
    use flipper_ui::FlipperKey;

    let names: Vec<&str> = FlipperKey::SOFT_ROW.iter().map(|k| k.name()).collect();
    assert_eq!(names, ["esc", "view", "power", "edit", "run"]);

    // KEY_4, KEY_5, KEY_6, KEY_7, KEY_8 (`5..=9`) directly beneath the 320x170 LCD.
    let codes = [5u16, 6, 7, 8, 9];
    for (code, expected) in codes.iter().zip(FlipperKey::SOFT_ROW) {
        assert_eq!(
            FlipperKey::from_evdev(*code),
            Some(expected),
            "keycode {code} should be {}",
            expected.name()
        );
    }
}

#[test]
fn fzxc_keys_act_as_arrows_in_menus() {
    use flipper_ui::key::code;
    use flipper_ui::FlipperKey;

    assert_eq!(FlipperKey::from_evdev(code::KEY_F), Some(FlipperKey::Up));
    assert_eq!(FlipperKey::from_evdev(code::KEY_Z), Some(FlipperKey::Left));
    assert_eq!(FlipperKey::from_evdev(code::KEY_X), Some(FlipperKey::Down));
    assert_eq!(FlipperKey::from_evdev(code::KEY_C), Some(FlipperKey::Right));
}

#[cfg(feature = "device")]
#[test]
fn paging_keys_reach_menus_and_apps_as_themselves() {
    use flipper_ui::uinput::fb_evdev_for_flipper;
    use flipper_ui::FlipperKey::{self, Down, End, Home, PageDown, PageUp};

    for (code, key) in [(104, PageUp), (109, PageDown), (102, Home), (107, End)] {
        assert_eq!(FlipperKey::from_evdev(code), Some(key));
        assert_eq!((key.to_evdev(), fb_evdev_for_flipper(key)), (code, code));
    }
    let to = [PageUp, PageDown, Home, End].map(|key| key.jump(4, 9, 6));
    assert_eq!(to, [Some(0), Some(9), Some(0), Some(9)]);
    assert_eq!(PageDown.jump(0, -1, 6), Some(0), "an empty list");
    assert_eq!(Down.jump(4, 9, 6), None);
}

#[test]
fn soft_keys_emit_flipper_wire_codes_for_hosted_apps() {
    use flipper_ui::key::code;
    use flipper_ui::FlipperKey;

    // Physical `4..8` -> `Escape..Run`, which forward to hosted Wayland apps as
    // `z/x/c/v/b` (`KEY_Z..KEY_B`) and `~` (`Ptt`) as `a` (`KEY_A`), matching
    // Flipper Catalogue `.AppImage` bundles, Doom, and Python/JS runtimes.
    assert_eq!(FlipperKey::Escape.to_evdev(), code::KEY_Z);
    assert_eq!(FlipperKey::View.to_evdev(), code::KEY_X);
    assert_eq!(FlipperKey::Power.to_evdev(), code::KEY_C);
    assert_eq!(FlipperKey::Edit.to_evdev(), code::KEY_V);
    assert_eq!(FlipperKey::Run.to_evdev(), code::KEY_B);
    assert_eq!(FlipperKey::Ptt.to_evdev(), code::KEY_A);
}

#[test]
fn key_names_round_trip() {
    use flipper_ui::FlipperKey;

    let mut seen = std::collections::HashSet::new();
    for key in FlipperKey::ALL {
        assert!(seen.insert(key.name()), "duplicate key name {}", key.name());
        assert_eq!(FlipperKey::from_name(key.name()), Some(key));
    }
    assert_eq!(FlipperKey::from_name("del"), None);
}

#[test]
fn button_bar_centers_align_with_physical_keys_4_to_8() {
    use flipper_ui::layout::{soft_slot_center_x, soft_slot_x};
    use flipper_ui::FlipperKey;

    assert_eq!(FlipperKey::SOFT_ROW.len(), 5);
    assert_eq!([0, 1, 2, 3, 4].map(soft_slot_x), [22, 78, 134, 190, 246]);
    // The centers of the physical keys 4 to 8 under the panel.
    assert_eq!([0, 1, 2, 3, 4].map(soft_slot_center_x), [48, 104, 160, 216, 272]);
}

#[test]
fn the_list_fits_above_the_soft_button_strip() {
    use flipper_ui::theme::{count, metric};

    let rows = count::LIST_VISIBLE_ROWS;
    let viewport = rows * metric::MENU_LINE_H + (rows - 1);
    assert_eq!(viewport, metric::LIST_VIEWPORT_H, "{rows} rows plus dividers");

    let main_bottom = metric::LIST_CONTAINER_Y + viewport;
    let sub_bottom = metric::SUBMENU_CONTAINER_Y + viewport;
    let strip_top = i32::from(flipper_ui::PANEL_H) - metric::BUTTON_H;
    assert!(main_bottom <= strip_top);
    assert!(sub_bottom <= strip_top);
}

/// The HDMI desktop's files hold colours of their own, as sway, foot and fuzzel read
/// nothing else. Each is a Kali Dark token, except the terminal colours that have none.
#[test]
fn the_desktop_uses_kali_dark_tokens() {
    // foot's magenta and bright colours, the same as cz-term's.
    const TERMINAL: [&str; 8] =
        ["b666ff", "ff6874", "4ef29e", "ffdc58", "66acff", "d48eff", "6ce8ff", "ffffff"];
    let repo = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
    let is_hex = |s: &str| s.bytes().all(|b| b.is_ascii_hexdigit());
    let token = |rgb: &str| theme::ALL_COLORS.iter().any(|c| c.1[1..].eq_ignore_ascii_case(rgb));
    for (file, alpha) in [
        ("overlays/desktop/foot.ini", false),
        ("overlays/desktop/fuzzel.ini", true),
        ("overlays/desktop/sway-config", false),
    ] {
        let text = std::fs::read_to_string(format!("{repo}/{file}")).expect(file);
        let mut seen = 0;
        for line in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
            let words = line.split(|c: char| c.is_whitespace() || "\"'=,:()".contains(c));
            for word in words.map(|w| w.trim_start_matches('#')) {
                if word.len() != if alpha { 8 } else { 6 } || !is_hex(word) {
                    continue;
                }
                seen += 1;
                let rgb = &word[..6];
                let known =
                    token(rgb) || (file == "overlays/desktop/foot.ini" && TERMINAL.contains(&rgb));
                assert!(known, "{file}: {word} is not a Kali Dark token: {line}");
            }
        }
        assert!(seen >= 10, "{file}: only {seen} colours found");
    }
}

/// Nothing else in this file reads the active theme, which is the whole process's.
#[test]
fn surfaces_clear_to_the_active_theme() {
    use flipper_ui::theme_choice::{current, set_ephemeral, ThemeChoice};
    let was = current();
    for theme in ThemeChoice::ALL {
        set_ephemeral(theme);
        let p = theme.palette();
        let ground = Gray8::from_rgb(p.white.0, p.white.1, p.white.2);
        assert_eq!(Gray8::ground(), ground, "{theme:?}");
        assert_eq!(Gray8::ink(), Gray8::from_rgb(p.black.0, p.black.1, p.black.2), "{theme:?}");
        assert_eq!(flipper_ui::Surface::new(2, 1).pixels(), [ground; 2], "{theme:?}");
    }
    set_ephemeral(was);
}
