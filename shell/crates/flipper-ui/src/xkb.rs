//! The keyboard layout of external keyboards, as the system sets it.
//!
//! An external keyboard's keys are only positions; which character each one types
//! depends on the layout printed on it. That is `/etc/default/keyboard` (`XKBLAYOUT`
//! and friends, what `dpkg-reconfigure keyboard-configuration` and `localectl` write),
//! compiled with libxkbcommon. The library is loaded when first needed, not linked,
//! so a system without it falls back to US QWERTY rather than failing to start.
//!
//! The built-in keypad does not use this: its legends are US, and its `Sym` layer
//! has a keymap of its own.

use std::ffi::{c_char, CStr, CString};
use std::path::Path;

use xkbcommon_dl::{
    xkb_context, xkb_context_flags, xkb_key_direction, xkb_keymap, xkb_keymap_compile_flags,
    xkb_keymap_format, xkb_rule_names, xkb_state, xkb_state_component, XkbCommon,
};

/// Where Debian keeps the console and X keyboard layout.
pub const KEYBOARD_CONF: &str = "/etc/default/keyboard";

/// XKB rule names: what a keymap is compiled from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    pub model: String,
    pub layout: String,
    pub variant: String,
    pub options: String,
}

impl Default for Names {
    fn default() -> Self {
        Self {
            model: "pc105".into(),
            layout: "us".into(),
            variant: String::new(),
            options: String::new(),
        }
    }
}

impl Names {
    /// The system's layout, or US when it has none.
    pub fn system() -> Self {
        Self::read(Path::new(KEYBOARD_CONF))
    }

    pub fn read(path: &Path) -> Self {
        Self::parse(&std::fs::read_to_string(path).unwrap_or_default())
    }

    /// Read `XKBMODEL`, `XKBLAYOUT`, `XKBVARIANT` and `XKBOPTIONS` from the shell
    /// assignments of `/etc/default/keyboard`.
    pub fn parse(text: &str) -> Self {
        let mut names = Self::default();
        for line in text.lines() {
            let line = line.trim();
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim().trim_matches(|c| c == '"' || c == '\'').trim().to_string();
            match key.trim() {
                "XKBMODEL" if !value.is_empty() => names.model = value,
                "XKBLAYOUT" if !value.is_empty() => names.layout = value,
                "XKBVARIANT" => names.variant = value,
                "XKBOPTIONS" => names.options = value,
                _ => {}
            }
        }
        names
    }
}

/// A compiled keymap and the state of one keyboard typing on it.
pub struct Keymap {
    lib: &'static XkbCommon,
    ctx: *mut xkb_context,
    keymap: *mut xkb_keymap,
    state: *mut xkb_state,
    names: Names,
}

// The pointers are owned here and only ever used through `&mut self` or `&self`
// from one thread at a time; libxkbcommon objects carry no thread affinity.
unsafe impl Send for Keymap {}

impl Keymap {
    /// The system's layout.
    pub fn system() -> Option<Self> {
        Self::new(&Names::system())
    }

    /// Compile `names`, or `None` when libxkbcommon is missing or does not know them.
    pub fn new(names: &Names) -> Option<Self> {
        let lib = xkbcommon_dl::xkbcommon_option()?;
        let cstr = |s: &str| CString::new(s).ok();
        let (rules, model, layout, variant, options) = (
            cstr("evdev")?,
            cstr(&names.model)?,
            cstr(&names.layout)?,
            cstr(&names.variant)?,
            cstr(&names.options)?,
        );
        let rule_names = xkb_rule_names {
            rules: rules.as_ptr(),
            model: model.as_ptr(),
            layout: layout.as_ptr(),
            variant: variant.as_ptr(),
            options: options.as_ptr(),
        };
        unsafe {
            // Not from the environment: the file is the setting, and an XKB_DEFAULT_*
            // left in czctl's environment must not quietly win over it.
            let ctx = (lib.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_ENVIRONMENT_NAMES);
            if ctx.is_null() {
                return None;
            }
            let keymap = (lib.xkb_keymap_new_from_names)(
                ctx,
                &rule_names,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            );
            if keymap.is_null() {
                (lib.xkb_context_unref)(ctx);
                return None;
            }
            let state = (lib.xkb_state_new)(keymap);
            if state.is_null() {
                (lib.xkb_keymap_unref)(keymap);
                (lib.xkb_context_unref)(ctx);
                return None;
            }
            Some(Self { lib, ctx, keymap, state, names: names.clone() })
        }
    }

    pub fn names(&self) -> &Names {
        &self.names
    }

    /// The keymap as XKB text, to hand to a Wayland virtual keyboard.
    pub fn text(&self) -> Option<String> {
        unsafe {
            let p = (self.lib.xkb_keymap_get_as_string)(
                self.keymap,
                xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1,
            );
            if p.is_null() {
                return None;
            }
            let text = CStr::from_ptr(p).to_string_lossy().into_owned();
            libc::free(p as *mut libc::c_void);
            Some(text)
        }
    }

    /// Feed a press or release of evdev key `code`. Autorepeats are not fed: they
    /// change nothing.
    pub fn update(&mut self, code: u16, down: bool) {
        let dir = if down {
            xkb_key_direction::XKB_KEY_DOWN
        } else {
            xkb_key_direction::XKB_KEY_UP
        };
        unsafe {
            (self.lib.xkb_state_update_key)(self.state, u32::from(code) + 8, dir);
        }
    }

    /// Forget every held key and lock, as after the keyboard has gone away.
    pub fn reset(&mut self) {
        unsafe {
            let fresh = (self.lib.xkb_state_new)(self.keymap);
            if !fresh.is_null() {
                (self.lib.xkb_state_unref)(self.state);
                self.state = fresh;
            }
        }
    }

