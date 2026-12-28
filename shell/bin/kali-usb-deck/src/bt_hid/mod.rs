//! USB & Bluetooth HID Deck (`kali-usb-deck --bt-hid`) for M5Stack CardputerZero.
//!
//! Forwards CardputerZero's physical 46-key keyboard (`a-z`, `A-Z`, `0-9`, `Sym`
//! symbols, `Ctrl` chords, `Enter`, `Backspace`, `Delete`, and `Fn+Arrows`) directly
//! over USB-C or Bluetooth LE HID without an on-screen virtual keyboard.
//!
//! It starts connected to nothing: a USB-C connection stops the USB network and the
//! header's 5V power, and a Bluetooth one advertises, so either is the user's to ask
//! for, with `Enter` (or `Fn+5`) once the page has said so. `Fn+5` lets the host go
//! again. `Fn+6` toggles between Live Keyboard mode and Mouse + Media mode; `Fn+8` lets
//! go of one host and picks the other; `Fn+4` and `Esc` close the app.
//!
//! With a host, `Esc` and `Tab` are typed there too, so there `Esc` closes the app only
//! when it is held.

mod bt;
pub(crate) mod hid;
mod usb;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use flipctl_app::{EvdevSource, Key, StatusSource, Touch, TouchpadSource, TypedEvent};
use slint::ComponentHandle;

use self::bt::Bluetooth;
use self::usb::Usb;
use crate::flipctl_pages::{BtHidWindow, FlipperTheme, PanelStatus};
use crate::passive;
use crate::usb_arsenal::UsbArsenal;

const TAP: Duration = Duration::from_millis(250);
const TAP_TRAVEL: i32 = 40;
const MOUSE_STEP: i8 = 14;
/// How often Passive and what a USB connection would stop are looked at.
const LOOK: Duration = Duration::from_secs(1);
const IDLE: &str = "idle";
const FAILED: &str = "failed";
const PRESS_ENTER: &str = "Enter: Connect";

/// Where czctl and this app leave notes for each other (`cz/app_notes.rs` in czctl).
/// `keys` keeps `Esc` and `Tab` for this app, `behind` says another screen has the keys.
fn note(name: &str) -> Option<PathBuf> {
    std::env::var_os("FLIPCTL_HOSTED")?;
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    Some(dir.join(format!("{name}-{}", std::process::id())))
}

