//! Keyboards: the CardputerZero keypad (TCA8418) and external USB or Bluetooth
//! keyboards, read from evdev, and the bytes each key sends to the program.

use std::ffi::{c_char, c_int, c_void, CString};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};

pub mod key {
    pub const ESC: u16 = 1;
    pub const N1: u16 = 2;
    pub const N2: u16 = 3;
    pub const N3: u16 = 4;
    pub const N4: u16 = 5;
    pub const N5: u16 = 6;
    pub const N6: u16 = 7;
    pub const N7: u16 = 8;
    pub const N8: u16 = 9;
    pub const N9: u16 = 10;
    pub const N0: u16 = 11;
    pub const MINUS: u16 = 12;
    pub const EQUAL: u16 = 13;
    pub const BACKSPACE: u16 = 14;
    pub const TAB: u16 = 15;
    pub const Q: u16 = 16;
    pub const W: u16 = 17;
    pub const E: u16 = 18;
    pub const R: u16 = 19;
    pub const T: u16 = 20;
    pub const Y: u16 = 21;
    pub const U: u16 = 22;
    pub const I: u16 = 23;
    pub const O: u16 = 24;
    pub const P: u16 = 25;
    pub const LEFTBRACE: u16 = 26;
    pub const RIGHTBRACE: u16 = 27;
    pub const ENTER: u16 = 28;
    pub const LEFTCTRL: u16 = 29;
    pub const A: u16 = 30;
    pub const S: u16 = 31;
    pub const D: u16 = 32;
    pub const F: u16 = 33;
    pub const G: u16 = 34;
    pub const H: u16 = 35;
    pub const J: u16 = 36;
    pub const K: u16 = 37;
    pub const L: u16 = 38;
    pub const SEMICOLON: u16 = 39;
    pub const APOSTROPHE: u16 = 40;
    pub const GRAVE: u16 = 41;
    pub const LEFTSHIFT: u16 = 42;
    pub const BACKSLASH: u16 = 43;
    pub const Z: u16 = 44;
    pub const X: u16 = 45;
    pub const C: u16 = 46;
    pub const V: u16 = 47;
    pub const B: u16 = 48;
    pub const N: u16 = 49;
    pub const M: u16 = 50;
    pub const COMMA: u16 = 51;
    pub const DOT: u16 = 52;
    pub const SLASH: u16 = 53;
    pub const RIGHTSHIFT: u16 = 54;
    pub const LEFTALT: u16 = 56;
    pub const SPACE: u16 = 57;
    pub const F1: u16 = 59;
    pub const F2: u16 = 60;
    pub const F3: u16 = 61;
    pub const F4: u16 = 62;
    pub const F5: u16 = 63;
    pub const F6: u16 = 64;
    pub const F7: u16 = 65;
    pub const F8: u16 = 66;
    pub const F9: u16 = 67;
    pub const F10: u16 = 68;
    pub const F11: u16 = 87;
    pub const F12: u16 = 88;
    pub const KPENTER: u16 = 96;
    pub const RIGHTCTRL: u16 = 97;
    pub const RIGHTALT: u16 = 100;
    pub const HOME: u16 = 102;
    pub const UP: u16 = 103;
    pub const PAGEUP: u16 = 104;
    pub const LEFT: u16 = 105;
    pub const RIGHT: u16 = 106;
    pub const END: u16 = 107;
    pub const DOWN: u16 = 108;
    pub const PAGEDOWN: u16 = 109;
    pub const INSERT: u16 = 110;
    pub const DELETE: u16 = 111;
    pub const HELP: u16 = 138;
    /// The keypad's `Fn`: `KEY_DVD` in its device tree.
    pub const CZ_FN: u16 = 389;
    pub const NEXTSONG: u16 = 163;
    pub const PLAYPAUSE: u16 = 164;
    pub const PREVIOUSSONG: u16 = 165;
    pub const BRIGHTNESSDOWN: u16 = 224;
    pub const BRIGHTNESSUP: u16 = 225;
    pub const MAX: usize = 0x2ff;
}

const EV_KEY: u16 = 1;
const EV_REP: u16 = 20;
const KEYPAD_PATH: &str = "/dev/input/by-path/platform-3f804000.i2c-event";
const KEYPAD_LINK: &str = "/dev/input/cardputer-zero-internal";
const KEYMAP_PATH: &str = "/usr/share/keymaps/tca8418_keypad_m5stack_keymap.map";
const INPUT_DIR: &str = "/dev/input";
const MAX_INPUTS: usize = 12;
pub const SYM_MAX: usize = 256; // one per keycode byte; not-a-panel-dimension

const fn ioc_read(nr: u32, size: usize) -> libc::c_ulong {
    ((2u32 << 30) | ((size as u32) << 16) | ((b'E' as u32) << 8) | nr) as libc::c_ulong
}

#[derive(Clone, Copy, Debug)]
pub struct KeyEvent {
    pub code: u16,
    /// 0 release, 1 press, 2 auto-repeat.
    pub value: i32,
}

pub struct InputDev {
    file: File,
    pub is_keypad: bool,
    pub kernel_repeats: bool,
    /// Unplugged. Its descriptor is ready for ever, so it must leave the poll set.
    gone: bool,
}

