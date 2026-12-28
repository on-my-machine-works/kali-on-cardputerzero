//! Raw evdev input source for CardputerZero's TCA8418 46-key I2C matrix keyboard,
//! external USB/Bluetooth keyboards, and Flipper One button devices.
//!
//! Preserves full compatibility with CardputerZero interactions:
//!   - Discovers `/dev/input/cardputer-zero-internal` (`platform-3f804000.i2c-event`)
//!     and any attached USB/Bluetooth keyboards, deduplicating symlinks by inode
//!     while ignoring HDMI/audio/power-only dummy nodes.
//!   - Translates all 32 `TCA8418` `Sym` (`linux,keymap1`) keycodes and `/usr/share/keymaps/tca8418_keypad_m5stack_keymap.map`
//!     entries plus `Shift` + US QWERTY so physical typing works natively inside `TextInput`
//!     (e.g. Wi-Fi passphrases, profile renames, and app prompts).
//!   - Tracks physical `ESC` hold duration so holding `ESC` rescues any hung foreground app.

use std::cell::LazyCell;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::platform::{InputSource, Touch};
use crate::xdg::ConfigWatch;
use crate::{FlipperKey, KeyEvent};

const EVENT_SIZE: usize = 24;
const EV_KEY: u16 = 1;
/// The keypad's `Fn` (`KEY_DVD` in its device tree): down while the layer is on.
const KEY_CZ_FN: u16 = 389;
const TCA8418_KEYMAP_PATH: &str = "/usr/share/keymaps/tca8418_keypad_m5stack_keymap.map";
const SYM_MAX: usize = 256; // not-a-panel-dimension

const KEY_ESC: u16 = 1;
const KEY_BACKSPACE: u16 = 14;
const KEY_TAB: u16 = 15;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTSHIFT: u16 = 54;
const KEY_LEFTCTRL: u16 = 29;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_LEFTALT: u16 = 56;
const KEY_RIGHTALT: u16 = 100;
const KEY_BRIGHTNESSDOWN: u16 = 224;
const KEY_BRIGHTNESSUP: u16 = 225;
const KEY_MUTE: u16 = 113;
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;

/// Raw keyboard typing events used by `Screen::TextInput` and `raw_keyboard` apps so
/// all 46 physical keys (including `4`..`8`, `Backspace`, `Enter`, `Shift`, `Sym`, and
/// `Fn` navigation chords) operate directly without an on-screen virtual keyboard.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TypedEvent {
    Char(char),
    CtrlChar(char),
    Backspace,
    Delete,
    Enter,
    Esc,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    F4,
    F5,
    F6,
    F7,
    F8,
    /// Only after [`EvdevSource::type_tab`]: `Tab` is the switcher's key elsewhere.
    Tab {
        shift: bool,
    },
}

/// Raw physical key event used when forwarding CardputerZero's 46-key matrix into the
/// Sway Wayland desktop (`czctl-desktop-hid`).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct RawKeyEvent {
    pub code: u16,
    /// `0` = release, `1` = press, `2` = repeat.
    pub value: i32,
    /// Non-zero when `code` came from `TCA8418`'s hardware `Sym` layer (`keymap1`).
    pub sym_ascii: Option<u8>,
}

/// The last key pressed on a device that does not repeat held keys itself, as the
/// keypad and a browser do not. `K` is what it takes to press the key again.
pub struct KeyRepeat<K> {
    held: Option<Held<K>>,
}

struct Held<K> {
    key: K,
    code: u16,
    /// The key went to a text field. One that was a button does not start typing in
    /// the field it has just opened.
    typing: bool,
    next: Instant,
    until: Instant,
}

impl<K> Default for KeyRepeat<K> {
    fn default() -> Self {
        KeyRepeat { held: None }
    }
}

impl<K: Copy> KeyRepeat<K> {
    const DELAY: Duration = Duration::from_millis(500);
    const TYPING: Duration = Duration::from_millis(33);
    const MENU: Duration = Duration::from_millis(80);
    const LEVEL: Duration = Duration::from_millis(150);
    /// A key pressed in a bag must not keep the screen on and the device unlocked.
    const LONGEST: Duration = Duration::from_secs(10);

    pub fn edge(&mut self, code: u16, down: bool, key: K, typing: bool, now: Instant) {
        if down {
            let once = matches!(
                code,
                KEY_ESC
                    | KEY_TAB
                    | crate::key::code::KEY_ENTER
                    | crate::key::code::KEY_KPENTER
                    | KEY_MUTE
                    | KEY_CZ_FN
                    | KEY_LEFTSHIFT
                    | KEY_RIGHTSHIFT
                    | KEY_LEFTCTRL
                    | KEY_RIGHTCTRL
                    | KEY_LEFTALT
                    | KEY_RIGHTALT
            );
            let (next, until) = (now + Self::DELAY, now + Self::LONGEST);
            self.held = (!once).then_some(Held { key, code, typing, next, until });
        } else if self.held.as_ref().is_some_and(|h| h.code == code) {
            self.stop();
        }
    }

    pub fn stop(&mut self) {
        self.held = None;
    }

    pub fn armed(&self) -> bool {
        self.held.is_some()
    }

    pub fn not_typing(&mut self) {
        if let Some(h) = &mut self.held {
            h.typing = false;
        }
    }

    /// The key, and whether it types.
    pub fn due(&mut self, now: Instant) -> Option<(K, bool)> {
        let h = self.held.as_mut().filter(|h| now >= h.next)?;
        if now >= h.until {
            self.held = None;
            return None;
        }
        h.next = now
            + match h.code {
                KEY_BRIGHTNESSDOWN | KEY_BRIGHTNESSUP | KEY_VOLUMEDOWN | KEY_VOLUMEUP => {
                    Self::LEVEL
                }
                _ if h.typing => Self::TYPING,
                _ => Self::MENU,
            };
        Some((h.key, h.typing))
    }

    fn wait(&self, now: Instant) -> Option<Duration> {
        self.held.as_ref().map(|h| h.next.saturating_duration_since(now))
    }
}

#[derive(Copy, Clone)]
struct DevKey {
    code: u16,
    is_tca8418: bool,
    external: bool,
}

struct DevEntry {
    file: File,
    /// The device and inode of its node.
    node: (u64, u64),
    kernel_repeats: bool,
    is_tca8418: bool,
    /// A keyboard of its own (USB, Bluetooth), not the keypad or Flipper buttons.
    external: bool,
}

/// Track Alt separately from typing and navigation so even a tap between
/// frames is observed, without consuming the other key in a shortcut.
#[derive(Default)]
pub struct KeyState {
    held: Vec<u16>,
    // The local clock drives the preview. Device or browser timestamps
    // measure the actual hold, even if both edges arrive in one frame.
    alt_since: Option<(Instant, Option<Duration>)>,
    peeked: bool,
    tapped: bool,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct AltGesture {
    pub tapped: bool,
    pub held: bool,
    pub waiting: bool,
}

impl KeyState {
    const HOLD: Duration = Duration::from_millis(300);

    pub fn edge(&mut self, code: u16, down: bool, now: Instant, source_time: Option<Duration>) {
        if down {
            if self.held.contains(&code) {
                return;
            }
            // Left Alt only. Right Alt selects characters on AltGr layouts.
            self.alt_since =
                (code == KEY_LEFTALT && self.held.is_empty()).then_some((now, source_time));
            self.peeked = false;
            self.held.push(code);
        } else {
            self.held.retain(|&c| c != code);
            if code == KEY_LEFTALT {
                if let Some((start, source_start)) = self.alt_since.take() {
                    let elapsed = match (source_start, source_time) {
                        (Some(a), Some(b)) => b.checked_sub(a),
                        _ => now.checked_duration_since(start),
                    };
                    // Once a preview has appeared, releasing it must always hide it.
                    self.tapped ^= !self.peeked && elapsed.is_some_and(|d| d < Self::HOLD);
                }
            }
        }
    }

    pub fn take_alt(&mut self, focused: bool, now: Instant) -> AltGesture {
        if !focused {
            self.cancel_alt();
        }
        let held = self.alt_since.is_some_and(|(start, _)| now.duration_since(start) >= Self::HOLD);
        self.peeked |= held;
        AltGesture {
            tapped: std::mem::take(&mut self.tapped),
            held,
            waiting: self.alt_since.is_some() && !held,
        }
    }

    fn cancel_alt(&mut self) {
        self.alt_since = None;
        self.tapped = false;
    }
}

/// Where the nodes and their descriptions are.
struct InputDirs {
    dev: PathBuf,
    sys: PathBuf,
}

pub struct EvdevSource {
    devices: Vec<DevEntry>,
    queue: VecDeque<KeyEvent>,
    typed: VecDeque<TypedEvent>,
    raw_keys: VecDeque<RawKeyEvent>,
    raw_mode: bool,
    sym_map: [u8; SYM_MAX],
    shift: bool,
    ctrl: bool,
    alt: bool,
    fn_layer: bool,
    esc_down_since: Option<Instant>,
    keys: KeyState,
    repeat: KeyRepeat<DevKey>,
    swallowed_codes: Vec<u16>,
    had_key_press: bool,
    /// `Alt+Tab` was pressed: the switcher's key in a terminal, which keeps `Tab`.
    alt_tab: bool,
    types_tab: bool,
    dirs: InputDirs,
    /// Says when a node appears, or when udev opens one up to this user.
    nodes: ConfigWatch,
    exclusive: bool,
    last_hotplug_check: Instant,
    buf: [u8; EVENT_SIZE * 32],
    ext: External,
}

/// External keyboards are keyboards, not the keypad: their keys type what the
/// system layout says, and only the keys an external keyboard has for the purpose
/// (arrows, `Enter`, `Esc`) move through the shell. Nothing on them is a softkey.
#[derive(Default)]
struct External {
    /// The system layout, or `None` to type US QWERTY.
    xkb: Option<crate::xkb::Keymap>,
    layout_mtime: Option<std::time::SystemTime>,
    layout_read: bool,
    shift: bool,
    ctrl: bool,
    alt: bool,
    /// Hand keys to the front app as they are (`poll_ext_key`) rather than as
    /// typing and buttons.
    passthrough: Option<ExtNav>,
    keys: VecDeque<RawKeyEvent>,
    /// Keys sent on as buttons while passing through, so their release follows.
    nav_down: Vec<u16>,
    /// The HDMI desktop has external keyboards: the shell ignores them.
    desktop_owns: bool,
    /// What the desktop's sway was last told, while it runs.
    desktop_told: Option<bool>,
    owner_checked: Option<Instant>,
}

/// Where the arrows, `Enter` and `Esc` of an external keyboard go while the front app
/// gets its other keys ([`EvdevSource::set_ext_passthrough`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtNav {
    /// Through the shell, as the keypad's: a portrait app gets its arrows turned, and
    /// `Esc` leaves an app that does not take Back.
    Buttons,
    /// To the app, which the keypad types into now. `Esc` ends that.
    Typed,
    /// To the app, which gets `Esc` typed too.
    TypedWithEsc,
}