/// How long `Esc` is held to quit, which is a setting.
fn esc_hold() -> Duration {
    let saved = flipctl_app::xdg::read_pref(cz_hub::esc_hold::PREF);
    Duration::from_millis(cz_hub::esc_hold::parse(saved.as_deref()).into())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Link {
    Usb,
    Bluetooth,
}

struct Stroke {
    at: Instant,
    last: (i32, i32),
    travel: i32,
}

struct State {
    usb: Option<Usb>,
    bt: Option<Bluetooth>,
    ev: Option<EvdevSource>,
    pad: Option<TouchpadSource>,
    pointer: hid::Pointer,
    stroke: Option<Stroke>,
    /// False = physical QWERTY keyboard forwarding; true = Mouse + Media mode.
    to_host: bool,
    link: Link,
    state: String,
    port: String,
    last_sent: String,
    /// What connecting over USB-C would stop, for the page to say first.
    pauses: String,
    looked: Instant,
    passive: fn() -> bool,
    /// `Esc` is down, and is typed when it comes up or the next key goes down.
    esc: bool,
    /// Whether another screen had the keys at the last look.
    behind: bool,
    /// Whether czctl was told that this app keeps `Esc` and `Tab`.
    keeps: Option<bool>,
}

/// What the `hid` claim takes away for as long as it is held.
fn pauses(gadget: bool, header_5v: bool) -> String {
    match (gadget, header_5v) {
        (true, true) => "Pauses USB network (10.55.0.1), Cap 5V".into(),
        (true, false) => "Pauses USB network (10.55.0.1)".into(),
        (false, true) => "Pauses Cap 5V power".into(),
        (false, false) => String::new(),
    }
}

fn pauses_now() -> String {
    let rail = std::fs::read_to_string("/sys/class/leds/ext_5v_out/brightness");
    let header_5v = rail.is_ok_and(|v| v.trim().parse().is_ok_and(|v: u32| v > 0));
    pauses(UsbArsenal::active_mode() != "off", header_5v)
}

impl State {
    /// Connected to nothing: see the module's notes.
    fn new() -> State {
        let port = flipctl_app::device_port_name();
        #[cfg(not(test))]
        let mut ev = EvdevSource::open().ok();
        #[cfg(test)]
        let mut ev: Option<EvdevSource> = None;
        if let Some(ev) = ev.as_mut() {
            ev.type_tab(true);
        }
        State {
            usb: None,
            bt: None,
            ev,
            pad: TouchpadSource::open().ok(),
            pointer: hid::Pointer::default(),
            stroke: None,
            to_host: false,
            link: Link::Usb,
            state: IDLE.into(),
            port: if port.is_empty() { "USB-C".into() } else { port },
            last_sent: PRESS_ENTER.into(),
            pauses: pauses_now(),
            looked: Instant::now(),
            passive: passive::active,
            esc: false,
            behind: false,
            keeps: None,
        }
    }

    /// Whether a host is connected to, or being connected to.
    fn live(&self) -> bool {
        self.usb.is_some() || self.bt.is_some()
    }

    fn locked(&self) -> bool {
        self.link == Link::Bluetooth && (self.passive)()
    }

    /// Let go of the host. Closing the claim puts the USB network, the 5V power and
    /// the radio back as they were.
    fn release(&mut self, state: &str, note: &str) {
        self.usb = None;
        self.bt = None;
        self.stroke = None;
        self.pointer.reset();
        self.esc = false;
        self.state = state.into();
        self.last_sent = note.into();
    }

    /// Tell czctl whose keys `Esc` and `Tab` are.
    fn keep_keys(&mut self, keep: bool) {
        if self.keeps == Some(keep) {
            return;
        }
        self.keeps = Some(keep);
        if let Some(note) = note("keys") {
            let _ = if keep { std::fs::write(note, "") } else { std::fs::remove_file(note) };
        }
    }

    fn connect(&mut self) {
        if self.live() {
            return;
        }
        if self.locked() {
            self.release(passive::LOCKED, passive::WHY);
            return;
        }
        match self.link {
            Link::Usb => self.usb = Some(Usb::start()),
            Link::Bluetooth => self.bt = Some(Bluetooth::start()),
        }
        self.state = "starting".into();
        self.last_sent = format!("Connecting to {}", self.link_name());
    }

    fn link_name(&self) -> String {
        match self.link {
            Link::Usb => self.port.clone(),
            Link::Bluetooth => "Bluetooth".into(),
        }
    }

    /// The soft keys, which are `Fn+4` to `Fn+8` here: the bare digits are typed.
    fn buttons(&self) -> [&'static str; 5] {
        let connect = match (self.live(), self.locked()) {
            (true, _) => "Disconn",
            (false, true) => passive::LOCKED,
            (false, false) => "Connect",
        };
        let mode = if self.to_host { "Keys" } else { "Mouse" };
        let other = if self.link == Link::Usb { "BT" } else { "USB" };
        ["Close", connect, mode, "", other]
    }

    fn hint(&self) -> &str {
        match (self.live(), self.link) {
            (false, Link::Usb) => &self.pauses,
            (false, Link::Bluetooth) if self.locked() => "Off while Passive is on",
            (false, Link::Bluetooth) => "Visible to nearby devices while open",
            (true, _) if self.to_host => "Arrows move, Enter clicks, 5/7 volume",
            (true, _) => "Esc and Tab are typed. Hold Esc to close.",
        }
    }

    /// Connect, or let the host go.
    fn connect_or_release(&mut self) {
        if self.live() {
            self.release(IDLE, PRESS_ENTER);
        } else {
            self.connect();
        }
    }

    fn toggle_mode(&mut self) {
        self.to_host = !self.to_host;
        self.stroke = None;
        self.pointer.reset();
        if self.live() {
            self.last_sent = "Ready".into();
        }
    }

    /// The other host, not connected to yet: what that would stop is said first.
    fn switch(&mut self) {
        self.link = if self.link == Link::Usb { Link::Bluetooth } else { Link::Usb };
        self.pauses = pauses_now();
        if self.locked() {
            self.release(passive::LOCKED, passive::WHY);
        } else {
            self.release(IDLE, PRESS_ENTER);
        }
    }

    fn send(&mut self, report: &[u8]) {
        if let Some(usb) = self.usb.as_mut() {
            usb.send(report);
        }
        if let Some(bt) = self.bt.as_mut() {
            bt.send(report);
        }
    }

    fn tap_key(&mut self, modifiers: u8, keycode: u8) {
        self.send(&hid::keyboard(modifiers, keycode));
        self.send(&hid::keyboard(0, 0));
    }

    fn tap_consumer(&mut self, usage: u16) {
        self.send(&hid::consumer(usage));
        self.send(&hid::consumer(0));
    }

    fn type_esc(&mut self) {
        if std::mem::take(&mut self.esc) {
            self.tap_key(0, hid::ESCAPE);
            self.last_sent = "Sent: Esc".into();
        }
    }

    /// Type the `Esc` that came up. False when it is `down` for long enough to quit.
    fn esc_up(&mut self, down: Option<Duration>, quits: Duration) -> bool {
        match down {
            Some(held) if self.esc => held < quits,
            _ => {
                self.type_esc();
                true
            }
        }
    }

    fn handle_typed(&mut self, tev: TypedEvent) -> bool {
        self.type_esc();
        match tev {
            TypedEvent::Esc => {
                self.esc = self.live();
                return self.esc;
            }
            TypedEvent::F4 => return false,
            TypedEvent::F5 => {
                self.connect_or_release();
                return true;
            }
            TypedEvent::F6 => {
                self.toggle_mode();
                return true;
            }
            TypedEvent::F8 => {
                self.switch();
                return true;
            }
            _ => {}
        }

        if !self.live() {
            if tev == TypedEvent::Enter {
                self.connect();
            }
            return true;
        }
        if let TypedEvent::Tab { shift } = tev {
            self.tap_key(if shift { hid::SHIFT } else { 0 }, hid::TAB);
            self.last_sent = if shift { "Sent: Shift+Tab".into() } else { "Sent: Tab".into() };
            return true;
        }
        if !self.to_host {
            match tev {
                TypedEvent::Char(ch) => {
                    if let Some((mods, keycode)) = hid::usage(ch) {
                        self.tap_key(mods, keycode);
                        self.last_sent =
                            if ch == ' ' { "Sent: Space".into() } else { format!("Sent: '{ch}'") };
                    }
                }
                TypedEvent::CtrlChar(ch) => {
                    if let Some((_, keycode)) = hid::usage(ch) {
                        self.tap_key(hid::CTRL, keycode);
                        self.last_sent = format!("Sent: Ctrl+{}", ch.to_ascii_uppercase());
                    }
                }
                TypedEvent::Enter => {
                    self.tap_key(0, hid::ENTER);
                    self.last_sent = "Sent: Enter".into();
                }
                TypedEvent::Backspace => {
                    self.tap_key(0, hid::BACKSPACE);
                    self.last_sent = "Sent: Backspace".into();
                }
                TypedEvent::Delete => {
                    self.tap_key(0, hid::DELETE);
                    self.last_sent = "Sent: Delete".into();
                }
                TypedEvent::Left => {
                    self.tap_key(0, hid::LEFT);
                    self.last_sent = "Sent: Left".into();
                }
                TypedEvent::Right => {
                    self.tap_key(0, hid::RIGHT);
                    self.last_sent = "Sent: Right".into();
                }
                TypedEvent::Up => {
                    self.tap_key(0, hid::UP);
                    self.last_sent = "Sent: Up".into();
                }
                TypedEvent::Down => {
                    self.tap_key(0, hid::DOWN);
                    self.last_sent = "Sent: Down".into();
                }
                TypedEvent::PageUp => {
                    self.tap_key(0, hid::PAGE_UP);
                    self.last_sent = "Sent: Page Up".into();
                }
                TypedEvent::PageDown => {
                    self.tap_key(0, hid::PAGE_DOWN);
                    self.last_sent = "Sent: Page Down".into();
                }
                TypedEvent::Home => {
                    self.tap_key(0, hid::HOME);
                    self.last_sent = "Sent: Home".into();
                }
                TypedEvent::End => {
                    self.tap_key(0, hid::END);
                    self.last_sent = "Sent: End".into();
                }
                TypedEvent::Esc
                | TypedEvent::Tab { .. }
                | TypedEvent::F4
                | TypedEvent::F5
                | TypedEvent::F6
                | TypedEvent::F7
                | TypedEvent::F8 => {}
            }
        } else {
            match tev {
                TypedEvent::Up | TypedEvent::Char('f' | 'F' | 'w' | 'W' | 'k' | 'K') => {
                    self.send(&hid::mouse(0, 0, -MOUSE_STEP, 0));
                    self.last_sent = "Mouse: Up".into();
                }
                TypedEvent::Down | TypedEvent::Char('x' | 'X' | 's' | 'S' | 'j' | 'J') => {
                    self.send(&hid::mouse(0, 0, MOUSE_STEP, 0));
                    self.last_sent = "Mouse: Down".into();
                }
                TypedEvent::Left | TypedEvent::Char('z' | 'Z' | 'a' | 'A' | 'h' | 'H') => {
                    self.send(&hid::mouse(0, -MOUSE_STEP, 0, 0));
                    self.last_sent = "Mouse: Left".into();
                }
                TypedEvent::Right | TypedEvent::Char('c' | 'C' | 'd' | 'D' | 'l' | 'L') => {
                    self.send(&hid::mouse(0, MOUSE_STEP, 0, 0));
                    self.last_sent = "Mouse: Right".into();
                }
                TypedEvent::Enter | TypedEvent::Char(' ') => {
                    self.send(&hid::mouse(1, 0, 0, 0));
                    self.send(&hid::mouse(0, 0, 0, 0));
                    self.last_sent = "Mouse: Left Click".into();
                }
                TypedEvent::Backspace => {
                    self.send(&hid::mouse(2, 0, 0, 0));
                    self.send(&hid::mouse(0, 0, 0, 0));
                    self.last_sent = "Mouse: Right Click".into();
                }
                TypedEvent::Char('7' | '+' | '=') => {
                    self.tap_consumer(hid::VOLUME_UP);
                    self.last_sent = "Media: Volume +".into();
                }
                TypedEvent::Char('5' | '-' | '_') => {
                    self.tap_consumer(hid::VOLUME_DOWN);
                    self.last_sent = "Media: Volume -".into();
                }
                _ => {}
            }
        }
        true
    }

    fn touch(&mut self, t: Touch) -> bool {
        if !self.live() {
            return false;
        }
        let previous = self.stroke.as_ref().map(|s| s.last);
        if t.down {
            let stroke = self.stroke.get_or_insert(Stroke {
                at: Instant::now(),
                last: (t.x, t.y),
                travel: 0,
            });
            stroke.travel += (t.x - stroke.last.0).abs() + (t.y - stroke.last.1).abs();
            stroke.last = (t.x, t.y);
            if let Some((x, y)) = previous {
                for (dx, dy) in self.pointer.moved(t.x - x, t.y - y) {
                    self.send(&hid::mouse(0, dx, dy, 0));
                }
            }
            return false;
        }
        let tap = self.stroke.take().is_some_and(|s| s.at.elapsed() < TAP && s.travel < TAP_TRAVEL);
        self.pointer.reset();
        if tap {
            self.send(&hid::mouse(1, 0, 0, 0));
            self.send(&hid::mouse(0, 0, 0, 0));
            self.last_sent = "Mouse: Left Click".into();
            return true;
        }
        false
    }

    /// Once a second: end a Bluetooth connection when Passive comes on, and
    /// unlock the page when it goes off. True when the page changed.
    fn look(&mut self) -> bool {
        let locked = self.locked();
        if locked && (self.live() || self.state != passive::LOCKED) {
            self.release(passive::LOCKED, passive::WHY);
            return true;
        }
        if !locked && self.state == passive::LOCKED {
            self.release(IDLE, PRESS_ENTER);
            return true;
        }
        let pauses = if self.live() { self.pauses.clone() } else { pauses_now() };
        std::mem::replace(&mut self.pauses, pauses) != self.pauses
    }

    fn poll(&mut self) -> (bool, bool) {
        let looked = self.looked.elapsed() >= LOOK && {
            self.looked = Instant::now();
            self.look()
        };
        if self.ev.as_mut().is_some_and(EvdevSource::swallow_if_backlight_off) {
            return (true, looked);
        }
        // What is typed in the switcher or on the lock screen is not for the host, nor is
        // what is left of it when this app comes back.
        let behind = note("behind").is_some_and(|note| note.exists());
        if std::mem::replace(&mut self.behind, behind) || behind {
            self.esc = false;
            if let Some(ev) = self.ev.as_mut() {
                ev.clear_queues();
            }
        }
        let mut alive = true;
        let mut changed = looked;
        while let Some(tev) = self.ev.as_mut().and_then(EvdevSource::poll_typed) {
            changed = true;
            if !self.handle_typed(tev) {
                alive = false;
                break;
            }
        }
        if let Some(ev) = self.ev.as_mut() {
            ev.discard_navigation();
            let down = ev.esc_down_for();
            if self.esc {
                alive &= self.esc_up(down, esc_hold());
                changed |= !self.esc;
            }
        }
        let state = match (self.usb.as_mut(), self.bt.as_ref()) {
            (Some(usb), _) => {
                usb.poll();
                usb.state()
            }
            (None, Some(bt)) => bt.state(),
            (None, None) => self.state.clone(),
        };
        if state == FAILED && self.live() {
            self.release(FAILED, "Enter: Try again");
            changed = true;
        } else if state != self.state {
            if state == "ready" {
                self.last_sent = "Ready".into();
            } else if self.state == "ready" {
                self.last_sent = "The host went away".into();
            }
            self.state = state;
            changed = true;
        }
        self.keep_keys(self.live());
        (alive, changed)
    }
}

fn apply(ui: &BtHidWindow, s: &State) {
    ui.set_to_host(s.to_host);
    ui.set_link(s.link_name().as_str().into());
    ui.set_state(s.state.as_str().into());
    ui.set_last_sent(s.last_sent.as_str().into());
    ui.set_hint(s.hint().into());
    let buttons: Vec<slint::SharedString> = s.buttons().iter().map(|&b| b.into()).collect();
    ui.set_buttons(slint::ModelRc::new(slint::VecModel::from(buttons)));
}

fn key(s: &mut State, key: Key, down: bool) -> bool {
    if !down {
        return true;
    }
    match key {
        Key::Escape | Key::Back => return false,
        Key::Ptt | Key::Power => s.toggle_mode(),
        Key::Run => s.switch(),
        Key::Up => {
            let _ = s.handle_typed(TypedEvent::Up);
        }
        Key::Down => {
            let _ = s.handle_typed(TypedEvent::Down);
        }
        Key::PageUp => {
            let _ = s.handle_typed(TypedEvent::PageUp);
        }
        Key::PageDown => {
            let _ = s.handle_typed(TypedEvent::PageDown);
        }
        Key::Home => {
            let _ = s.handle_typed(TypedEvent::Home);
        }
        Key::End => {
            let _ = s.handle_typed(TypedEvent::End);
        }
        Key::Left => {
            let _ = s.handle_typed(TypedEvent::Left);
        }
        Key::Right => {
            let _ = s.handle_typed(TypedEvent::Right);
        }
        Key::Ok => {
            let _ = s.handle_typed(TypedEvent::Enter);
        }
        Key::Edit => {
            let _ = s.handle_typed(TypedEvent::Backspace);
        }
        Key::View => s.connect_or_release(),
    }
    true
}

/// A key from Web KVM that is typed on the host rather than going back here.
fn typed_from_slint(text: &str) -> Option<TypedEvent> {
    use slint::platform::Key as K;
    match text.chars().next()? {
        c if c == char::from(K::Escape) => Some(TypedEvent::Esc),
        c if c == char::from(K::Backspace) => Some(TypedEvent::Backspace),
        c @ ('q' | 'Q') => Some(TypedEvent::Char(c)),
        _ => None,
    }
}

pub fn run() -> Result<(), slint::PlatformError> {
    let ui = BtHidWindow::new()?;
    let mut cur_theme = flipctl_app::theme_choice::load();
    flipctl_app::apply_slint_palette!(ui.global::<FlipperTheme>(), cur_theme.palette());
    let state = Rc::new(RefCell::new(State::new()));
    apply(&ui, &state.borrow());

    let mut status = StatusSource::new(Duration::from_secs(2));
    flipctl_app::apply_status!(&ui, PanelStatus, status.current());

    let tick = slint::Timer::default();
    let ticking = ui.as_weak();
    let ticked = Rc::clone(&state);
    tick.start(slint::TimerMode::Repeated, Duration::from_millis(30), move || {
        let Some(ui) = ticking.upgrade() else { return };
        let mut s = ticked.borrow_mut();
        let (alive, mut changed) = s.poll();
        if !alive {
            let _ = slint::quit_event_loop();
            return;
        }
        while let Some(t) = s.pad.as_mut().and_then(TouchpadSource::poll) {
            changed |= s.touch(t);
        }
        if changed {
            apply(&ui, &s);
        }
        if let Some(now) = status.poll() {
            let next_theme = flipctl_app::theme_choice::load();
            if next_theme != cur_theme {
                cur_theme = next_theme;
                flipctl_app::apply_slint_palette!(ui.global::<FlipperTheme>(), cur_theme.palette());
            }
            flipctl_app::apply_status!(&ui, PanelStatus, now);
        }
    });

    let keys = ui.as_weak();
    let keyed = Rc::clone(&state);
    ui.on_keyed(move |text, down| {
        let Some(ui) = keys.upgrade() else { return };
        let mut s = keyed.borrow_mut();
        if let Some(tev) = typed_from_slint(text.as_str()).filter(|_| s.live()) {
            if down {
                let _ = s.handle_typed(tev);
                s.type_esc();
                apply(&ui, &s);
            }
            return;
        }
        let Some(pressed) = Key::from_slint(text.as_str()) else { return };
        if !key(&mut s, pressed, down) {
            let _ = slint::quit_event_loop();
            return;
        }
        apply(&ui, &s);
    });

    let ran = ui.run();
    let mut s = state.borrow_mut();
    s.keep_keys(false);
    if let Some(bt) = s.bt.take() {
        bt.close();
    }
    ran
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot(s: &State) -> Vec<u8> {
        let window = flipctl_app::render::panel();
        let ui = BtHidWindow::new().expect("create BtHidWindow");
        let cur = flipctl_app::theme_choice::load();
        flipctl_app::apply_slint_palette!(ui.global::<FlipperTheme>(), cur.palette());
        apply(&ui, s);
        ui.show().expect("show");
        let frame = flipctl_app::render::frame(&window);
        assert_eq!(
            frame.len(),
            usize::from(flipctl_app::theme::PANEL_W) * usize::from(flipctl_app::theme::PANEL_H) * 3
        );
        frame
    }

    fn idle(passive: fn() -> bool) -> State {
        State { passive, port: "USB-C1".into(), ..State::new() }
    }

    #[test]
    fn both_modes_draw_and_type_directly() {
        let mut s = idle(|| false);
        shot(&s);
        s.usb = Some(Usb::start());
        s.state = "ready".into();
        assert!(s.handle_typed(TypedEvent::Char('k')));
        assert_eq!(s.last_sent, "Sent: 'k'");
        shot(&s);
        assert!(s.handle_typed(TypedEvent::F6));
        assert!(s.to_host);
        s.link = Link::Bluetooth;
        s.state = "waiting".into();
        shot(&s);
        s.to_host = false;
        s.state = FAILED.into();
        shot(&s);
        assert!(!s.handle_typed(TypedEvent::F4));
        assert!(!key(&mut s, Key::Escape, true));
    }

    #[test]
    fn esc_and_tab_are_typed_on_a_host_and_a_held_esc_quits() {
        const QUITS: Duration = Duration::from_millis(1600);
        let ms = |n| Some(Duration::from_millis(n));
        let mut s = idle(|| false);
        assert!(!s.handle_typed(TypedEvent::Esc), "with no host, Esc closes the app");
        assert!(s.handle_typed(TypedEvent::Tab { shift: false }));
        assert_eq!(s.last_sent, PRESS_ENTER);

        let (bt, sent) = Bluetooth::for_test();
        s.link = Link::Bluetooth;
        s.bt = Some(bt);
        s.state = "ready".into();
        let keys = || -> Vec<(u8, u8)> {
            let reports: Vec<Vec<u8>> = sent.try_iter().collect();
            // Every key that goes down comes up.
            assert!(reports.iter().skip(1).step_by(2).all(|r| r[1..] == [0; 8]));
            reports.iter().step_by(2).map(|r| (r[1], r[3])).collect()
        };
        assert!(s.handle_typed(TypedEvent::Tab { shift: false }));
        assert!(s.handle_typed(TypedEvent::Tab { shift: true }));
        assert_eq!(keys(), [(0, 0x2b), (hid::SHIFT, 0x2b)]);

        assert!(s.handle_typed(TypedEvent::Esc));
        assert!(s.esc_up(ms(300), QUITS));
        assert!(keys().is_empty(), "it may still be held to quit");
        assert!(s.esc_up(None, QUITS));
        assert_eq!(keys(), [(0, 0x29)]);
        assert_eq!(s.last_sent, "Sent: Esc");
        assert!(s.esc_up(None, QUITS));
        assert!(keys().is_empty(), "once");

        assert!(s.handle_typed(TypedEvent::Esc));
        assert!(s.handle_typed(TypedEvent::Char(':')));
        assert_eq!(keys(), [(0, 0x29), (hid::SHIFT, 0x33)], "in the order they were typed");

        assert!(s.handle_typed(TypedEvent::Esc));
        assert!(!s.esc_up(ms(1600), QUITS));
        assert!(keys().is_empty(), "the one that quits is not typed");
    }

    #[test]
    fn a_connected_host_can_be_let_go() {
        for link in [Link::Usb, Link::Bluetooth] {
            let mut s = idle(|| false);
            s.link = link;
            match link {
                Link::Usb => s.usb = Some(Usb::start()),
                Link::Bluetooth => s.bt = Some(Bluetooth::for_test().0),
            }
            s.state = "ready".into();
            assert_eq!(s.buttons()[1], "Disconn");
            shot(&s);
            assert!(s.handle_typed(TypedEvent::F5));
            assert!(!s.live());
            assert_eq!((s.state.as_str(), s.last_sent.as_str()), (IDLE, PRESS_ENTER));
            assert_eq!(s.buttons()[1], "Connect");
        }
    }

    #[test]
    fn a_host_that_goes_away_is_waited_for() {
        let mut s = idle(|| false);
        let (bt, _sent) = Bluetooth::for_test();
        s.link = Link::Bluetooth;
        s.state = "ready".into();
        s.bt = Some(bt);
        s.poll();
        assert_eq!((s.state.as_str(), s.last_sent.as_str()), ("waiting", "The host went away"));
        assert!(s.live(), "it can come back");
    }

    #[test]
    fn nothing_is_claimed_until_it_is_asked_for() {
        let mut s = idle(|| false);
        assert!(!s.live());
        assert_eq!(s.buttons(), ["Close", "Connect", "Mouse", "", "BT"]);
        for typed in [TypedEvent::Char('8'), TypedEvent::Up, TypedEvent::F6, TypedEvent::F6] {
            assert!(s.handle_typed(typed));
            assert!(!s.live());
        }
        assert_eq!(s.last_sent, PRESS_ENTER);
        // Picking the other host connects to neither.
        assert!(s.handle_typed(TypedEvent::F8));
        assert!(s.link == Link::Bluetooth && !s.live());
        assert!(s.handle_typed(TypedEvent::F8));
        assert!(s.link == Link::Usb && !s.live());
        assert!(s.handle_typed(TypedEvent::Enter));
        assert!(s.usb.is_some() && s.bt.is_none());
        assert_eq!(s.buttons(), ["Close", "Disconn", "Mouse", "", "BT"]);
    }

    #[test]
    fn passive_never_starts_bluetooth() {
        let mut s = idle(|| true);
        assert_eq!(s.buttons()[1], "Connect", "USB-C is not a radio");
        assert!(s.handle_typed(TypedEvent::F8));
        assert_eq!(s.buttons(), ["Close", "[LOCKED]", "Mouse", "", "USB"]);
        assert_eq!((s.state.as_str(), s.last_sent.as_str()), (passive::LOCKED, passive::WHY));
        for typed in [TypedEvent::Enter, TypedEvent::F5] {
            assert!(s.handle_typed(typed));
            assert!(!s.live());
        }
        assert!(key(&mut s, Key::View, true));
        assert!(!s.live());
        shot(&s);
        s.passive = || false;
        assert!(s.look());
        assert_eq!((s.state.as_str(), s.last_sent.as_str()), (IDLE, PRESS_ENTER));
        s.passive = || true;
        assert!(s.look(), "coming on, it ends what Bluetooth was doing");
        assert_eq!(s.state, passive::LOCKED);
    }

    #[test]
    fn the_page_says_what_usb_would_stop() {
        assert_eq!(pauses(false, false), "");
        assert!(pauses(true, false).contains("10.55.0.1"));
        assert!(pauses(true, true).contains("Cap 5V"));
        // The hint's row holds this many letters.
        assert!(pauses(true, true).len() <= 48);
    }
}