impl InputDev {
    fn new(file: File) -> InputDev {
        let (is_keypad, kernel_repeats) = (is_keypad(&file), has_ev(&file, EV_REP));
        InputDev { file, is_keypad, kernel_repeats, gone: false }
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    /// Key events waiting on this device.
    pub fn read_keys(&mut self) -> Vec<KeyEvent> {
        let mut out = Vec::new();
        let size = std::mem::size_of::<libc::input_event>();
        let mut buf = vec![0u8; size * 64];
        loop {
            match self.file.read(&mut buf) {
                Ok(n) if n >= size => {
                    for chunk in buf[..n - n % size].chunks_exact(size) {
                        // SAFETY: the chunk is exactly one input_event; read_unaligned
                        // copies it out of the byte buffer.
                        let ev: libc::input_event = unsafe {
                            std::ptr::read_unaligned(chunk.as_ptr() as *const libc::input_event)
                        };
                        if ev.type_ == EV_KEY {
                            out.push(KeyEvent { code: ev.code, value: ev.value });
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                // ENODEV, or the end of the file.
                _ => {
                    self.gone = true;
                    break;
                }
            }
        }
        out
    }
}

/// Every device with keys. Keyboards come and go while the terminal runs: a Bluetooth one
/// leaves each time it goes to sleep.
pub struct Inputs {
    pub devs: Vec<InputDev>,
    /// Says when a device node appears, or when udev opens one up to this user.
    watch: Option<File>,
}

impl Inputs {
    pub fn open() -> Inputs {
        // The watch comes first, so no device can slip in between.
        let mut inputs = Inputs { devs: Vec::new(), watch: watch_dir(INPUT_DIR) };
        inputs.scan();
        inputs
    }

    /// What to poll: one entry for each device in `devs`, then the watch.
    pub fn poll_fds(&self) -> Vec<libc::pollfd> {
        let fds = self.devs.iter().map(InputDev::fd).chain(self.watch.iter().map(File::as_raw_fd));
        fds.map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect()
    }

    /// The keys of device `di` after a poll. The device stays in its place until `settle`, so
    /// the numbers of the others hold for the whole pass.
    pub fn read(&mut self, di: usize, revents: libc::c_short) -> Vec<KeyEvent> {
        let dev = &mut self.devs[di];
        let keys = if revents & libc::POLLIN != 0 { dev.read_keys() } else { Vec::new() };
        dev.gone |= revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0;
        keys
    }

    /// Ends a pass: closes the devices that are gone and opens new ones. `watch` is what poll
    /// said about the watch. Returns the numbers that the closed ones had, the highest first.
    pub fn settle(&mut self, watch: libc::c_short) -> Vec<usize> {
        let gone: Vec<usize> = (0..self.devs.len()).rev().filter(|&i| self.devs[i].gone).collect();
        for &i in &gone {
            self.devs.remove(i);
        }
        if watch != 0 {
            let mut buf = [0u8; 4096];
            let end = self.watch.as_mut().map(|w| loop {
                match w.read(&mut buf) {
                    Ok(n) if n > 0 => {}
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => break e.kind(),
                    Ok(_) => break ErrorKind::UnexpectedEof,
                }
            });
            if end != Some(ErrorKind::WouldBlock) {
                self.watch = None;
            }
        }
        // Also after a loss: the device can be back already, with the number of the old one.
        if watch != 0 || !gone.is_empty() {
            self.scan();
        }
        gone
    }

    /// Opens the devices with keys that are not open yet, the keypad first.
    fn scan(&mut self) {
        let mut seen: Vec<u64> =
            self.devs.iter().filter_map(|d| d.file.metadata().ok()).map(|m| m.rdev()).collect();
        let nodes = std::fs::read_dir(INPUT_DIR).into_iter().flatten().flatten();
        let nodes = nodes.filter(|e| e.file_name().to_string_lossy().starts_with("event"));
        for path in std::iter::once(KEYPAD_PATH.into()).chain(nodes.map(|e| e.path())) {
            if self.devs.len() >= MAX_INPUTS {
                break;
            }
            let Some(f) = open_nb(&path) else { continue };
            let Ok(m) = f.metadata() else { continue };
            if seen.contains(&m.rdev()) || !has_ev(&f, EV_KEY) {
                continue;
            }
            seen.push(m.rdev());
            self.devs.push(InputDev::new(f));
        }
    }
}

fn watch_dir(dir: &str) -> Option<File> {
    let dir = std::ffi::CString::new(dir).ok()?;
    // SAFETY: a new descriptor that only this File owns, and a string that outlives the call.
    unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        let file = (fd >= 0).then(|| File::from_raw_fd(fd))?;
        let mask = libc::IN_CREATE | libc::IN_ATTRIB;
        (libc::inotify_add_watch(fd, dir.as_ptr(), mask) >= 0).then_some(file)
    }
}

fn open_nb(path: &std::path::Path) -> Option<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .ok()
}

fn has_ev(f: &File, kind: u16) -> bool {
    let mut bits: libc::c_ulong = 0;
    // SAFETY: EVIOCGBIT(0) fills at most size_of(c_ulong) bytes into `bits`.
    let rc = unsafe {
        libc::ioctl(
            f.as_raw_fd(),
            ioc_read(0x20, std::mem::size_of::<libc::c_ulong>()) as _,
            &mut bits,
        )
    };
    rc >= 0 && bits & (1 << kind) != 0
}

fn rdev_of(path: &str) -> Option<u64> {
    std::fs::metadata(path).ok().filter(|m| m.file_type().is_char_device()).map(|m| m.rdev())
}

fn is_keypad(f: &File) -> bool {
    let rdev = f.metadata().map(|m| m.rdev()).ok();
    if rdev.is_some() && (rdev == rdev_of(KEYPAD_PATH) || rdev == rdev_of(KEYPAD_LINK)) {
        return true;
    }
    let mut name = [0u8; 64];
    // SAFETY: EVIOCGNAME writes at most 64 bytes into `name`.
    let rc =
        unsafe { libc::ioctl(f.as_raw_fd(), ioc_read(0x06, name.len()) as _, name.as_mut_ptr()) };
    if rc < 0 {
        return false;
    }
    let name = String::from_utf8_lossy(&name).to_ascii_lowercase();
    name.contains("tca84")
}

/// Shift, Ctrl and Alt as held now on any device.
pub fn sync_modifiers(devs: &[InputDev]) -> (bool, bool, bool) {
    let (mut sh, mut ct, mut al) = (false, false, false);
    let word = std::mem::size_of::<libc::c_ulong>() * 8;
    for d in devs {
        let mut bits = vec![0 as libc::c_ulong; key::MAX / word + 1];
        let bytes = bits.len() * std::mem::size_of::<libc::c_ulong>();
        // SAFETY: EVIOCGKEY writes at most `bytes` bytes into `bits`.
        let rc = unsafe { libc::ioctl(d.fd(), ioc_read(0x18, bytes) as _, bits.as_mut_ptr()) };
        if rc < 0 {
            continue;
        }
        let held = |k: u16| bits[k as usize / word] >> (k as usize % word) & 1 != 0;
        sh |= held(key::LEFTSHIFT) || held(key::RIGHTSHIFT);
        ct |= held(key::LEFTCTRL) || held(key::RIGHTCTRL);
        al |= held(key::LEFTALT) || held(key::RIGHTALT);
    }
    (sh, ct, al)
}

/// The keypad's Sym layer: built-in defaults, then the keymap file.
pub fn keypad_sym_map() -> [u8; SYM_MAX] {
    let mut m = [0u8; SYM_MAX];
    for (k, c) in [
        (26, b'!'),
        (27, b'@'),
        (39, b'#'),
        (40, b'$'),
        (41, b'%'),
        (43, b'^'),
        (51, b'&'),
        (52, b'*'),
        (53, b'('),
        (94, b')'),
        (55, b'~'),
        (69, b'`'),
        (70, b'_'),
        (71, b'-'),
        (72, b'+'),
        (73, b'='),
        (74, b'['),
        (75, b']'),
        (76, b'{'),
        (77, b'}'),
        (79, b';'),
        (80, b':'),
        (81, b'\''),
        (82, b'"'),
        (83, b'<'),
        (85, b'>'),
        (86, b'\\'),
        (89, b'|'),
        (90, b','),
        (91, b'.'),
        (92, b'/'),
        (93, b'?'),
    ] {
        m[k] = c;
    }
    if let Ok(text) = std::fs::read_to_string(KEYMAP_PATH) {
        apply_keymap(&mut m, &text);
    }
    m
}

fn apply_keymap(m: &mut [u8; SYM_MAX], text: &str) {
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim_start();
        let Some(rest) = line.strip_prefix("keycode") else { continue };
        // Like sscanf("keycode %u = %s"): spaces around '=' are optional.
        let rest = rest.replacen('=', " = ", 1);
        let mut parts = rest.split_whitespace();
        let (Some(kc), Some("="), Some(sym)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let Ok(kc) = kc.parse::<usize>() else { continue };
        if kc < SYM_MAX {
            if let Some(ch) = keysym_to_ascii(sym) {
                m[kc] = ch;
            }
        }
    }
}

fn keysym_to_ascii(name: &str) -> Option<u8> {
    if name.len() == 1 && (0x20..=0x7E).contains(&name.as_bytes()[0]) {
        return Some(name.as_bytes()[0]);
    }
    const TBL: [(&str, u8); 35] = [
        ("space", b' '),
        ("exclam", b'!'),
        ("quotedbl", b'"'),
        ("numbersign", b'#'),
        ("dollar", b'$'),
        ("percent", b'%'),
        ("ampersand", b'&'),
        ("apostrophe", b'\''),
        ("quoteright", b'\''),
        ("parenleft", b'('),
        ("parenright", b')'),
        ("asterisk", b'*'),
        ("plus", b'+'),
        ("comma", b','),
        ("minus", b'-'),
        ("period", b'.'),
        ("slash", b'/'),
        ("colon", b':'),
        ("semicolon", b';'),
        ("less", b'<'),
        ("equal", b'='),
        ("greater", b'>'),
        ("question", b'?'),
        ("at", b'@'),
        ("bracketleft", b'['),
        ("backslash", b'\\'),
        ("bracketright", b']'),
        ("asciicircum", b'^'),
        ("underscore", b'_'),
        ("grave", b'`'),
        ("quoteleft", b'`'),
        ("braceleft", b'{'),
        ("bar", b'|'),
        ("braceright", b'}'),
        ("asciitilde", b'~'),
    ];
    TBL.iter().find(|(n, _)| *n == name).map(|&(_, c)| c)
}

/// External keyboards type in the system layout (`/etc/default/keyboard`) through
/// libxkbcommon, loaded at run time: without it they type US QWERTY. The keypad keeps
/// its own US and Sym tables, which match its legends.
pub struct Xkb {
    state: *mut c_void,
    update_key: unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int,
    get_utf8: unsafe extern "C" fn(*mut c_void, u32, *mut c_char, usize) -> c_int,
}

#[repr(C)]
struct RuleNames {
    rules: *const c_char,
    model: *const c_char,
    layout: *const c_char,
    variant: *const c_char,
    options: *const c_char,
}

impl Xkb {
    pub fn load() -> Option<Xkb> {
        let (mut model, mut layout, mut variant, mut options) =
            ("pc105".to_string(), "us".to_string(), String::new(), String::new());
        if let Ok(text) = std::fs::read_to_string("/etc/default/keyboard") {
            let get = |key| cz_hub::conf::get(&text, key).map(str::to_string);
            model = get("XKBMODEL").filter(|v| !v.is_empty()).unwrap_or(model);
            layout = get("XKBLAYOUT").filter(|v| !v.is_empty()).unwrap_or(layout);
            variant = get("XKBVARIANT").unwrap_or(variant);
            options = get("XKBOPTIONS").unwrap_or(options);
        }
        let c = |s: &str| CString::new(s).ok();
        let (rules, model, layout, variant, options) =
            (c("evdev")?, c(&model)?, c(&layout)?, c(&variant)?, c(&options)?);
        // SAFETY: the library is opened once and never closed; each symbol is cast to
        // its documented xkbcommon signature. The rule name strings outlive the call.
        unsafe {
            let lib =
                libc::dlopen(c"libxkbcommon.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            let sym = |name: &std::ffi::CStr| {
                let p = libc::dlsym(lib, name.as_ptr());
                (!p.is_null()).then_some(p)
            };
            let context_new: unsafe extern "C" fn(c_int) -> *mut c_void =
                std::mem::transmute(sym(c"xkb_context_new")?);
            let keymap_new: unsafe extern "C" fn(
                *mut c_void,
                *const RuleNames,
                c_int,
            ) -> *mut c_void = std::mem::transmute(sym(c"xkb_keymap_new_from_names")?);
            let state_new: unsafe extern "C" fn(*mut c_void) -> *mut c_void =
                std::mem::transmute(sym(c"xkb_state_new")?);
            let update_key = std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int,
            >(sym(c"xkb_state_update_key")?);
            let get_utf8 = std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(*mut c_void, u32, *mut c_char, usize) -> c_int,
            >(sym(c"xkb_state_key_get_utf8")?);
            // XKB_CONTEXT_NO_ENVIRONMENT_NAMES: the file is the setting.
            let ctx = context_new(1 << 1);
            if ctx.is_null() {
                return None;
            }
            let names = RuleNames {
                rules: rules.as_ptr(),
                model: model.as_ptr(),
                layout: layout.as_ptr(),
                variant: variant.as_ptr(),
                options: options.as_ptr(),
            };
            let keymap = keymap_new(ctx, &names, 0);
            if keymap.is_null() {
                return None;
            }
            let state = state_new(keymap);
            (!state.is_null()).then_some(Xkb { state, update_key, get_utf8 })
        }
    }

    /// A press (true) or release of an external keyboard's key.
    pub fn update(&self, code: u16, down: bool) {
        // SAFETY: state is a live xkb_state; evdev codes are xkb codes minus 8.
        unsafe {
            (self.update_key)(self.state, code as u32 + 8, if down { 1 } else { 0 });
        }
    }

    /// Lets go of every modifier key, for a keyboard that went away with one down.
    pub fn release_modifiers(&self) {
        use key::*;
        const META: [u16; 2] = [125, 126];
        for code in
            [LEFTSHIFT, RIGHTSHIFT, LEFTCTRL, RIGHTCTRL, LEFTALT, RIGHTALT].iter().chain(&META)
        {
            self.update(*code, false);
        }
    }

    /// The text the key types now, with Ctrl applied; empty for dead keys.
    pub fn utf8(&self, code: u16) -> Vec<u8> {
        let mut buf = [0u8; 8];
        // SAFETY: the call writes at most buf.len() bytes, NUL included.
        let n = unsafe {
            (self.get_utf8)(self.state, code as u32 + 8, buf.as_mut_ptr() as *mut c_char, buf.len())
        };
        if n > 0 && (n as usize) < buf.len() {
            buf[..n as usize].to_vec()
        } else {
            Vec::new()
        }
    }
}

/// While the HDMI desktop has the external keyboards, czctl leaves this flag.
pub fn ext_keyboards_on_desktop() -> bool {
    let p = match std::env::var("XDG_RUNTIME_DIR") {
        Ok(rt) if !rt.is_empty() => format!("{rt}/czctl/external-keyboard-on-desktop"),
        _ => format!("/run/user/{}/czctl/external-keyboard-on-desktop", unsafe { libc::getuid() }),
    };
    std::path::Path::new(&p).exists()
}

/// The bezel soft key (0..4) a keypad key stands for: 4..8, F4..F8, and the keypad's
/// own codes for those keys. External keyboards have no soft keys.
pub fn softkey_slot(code: u16, is_keypad: bool) -> Option<usize> {
    if !is_keypad {
        return None;
    }
    match code {
        key::N4 | key::F4 | 40 => Some(0),
        key::N5 | key::F5 | 41 => Some(1),
        key::N6 | key::F6 | 43 => Some(2),
        key::N7 | key::F7 | 51 => Some(3),
        key::N8 | key::F8 | 52 => Some(4),
        _ => None,
    }
}

pub fn us_qwerty(code: u16, shift: bool) -> Option<u8> {
    use key::*;
    let (lo, hi) = match code {
        A => (b'a', b'A'),
        B => (b'b', b'B'),
        C => (b'c', b'C'),
        D => (b'd', b'D'),
        E => (b'e', b'E'),
        F => (b'f', b'F'),
        G => (b'g', b'G'),
        H => (b'h', b'H'),
        I => (b'i', b'I'),
        J => (b'j', b'J'),
        K => (b'k', b'K'),
        L => (b'l', b'L'),
        M => (b'm', b'M'),
        N => (b'n', b'N'),
        O => (b'o', b'O'),
        P => (b'p', b'P'),
        Q => (b'q', b'Q'),
        R => (b'r', b'R'),
        S => (b's', b'S'),
        T => (b't', b'T'),
        U => (b'u', b'U'),
        V => (b'v', b'V'),
        W => (b'w', b'W'),
        X => (b'x', b'X'),
        Y => (b'y', b'Y'),
        Z => (b'z', b'Z'),
        N1 => (b'1', b'!'),
        N2 => (b'2', b'@'),
        N3 => (b'3', b'#'),
        N4 => (b'4', b'$'),
        N5 => (b'5', b'%'),
        N6 => (b'6', b'^'),
        N7 => (b'7', b'&'),
        N8 => (b'8', b'*'),
        N9 => (b'9', b'('),
        N0 => (b'0', b')'),
        MINUS => (b'-', b'_'),
        EQUAL => (b'=', b'+'),
        LEFTBRACE => (b'[', b'{'),
        RIGHTBRACE => (b']', b'}'),
        BACKSLASH => (b'\\', b'|'),
        SEMICOLON => (b';', b':'),
        APOSTROPHE => (b'\'', b'"'),
        GRAVE => (b'`', b'~'),
        COMMA => (b',', b'<'),
        DOT => (b'.', b'>'),
        SLASH => (b'/', b'?'),
        SPACE => (b' ', b' '),
        _ => return None,
    };
    Some(if shift { hi } else { lo })
}

/// The ASCII a key types: the keypad's Sym table first, else US QWERTY.
pub fn ascii_of(code: u16, shift: bool, is_keypad: bool, sym: &[u8; SYM_MAX]) -> Option<u8> {
    if is_keypad {
        if let Some(&c) = sym.get(code as usize).filter(|&&c| c != 0) {
            return Some(c);
        }
    }
    us_qwerty(code, shift)
}

const REPEAT_DELAY: f64 = 0.5;
const REPEAT_PERIOD: f64 = 1.0 / 30.0;
/// A release can get lost, as when a Web KVM viewer drops off the network.
const REPEAT_LONGEST: f64 = 10.0;

/// The last key pressed, while it is held. `F` is where its presses go: when that
/// changes, the key stops, so a held Ctrl+D ends one session and not the next one too.
pub struct KeyRepeat<F> {
    held: Option<(usize, u16, F)>,
    next: f64,
    until: f64,
}

impl<F> Default for KeyRepeat<F> {
    fn default() -> Self {
        KeyRepeat { held: None, next: f64::INFINITY, until: f64::INFINITY }
    }
}

impl<F: PartialEq> KeyRepeat<F> {
    pub fn press(&mut self, dev: usize, code: u16, focus: F, by_kernel: bool, now: f64) {
        use key::*;
        let once = matches!(
            code,
            ESC | CZ_FN | LEFTSHIFT | RIGHTSHIFT | LEFTCTRL | RIGHTCTRL | LEFTALT | RIGHTALT
        );
        self.held = Some((dev, code, focus));
        self.next = if by_kernel || once { f64::INFINITY } else { now + REPEAT_DELAY };
        self.until = now + REPEAT_LONGEST;
    }

    pub fn release(&mut self, dev: usize, code: u16) {
        if self.held.as_ref().is_some_and(|h| (h.0, h.1) == (dev, code)) {
            self.stop();
        }
    }

    pub fn stop(&mut self) {
        *self = Self::default();
    }

    /// Device `dev` was closed. The ones after it move up by one.
    pub fn device_gone(&mut self, dev: usize) {
        match &mut self.held {
            Some(h) if h.0 == dev => self.stop(),
            Some(h) if h.0 > dev => h.0 -= 1,
            _ => {}
        }
    }

    /// Keeps repeating where the key itself has just led.
    pub fn follow(&mut self, focus: F) {
        if let Some(h) = &mut self.held {
            h.2 = focus;
        }
    }

    pub fn is_held_in(&self, dev: usize, code: u16, focus: F) -> bool {
        self.held == Some((dev, code, focus))
    }

    pub fn due(&mut self, now: f64, focus: F) -> Option<(usize, u16)> {
        if now < self.next {
            return None;
        }
        self.next = now + REPEAT_PERIOD;
        let at =
            self.held.as_ref().filter(|h| h.2 == focus && now < self.until).map(|h| (h.0, h.1));
        if at.is_none() {
            self.stop();
        }
        at
    }

    pub fn wait_ms(&self, now: f64, max: i32) -> i32 {
        ms_until(self.next, now, max)
    }
}

fn ms_until(at: f64, now: f64, max: i32) -> i32 {
    ((at - now) * 1000.0).ceil().clamp(0.0, f64::from(max)) as i32
}

/// A tap of Esc is the program's and a hold is the terminal's, so the program gets Esc
/// only when the key comes up.
#[derive(Default)]
pub struct EscKey {
    held_at: Option<f64>,
    tap: Vec<u8>,
}

impl EscKey {
    /// `hold` is how long a press has to be to leave the terminal, in seconds.
    pub fn press(&mut self, now: f64, hold: f64) {
        *self = EscKey { held_at: Some(now + hold), tap: Vec::new() };
    }

    pub fn set_tap(&mut self, bytes: Vec<u8>) {
        self.tap = bytes;
    }

    /// The key came up, or another key went down, which makes it a tap as well: the
    /// program has to get Esc before that key. Returns what to send.
    pub fn tapped(&mut self) -> Vec<u8> {
        std::mem::take(self).tap
    }

    pub fn cancel(&mut self) {
        *self = EscKey::default();
    }

    pub fn wait_ms(&self, now: f64, max: i32) -> i32 {
        ms_until(self.held_at.unwrap_or(f64::INFINITY), now, max)
    }

    /// True once per press.
    pub fn held(&mut self, now: f64) -> bool {
        let held = self.held_at.is_some_and(|t| now >= t);
        if held {
            self.cancel();
        }
        held
    }
}

pub struct Mods {
    pub fn_layer: bool,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// The bytes a key sends to the program, as xterm sends them.
pub fn key_bytes(
    code: u16,
    m: &Mods,
    app_cursor: bool,
    is_keypad: bool,
    sym: &[u8; SYM_MAX],
    xkb: Option<&Xkb>,
) -> Vec<u8> {
    use key::*;
    let xmod = 1 + m.shift as u8 + if m.alt { 2 } else { 0 } + if m.ctrl { 4 } else { 0 };
    let pfx = if app_cursor { 'O' } else { '[' };
    let csi_letter = |l: char| -> Vec<u8> {
        if xmod > 1 {
            format!("\x1b[1;{xmod}{l}").into_bytes()
        } else {
            format!("\x1b{pfx}{l}").into_bytes()
        }
    };
    let fixed = |l: char, plain: &str| -> Vec<u8> {
        if xmod > 1 {
            format!("\x1b[1;{xmod}{l}").into_bytes()
        } else {
            plain.as_bytes().to_vec()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if xmod > 1 {
            format!("\x1b[{n};{xmod}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        }
    };
    match code {
        ENTER | KPENTER => {
            if m.alt {
                b"\x1b\r".to_vec()
            } else {
                b"\r".to_vec()
            }
        }
        BACKSPACE => {
            if m.alt {
                b"\x1b\x7f".to_vec()
            } else if m.ctrl {
                vec![0x08]
            } else {
                vec![0x7F]
            }
        }
        TAB => {
            if m.shift {
                b"\x1b[Z".to_vec()
            } else {
                b"\t".to_vec()
            }
        }
        ESC => vec![0x1B],
        UP => csi_letter('A'),
        DOWN => csi_letter('B'),
        RIGHT => csi_letter('C'),
        LEFT => csi_letter('D'),
        HOME => fixed('H', "\x1b[H"),
        END => fixed('F', "\x1b[F"),
        INSERT => tilde(2),
        DELETE => tilde(3),
        PAGEUP => tilde(5),
        PAGEDOWN => tilde(6),
        F1 => fixed('P', "\x1bOP"),
        F2 => fixed('Q', "\x1bOQ"),
        F3 => fixed('R', "\x1bOR"),
        F4 => fixed('S', "\x1bOS"),
        F5 => tilde(15),
        F6 => tilde(17),
        F7 => tilde(18),
        F8 => tilde(19),
        F9 => tilde(20),
        F10 => tilde(21),
        F11 => tilde(23),
        F12 => tilde(24),
        _ => {
            if !is_keypad {
                if let Some(x) = xkb {
                    let u = x.utf8(code);
                    // Ctrl is already applied by xkb; Alt is ESC first, as below.
                    // With a layout loaded, a key that types nothing (a dead key) sends
                    // nothing.
                    return if u.is_empty() {
                        Vec::new()
                    } else if m.alt {
                        [&[0x1B][..], &u].concat()
                    } else {
                        u
                    };
                }
            }
            let Some(mut ch) = ascii_of(code, m.shift, is_keypad, sym) else { return Vec::new() };
            if m.ctrl {
                ch = match ch {
                    b'a'..=b'z' => ch - b'a' + 1,
                    b'A'..=b'Z' => ch - b'A' + 1,
                    b' ' | b'@' => 0,
                    b'[' => 27,
                    b'\\' => 28,
                    b']' => 29,
                    b'^' | b'~' => 30,
                    b'_' | b'/' => 31,
                    b'?' => 127,
                    _ => ch,
                };
            }
            if m.alt {
                vec![0x1B, ch]
            } else {
                vec![ch]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    /// A device whose events come from the other end of a socket.
    fn plugged() -> (InputDev, UnixStream) {
        let (here, there) = UnixStream::pair().unwrap();
        here.set_nonblocking(true).unwrap();
        (InputDev::new(File::from(std::os::fd::OwnedFd::from(here))), there)
    }

    fn send(to: &mut UnixStream, code: u16) {
        // SAFETY: all-zero bytes are a valid input_event, and it is read as plain bytes.
        let bytes = unsafe {
            let mut ev: libc::input_event = std::mem::zeroed();
            (ev.type_, ev.code, ev.value) = (EV_KEY, code, 1);
            let p = &ev as *const libc::input_event as *const u8;
            std::slice::from_raw_parts(p, std::mem::size_of_val(&ev)).to_vec()
        };
        to.write_all(&bytes).unwrap();
    }

    /// Closing the socket is not enough: a program that another test starts at that moment
    /// holds a copy of it until its exec.
    fn unplug(end: UnixStream) {
        end.shutdown(std::net::Shutdown::Both).unwrap();
    }

    /// One pass of the main loop: how many descriptors woke it, the keys, and what it closed.
    fn pass(inputs: &mut Inputs) -> (i32, Vec<(usize, u16)>, Vec<usize>) {
        let mut fds = inputs.poll_fds();
        // SAFETY: fds is a valid array for the call.
        let woke = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 30) };
        let mut keys = Vec::new();
        for (di, fd) in fds.iter().enumerate() {
            keys.extend(inputs.read(di, fd.revents).iter().map(|k| (di, k.code)));
        }
        (woke, keys, inputs.settle(0))
    }

    /// Linux keeps an unplugged device ready for ever (POLLHUP and POLLERR), so one that stays
    /// in the poll set makes the main loop spin.
    #[test]
    fn an_unplugged_device_leaves_the_poll_set_at_once() {
        let (devs, mut ends): (Vec<_>, Vec<_>) = (0..4).map(|_| plugged()).unzip();
        let mut inputs = Inputs { devs, watch: None };
        assert_eq!(pass(&mut inputs), (0, vec![], vec![]));
        // The first and the third go. The last key of the third still counts, and so do
        // the keys that come at the same time from the devices around it.
        for (i, code) in [(1, key::B), (2, key::C), (3, key::D)] {
            send(&mut ends[i], code);
        }
        unplug(ends.remove(2));
        unplug(ends.remove(0));
        let keys = vec![(1, key::B), (2, key::C), (3, key::D)];
        assert_eq!(pass(&mut inputs), (4, keys, vec![2, 0]));
        // No spin: nothing is ready, and poll waits its whole time.
        let start = std::time::Instant::now();
        assert_eq!(pass(&mut inputs), (0, vec![], vec![]));
        assert!(start.elapsed().as_millis() >= 25);
        send(&mut ends[1], key::E);
        assert_eq!(pass(&mut inputs), (1, vec![(1, key::E)], vec![]));
        ends.into_iter().for_each(unplug);
        assert_eq!(pass(&mut inputs).2, [1, 0]);
        assert!(inputs.poll_fds().is_empty());
    }

    #[test]
    fn a_device_is_gone_after_an_error_and_not_without_events() {
        for revents in [libc::POLLHUP, libc::POLLERR, libc::POLLNVAL, libc::POLLIN] {
            let (dev, _end) = plugged();
            let mut inputs = Inputs { devs: vec![dev], watch: None };
            inputs.read(0, revents);
            let gone = if revents == libc::POLLIN { vec![] } else { vec![0] };
            assert_eq!(inputs.settle(0), gone, "{revents}");
        }
        // A read that fails without EAGAIN, as ENODEV does.
        let mut dev = InputDev::new(File::open("/").unwrap());
        assert!(dev.read_keys().is_empty() && dev.gone);
    }

    /// A new device node wakes the main loop once, and so does udev when it opens it up.
    #[test]
    fn a_new_device_node_wakes_the_watch() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("cz-term-input-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut inputs = Inputs { devs: Vec::new(), watch: watch_dir(dir.to_str().unwrap()) };
        let mut woke = || {
            let mut fds = inputs.poll_fds();
            // SAFETY: fds is a valid array for the call.
            unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 0) };
            inputs.settle(fds[0].revents);
            fds[0].revents & libc::POLLIN != 0
        };
        assert!(!woke());
        std::fs::write(dir.join("event9"), "").unwrap();
        assert_eq!((woke(), woke()), (true, false));
        let mode = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(dir.join("event9"), mode).unwrap();
        assert_eq!((woke(), woke()), (true, false));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_held_key_stops_with_its_device() {
        for (gone, left) in [(0, Some((1, key::X))), (2, None), (3, Some((2, key::X)))] {
            let mut r = KeyRepeat::default();
            r.press(2, key::X, 'a', false, 1.0);
            r.device_gone(gone);
            assert_eq!(r.due(2.0, 'a'), left, "{gone}");
        }
    }

    fn mods(shift: bool, ctrl: bool, alt: bool) -> Mods {
        Mods { shift, ctrl, alt, fn_layer: false }
    }

    #[test]
    fn a_held_key_repeats_until_release() {
        let mut r = KeyRepeat::default();
        assert_eq!((r.due(0.0, 'a'), r.wait_ms(0.0, 40)), (None, 40));
        r.press(0, key::X, 'a', false, 1.0);
        assert_eq!((r.due(1.25, 'a'), r.wait_ms(1.25, 1000)), (None, 250));
        assert_eq!(r.due(1.5, 'a'), Some((0, key::X)));
        assert_eq!(r.due(1.51, 'a'), None);
        assert_eq!(r.due(3.0, 'a'), Some((0, key::X)));
        assert_eq!(r.due(3.01, 'a'), None);
        r.release(0, key::Z);
        assert!(r.due(4.0, 'a').is_some());
        r.release(0, key::X);
        assert_eq!(r.due(5.0, 'a'), None);
        r.press(0, key::X, 'a', false, 10.0);
        assert!(r.due(19.9, 'a').is_some());
        assert_eq!((r.due(20.0, 'a'), r.due(21.0, 'a')), (None, None));
    }

    #[test]
    fn a_held_key_stays_where_it_was_pressed() {
        let mut r = KeyRepeat::default();
        r.press(0, key::D, 'a', false, 1.0);
        assert!(r.is_held_in(0, key::D, 'a') && !r.is_held_in(0, key::D, 'b'));
        assert_eq!((r.due(2.0, 'b'), r.due(3.0, 'a')), (None, None));
        r.press(0, key::D, 'a', false, 4.0);
        r.follow('b');
        assert!(r.due(5.0, 'b').is_some());
        for (code, by_kernel) in [(key::D, true), (key::ESC, false), (key::LEFTSHIFT, false)] {
            r.press(0, code, 'a', by_kernel, 6.0);
            assert_eq!(r.due(9.0, 'a'), None);
        }
    }

    #[test]
    fn esc_is_a_tap_or_a_hold() {
        let mut e = EscKey::default();
        e.press(10.0, 2.8);
        e.set_tap(vec![27]);
        assert!(!e.held(12.7));
        assert_eq!(e.tapped(), [27]);
        assert!(!e.held(20.0) && e.tapped().is_empty());

        e.press(30.0, 1.0);
        e.set_tap(vec![27]);
        assert_eq!([30.0, 30.75, 31.5].map(|now| e.wait_ms(now, 400)), [400, 250, 0]);
        assert!(!e.held(30.9) && e.held(31.1) && !e.held(31.2));
        assert_eq!(e.wait_ms(31.2, 40), 40);
        assert!(e.tapped().is_empty());
    }

    #[test]
    fn keys_send_xterm_sequences() {
        let sym = [0u8; SYM_MAX];
        let k = |code, m: Mods, app| key_bytes(code, &m, app, false, &sym, None);
        assert_eq!(k(key::UP, mods(false, false, false), false), b"\x1b[A");
        assert_eq!(k(key::UP, mods(false, false, false), true), b"\x1bOA");
        assert_eq!(k(key::LEFT, mods(true, true, false), false), b"\x1b[1;6D");
        assert_eq!(k(key::F5, mods(false, false, false), false), b"\x1b[15~");
        assert_eq!(k(key::F1, mods(false, true, false), false), b"\x1b[1;5P");
        assert_eq!(k(key::PAGEUP, mods(false, false, true), false), b"\x1b[5;3~");
        assert_eq!(k(key::C, mods(false, true, false), false), [3]);
        assert_eq!(k(key::SLASH, mods(false, true, false), false), [31]);
        assert_eq!(k(key::X, mods(false, false, true), false), b"\x1bx");
        assert_eq!(k(key::BACKSPACE, mods(false, true, false), false), [8]);
        assert_eq!(k(key::TAB, mods(true, false, false), false), b"\x1b[Z");
    }

    #[test]
    fn keypad_sym_layer_and_keymap_file() {
        let mut m = keypad_sym_map();
        apply_keymap(
            &mut m,
            "keycode 26 = braceleft # comment\n  keycode 300 = a\nkeycode 7 = Z\n",
        );
        assert_eq!(m[26], b'{');
        assert_eq!(m[7], b'Z');
        assert_eq!(ascii_of(26, false, true, &m), Some(b'{'));
        assert_eq!(ascii_of(26, false, false, &m), Some(b'['));
        let sym = [0u8; SYM_MAX];
        assert_eq!(key_bytes(40, &mods(false, false, false), false, true, &m, None), b"$");
        assert_eq!(key_bytes(key::A, &mods(true, false, false), false, true, &sym, None), b"A");
    }

    #[test]
    fn soft_keys_only_on_the_keypad() {
        assert_eq!(softkey_slot(key::N6, true), Some(2));
        assert_eq!(softkey_slot(51, true), Some(3));
        assert_eq!(softkey_slot(key::N6, false), None);
    }
}