impl ExtNav {
    fn is_button(self, key: FlipperKey) -> bool {
        match self {
            Self::Buttons => true,
            Self::Typed => key == FlipperKey::Back,
            Self::TypedWithEsc => false,
        }
    }
}

/// The desktop's own seat gets external keyboards from libinput. While it is on a
/// screen it keeps them; otherwise the shell has them, and the desktop is told to
/// leave them alone except for the keypad's bridge.
const DESKTOP_HID_IDENT: &str = "7531:261:czctl-desktop-hid";

/// Exists while the HDMI desktop owns external keyboards, so `/dev/fb_lcd` apps
/// that read them directly (`cz-term`) leave them alone too.
pub fn desktop_owns_flag() -> PathBuf {
    crate::xdg::runtime_dir().join("czctl/external-keyboard-on-desktop")
}

pub fn hdmi_connected() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name().to_str().is_some_and(|n| n.contains("-HDMI-A-"))
            && std::fs::read_to_string(e.path().join("status"))
                .is_ok_and(|s| s.trim() == "connected")
    })
}

/// The keys of an external keyboard that move through the shell.
fn external_nav(code: u16) -> Option<FlipperKey> {
    use crate::key::code;
    Some(match code {
        code::KEY_UP => FlipperKey::Up,
        code::KEY_DOWN => FlipperKey::Down,
        code::KEY_LEFT => FlipperKey::Left,
        code::KEY_RIGHT => FlipperKey::Right,
        code::KEY_PAGEUP => FlipperKey::PageUp,
        code::KEY_PAGEDOWN => FlipperKey::PageDown,
        code::KEY_HOME => FlipperKey::Home,
        code::KEY_END => FlipperKey::End,
        code::KEY_ENTER | code::KEY_KPENTER => FlipperKey::Ok,
        code::KEY_ESC => FlipperKey::Back,
        _ => return None,
    })
}

impl EvdevSource {
    pub fn open() -> std::io::Result<Self> {
        Self::open_in(InputDirs { dev: "/dev/input".into(), sys: "/sys/class/input".into() })
    }

    fn open_in(dirs: InputDirs) -> std::io::Result<Self> {
        let mut source = Self {
            devices: Vec::new(),
            queue: VecDeque::new(),
            typed: VecDeque::new(),
            raw_keys: VecDeque::new(),
            raw_mode: false,
            sym_map: load_tca8418_sym_map(Path::new(TCA8418_KEYMAP_PATH)),
            shift: false,
            ctrl: false,
            alt: false,
            fn_layer: false,
            esc_down_since: None,
            keys: KeyState::default(),
            repeat: KeyRepeat::default(),
            swallowed_codes: Vec::new(),
            had_key_press: false,
            alt_tab: false,
            types_tab: false,
            // Before the search, so no device can slip in between.
            nodes: ConfigWatch::watch_dirs(std::slice::from_ref(&dirs.dev)),
            dirs,
            exclusive: false,
            last_hotplug_check: Instant::now(),
            buf: [0; EVENT_SIZE * 32],
            ext: External::default(),
        };
        let candidates = Self::find_devices(&source.dirs)?;
        if candidates.is_empty() {
            return Err(std::io::Error::other(
                "no CardputerZero keypad or keyboard input devices found",
            ));
        }
        source.attach(candidates);
        if source.devices.is_empty() {
            return Err(std::io::Error::other(
                "found keyboard input devices but could not open any of them",
            ));
        }
        Ok(source)
    }

    /// Open the devices that are not open yet.
    ///
    /// Deliberately without EVIOCGRAB: `72-seat-cardputer-czctl.rules` already isolates
    /// TCA8418 from tty1/Sway, and shared non-exclusive reads let `czctl` watch `Hold Esc`
    /// rescue while `raw_keyboard` / `/dev/fb_lcd` child apps read the 46-key keypad directly.
    fn attach(&mut self, candidates: Vec<(PathBuf, bool, bool)>) {
        for (path, is_tca8418, external) in candidates {
            let Ok(file) =
                OpenOptions::new().read(true).custom_flags(libc_o_nonblock()).open(&path)
            else {
                continue;
            };
            let Ok(meta) = file.metadata() else {
                continue;
            };
            // Not the device number: a keyboard that is plugged in again can get the number
            // of the old one before that one is closed here. Its node is always a new one.
            let node = (meta.dev(), meta.ino());
            if self.devices.iter().any(|d| d.node == node) {
                continue;
            }
            let kernel_repeats = has_repeat(&file);
            self.devices.push(DevEntry { file, node, kernel_repeats, is_tca8418, external });
        }
    }

    /// Compile the system layout again if `/etc/default/keyboard` has changed.
    fn refresh_layout(&mut self) {
        let mtime = std::fs::metadata(crate::xkb::KEYBOARD_CONF).and_then(|m| m.modified()).ok();
        if self.ext.layout_read && mtime == self.ext.layout_mtime {
            return;
        }
        self.ext.layout_read = true;
        self.ext.layout_mtime = mtime;
        self.ext.xkb = crate::xkb::Keymap::system();
        match &self.ext.xkb {
            Some(map) => eprintln!("keyboard       external layout {}", map.names().layout),
            None => {
                eprintln!("keyboard       external layout US (no libxkbcommon or unknown layout)")
            }
        }
    }

    /// Decide who has external keyboards: the HDMI desktop while it is on a screen
    /// or being driven from the keypad, the shell otherwise.
    fn refresh_owner(&mut self, force: bool) {
        if !force
            && self.ext.owner_checked.is_some_and(|t| t.elapsed() < Duration::from_millis(1000))
        {
            return;
        }
        self.ext.owner_checked = Some(Instant::now());
        let live = crate::desktop::socket_live();
        let owns = live && (self.raw_mode || hdmi_connected());
        if owns != self.ext.desktop_owns {
            self.ext.desktop_owns = owns;
            eprintln!(
                "keyboard       external keyboards to the {}",
                if owns { "HDMI desktop" } else { "handheld" }
            );
            let flag = desktop_owns_flag();
            if owns {
                let _ = std::fs::write(&flag, b"");
            } else {
                let _ = std::fs::remove_file(&flag);
            }
            // What was held goes with them.
            self.ext.keys.clear();
            self.ext.nav_down.clear();
            if let Some(map) = self.ext.xkb.as_mut() {
                map.reset();
            }
            self.ext.shift = false;
            self.ext.ctrl = false;
            self.ext.alt = false;
        }
        if !live {
            self.ext.desktop_told = None;
        } else if self.ext.desktop_told != Some(owns) {
            let cmd = if owns {
                "input type:keyboard events enabled".to_string()
            } else {
                format!(
                    "input type:keyboard events disabled; input {DESKTOP_HID_IDENT} events enabled"
                )
            };
            if crate::desktop::sway_command(&cmd) {
                self.ext.desktop_told = Some(owns);
            }
        }
    }

    /// `(node, is the TCA8418 keypad, is an external keyboard)`.
    fn find_devices(dirs: &InputDirs) -> std::io::Result<Vec<(PathBuf, bool, bool)>> {
        let mut found = Vec::new();

        if let Ok(explicit) = std::env::var("FLIPCTL_INPUT_DEVICE") {
            let p = PathBuf::from(&explicit);
            if p.exists() {
                found.push((
                    p,
                    explicit.contains("cardputer") || explicit.contains("3f804000"),
                    false,
                ));
                return Ok(found);
            }
        }

        for primary in ["cardputer-zero-internal", "by-path/platform-3f804000.i2c-event"] {
            let p = dirs.dev.join(primary);
            if p.exists() {
                found.push((p, true, false));
            }
        }

        if let Ok(entries) = std::fs::read_dir(&dirs.sys) {
            let mut sys_nodes: Vec<(PathBuf, bool, bool)> = Vec::new();
            for entry in entries.flatten() {
                let node = entry.file_name();
                let Some(node) = node.to_str() else { continue };
                if !node.starts_with("event") {
                    continue;
                }
                let name =
                    std::fs::read_to_string(entry.path().join("device/name")).unwrap_or_default();
                let name = name.trim();
                let lower = name.to_ascii_lowercase();

                // Skip non-keyboard input nodes and our own uinput virtual keyboard.
                if lower.contains("hdmi")
                    || lower.contains("vc4")
                    || lower.contains("headphone")
                    || lower.contains("ir_recv")
                    || lower.contains("gpio_ir")
                    || lower.contains("touchpad")
                    || lower.contains("flipctl-remote")
                    || lower.contains("czctl-desktop")
                {
                    continue;
                }

                let is_tca = lower.contains("tca8418") || lower.contains("cardputer");
                let is_flipper = name.starts_with("Flipper One") && name.ends_with("Buttons");
                let is_kbd =
                    lower.contains("keyboard") || lower.contains("kbd") || lower.contains("hid");

                // Check capabilities/key bitmap for KEY_ENTER (bit 28) to catch generic USB keyboards.
                let has_enter =
                    std::fs::read_to_string(entry.path().join("device/capabilities/key"))
                        .ok()
                        .is_some_and(|caps| has_key_bit(&caps, 28));

                if is_tca || is_flipper || is_kbd || has_enter {
                    sys_nodes.push((dirs.dev.join(node), is_tca, !is_tca && !is_flipper));
                }
            }
            sys_nodes.sort_by(|a, b| a.0.cmp(&b.0));
            found.extend(sys_nodes);
        }

        Ok(found)
    }

