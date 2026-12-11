//! Virtual Linux `/dev/uinput` keyboard injector for `:8899` Web Remote control
//! of foreground `/dev/fb_lcd` apps (`cz-flipper-term`, `cz-kali-menu`, M5 LVGL apps,
//! `camera_app`, and Cap tools).
//!
//! Opened once at `flipctl` startup as `"flipctl-remote-kbd"` so `/dev/input/event*`
//! already exists before any child `/dev/fb_lcd` process scans `/dev/input`, while
//! `EvdevSource::find_devices()` skips `"flipctl-remote"` to avoid feedback loops.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

use crate::FlipperKey;

pub const UINPUT_DEVICE_NAME: &str = "flipctl-remote-kbd";
pub const DESKTOP_HID_DEVICE_NAME: &str = "czctl-desktop-hid";

const O_NONBLOCK_OCT: i32 = 0o4000;
const BUS_VIRTUAL: u16 = 0x06;
const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const SYN_REPORT: u16 = 0x00;
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_WHEEL: u16 = 0x08;
const MAX_KEYCODE: u16 = 248;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
const KEY_LEFTSHIFT: u16 = 42;

// Standard Linux <linux/uinput.h> ioctls:
//   UI_DEV_CREATE  = _IO('U', 1)
//   UI_DEV_DESTROY = _IO('U', 2)
//   UI_DEV_SETUP   = _IOW('U', 3, struct uinput_setup)  (sizeof == 92 == 0x5c)
//   UI_SET_EVBIT   = _IOW('U', 100, int)
//   UI_SET_KEYBIT  = _IOW('U', 101, int)
//   UI_SET_RELBIT  = _IOW('U', 102, int)
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

const _: () = assert!(std::mem::size_of::<UinputSetup>() == 92);

#[repr(C)]
struct RawInputEvent {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
    kind: u16,
    code: u16,
    value: i32,
}

pub struct UinputInjector {
    file: File,
    held: Vec<u16>,
}

impl UinputInjector {
    pub fn open() -> std::io::Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(O_NONBLOCK_OCT)
            .open("/dev/uinput")?;
        let fd = file.as_raw_fd();

        unsafe {
            if libc::ioctl(fd, UI_SET_EVBIT as _, libc::c_int::from(EV_KEY)) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(fd, UI_SET_EVBIT as _, libc::c_int::from(EV_SYN)) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            for kc in 1..=MAX_KEYCODE {
                let _ = libc::ioctl(fd, UI_SET_KEYBIT as _, libc::c_int::from(kc));
            }

            let mut setup = UinputSetup {
                id: InputId {
                    bustype: BUS_VIRTUAL,
                    vendor: 0x1d6b,
                    product: 0x0104,
                    version: 1,
                },
                name: [0u8; 80],
                ff_effects_max: 0,
            };
            let bytes = UINPUT_DEVICE_NAME.as_bytes();
            let copy_len = bytes.len().min(setup.name.len() - 1);
            setup.name[..copy_len].copy_from_slice(&bytes[..copy_len]);

            if libc::ioctl(fd, UI_DEV_SETUP as _, &setup as *const UinputSetup) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(fd, UI_DEV_CREATE as _) < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }

        Ok(Self {
            file,
            held: Vec::with_capacity(8),
        })
    }

    fn write_event(&mut self, kind: u16, code: u16, value: i32) {
        let ev = RawInputEvent {
            tv_sec: 0,
            tv_usec: 0,
            kind,
            code,
            value,
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&ev as *const RawInputEvent).cast::<u8>(),
                std::mem::size_of::<RawInputEvent>(),
            )
        };
        let _ = self.file.write_all(bytes);
    }

    /// Inject a raw Linux evdev keycode (`1..=248`) press or release.
    pub fn send_code(&mut self, code: u16, down: bool) {
        if code == 0 || code > MAX_KEYCODE {
            return;
        }
        if down {
            if self.held.contains(&code) {
                return;
            }
            self.held.push(code);
            self.write_event(EV_KEY, code, 1);
            self.write_event(EV_SYN, SYN_REPORT, 0);
        } else if let Some(pos) = self.held.iter().position(|&k| k == code) {
            self.held.swap_remove(pos);
            self.write_event(EV_KEY, code, 0);
            self.write_event(EV_SYN, SYN_REPORT, 0);
        }
    }

    /// Inject a semantic `FlipperKey` mapped to CardputerZero's physical keycodes.
    pub fn send_flipper_key(&mut self, key: FlipperKey, down: bool) {
        self.send_code(fb_evdev_for_flipper(key), down);
    }

    /// Release any keys still held (called when a foreground `/dev/fb_lcd` app exits).
    pub fn release_all(&mut self) {
        let codes: Vec<u16> = self.held.drain(..).collect();
        if codes.is_empty() {
            return;
        }
        for code in codes {
            self.write_event(EV_KEY, code, 0);
        }
        self.write_event(EV_SYN, SYN_REPORT, 0);
    }
}