    /// What evdev key `code` types now, given the modifiers held and locked. Control
    /// characters come out as they are (`Ctrl+K` is `'\u{b}'`); keys that type nothing,
    /// and dead keys, are `None`.
    pub fn char_for(&self, code: u16) -> Option<char> {
        let mut buf = [0 as c_char; 8];
        let n = unsafe {
            (self.lib.xkb_state_key_get_utf8)(
                self.state,
                u32::from(code) + 8,
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        if n <= 0 || n as usize >= buf.len() {
            return None;
        }
        let bytes: Vec<u8> = buf[..n as usize].iter().map(|&b| b as u8).collect();
        let s = std::str::from_utf8(&bytes).ok()?;
        let mut chars = s.chars();
        let ch = chars.next()?;
        chars.next().is_none().then_some(ch)
    }

    /// `(depressed, latched, locked, group)`: what `wl_keyboard.modifiers` carries.
    pub fn modifiers(&self) -> (u32, u32, u32, u32) {
        unsafe {
            let m = |c| (self.lib.xkb_state_serialize_mods)(self.state, c);
            (
                m(xkb_state_component::XKB_STATE_MODS_DEPRESSED),
                m(xkb_state_component::XKB_STATE_MODS_LATCHED),
                m(xkb_state_component::XKB_STATE_MODS_LOCKED),
                (self.lib.xkb_state_serialize_layout)(
                    self.state,
                    xkb_state_component::XKB_STATE_LAYOUT_EFFECTIVE,
                ),
            )
        }
    }

    /// Whether Control is held.
    pub fn ctrl(&self) -> bool {
        self.mod_active(b"Control\0")
    }

    /// Whether Alt is held. AltGr is not Alt: it picks a level, as Shift does.
    pub fn alt(&self) -> bool {
        self.mod_active(b"Mod1\0")
    }

    fn mod_active(&self, name: &[u8]) -> bool {
        unsafe {
            (self.lib.xkb_state_mod_name_is_active)(
                self.state,
                name.as_ptr().cast(),
                xkb_state_component::XKB_STATE_MODS_EFFECTIVE,
            ) > 0
        }
    }
}

impl Drop for Keymap {
    fn drop(&mut self) {
        unsafe {
            (self.lib.xkb_state_unref)(self.state);
            (self.lib.xkb_keymap_unref)(self.keymap);
            (self.lib.xkb_context_unref)(self.ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_LEFTSHIFT: u16 = 42;
    const KEY_RIGHTALT: u16 = 100;
    const KEY_LEFTCTRL: u16 = 29;
    const KEY_2: u16 = 3;
    const KEY_3: u16 = 4;
    const KEY_4: u16 = 5;
    const KEY_K: u16 = 37;
    const KEY_BACKSLASH: u16 = 43;
    const KEY_102ND: u16 = 86;
    const KEY_APOSTROPHE: u16 = 40;

    fn tap(map: &mut Keymap, code: u16) -> Option<char> {
        map.update(code, true);
        let ch = map.char_for(code);
        map.update(code, false);
        ch
    }

    fn shifted(map: &mut Keymap, code: u16) -> Option<char> {
        map.update(KEY_LEFTSHIFT, true);
        let ch = tap(map, code);
        map.update(KEY_LEFTSHIFT, false);
        ch
    }

    #[test]
    fn parses_debian_keyboard_file() {
        let names = Names::parse(
            "# KEYBOARD CONFIGURATION FILE\nXKBMODEL=\"pc105\"\nXKBLAYOUT=\"gb\"\nXKBVARIANT=\"\"\nXKBOPTIONS=\"compose:ralt\"\n\nBACKSPACE=\"guess\"\n",
        );
        assert_eq!(names.model, "pc105");
        assert_eq!(names.layout, "gb");
        assert_eq!(names.variant, "");
        assert_eq!(names.options, "compose:ralt");
        assert_eq!(Names::parse(""), Names::default());
    }

    #[test]
    fn uk_layout_types_uk_characters() {
        let Some(mut gb) = Keymap::new(&Names { layout: "gb".into(), ..Names::default() }) else {
            eprintln!("libxkbcommon or its data is missing: skipped");
            return;
        };
        assert_eq!(shifted(&mut gb, KEY_2), Some('"'));
        assert_eq!(shifted(&mut gb, KEY_3), Some('£'));
        assert_eq!(shifted(&mut gb, KEY_APOSTROPHE), Some('@'));
        assert_eq!(tap(&mut gb, KEY_BACKSLASH), Some('#'));
        assert_eq!(tap(&mut gb, KEY_102ND), Some('\\'));
        gb.update(KEY_RIGHTALT, true);
        assert!(!gb.alt(), "AltGr is a level, not Alt");
        assert_eq!(tap(&mut gb, KEY_4), Some('€'));
        gb.update(KEY_RIGHTALT, false);
        gb.update(KEY_LEFTCTRL, true);
        assert!(gb.ctrl());
        assert_eq!(tap(&mut gb, KEY_K), Some('\u{b}'));
        gb.update(KEY_LEFTCTRL, false);
        assert_eq!(gb.modifiers().0, 0);
        assert!(gb.text().is_some_and(|t| t.contains("xkb_keymap")));
    }

    #[test]
    fn us_layout_matches_the_builtin_table() {
        let Some(mut us) = Keymap::new(&Names::default()) else {
            eprintln!("libxkbcommon or its data is missing: skipped");
            return;
        };
        assert_eq!(shifted(&mut us, KEY_2), Some('@'));
        assert_eq!(shifted(&mut us, KEY_APOSTROPHE), Some('"'));
        assert_eq!(tap(&mut us, KEY_BACKSLASH), Some('\\'));
    }
}