    /// A login prompt must never share key events with a terminal or a
    /// background reader. Freeze the device set until the grab is released.
    pub fn exclusive(&mut self) -> std::io::Result<Exclusive<'_>> {
        if self.devices.is_empty() {
            return Err(std::io::Error::other("Keyboard disconnected"));
        }
        self.exclusive = true;
        let guard = Exclusive(self);
        for device in &guard.0.devices {
            grab(&device.file, true)?;
        }
        guard.0.swallow_wake_and_clear();
        Ok(guard)
    }

    pub fn connected(&self) -> bool {
        !self.devices.is_empty()
    }

    fn refresh_hotplug(&mut self) {
        if self.exclusive {
            return;
        }
        let due = self.last_hotplug_check.elapsed() >= Duration::from_millis(1500);
        if due {
            self.last_hotplug_check = Instant::now();
            self.refresh_layout();
        }
        // The kernel makes a node for root alone, and udev lets this user in up to 90 ms later.
        // That is a change of its own, so a node that could not be opened is tried again.
        let mut changed = self.nodes.poll_changed();
        if due && (self.nodes.fd().is_none() || self.devices.is_empty()) {
            // No inotify, or the folder went away with its last node.
            self.nodes = ConfigWatch::watch_dirs(std::slice::from_ref(&self.dirs.dev));
            changed = true;
        }
        if !changed || std::env::var_os("FLIPCTL_INPUT_DEVICE").is_some() {
            return;
        }
        if let Ok(candidates) = Self::find_devices(&self.dirs) {
            self.attach(candidates);
        }
    }

    fn process_ev_key(
        &mut self,
        is_tca8418: bool,
        code: u16,
        value: i32,
        bl_off: bool,
        at: Option<Duration>,
    ) {
        if matches!(value, 0 | 1) {
            self.keys.edge(code, value == 1, Instant::now(), at);
            if bl_off {
                self.keys.cancel_alt();
            }
        }

        // Always keep modifier release state synchronized even while a wake key is swallowed.
        if value == 0 {
            match code {
                KEY_LEFTSHIFT | KEY_RIGHTSHIFT => self.shift = false,
                KEY_LEFTCTRL | KEY_RIGHTCTRL => self.ctrl = false,
                KEY_LEFTALT | KEY_RIGHTALT => self.alt = false,
                KEY_ESC => self.esc_down_since = None,
                _ => {}
            }
        }

        if is_tca8418 && code == KEY_CZ_FN {
            self.fn_layer = value != 0;
        }

        if let Some(pos) = self.swallowed_codes.iter().position(|&c| c == code) {
            if value == 0 {
                self.swallowed_codes.swap_remove(pos);
            }
            return;
        }

        if value == 1 {
            self.had_key_press = true;
        }

        let sym_ascii = if is_tca8418 && usize::from(code) < SYM_MAX {
            let b = self.sym_map[usize::from(code)];
            (b != 0).then_some(b)
        } else {
            None
        };
        if self.raw_mode
            && !bl_off
            && matches!(value, 0..=2)
            && !matches!(
                code,
                KEY_BRIGHTNESSDOWN | KEY_BRIGHTNESSUP | KEY_VOLUMEDOWN | KEY_VOLUMEUP | KEY_MUTE
            )
        {
            self.raw_keys.push_back(RawKeyEvent { code, value, sym_ascii });
            if self.raw_keys.len() > 128 {
                self.raw_keys.pop_front();
            }
        }

        match code {
            KEY_LEFTSHIFT | KEY_RIGHTSHIFT => {
                self.shift = value != 0;
                return;
            }
            KEY_LEFTCTRL | KEY_RIGHTCTRL => {
                self.ctrl = value != 0;
                return;
            }
            KEY_LEFTALT | KEY_RIGHTALT => {
                self.alt = value != 0;
                return;
            }
            KEY_ESC => {
                if value == 1 && !bl_off {
                    self.esc_down_since = Some(Instant::now());
                } else if value == 0 {
                    self.esc_down_since = None;
                }
            }
            KEY_BRIGHTNESSDOWN | KEY_BRIGHTNESSUP if value == 1 || value == 2 => {
                if !bl_off {
                    let _ = crate::leds::cz::step_backlight(code == KEY_BRIGHTNESSUP);
                }
                return;
            }
            KEY_VOLUMEDOWN | KEY_VOLUMEUP if value == 1 || value == 2 => {
                if !bl_off {
                    let _ = crate::audio::step_volume(code == KEY_VOLUMEUP);
                }
                return;
            }
            KEY_MUTE if value == 1 => {
                if !bl_off {
                    let _ = crate::audio::toggle_mute();
                }
                return;
            }
            _ => {}
        }

        if code == KEY_TAB && value == 1 && self.alt {
            self.alt_tab = true;
        }

        if (value == 1 || value == 2) && !self.alt {
            if self.fn_layer && code == crate::key::code::KEY_V {
                // Fn+V pastes. `Fn` leaves `V` as it is, so it would type one.
                if value == 1 {
                    self.typed.push_back(TypedEvent::CtrlChar('V'));
                    self.swallowed_codes.push(code);
                }
                return;
            } else if self.ctrl {
                if value == 1 {
                    if let Some(ch) = evdev_to_ascii(&self.sym_map, is_tca8418, code, false) {
                        // Preserve the Deck paste chord through Direct Keyboard mode.
                        let ch =
                            if self.shift && ch == 'v' { 'V' } else { ch.to_ascii_lowercase() };
                        self.typed.push_back(TypedEvent::CtrlChar(ch));
                    }
                }
            } else {
                match code {
                    KEY_ESC if value == 1 => self.typed.push_back(TypedEvent::Esc),
                    KEY_TAB if value == 1 && self.types_tab => {
                        self.typed.push_back(TypedEvent::Tab { shift: self.shift });
                    }
                    KEY_BACKSPACE => self.typed.push_back(TypedEvent::Backspace),
                    111 => self.typed.push_back(TypedEvent::Delete),
                    28 | 96 if value == 1 => self.typed.push_back(TypedEvent::Enter),
                    105 => self.typed.push_back(TypedEvent::Left),
                    106 => self.typed.push_back(TypedEvent::Right),
                    103 => self.typed.push_back(TypedEvent::Up),
                    108 => self.typed.push_back(TypedEvent::Down),
                    104 => self.typed.push_back(TypedEvent::PageUp),
                    109 => self.typed.push_back(TypedEvent::PageDown),
                    102 => self.typed.push_back(TypedEvent::Home),
                    107 => self.typed.push_back(TypedEvent::End),
                    crate::key::code::KEY_F4..=crate::key::code::KEY_F8 if value == 1 => {
                        use TypedEvent::{F4, F5, F6, F7, F8};
                        let slot = usize::from(code - crate::key::code::KEY_F4);
                        self.typed.push_back([F4, F5, F6, F7, F8][slot]);
                    }
                    _ => {
                        if let Some(ch) =
                            evdev_to_ascii(&self.sym_map, is_tca8418, code, self.shift)
                        {
                            self.typed.push_back(TypedEvent::Char(ch));
                        }
                    }
                }
            }
            if self.typed.len() > 64 {
                self.typed.pop_front();
            }
        }

        // On TCA8418, if `Sym` (`linux,keymap1`) is latched, physical keys `4..8`
        // emit keycodes 40, 41, 43, 51, 52; map them to `SOFT_ROW` so `4..8`
        // always work as softkeys in menus regardless of `Fn` or `Sym` LED state!
        let mapped = if is_tca8418 {
            match code {
                40 => Some(FlipperKey::Escape),
                41 => Some(FlipperKey::View),
                43 => Some(FlipperKey::Power),
                51 => Some(FlipperKey::Edit),
                52 => Some(FlipperKey::Run),
                _ => FlipperKey::from_evdev(code),
            }
        } else {
            FlipperKey::from_evdev(code)
        };

        if let Some(key) = mapped {
            // Alt+Tab is the switcher's key everywhere, so it opens it here too.
            let opt_tab = key == FlipperKey::AppSwitch && self.alt && !self.ctrl;
            if value != 0 && (self.ctrl || self.alt) && !opt_tab {
                return;
            }
            let down = match value {
                0 => false,
                1 => true,
                2 if repeats_in_menus(key) => true,
                _ => return,
            };
            self.queue.push_back(KeyEvent { key, down });
        }
    }

    fn drain(&mut self) {
        self.refresh_hotplug();
        self.refresh_owner(false);
        // Two sysfs reads, so only for a key: the shell drains hundreds of times a second.
        let bl_off = LazyCell::new(crate::leds::cz::backlight_is_off);
        let mut dead: Vec<usize> = Vec::new();
        for i in 0..self.devices.len() {
            let is_tca8418 = self.devices[i].is_tca8418;
            let external = self.devices[i].external;
            loop {
                let read = match self.devices[i].file.read(&mut self.buf) {
                    Ok(n) if n > 0 => n,
                    Err(e)
                        if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
                    {
                        break;
                    }
                    // ENODEV, or the end of the file: poll reports it as ready for ever.
                    _ => {
                        dead.push(i);
                        break;
                    }
                };
                for idx in (0..read).step_by(EVENT_SIZE) {
                    if idx + EVENT_SIZE > read {
                        break;
                    }
                    let kind = u16::from_ne_bytes([self.buf[idx + 16], self.buf[idx + 17]]);
                    let code = u16::from_ne_bytes([self.buf[idx + 18], self.buf[idx + 19]]);
                    let value = i32::from_ne_bytes([
                        self.buf[idx + 20],
                        self.buf[idx + 21],
                        self.buf[idx + 22],
                        self.buf[idx + 23],
                    ]);
                    if kind == EV_KEY {
                        // input_event starts with a 64-bit timeval on this target.
                        let sec = u64::from_ne_bytes(self.buf[idx..idx + 8].try_into().unwrap());
                        let us =
                            u64::from_ne_bytes(self.buf[idx + 8..idx + 16].try_into().unwrap());
                        let at = Duration::from_secs(sec).checked_add(Duration::from_micros(us));
                        if !self.devices[i].kernel_repeats && matches!(value, 0 | 1) {
                            let key = DevKey { code, is_tca8418, external };
                            let typing = !self.raw_mode;
                            self.repeat.edge(code, value == 1, key, typing, Instant::now());
                        }
                        if external {
                            self.process_external_key(code, value, *bl_off, at);
                        } else {
                            self.process_ev_key(is_tca8418, code, value, *bl_off, at);
                        }
                    }
                }
                if read < EVENT_SIZE {
                    break;
                }
            }
        }
        for idx in dead.into_iter().rev() {
            self.keys = KeyState::default();
            self.repeat.stop();
            let gone = self.devices.swap_remove(idx);
            if gone.external {
                // Its held keys will never come up.
                if let Some(map) = self.ext.xkb.as_mut() {
                    map.reset();
                }
                self.ext.shift = false;
                self.ext.ctrl = false;
                self.ext.alt = false;
            }
        }
        self.repeat_held(|| *bl_off);
    }

    fn repeat_held(&mut self, bl_off: impl FnOnce() -> bool) {
        if !self.repeat.armed() {
            return;
        }
        if bl_off() {
            self.repeat.stop();
            return;
        }
        let Some((key, typing)) = self.repeat.due(Instant::now()) else { return };
        let (typed, queued) = (self.typed.len(), self.queue.len());
        if key.external {
            self.process_external_key(key.code, 2, false, None);
        } else {
            self.process_ev_key(key.is_tca8418, key.code, 2, false, None);
        }
        if !typing {
            self.typed.truncate(typed);
        }
        // A Wayland app repeats the keys it holds.
        if self.ext.passthrough.is_some() {
            self.queue.truncate(queued);
        }
    }

    /// One key of an external keyboard.
    fn process_external_key(&mut self, code: u16, value: i32, bl_off: bool, at: Option<Duration>) {
        if matches!(value, 0 | 1) {
            self.keys.edge(code, value == 1, Instant::now(), at);
            if bl_off {
                self.keys.cancel_alt();
            }
        }
        if matches!(value, 0 | 1) {
            if let Some(map) = self.ext.xkb.as_mut() {
                map.update(code, value == 1);
            }
            match code {
                KEY_LEFTSHIFT | KEY_RIGHTSHIFT => self.ext.shift = value == 1,
                KEY_LEFTCTRL | KEY_RIGHTCTRL => self.ext.ctrl = value == 1,
                // Right Alt is AltGr on most layouts: a level, not a modifier.
                KEY_LEFTALT => self.ext.alt = value == 1,
                KEY_ESC if value == 0 => self.esc_down_since = None,
                _ => {}
            }
        }
        if self.ext.desktop_owns {
            return;
        }

        if let Some(pos) = self.swallowed_codes.iter().position(|&c| c == code) {
            if value == 0 {
                self.swallowed_codes.swap_remove(pos);
            }
            return;
        }
        if value == 1 {
            self.had_key_press = true;
        }

        match code {
            KEY_BRIGHTNESSDOWN | KEY_BRIGHTNESSUP if value == 1 || value == 2 => {
                if !bl_off {
                    let _ = crate::leds::cz::step_backlight(code == KEY_BRIGHTNESSUP);
                }
                return;
            }
            KEY_VOLUMEDOWN | KEY_VOLUMEUP if value == 1 || value == 2 => {
                if !bl_off {
                    let _ = crate::audio::step_volume(code == KEY_VOLUMEUP);
                }
                return;
            }
            KEY_MUTE if value == 1 => {
                if !bl_off {
                    let _ = crate::audio::toggle_mute();
                }
                return;
            }
            KEY_ESC if value == 1 && !bl_off => self.esc_down_since = Some(Instant::now()),
            _ => {}
        }

        let (ctrl, alt) = match &self.ext.xkb {
            Some(map) => (map.ctrl(), map.alt()),
            None => (self.ext.ctrl, self.ext.alt),
        };
        let modified = match &self.ext.xkb {
            Some(map) => map.modifiers().0 != 0,
            None => self.ext.shift || self.ext.ctrl || self.ext.alt,
        };
        if code == KEY_TAB && value == 1 && alt {
            self.alt_tab = true;
        }
        let nav = external_nav(code);

        if let Some(to) = self.ext.passthrough {
            // What went down as a button comes up as one, whatever `to` is by then.
            let sent_as_button = self.ext.nav_down.contains(&code);
            match (nav, value) {
                (Some(key), 1) if !modified && to.is_button(key) => {
                    self.ext.nav_down.push(code);
                    self.queue.push_back(KeyEvent { key, down: true });
                }
                (Some(key), 0) if sent_as_button => {
                    self.ext.nav_down.retain(|&c| c != code);
                    self.queue.push_back(KeyEvent { key, down: false });
                }
                // The app's own client repeats held keys.
                (_, 2) => {}
                (_, 0 | 1) => {
                    self.ext.keys.push_back(RawKeyEvent { code, value, sym_ascii: None });
                    if self.ext.keys.len() > 128 {
                        self.ext.keys.pop_front();
                    }
                }
                _ => {}
            }
            return;
        }

        if (value == 1 || value == 2) && !alt {
            if ctrl {
                if value == 1 {
                    let ch = match &self.ext.xkb {
                        // Control turns letters into control characters: turn them back.
                        Some(map) => map.char_for(code).map(|c| match c as u32 {
                            1..=26 => char::from(b'a' + (c as u8) - 1),
                            _ => c.to_ascii_lowercase(),
                        }),
                        None => evdev_to_ascii(&self.sym_map, false, code, false),
                    };
                    if let Some(ch) = ch.filter(|c| !c.is_control()) {
                        self.typed.push_back(TypedEvent::CtrlChar(ch));
                    }
                }
            } else {
                let edit = match code {
                    KEY_ESC if value == 1 => Some(TypedEvent::Esc),
                    KEY_TAB if value == 1 && self.types_tab => {
                        Some(TypedEvent::Tab { shift: self.ext.shift })
                    }
                    KEY_BACKSPACE => Some(TypedEvent::Backspace),
                    111 => Some(TypedEvent::Delete),
                    28 | 96 if value == 1 => Some(TypedEvent::Enter),
                    105 => Some(TypedEvent::Left),
                    106 => Some(TypedEvent::Right),
                    103 => Some(TypedEvent::Up),
                    108 => Some(TypedEvent::Down),
                    104 => Some(TypedEvent::PageUp),
                    109 => Some(TypedEvent::PageDown),
                    102 => Some(TypedEvent::Home),
                    107 => Some(TypedEvent::End),
                    KEY_ESC | 28 | 96 => None,
                    _ => match &self.ext.xkb {
                        Some(map) => map.char_for(code).filter(|c| !c.is_control()),
                        None => evdev_to_ascii(&self.sym_map, false, code, self.ext.shift),
                    }
                    .map(TypedEvent::Char),
                };
                if let Some(tev) = edit {
                    self.typed.push_back(tev);
                }
            }
            if self.typed.len() > 64 {
                self.typed.pop_front();
            }
        }

        if let Some(key) = nav {
            if value != 0 && (ctrl || alt) {
                return;
            }
            let down = match value {
                0 => false,
                1 => true,
                2 if repeats_in_menus(key) => true,
                _ => return,
            };
            self.queue.push_back(KeyEvent { key, down });
        }
    }

    pub fn take_alt(&mut self, focused: bool, now: Instant) -> AltGesture {
        self.keys.take_alt(focused, now)
    }

    /// Pop the next physical character/key typing event (for `Screen::TextInput`).
    pub fn poll_typed(&mut self) -> Option<TypedEvent> {
        if self.typed.is_empty() {
            self.drain();
        }
        self.typed.pop_front()
    }

    pub fn discard_typed(&mut self) {
        while self.poll_typed().is_some() {}
        self.repeat.not_typing();
    }

    /// Pop the next raw physical key event (for `Kali Desktop` Keyboard/Trackpad input mode).
    pub fn poll_raw_key(&mut self) -> Option<RawKeyEvent> {
        if self.raw_keys.is_empty() {
            self.drain();
        }
        self.raw_keys.pop_front()
    }

    /// Enable or disable `raw_keys` capture (`run_desktop_input`), ensuring `raw_keys`
    /// never accumulates unconsumed events on normal menus/screens (which would keep
    /// `wait()` from sleeping in `poll(2)`!).
    pub fn set_raw_mode(&mut self, enabled: bool) {
        let changed = self.raw_mode != enabled;
        self.raw_mode = enabled;
        if !enabled {
            self.raw_keys.clear();
        }
        // Driving the desktop from the keypad gives it external keyboards too, now
        // rather than a second later.
        if changed {
            self.refresh_owner(true);
        }
    }

    /// Pass external keyboards' keys to the front app as they are (`poll_ext_key`)
    /// rather than as typing and buttons. `None` whenever no app has the panel.
    pub fn set_ext_passthrough(&mut self, nav: Option<ExtNav>) {
        if nav.is_none() {
            self.ext.keys.clear();
        }
        self.ext.passthrough = nav;
    }

    /// Pop the next external keyboard key for the front app (`set_ext_passthrough`).
    pub fn poll_ext_key(&mut self) -> Option<RawKeyEvent> {
        if self.ext.keys.is_empty() {
            self.drain();
        }
        self.ext.keys.pop_front()
    }

    /// Clear queued semantic & typed events while consuming `poll_raw_key` directly.
    pub fn discard_cooked(&mut self) {
        self.queue.clear();
        self.typed.clear();
        self.keys.cancel_alt();
    }

    /// Clear queued semantic navigation events when consuming `poll_typed` directly.
    pub fn discard_navigation(&mut self) {
        self.queue.clear();
        self.raw_keys.clear();
    }

    /// Discard buffered events (e.g., when transitioning into or out of a foreground `/dev/fb_lcd` app).
    pub fn clear_queues(&mut self) {
        self.drain();
        self.queue.clear();
        self.typed.clear();
        self.keys.cancel_alt();
        self.raw_keys.clear();
        self.ext.keys.clear();
        self.esc_down_since = None;
        self.had_key_press = false;
    }

    /// Whether any physical `EV_KEY` key-down (`value == 1`) arrived since the last check,
    /// including non-navigation keys (`Space`, `A..Z`, `0..3`, `9`, modifiers, brightness/volume).
    pub fn take_key_activity(&mut self) -> bool {
        if !self.had_key_press && self.queue.is_empty() && self.typed.is_empty() {
            self.drain();
        }
        std::mem::take(&mut self.had_key_press)
    }

    /// Consume all queued input that woke a dark LCD and mark any currently held
    /// physical keys so their auto-repeats (`value == 2`) and release (`value == 0`)
    /// are silently discarded until lifted.
    pub fn swallow_wake_and_clear(&mut self) {
        self.drain();
        for &code in &self.keys.held {
            if !self.swallowed_codes.contains(&code) {
                self.swallowed_codes.push(code);
            }
        }
        self.queue.clear();
        self.typed.clear();
        self.keys.cancel_alt();
        self.raw_keys.clear();
        self.ext.keys.clear();
        self.esc_down_since = None;
        self.had_key_press = false;
    }

    /// If the physical LCD backlight is off, consume any pending/held wake key events
    /// and return `true` so callers do not forward blind keystrokes while waking.
    pub fn swallow_if_backlight_off(&mut self) -> bool {
        if !crate::leds::cz::backlight_is_off() {
            return false;
        }
        if self.take_key_activity() {
            self.swallow_wake_and_clear();
        }
        true
    }

    /// Whether `Alt+Tab` was pressed since the last call. A terminal keeps `Tab` for
    /// itself, so this is how one asks for the switcher.
    pub fn take_alt_tab(&mut self) -> bool {
        self.drain();
        std::mem::take(&mut self.alt_tab)
    }

    /// Whether `Tab` is typed like any other key, for an app that sends the keys on.
    pub fn type_tab(&mut self, on: bool) {
        self.types_tab = on;
    }

    /// How long `Esc` has been down, by what was read so far.
    pub fn esc_down_for(&self) -> Option<Duration> {
        self.esc_down_since.map(|since| since.elapsed())
    }

    /// Pump non-blocking reads and check whether physical `ESC` has been held for `limit`.
    pub fn poll_esc_held(&mut self, limit: Duration) -> bool {
        self.drain();
        self.queue.clear();
        self.typed.clear();
        self.keys.cancel_alt();
        self.raw_keys.clear();
        self.ext.keys.clear();
        self.esc_down_since.is_some_and(|t| t.elapsed() >= limit)
    }

    /// Whether physical `Ctrl` and `Alt` are both held right now.
    pub fn ctrl_alt_held(&self) -> bool {
        self.ctrl && self.alt
    }

    pub fn shift_held(&self) -> bool {
        self.shift
    }

    pub fn alt_held(&self) -> bool {
        self.alt
    }

    pub fn ctrl_held(&self) -> bool {
        self.ctrl
    }

    pub fn fds(&self) -> Vec<std::os::fd::BorrowedFd<'_>> {
        use std::os::fd::AsFd;
        self.devices.iter().map(|d| d.file.as_fd()).collect()
    }

    /// Block up to `timeout` until any keyboard evdev fd becomes readable (`POLLIN`) or a
    /// device node changes, waking the UI loop in <0.1ms on physical TCA8418 keypresses
    /// while keeping CPU idle.
    pub fn wait(&self, timeout: Duration) {
        use std::os::fd::AsRawFd;
        if !self.queue.is_empty()
            || !self.typed.is_empty()
            || !self.ext.keys.is_empty()
            || (self.raw_mode && !self.raw_keys.is_empty())
        {
            return;
        }
        // A frozen device set leaves the watch unread, so it would be ready all the time.
        let nodes = self.nodes.fd().filter(|_| !self.exclusive);
        let mut pfds: Vec<libc::pollfd> = self
            .devices
            .iter()
            .map(|d| d.file.as_raw_fd())
            .chain(nodes)
            .map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 })
            .collect();
        if pfds.is_empty() {
            std::thread::sleep(timeout);
            return;
        }
        let until_repeat = self.repeat.wait(Instant::now()).map(|d| d + Duration::from_millis(1));
        let timeout = until_repeat.map_or(timeout, |d| d.min(timeout));
        let ms = timeout.as_millis().min(1000) as libc::c_int;
        unsafe {
            let _ = libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, ms);
        }
    }
}