impl Drop for UinputInjector {
    fn drop(&mut self) {
        self.release_all();
        unsafe {
            let _ = libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY as _);
        }
    }
}

/// Map `FlipperKey` buttons to CardputerZero physical evdev keycodes (`4..8`, arrows,
/// `Enter`, `Esc`, `Tab`, `Grave`) so `/dev/fb_lcd` apps (`cz-flipper-term`, M5 LVGL apps,
/// `whiptail` menus) respond identically to physical button presses.
pub const fn fb_evdev_for_flipper(key: FlipperKey) -> u16 {
    use crate::key::code;
    match key {
        FlipperKey::Up => code::KEY_UP,
        FlipperKey::Down => code::KEY_DOWN,
        FlipperKey::Left => code::KEY_LEFT,
        FlipperKey::Right => code::KEY_RIGHT,
        FlipperKey::Ok => code::KEY_ENTER,
        FlipperKey::Back => code::KEY_ESC,
        FlipperKey::AppSwitch => code::KEY_TAB,
        FlipperKey::Ptt => code::KEY_GRAVE,
        FlipperKey::Escape => code::KEY_4,
        FlipperKey::View => code::KEY_5,
        FlipperKey::Power => code::KEY_6,
        FlipperKey::Edit => code::KEY_7,
        FlipperKey::Run => code::KEY_8,
    }
}

/// Map an ASCII punctuation character from `TCA8418`'s hardware `Sym` layer onto
/// standard US QWERTY `(evdev_keycode, needs_shift)` so Wayland/XKB clients receive
/// the exact symbol (including chords like `Opt + /` -> `Mod1 + slash`).
pub const fn ascii_to_us_qwerty(ch: u8) -> Option<(u16, bool)> {
    Some(match ch {
        b'!' => (2, true),
        b'@' => (3, true),
        b'#' => (4, true),
        b'$' => (5, true),
        b'%' => (6, true),
        b'^' => (7, true),
        b'&' => (8, true),
        b'*' => (9, true),
        b'(' => (10, true),
        b')' => (11, true),
        b'-' => (12, false),
        b'_' => (12, true),
        b'=' => (13, false),
        b'+' => (13, true),
        b'[' => (26, false),
        b'{' => (26, true),
        b']' => (27, false),
        b'}' => (27, true),
        b';' => (39, false),
        b':' => (39, true),
        b'\'' => (40, false),
        b'"' => (40, true),
        b'`' => (41, false),
        b'~' => (41, true),
        b'\\' => (43, false),
        b'|' => (43, true),
        b',' => (51, false),
        b'<' => (51, true),
        b'.' => (52, false),
        b'>' => (52, true),
        b'/' => (53, false),
        b'?' => (53, true),
        b' ' => (57, false),
        _ => return None,
    })
}

/// Virtual `/dev/uinput` combo keyboard + relative mouse + scroll wheel on `seat0`
/// (`"czctl-desktop-hid"`), letting CardputerZero's 46-key matrix and D-pad drive the
/// Sway Wayland desktop (both native Wayland & Xwayland windows) with zero extra daemons.
pub struct DesktopHidInjector {
    file: File,
    held: Vec<u16>,
    active_sym: Vec<(u16, u16, bool)>,
}

impl DesktopHidInjector {
    pub fn open() -> std::io::Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(O_NONBLOCK_OCT)
            .open("/dev/uinput")?;
        let fd = file.as_raw_fd();

        unsafe {
            for ev in [EV_SYN, EV_KEY, EV_REL] {
                if libc::ioctl(fd, UI_SET_EVBIT as _, libc::c_int::from(ev)) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            for kc in 1..=MAX_KEYCODE {
                let _ = libc::ioctl(fd, UI_SET_KEYBIT as _, libc::c_int::from(kc));
            }
            for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
                let _ = libc::ioctl(fd, UI_SET_KEYBIT as _, libc::c_int::from(btn));
            }
            for rel in [REL_X, REL_Y, REL_WHEEL] {
                let _ = libc::ioctl(fd, UI_SET_RELBIT as _, libc::c_int::from(rel));
            }

            let mut setup = UinputSetup {
                id: InputId {
                    bustype: BUS_VIRTUAL,
                    vendor: 0x1d6b,
                    product: 0x0105,
                    version: 1,
                },
                name: [0u8; 80],
                ff_effects_max: 0,
            };
            let bytes = DESKTOP_HID_DEVICE_NAME.as_bytes();
            let copy_len = bytes.len().min(setup.name.len() - 1);
            setup.name[..copy_len].copy_from_slice(&bytes[..copy_len]);

            if libc::ioctl(fd, UI_DEV_SETUP as _, &setup as *const UinputSetup) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(fd, UI_DEV_CREATE as _) < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }

        Ok(Self {
            file,
            held: Vec::with_capacity(12),
            active_sym: Vec::with_capacity(4),
        })
    }

    fn write_event(&mut self, kind: u16, code: u16, value: i32) {
        let ev = RawInputEvent {
            tv_sec: 0,
            tv_usec: 0,
            kind,
            code,
            value,
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&ev as *const RawInputEvent).cast::<u8>(),
                std::mem::size_of::<RawInputEvent>(),
            )
        };
        let _ = self.file.write_all(bytes);
    }

    fn valid_code(code: u16) -> bool {
        (1..=MAX_KEYCODE).contains(&code)
            || matches!(code, BTN_LEFT | BTN_RIGHT | BTN_MIDDLE)
    }

    pub fn is_held(&self, code: u16) -> bool {
        self.held.contains(&code)
    }

    /// Inject a key or mouse button (`BTN_LEFT`/`BTN_RIGHT`/`BTN_MIDDLE`) press or release.
    pub fn send_code(&mut self, code: u16, down: bool) {
        if !Self::valid_code(code) {
            return;
        }
        if down {
            if self.held.contains(&code) {
                return;
            }
            self.held.push(code);
            self.write_event(EV_KEY, code, 1);
            self.write_event(EV_SYN, SYN_REPORT, 0);
        } else if let Some(pos) = self.held.iter().position(|&k| k == code) {
            self.held.swap_remove(pos);
            self.write_event(EV_KEY, code, 0);
            self.write_event(EV_SYN, SYN_REPORT, 0);
        }
    }

    /// Handle a `TCA8418` `Sym`-mapped key press/release by synthesizing US QWERTY
    /// `(target_code, shift)` cleanly while preserving outer modifiers like `Opt` (`Alt`).
    pub fn send_sym(&mut self, raw_code: u16, ascii: u8, down: bool, phys_shift: bool) {
        if down {
            let Some((target, needs_shift)) = ascii_to_us_qwerty(ascii) else {
                self.send_code(raw_code, true);
                return;
            };
            let added_shift = needs_shift && !phys_shift && !self.held.contains(&KEY_LEFTSHIFT);
            if added_shift {
                self.send_code(KEY_LEFTSHIFT, true);
            }
            self.send_code(target, true);
            self.active_sym.push((raw_code, target, added_shift));
        } else if let Some(pos) = self.active_sym.iter().position(|&(rc, _, _)| rc == raw_code) {
            let (_, target, added_shift) = self.active_sym.swap_remove(pos);
            self.send_code(target, false);
            if added_shift && !phys_shift {
                self.send_code(KEY_LEFTSHIFT, false);
            }
        } else {
            self.send_code(raw_code, false);
        }
    }

    /// Move the desktop mouse cursor by `(dx, dy)` pixels.
    pub fn move_rel(&mut self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        if dx != 0 {
            self.write_event(EV_REL, REL_X, dx);
        }
        if dy != 0 {
            self.write_event(EV_REL, REL_Y, dy);
        }
        self.write_event(EV_SYN, SYN_REPORT, 0);
    }

    /// Scroll the desktop mouse wheel (`+1` up, `-1` down).
    pub fn scroll(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        self.write_event(EV_REL, REL_WHEEL, delta);
        self.write_event(EV_SYN, SYN_REPORT, 0);
    }

    pub fn release_all(&mut self) {
        self.active_sym.clear();
        let codes: Vec<u16> = self.held.drain(..).collect();
        if codes.is_empty() {
            return;
        }
        for code in codes {
            self.write_event(EV_KEY, code, 0);
        }
        self.write_event(EV_SYN, SYN_REPORT, 0);
    }
}

impl Drop for DesktopHidInjector {
    fn drop(&mut self) {
        self.release_all();
        unsafe {
            let _ = libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY as _);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::code;

    #[test]
    fn maps_every_flipper_key_to_valid_cardputer_evdev() {
        for k in FlipperKey::ALL {
            let ev = fb_evdev_for_flipper(k);
            assert!((1..=MAX_KEYCODE).contains(&ev), "invalid keycode {ev} for {k:?}");
        }
        assert_eq!(fb_evdev_for_flipper(FlipperKey::Back), code::KEY_ESC);
        assert_eq!(fb_evdev_for_flipper(FlipperKey::Ok), code::KEY_ENTER);
        assert_eq!(fb_evdev_for_flipper(FlipperKey::Escape), code::KEY_4);
        assert_eq!(fb_evdev_for_flipper(FlipperKey::Run), code::KEY_8);
    }

    #[test]
    fn maps_all_32_tca8418_sym_characters_to_us_qwerty() {
        let syms = b"!@#$%^&*()~`_-+=[]{};:'\"<>\\|,./?";
        assert_eq!(syms.len(), 32);
        for &ch in syms {
            let mapped = ascii_to_us_qwerty(ch);
            assert!(mapped.is_some(), "missing US QWERTY mapping for {:?}", ch as char);
            let (kc, _) = mapped.unwrap();
            assert!((1..=MAX_KEYCODE).contains(&kc), "invalid keycode {kc} for {:?}", ch as char);
        }
        assert_eq!(ascii_to_us_qwerty(b'/'), Some((53, false)));
        assert_eq!(ascii_to_us_qwerty(b'?'), Some((53, true)));
        assert_eq!(ascii_to_us_qwerty(b'!'), Some((2, true)));
    }
}