fn has_repeat(file: &File) -> bool {
    use std::os::fd::AsRawFd;
    // Linux EVIOCGBIT(0, 4) = _IOC(_IOC_READ, 'E', 0x20, 4): the event types it sends.
    const EVIOCGBIT: libc::c_ulong = 0x80044520;
    const EV_REP: u32 = 20;
    let mut kinds = 0u32;
    // SAFETY: the request writes at most the four bytes of `kinds`.
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGBIT, &mut kinds) };
    rc >= 0 && kinds & (1 << EV_REP) != 0
}

/// Left and Right flip switches in the menus: Wi-Fi, Airplane Mode, the 5V rail.
pub fn repeats_in_menus(key: FlipperKey) -> bool {
    use FlipperKey::{Down, PageDown, PageUp, Up};
    matches!(key, Up | Down | PageUp | PageDown)
}

fn grab(file: &File, on: bool) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // Linux EVIOCGRAB = _IOW('E', 0x90, int). The argument is a flag.
    const EVIOCGRAB: libc::c_ulong = 0x40044590;
    if unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGRAB, on as libc::c_int) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub struct Exclusive<'a>(pub &'a mut EvdevSource);

impl Drop for Exclusive<'_> {
    fn drop(&mut self) {
        self.0.swallow_wake_and_clear();
        self.0.buf.fill(0);
        self.0.exclusive = false;
        for device in &self.0.devices {
            let _ = grab(&device.file, false);
        }
    }
}

impl InputSource for EvdevSource {
    fn poll(&mut self) -> Option<KeyEvent> {
        if self.queue.is_empty() {
            self.drain();
        }
        self.queue.pop_front()
    }
}

fn has_key_bit(caps: &str, bit: usize) -> bool {
    let words: Vec<u64> =
        caps.split_whitespace().filter_map(|w| u64::from_str_radix(w, 16).ok()).collect();
    if words.is_empty() {
        return false;
    }
    let word_idx = bit / 64;
    if word_idx >= words.len() {
        return false;
    }
    let from_right = words[words.len() - 1 - word_idx];
    ((from_right >> (bit % 64)) & 1) != 0
}

fn load_tca8418_sym_map(path: &Path) -> [u8; SYM_MAX] {
    let mut m = [0u8; SYM_MAX];
    // The keypad's `Sym` layer, for a device that has no keymap file.
    m[26] = b'!';
    m[27] = b'@';
    m[39] = b'#';
    m[40] = b'$';
    m[41] = b'%';
    m[43] = b'^';
    m[51] = b'&';
    m[52] = b'*';
    m[53] = b'(';
    m[94] = b')';
    m[55] = b'~';
    m[69] = b'`';
    m[70] = b'_';
    m[71] = b'-';
    m[72] = b'+';
    m[73] = b'=';
    m[74] = b'[';
    m[75] = b']';
    m[76] = b'{';
    m[77] = b'}';
    m[79] = b';';
    m[80] = b':';
    m[81] = b'\'';
    m[82] = b'"';
    m[83] = b'<';
    m[85] = b'>';
    m[86] = b'\\';
    m[89] = b'|';
    m[90] = b',';
    m[91] = b'.';
    m[92] = b'/';
    m[93] = b'?';

    if let Ok(text) = std::fs::read_to_string(path) {
        for raw in text.lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            let Some(rest) = line.strip_prefix("keycode") else { continue };
            let Some((lhs, rhs)) = rest.split_once('=') else { continue };
            let Ok(kc) = lhs.trim().parse::<usize>() else { continue };
            let Some(sym) = rhs.split_whitespace().next() else { continue };
            if kc < SYM_MAX {
                if let Some(ch) = keysym_to_ascii(sym) {
                    m[kc] = ch;
                }
            }
        }
    }
    m
}

fn keysym_to_ascii(name: &str) -> Option<u8> {
    if name.len() == 1 {
        let b = name.as_bytes()[0];
        if (0x20..=0x7e).contains(&b) {
            return Some(b);
        }
    }
    Some(match name {
        "space" => b' ',
        "exclam" => b'!',
        "quotedbl" => b'"',
        "numbersign" => b'#',
        "dollar" => b'$',
        "percent" => b'%',
        "ampersand" => b'&',
        "apostrophe" | "quoteright" => b'\'',
        "parenleft" => b'(',
        "parenright" => b')',
        "asterisk" => b'*',
        "plus" => b'+',
        "comma" => b',',
        "minus" => b'-',
        "period" => b'.',
        "slash" => b'/',
        "colon" => b':',
        "semicolon" => b';',
        "less" => b'<',
        "equal" => b'=',
        "greater" => b'>',
        "question" => b'?',
        "at" => b'@',
        "bracketleft" => b'[',
        "backslash" => b'\\',
        "bracketright" => b']',
        "asciicircum" => b'^',
        "underscore" => b'_',
        "grave" | "quoteleft" => b'`',
        "braceleft" => b'{',
        "bar" => b'|',
        "braceright" => b'}',
        "asciitilde" => b'~',
        _ => return None,
    })
}

fn evdev_to_ascii(
    sym_map: &[u8; SYM_MAX],
    is_tca8418: bool,
    code: u16,
    shift: bool,
) -> Option<char> {
    let idx = usize::from(code);
    if is_tca8418 && idx < SYM_MAX && sym_map[idx] != 0 {
        return Some(sym_map[idx] as char);
    }
    let ch = match code {
        30 => {
            if shift {
                'A'
            } else {
                'a'
            }
        }
        48 => {
            if shift {
                'B'
            } else {
                'b'
            }
        }
        46 => {
            if shift {
                'C'
            } else {
                'c'
            }
        }
        32 => {
            if shift {
                'D'
            } else {
                'd'
            }
        }
        18 => {
            if shift {
                'E'
            } else {
                'e'
            }
        }
        33 => {
            if shift {
                'F'
            } else {
                'f'
            }
        }
        34 => {
            if shift {
                'G'
            } else {
                'g'
            }
        }
        35 => {
            if shift {
                'H'
            } else {
                'h'
            }
        }
        23 => {
            if shift {
                'I'
            } else {
                'i'
            }
        }
        36 => {
            if shift {
                'J'
            } else {
                'j'
            }
        }
        37 => {
            if shift {
                'K'
            } else {
                'k'
            }
        }
        38 => {
            if shift {
                'L'
            } else {
                'l'
            }
        }
        50 => {
            if shift {
                'M'
            } else {
                'm'
            }
        }
        49 => {
            if shift {
                'N'
            } else {
                'n'
            }
        }
        24 => {
            if shift {
                'O'
            } else {
                'o'
            }
        }
        25 => {
            if shift {
                'P'
            } else {
                'p'
            }
        }
        16 => {
            if shift {
                'Q'
            } else {
                'q'
            }
        }
        19 => {
            if shift {
                'R'
            } else {
                'r'
            }
        }
        31 => {
            if shift {
                'S'
            } else {
                's'
            }
        }
        20 => {
            if shift {
                'T'
            } else {
                't'
            }
        }
        22 => {
            if shift {
                'U'
            } else {
                'u'
            }
        }
        47 => {
            if shift {
                'V'
            } else {
                'v'
            }
        }
        17 => {
            if shift {
                'W'
            } else {
                'w'
            }
        }
        45 => {
            if shift {
                'X'
            } else {
                'x'
            }
        }
        21 => {
            if shift {
                'Y'
            } else {
                'y'
            }
        }
        44 => {
            if shift {
                'Z'
            } else {
                'z'
            }
        }
        2 => {
            if shift {
                '!'
            } else {
                '1'
            }
        }
        3 => {
            if shift {
                '@'
            } else {
                '2'
            }
        }
        4 => {
            if shift {
                '#'
            } else {
                '3'
            }
        }
        5 => {
            if shift {
                '$'
            } else {
                '4'
            }
        }
        6 => {
            if shift {
                '%'
            } else {
                '5'
            }
        }
        7 => {
            if shift {
                '^'
            } else {
                '6'
            }
        }
        8 => {
            if shift {
                '&'
            } else {
                '7'
            }
        }
        9 => {
            if shift {
                '*'
            } else {
                '8'
            }
        }
        10 => {
            if shift {
                '('
            } else {
                '9'
            }
        }
        11 => {
            if shift {
                ')'
            } else {
                '0'
            }
        }
        12 => {
            if shift {
                '_'
            } else {
                '-'
            }
        }
        13 => {
            if shift {
                '+'
            } else {
                '='
            }
        }
        26 => {
            if shift {
                '{'
            } else {
                '['
            }
        }
        27 => {
            if shift {
                '}'
            } else {
                ']'
            }
        }
        43 => {
            if shift {
                '|'
            } else {
                '\\'
            }
        }
        39 => {
            if shift {
                ':'
            } else {
                ';'
            }
        }
        40 => {
            if shift {
                '"'
            } else {
                '\''
            }
        }
        41 => {
            if shift {
                '~'
            } else {
                '`'
            }
        }
        51 => {
            if shift {
                '<'
            } else {
                ','
            }
        }
        52 => {
            if shift {
                '>'
            } else {
                '.'
            }
        }
        53 => {
            if shift {
                '?'
            } else {
                '/'
            }
        }
        57 => ' ',
        _ => return None,
    };
    Some(ch)
}

/// Optional single-touch pad source (kept for upstream Flipper One compatibility).
pub struct TouchpadSource {
    device: File,
    queue: VecDeque<Touch>,
    buf: [u8; EVENT_SIZE * 32],
    at: Touch,
    sent: Option<Touch>,
}

const TOUCHPAD_NAME: &str = "Flipper One Touchpad";
const EV_SYN: u16 = 0;
const EV_ABS: u16 = 3;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const BTN_TOUCH: u16 = 0x14a;

impl TouchpadSource {
    pub fn open() -> std::io::Result<Self> {
        let mut path = None;
        for entry in std::fs::read_dir("/sys/class/input")? {
            let entry = entry?;
            let node = entry.file_name();
            let Some(node) = node.to_str() else { continue };
            if !node.starts_with("event") {
                continue;
            }
            let Ok(name) = std::fs::read_to_string(entry.path().join("device/name")) else {
                continue;
            };
            if name.trim() == TOUCHPAD_NAME {
                path = Some(PathBuf::from("/dev/input").join(node));
                break;
            }
        }
        let Some(path) = path else {
            return Err(std::io::Error::other(format!("no input device named {TOUCHPAD_NAME}")));
        };
        let device = OpenOptions::new().read(true).custom_flags(libc_o_nonblock()).open(path)?;
        Ok(Self {
            device,
            queue: VecDeque::new(),
            buf: [0; EVENT_SIZE * 32],
            at: Touch { x: 0, y: 0, down: false },
            sent: None,
        })
    }

    pub fn poll(&mut self) -> Option<Touch> {
        if self.queue.is_empty() {
            self.drain();
        }
        self.queue.pop_front()
    }

    fn drain(&mut self) {
        loop {
            let read = match self.device.read(&mut self.buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => break,
            };
            for chunk in self.buf[..read].as_chunks::<EVENT_SIZE>().0 {
                let kind = u16::from_ne_bytes([chunk[16], chunk[17]]);
                let code = u16::from_ne_bytes([chunk[18], chunk[19]]);
                let value = i32::from_ne_bytes([chunk[20], chunk[21], chunk[22], chunk[23]]);
                match (kind, code) {
                    (EV_ABS, ABS_X) => self.at.x = value,
                    (EV_ABS, ABS_Y) => self.at.y = value,
                    (EV_KEY, BTN_TOUCH) => self.at.down = value != 0,
                    (EV_SYN, 0) if self.sent != Some(self.at) => {
                        self.sent = Some(self.at);
                        self.queue.push_back(self.at);
                    }
                    _ => {}
                }
            }
            if read < EVENT_SIZE {
                break;
            }
        }
    }

    pub fn fd(&self) -> std::os::fd::BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.device.as_fd()
    }
}

/// `O_NONBLOCK`, without taking a dependency on libc for one constant.
const fn libc_o_nonblock() -> i32 {
    0o4000
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_source() -> EvdevSource {
        EvdevSource {
            devices: Vec::new(),
            queue: VecDeque::new(),
            typed: VecDeque::new(),
            raw_keys: VecDeque::new(),
            raw_mode: false,
            sym_map: [0; SYM_MAX],
            shift: false,
            ctrl: false,
            alt: false,
            fn_layer: false,
            esc_down_since: None,
            keys: KeyState::default(),
            repeat: KeyRepeat::default(),
            swallowed_codes: Vec::new(),
            had_key_press: false,
            alt_tab: false,
            types_tab: false,
            nodes: ConfigWatch::watch_dirs(&[]),
            dirs: InputDirs { dev: PathBuf::new(), sys: PathBuf::new() },
            exclusive: false,
            last_hotplug_check: Instant::now(),
            buf: [0; EVENT_SIZE * 32],
            ext: External { owner_checked: Some(Instant::now()), ..External::default() },
        }
    }

    /// A place for device nodes, which are pipes here. The writer of one is its keyboard:
    /// without it a read finds the end of the file, as it finds ENODEV on a real node.
    struct Port {
        root: PathBuf,
    }

    impl Port {
        fn new(name: &str) -> (Self, EvdevSource) {
            let root = std::env::temp_dir().join(format!("cz-evdev-{name}-{}", std::process::id()));
            let dirs = InputDirs { dev: root.join("dev"), sys: root.join("sys") };
            std::fs::create_dir_all(&dirs.dev).unwrap();
            let device = dirs.sys.join("event7/device");
            std::fs::create_dir_all(&device).unwrap();
            std::fs::write(device.join("name"), "USB Keyboard\n").unwrap();
            let nodes = ConfigWatch::watch_dirs(std::slice::from_ref(&dirs.dev));
            assert!(nodes.fd().is_some());
            (Self { root }, EvdevSource { nodes, dirs, ..dummy_source() })
        }

        fn node(&self) -> PathBuf {
            self.root.join("dev/event7")
        }

        fn plug_in(&self) -> File {
            let path = std::ffi::CString::new(self.node().as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: a string that outlives the call.
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            OpenOptions::new().read(true).write(true).open(self.node()).unwrap()
        }

        fn unplug(&self, keyboard: File) {
            std::fs::remove_file(self.node()).unwrap();
            drop(keyboard);
        }
    }

    impl Drop for Port {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn typed_a(ev: &mut EvdevSource, keyboard: &mut File) -> bool {
        use std::io::Write;
        for value in [1i32, 0] {
            let mut event = [0u8; EVENT_SIZE];
            event[16..18].copy_from_slice(&EV_KEY.to_ne_bytes());
            event[18..20].copy_from_slice(&30u16.to_ne_bytes());
            event[20..24].copy_from_slice(&value.to_ne_bytes());
            keyboard.write_all(&event).unwrap();
        }
        ev.poll_typed() == Some(TypedEvent::Char('a')) && ev.poll_typed().is_none()
    }

    /// Read until this many devices are open. A program that another test starts has a copy
    /// of the pipe until it runs, so the end of the file can come a little later.
    fn settle(ev: &mut EvdevSource, devices: usize) {
        let start = Instant::now();
        while ev.devices.len() != devices {
            assert!(start.elapsed() < Duration::from_secs(5), "{} open", ev.devices.len());
            ev.wait(Duration::from_millis(10));
            ev.drain();
        }
    }

    /// How long `wait` takes when it may take `limit`.
    fn waited(ev: &EvdevSource, limit: u64) -> Duration {
        let start = Instant::now();
        ev.wait(Duration::from_millis(limit));
        start.elapsed()
    }

    #[test]
    fn a_keyboard_is_opened_when_udev_gives_the_permission() {
        use std::os::unix::fs::PermissionsExt;
        let (port, mut ev) = Port::new("permission");
        let mode = |bits| {
            std::fs::set_permissions(port.node(), std::fs::Permissions::from_mode(bits)).unwrap();
        };
        let mut keyboard = port.plug_in();
        mode(0o000);
        if File::open(port.node()).is_ok() {
            return; // root opens it anyway
        }
        assert!(waited(&ev, 900) < Duration::from_millis(500), "a new node wakes the shell");
        ev.drain();
        assert!(!ev.connected());
        assert!(waited(&ev, 60) >= Duration::from_millis(55), "no spin while udev works");
        mode(0o600);
        assert!(waited(&ev, 900) < Duration::from_millis(500), "so does its permission");
        assert!(typed_a(&mut ev, &mut keyboard));
        assert!(waited(&ev, 60) >= Duration::from_millis(55));
    }

    #[test]
    fn a_keyboard_that_comes_back_on_the_same_node_is_opened_again() {
        let (port, mut ev) = Port::new("replug");
        let mut keyboard = port.plug_in();
        assert!(typed_a(&mut ev, &mut keyboard));
        for _ in 0..25 {
            // Out and in again before the shell looks.
            port.unplug(keyboard);
            keyboard = port.plug_in();
            assert!(typed_a(&mut ev, &mut keyboard));
            settle(&mut ev, 1);
        }
        port.unplug(keyboard);
        settle(&mut ev, 0);
        ev.drain();
        assert!(waited(&ev, 60) >= Duration::from_millis(55), "no spin without it");
    }

    #[test]
    fn a_keyboard_plugged_in_during_a_login_prompt_is_opened_after_it() {
        let (port, mut ev) = Port::new("prompt");
        ev.exclusive = true;
        let mut keyboard = port.plug_in();
        assert!(waited(&ev, 60) >= Duration::from_millis(55), "no spin during the prompt");
        ev.drain();
        assert!(!ev.connected());
        ev.exclusive = false;
        assert!(typed_a(&mut ev, &mut keyboard));
    }

    #[test]
    fn alt_taps_and_holds_survive_poll_boundaries() {
        let mut keys = KeyState::default();
        let start = Instant::now();
        let later = |ms| start + Duration::from_millis(ms);
        keys.edge(KEY_LEFTALT, true, start, None);
        keys.edge(KEY_LEFTALT, false, later(299), None);
        assert!(keys.take_alt(true, later(400)).tapped);
        assert_eq!(keys.take_alt(true, later(401)), AltGesture::default());
        keys.edge(KEY_LEFTALT, true, later(500), None);
        keys.edge(KEY_LEFTALT, true, later(700), None);
        assert!(!keys.take_alt(true, later(799)).held);
        assert!(keys.take_alt(true, later(800)).held);
        keys.edge(KEY_LEFTALT, false, later(810), None);
        assert_eq!(keys.take_alt(true, later(820)), AltGesture::default());
    }

    #[test]
    fn delayed_alt_release_never_leaves_a_peek_visible() {
        let mut keys = KeyState::default();
        let start = Instant::now();
        let stamp = |ms| Some(Duration::from_millis(ms));
        for ms in [300, 307, 800] {
            keys.edge(KEY_LEFTALT, true, start, stamp(1000));
            keys.edge(KEY_LEFTALT, false, start, stamp(1000 + ms));
            assert_eq!(keys.take_alt(true, start), AltGesture::default());
        }
        // Old clients only supply the time of arrival, independent of polling.
        let later = start + Duration::from_millis(307);
        keys.edge(KEY_LEFTALT, true, start, None);
        keys.edge(KEY_LEFTALT, false, later, None);
        assert_eq!(keys.take_alt(true, later), AltGesture::default());
        keys.edge(KEY_LEFTALT, true, start, stamp(10));
        assert!(keys.take_alt(true, later).held);
        keys.edge(KEY_LEFTALT, false, later, stamp(250));
        assert_eq!(keys.take_alt(true, later), AltGesture::default());
        keys.edge(KEY_LEFTALT, true, start, stamp(10));
        keys.edge(KEY_LEFTALT, false, start, stamp(309));
        assert!(keys.take_alt(true, later).tapped);
    }

    #[test]
    fn wake_chords_and_lost_focus_never_reveal() {
        let mut ev = dummy_source();
        for code in [KEY_TAB, KEY_LEFTCTRL, 30] {
            for order in [[KEY_LEFTALT, code], [code, KEY_LEFTALT]] {
                for key in order {
                    ev.process_ev_key(true, key, 1, false, None);
                }
                for key in order {
                    ev.process_ev_key(true, key, 0, false, None);
                }
                assert_eq!(ev.take_alt(true, Instant::now()), AltGesture::default());
            }
        }
        ev.process_ev_key(true, KEY_LEFTALT, 1, true, None);
        ev.process_ev_key(true, KEY_LEFTALT, 0, false, None);
        ev.process_external_key(KEY_RIGHTALT, 1, false, None);
        ev.process_external_key(KEY_RIGHTALT, 0, false, None);
        assert_eq!(ev.take_alt(true, Instant::now()), AltGesture::default());
        ev.process_external_key(KEY_LEFTALT, 1, false, None);
        ev.take_alt(false, Instant::now());
        ev.process_external_key(KEY_LEFTALT, 0, false, None);
        assert_eq!(ev.take_alt(true, Instant::now()), AltGesture::default());
    }

    #[test]
    fn opt_tab_asks_for_the_switcher_and_tab_alone_does_not() {
        let mut ev = dummy_source();
        ev.process_ev_key(true, KEY_TAB, 1, false, None);
        ev.process_ev_key(true, KEY_TAB, 0, false, None);
        assert!(!ev.alt_tab);
        assert_eq!(
            ev.queue.drain(..).map(|k| (k.key, k.down)).collect::<Vec<_>>(),
            [(FlipperKey::AppSwitch, true), (FlipperKey::AppSwitch, false)]
        );

        // Alt+Tab: noted for a terminal, and still the switcher's key in our screens.
        ev.process_ev_key(true, KEY_LEFTALT, 1, false, None);
        ev.process_ev_key(true, KEY_TAB, 1, false, None);
        ev.process_ev_key(true, KEY_TAB, 0, false, None);
        ev.process_ev_key(true, KEY_LEFTALT, 0, false, None);
        assert!(std::mem::take(&mut ev.alt_tab));
        assert_eq!(ev.queue.len(), 2);
        assert!(ev.typed.is_empty());

        // Ctrl+Alt+Tab is neither.
        ev.queue.clear();
        ev.process_ev_key(true, KEY_LEFTCTRL, 1, false, None);
        ev.process_ev_key(true, KEY_LEFTALT, 1, false, None);
        ev.process_ev_key(true, KEY_TAB, 1, false, None);
        assert!(ev.queue.is_empty());
    }

    #[test]
    fn an_app_that_sends_keys_on_gets_tab_in_its_order() {
        let mut ev = dummy_source();
        ev.type_tab(true);
        ev.process_ev_key(true, 30, 1, false, None);
        ev.process_ev_key(true, KEY_TAB, 1, false, None);
        ev.process_ev_key(true, KEY_TAB, 0, false, None);
        ev.process_external_key(KEY_LEFTSHIFT, 1, false, None);
        ev.process_external_key(KEY_TAB, 1, false, None);
        ev.process_external_key(KEY_LEFTSHIFT, 0, false, None);
        ev.process_ev_key(true, KEY_LEFTALT, 1, false, None);
        ev.process_ev_key(true, KEY_TAB, 1, false, None);
        assert_eq!(
            ev.typed,
            [
                TypedEvent::Char('a'),
                TypedEvent::Tab { shift: false },
                TypedEvent::Tab { shift: true }
            ]
        );
    }

    #[test]
    fn a_held_key_repeats_until_release_but_not_for_ever() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut r = KeyRepeat::default();
        r.edge(KEY_BACKSPACE, true, 'b', true, t0);
        assert_eq!((r.due(at(499)), r.due(at(500))), (None, Some(('b', true))));
        assert_eq!((r.due(at(532)), r.due(at(533))), (None, Some(('b', true))));
        r.edge(KEY_TAB, false, 't', true, at(540));
        assert!(r.due(at(600)).is_some());
        r.not_typing();
        assert_eq!((r.due(at(633)), r.due(at(700))), (Some(('b', false)), None));
        assert_eq!((r.due(at(10_000)), r.due(at(10_500))), (None, None));

        r.edge(KEY_BACKSPACE, true, 'b', true, t0);
        r.edge(KEY_BACKSPACE, false, 'b', true, at(600));
        assert_eq!(r.due(at(700)), None);
        for once in [KEY_ESC, KEY_TAB, KEY_LEFTSHIFT, crate::key::code::KEY_ENTER] {
            r.edge(once, true, 'o', true, t0);
            assert_eq!(r.due(at(700)), None);
        }
    }

    fn hold(ev: &mut EvdevSource, code: u16) {
        let key = DevKey { code, is_tca8418: true, external: false };
        ev.repeat.edge(code, true, key, true, Instant::now());
        ev.process_ev_key(true, code, 1, false, None);
        ev.typed.clear();
        ev.queue.clear();
        ev.repeat.held.as_mut().unwrap().next = Instant::now();
    }

    #[test]
    fn a_held_keypad_key_types_in_a_field_and_moves_in_a_menu() {
        let mut ev = dummy_source();
        hold(&mut ev, 6);
        ev.repeat_held(|| false);
        assert_eq!((ev.typed.pop_front(), ev.queue.len()), (Some(TypedEvent::Char('5')), 0));

        // The soft key that opened a field types nothing in it.
        hold(&mut ev, 6);
        ev.repeat.not_typing();
        ev.repeat_held(|| false);
        assert!(ev.typed.is_empty() && ev.queue.is_empty());

        hold(&mut ev, 108);
        ev.repeat_held(|| false);
        assert_eq!(ev.queue.pop_front(), Some(KeyEvent { key: FlipperKey::Down, down: true }));
        hold(&mut ev, 106);
        ev.repeat_held(|| false);
        assert!(ev.queue.is_empty());
    }

    #[test]
    fn held_keys_stop_for_apps_a_dark_screen_and_a_swallowed_press() {
        let mut ev = dummy_source();
        ev.set_ext_passthrough(Some(ExtNav::Buttons));
        hold(&mut ev, 108);
        ev.repeat_held(|| false);
        assert!(ev.queue.is_empty());
        ev.set_ext_passthrough(None);

        hold(&mut ev, 108);
        ev.repeat_held(|| true);
        assert!(ev.queue.is_empty() && ev.repeat.held.is_none());

        hold(&mut ev, 108);
        ev.keys.edge(108, true, Instant::now(), None);
        ev.swallow_wake_and_clear();
        ev.repeat_held(|| false);
        assert!(ev.queue.is_empty() && ev.typed.is_empty());
    }

    #[test]
    fn fn_row_delivers_one_function_key_per_press() {
        use TypedEvent::{F4, F5, F6, F7, F8};
        let mut ev = dummy_source();
        ev.process_ev_key(true, KEY_CZ_FN, 1, false, None);
        for code in crate::key::code::KEY_F4..=crate::key::code::KEY_F8 {
            for value in [1, 2, 0] {
                ev.process_ev_key(true, code, value, false, None);
            }
        }
        ev.process_ev_key(true, KEY_CZ_FN, 0, false, None);
        assert_eq!(ev.typed, [F4, F5, F6, F7, F8]);
    }

    #[test]
    fn fn_v_pastes_once_and_is_no_button() {
        let mut ev = dummy_source();
        let v = crate::key::code::KEY_V;
        ev.process_ev_key(true, KEY_CZ_FN, 1, false, None);
        ev.process_ev_key(true, v, 1, false, None);
        ev.process_ev_key(true, v, 2, false, None);
        // `Fn` may come up first. V still owes nothing but its release.
        ev.process_ev_key(true, KEY_CZ_FN, 0, false, None);
        ev.process_ev_key(true, v, 0, false, None);
        assert_eq!(ev.typed.pop_front(), Some(TypedEvent::CtrlChar('V')));
        assert!(ev.typed.is_empty() && ev.queue.is_empty());
        ev.process_ev_key(true, v, 1, false, None);
        assert_eq!(ev.typed.pop_front(), Some(TypedEvent::Char('v')));
    }

    #[test]
    fn the_backlight_is_read_only_while_a_key_is_held() {
        let mut ev = dummy_source();
        ev.repeat_held(|| panic!("no key is held"));
        // A key that wakes the panel does not repeat once the panel is lit.
        let key = DevKey { code: 108, is_tca8418: true, external: false };
        ev.repeat.edge(108, true, key, true, Instant::now());
        ev.repeat_held(|| true);
        assert!(!ev.repeat.armed());
    }

    #[test]
    fn wake_swallow_drops_held_repeats_and_release_then_passes_next_press() {
        let mut ev = dummy_source();
        // Press KEY_DOWN (108) while backlight is off
        ev.process_ev_key(true, 108, 1, true, None);
        assert!(ev.take_key_activity());
        ev.swallow_wake_and_clear();
        assert!(ev.queue.is_empty());
        assert!(ev.typed.is_empty());

        // Auto-repeat (value == 2) and release (value == 0) of the wake key must be swallowed
        ev.process_ev_key(true, 108, 2, false, None);
        ev.process_ev_key(true, 108, 0, false, None);
        assert!(ev.queue.is_empty());
        assert!(ev.typed.is_empty());
        assert!(!ev.take_key_activity());

        // Subsequent intentional press while screen is on works normally
        ev.process_ev_key(true, 108, 1, false, None);
        assert_eq!(ev.queue.pop_front(), Some(KeyEvent { key: FlipperKey::Down, down: true }));
    }

    #[test]
    fn fast_tap_completed_before_wake_clear_does_not_poison_next_release() {
        let mut ev = dummy_source();
        // Fast tap of KEY_5 (code 6 -> FlipperKey::View): press + release in same batch
        ev.process_ev_key(true, 6, 1, true, None);
        ev.process_ev_key(true, 6, 0, true, None);
        assert!(ev.take_key_activity());
        ev.swallow_wake_and_clear();
        assert!(ev.swallowed_codes.is_empty());

        // Next tap after screen wakes delivers both press and release intact
        ev.process_ev_key(true, 6, 1, false, None);
        ev.process_ev_key(true, 6, 0, false, None);
        assert_eq!(ev.queue.pop_front(), Some(KeyEvent { key: FlipperKey::View, down: true }));
        assert_eq!(ev.queue.pop_front(), Some(KeyEvent { key: FlipperKey::View, down: false }));
    }

    #[test]
    fn non_flipper_letter_key_signals_wake_activity_and_is_swallowed() {
        let mut ev = dummy_source();
        // KEY_T (20) has no FlipperKey mapping, yet must report wake activity and clear typed
        ev.process_ev_key(true, 20, 1, true, None);
        assert!(ev.queue.is_empty());
        assert_eq!(ev.typed.len(), 1);
        assert!(ev.take_key_activity());
        ev.swallow_wake_and_clear();
        assert!(ev.typed.is_empty());
        ev.process_ev_key(true, 20, 2, false, None);
        ev.process_ev_key(true, 20, 0, false, None);
        assert!(ev.typed.is_empty());
    }

    #[test]
    fn external_keyboard_types_instead_of_pressing_softkeys() {
        let mut ev = dummy_source();
        // `5`, `x`, `q`, Space, Tab and F8 are buttons on the keypad, not here.
        for code in [6u16, 45, 16, 57, 15, 66] {
            ev.process_external_key(code, 1, false, None);
            ev.process_external_key(code, 0, false, None);
        }
        assert!(ev.queue.is_empty(), "{:?}", ev.queue);
        let typed: Vec<_> = ev.typed.drain(..).collect();
        assert_eq!(
            typed,
            vec![
                TypedEvent::Char('5'),
                TypedEvent::Char('x'),
                TypedEvent::Char('q'),
                TypedEvent::Char(' '),
            ]
        );
        // The keypad still has them.
        ev.process_ev_key(true, 6, 1, false, None);
        assert_eq!(ev.queue.pop_front(), Some(KeyEvent { key: FlipperKey::View, down: true }));
    }

    #[test]
    fn external_arrows_enter_and_esc_move_through_the_shell() {
        let mut ev = dummy_source();
        for (code, key) in [(108u16, FlipperKey::Down), (28, FlipperKey::Ok), (1, FlipperKey::Back)]
        {
            ev.process_external_key(code, 1, false, None);
            ev.process_external_key(code, 0, false, None);
            assert_eq!(ev.queue.pop_front(), Some(KeyEvent { key, down: true }));
            assert_eq!(ev.queue.pop_front(), Some(KeyEvent { key, down: false }));
        }
    }

    #[test]
    fn passthrough_hands_the_app_raw_keys_and_keeps_arrows_as_buttons() {
        let mut ev = dummy_source();
        ev.set_ext_passthrough(Some(ExtNav::Buttons));
        ev.process_external_key(45, 1, false, None); // x
        ev.process_external_key(45, 2, false, None);
        ev.process_external_key(45, 0, false, None);
        assert!(ev.queue.is_empty());
        assert!(ev.typed.is_empty());
        let raw: Vec<_> = ev.ext.keys.drain(..).map(|r| (r.code, r.value)).collect();
        assert_eq!(raw, vec![(45, 1), (45, 0)]);

        ev.process_external_key(103, 1, false, None); // Up
        ev.process_external_key(103, 0, false, None);
        assert_eq!(ev.queue.pop_front(), Some(KeyEvent { key: FlipperKey::Up, down: true }));
        assert_eq!(ev.queue.pop_front(), Some(KeyEvent { key: FlipperKey::Up, down: false }));
        assert!(ev.ext.keys.is_empty());

        // Shift+Up is the app's, all of it.
        ev.process_external_key(KEY_LEFTSHIFT, 1, false, None);
        ev.process_external_key(103, 1, false, None);
        ev.process_external_key(103, 0, false, None);
        ev.process_external_key(KEY_LEFTSHIFT, 0, false, None);
        assert!(ev.queue.is_empty());
        let raw: Vec<_> = ev.ext.keys.drain(..).map(|r| r.code).collect();
        assert_eq!(raw, vec![KEY_LEFTSHIFT, 103, 103, KEY_LEFTSHIFT]);

        ev.set_ext_passthrough(None);
        ev.process_external_key(45, 1, false, None);
        assert!(ev.ext.keys.is_empty());
        assert_eq!(ev.typed.pop_front(), Some(TypedEvent::Char('x')));
    }

    #[test]
    fn an_app_that_is_typed_into_gets_external_arrows_and_enter_too() {
        const KEYS: [u16; 6] = [103, 108, 105, 106, 28, 96];
        let tap = |ev: &mut EvdevSource, code| {
            ev.process_external_key(code, 1, false, None);
            ev.process_external_key(code, 0, false, None);
        };
        let raw = |ev: &mut EvdevSource| -> Vec<_> {
            ev.ext.keys.drain(..).map(|r| (r.code, r.value)).collect()
        };
        for to in [ExtNav::Typed, ExtNav::TypedWithEsc] {
            let mut ev = dummy_source();
            ev.set_ext_passthrough(Some(to));
            for code in KEYS {
                tap(&mut ev, code);
                assert_eq!(raw(&mut ev), [(code, 1), (code, 0)], "{to:?}");
            }
            assert!(ev.queue.is_empty() && ev.typed.is_empty());
            tap(&mut ev, KEY_ESC);
            if to == ExtNav::Typed {
                let key = FlipperKey::Back;
                assert_eq!(
                    ev.queue.drain(..).collect::<Vec<_>>(),
                    [KeyEvent { key, down: true }, KeyEvent { key, down: false }]
                );
                assert!(raw(&mut ev).is_empty());
            } else {
                assert_eq!(raw(&mut ev), [(KEY_ESC, 1), (KEY_ESC, 0)]);
                assert!(ev.queue.is_empty());
            }
        }
    }

    #[test]
    fn an_external_key_comes_up_where_it_went_down() {
        let mut ev = dummy_source();
        ev.set_ext_passthrough(Some(ExtNav::Buttons));
        ev.process_external_key(103, 1, false, None);
        ev.set_ext_passthrough(Some(ExtNav::TypedWithEsc));
        ev.process_external_key(103, 0, false, None);
        assert_eq!(ev.queue.len(), 2);
        assert!(ev.ext.keys.is_empty());

        ev.queue.clear();
        ev.process_external_key(103, 1, false, None);
        ev.set_ext_passthrough(Some(ExtNav::Buttons));
        ev.process_external_key(103, 0, false, None);
        assert!(ev.queue.is_empty());
        assert_eq!(ev.ext.keys.iter().map(|r| r.value).collect::<Vec<_>>(), [1, 0]);
    }

    #[test]
    fn external_keys_belong_to_the_desktop_while_it_has_them() {
        let mut ev = dummy_source();
        ev.ext.desktop_owns = true;
        ev.process_external_key(108, 1, false, None);
        ev.process_external_key(30, 1, false, None);
        assert!(ev.queue.is_empty());
        assert!(ev.typed.is_empty());
        assert!(!ev.take_key_activity());
        // The keypad is still the handheld's.
        ev.process_ev_key(true, 108, 1, false, None);
        assert_eq!(ev.queue.pop_front(), Some(KeyEvent { key: FlipperKey::Down, down: true }));
    }
}
