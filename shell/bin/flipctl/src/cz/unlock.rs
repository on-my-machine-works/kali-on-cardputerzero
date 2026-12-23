//! The password prompt of a sealed lock, the one that confirms the password
//! before a lock may be sealed at all, and the one that changes it.
//!
//! A sealed lock first shows the lock screen a plain lock does, "Press TAB or
//! ENTER", alone on the panel; the password field follows those keys, and Esc in it
//! goes back to the lock screen. A change asks for the current password, checked
//! as an unlock is (wrong ones count the same), then the new one twice.
//!
//! Like a sudo question it has a private frame and the keyboard to itself (the
//! caller holds the grab): nothing typed reaches a terminal, an app, Web KVM or a
//! frame anybody else is shown. The field is drawn over nothing, so a locked device
//! shows no address, status or menu around it.
pub use super::prompt::Purpose;
use super::{
    backlight::Backlight,
    direct_kbd::apply_typed_to_text_input,
    fb_handoff::PanelOut,
    lock,
    prompt::{Kind, Reveal},
    security,
    vault::{self, Answer},
};
use flipper_ui::{
    admin::{self, Zeroizing},
    evdev::{EvdevSource, TypedEvent},
    keyboard::TextInput,
    pixel::Gray8,
    slint_render::render_into,
    ui::{Root, Screen},
    Frame, InputSource, Rect, PANEL_H, PANEL_W,
};
use slint::{platform::software_renderer::MinimalSoftwareWindow, ModelRc, SharedString, VecModel};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// With no key for this long the prompt goes away, and a sealed panel dark again.
const IDLE: Duration = Duration::from_secs(30);

/// What a sealed lock is showing.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum Stage {
    /// The lock screen: the banner, its soft key, and nothing else. Lit as long as a
    /// plain lock's is for a key that does not unlock.
    Banner,
    /// The password field.
    Password,
    /// A change: the new password.
    New,
    /// A change: the new password again.
    Again,
}

impl Stage {
    fn idle(self) -> Duration {
        match self {
            Stage::Banner => lock::LOCK_AWAKE,
            Stage::Password | Stage::New | Stage::Again => IDLE,
        }
    }

    fn show(self, screen: &Root) {
        match self {
            Stage::Banner => {
                let lines: Vec<SharedString> = lock::BANNER.iter().map(|l| (*l).into()).collect();
                screen.set_curtain(true);
                screen.set_modal_lines(ModelRc::new(VecModel::from(lines)));
                screen.set_modal_left("".into());
                screen.set_modal_right("Unlock".into());
            }
            Stage::Password | Stage::New | Stage::Again => {
                screen.set_curtain(false);
                screen.set_modal_lines(ModelRc::default());
                screen.set_modal_left("".into());
                screen.set_modal_right("".into());
            }
        }
        screen.set_screen(Screen::TextInput);
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    Edit,
    Submit,
    Cancel,
}

struct Entry {
    input: TextInput,
    reveal: Reveal,
    /// Typed into since the last wrong answer: the hint stops saying it was wrong.
    edited: bool,
}

impl Drop for Entry {
    fn drop(&mut self) {
        admin::clear(&mut self.input.text);
    }
}

impl Entry {
    fn new(purpose: Purpose) -> Self {
        Self::titled(match purpose {
            Purpose::Unlock => "Device locked",
            Purpose::Confirm => "Password lock",
            Purpose::Change | Purpose::ChangeVnc | Purpose::Apply => "Login password",
            Purpose::OpenVault | Purpose::ChangeVault | Purpose::LinkVault | Purpose::WipePin => {
                "Storage vault"
            }
            Purpose::NewVault => "New passphrase",
        })
    }

    fn titled(title: &str) -> Self {
        let mut input = TextInput::draft(title, "");
        // Avoid reallocating a partly typed secret.
        input.text.reserve(admin::MAX_PASSWORD + 4);
        Self { input, reveal: Reveal::Masked, edited: false }
    }

    fn key(&mut self, key: TypedEvent, kind: Kind) -> Step {
        match key {
            TypedEvent::Esc => return Step::Cancel,
            TypedEvent::Enter if kind.warning(&self.input.text).is_empty() && !kind.busy() => {
                return Step::Submit
            }
            TypedEvent::Enter | TypedEvent::F8 => return Step::Edit,
            TypedEvent::Char(c)
                if c.is_control() || self.input.text.len() > admin::MAX_PASSWORD => {}
            TypedEvent::CtrlChar('u') => {
                self.edited = true;
                admin::clear(&mut self.input.text);
                self.input.clear_line();
                self.input.text.reserve(admin::MAX_PASSWORD + 4);
            }
            _ => {
                self.edited = true;
                apply_typed_to_text_input(&mut self.input, key, false);
            }
        }
        Step::Edit
    }
}

pub use super::security::Change;

#[derive(Default)]
struct Outcome {
    accepted: bool,
    change: Option<Change>,
    password: Option<Zeroizing<String>>,
    failed: Option<String>,
}

pub struct Panel<'a> {
    pub screen: &'a Root,
    pub window: &'a MinimalSoftwareWindow,
    /// Grabbed by the caller for as long as this runs.
    pub input: &'a mut EvdevSource,
    pub sink: &'a mut PanelOut,
    pub backlight: &'a mut Backlight,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Preview {
    Login,
    NewVnc,
    CurrentVnc,
}

pub fn password_preview(screen: &Root, password: &str, qr: bool, kind: Preview) {
    use super::{menus::labels, qr_scanner::encode_qr_image};
    let current = kind == Preview::CurrentVnc;
    let buttons = [
        if current { "Back" } else { "Cancel" },
        "",
        if qr { "Hide QR" } else { "Show QR" },
        "",
        if current { "" } else { "Apply" },
    ];
    let (title, reminder) = match kind {
        Preview::Login => ("New login password", "Save before applying"),
        Preview::NewVnc => ("New VNC password", "Viewers will disconnect"),
        Preview::CurrentVnc => ("VNC password", ""),
    };
    screen.set_backdrop(true);
    screen.set_qr_modal_open(qr);
    if qr {
        let layout = flipper_ui::wifi::qr_layout();
        screen.set_modal_lines(ModelRc::default());
        screen.set_qr_modal_x(layout.frame_x as f32);
        screen.set_qr_modal_y(layout.frame_y as f32);
        screen.set_qr_modal_w(layout.frame_w as f32);
        screen.set_qr_modal_h(layout.frame_h as f32);
        screen.set_qr_modal_image(encode_qr_image(password).unwrap_or_default());
        screen.set_qr_modal_tab(
            if kind == Preview::Login { "Login Password" } else { "VNC Password" }.into(),
        );
        screen.set_qr_modal_title(if current { "Current password" } else { "New password" }.into());
        screen.set_qr_modal_lines(if current {
            labels(&["Scan to copy", "the VNC password"])
        } else {
            labels(&[password, reminder])
        });
        screen.set_qr_modal_buttons(labels(&buttons));
        screen.set_qr_modal_countdown("".into());
        screen.set_qr_modal_reticle(false);
        screen.set_qr_modal_busy(false);
    } else {
        screen.set_qr_modal_image(slint::Image::default());
        screen.set_qr_modal_lines(ModelRc::default());
        let (first, last) = if current && (password.len() > 32 || !password.is_ascii()) {
            ("Use Show QR for", "the full password")
        } else if current && password.len() > 16 {
            password.split_at(16)
        } else {
            (password, reminder)
        };
        screen.set_modal_lines(labels(&[title, first, last]));
        screen.set_modal_left(buttons[0].into());
        screen.set_modal_center(buttons[2].into());
        screen.set_modal_right(buttons[4].into());
    }
}

impl Panel<'_> {
    /// Preview on the grabbed keyboard and physical LCD only. Never put the
    /// candidate or its QR in the frame used by Web KVM and the app switcher.
    pub fn preview(
        &mut self,
        kind: Preview,
        public: &mut Vec<Gray8>,
    ) -> std::io::Result<Option<Zeroizing<String>>> {
        let backdrop = self.screen.get_backdrop();
        let password = if kind == Preview::CurrentVnc {
            super::vnc_password::current()?
        } else {
            security::random_password()?
        };
        let screen = self.screen;
        let modal = (screen.get_modal_lines(), screen.get_modal_left(), screen.get_modal_right());
        let full = Rect::new(0, 0, PANEL_W, PANEL_H);
        let mut private = public.clone();
        let mut last_key = Instant::now();
        let mut qr = false;
        let mut dirty = true;
        self.input.swallow_wake_and_clear();
        let choice = 'preview: loop {
            if !self.input.connected() || last_key.elapsed() >= IDLE {
                break Ok(false);
            }
            if dirty {
                password_preview(screen, &password, qr, kind);
                self.window.request_redraw();
                render_into(self.window, &mut private);
                if let Err(e) = self.sink.commit(Frame::new(&private, PANEL_W, PANEL_H), full) {
                    break Err(e);
                }
                dirty = false;
            }
            while self.input.poll().is_some() {}
            while let Some(key) = self.input.poll_typed() {
                last_key = Instant::now();
                match key {
                    TypedEvent::Esc | TypedEvent::Char('4') => break 'preview Ok(false),
                    TypedEvent::F8 | TypedEvent::Char('8') => {
                        break 'preview Ok(kind != Preview::CurrentVnc)
                    }
                    TypedEvent::F6 | TypedEvent::Char('6') => {
                        qr = !qr;
                        // A held 6 must not repeatedly show and hide the code.
                        self.input.swallow_wake_and_clear();
                        dirty = true;
                    }
                    _ => {}
                }
            }
            self.input.wait(Duration::from_millis(16));
        };
        private.fill(Gray8::default());
        self.input.swallow_wake_and_clear();
        screen.set_qr_modal_open(false);
        screen.set_qr_modal_image(slint::Image::default());
        screen.set_qr_modal_lines(ModelRc::default());
        screen.set_backdrop(backdrop);
        screen.set_modal_center("".into());
        screen.set_modal_lines(modal.0);
        screen.set_modal_left(modal.1);
        screen.set_modal_right(modal.2);
        self.window.request_redraw();
        render_into(self.window, public);
        self.sink.commit(Frame::new(public, PANEL_W, PANEL_H), full)?;
        Ok(choice?.then_some(password))
    }

    /// Ask for the password. True when the right one was given. `public` is the
    /// shell's own frame: drawn again after, and put on the panel unless the lock
    /// stays sealed.
    pub fn ask(&mut self, purpose: Purpose, public: &mut Vec<Gray8>) -> std::io::Result<bool> {
        self.run(purpose, public).map(|o| o.accepted)
    }

    /// Ask for the current password and a new one. `None` when it was left, or the
    /// current one was not given. Nothing is changed here.
    pub fn change(
        &mut self,
        purpose: Purpose,
        public: &mut Vec<Gray8>,
    ) -> std::io::Result<Option<Change>> {
        self.run(purpose, public).map(|o| o.change)
    }

    /// Ask for the password before a change that rests on it. The password, once
    /// it is the right one; `None` when the prompt was left.
    pub fn confirm(
        &mut self,
        public: &mut Vec<Gray8>,
    ) -> std::io::Result<Option<Zeroizing<String>>> {
        self.run(Purpose::Apply, public).map(|o| o.password)
    }

    pub fn new_passphrase(
        &mut self,
        public: &mut Vec<Gray8>,
    ) -> std::io::Result<Option<Zeroizing<String>>> {
        self.run(Purpose::NewVault, public).map(|o| o.password)
    }

    /// The current passphrase as typed: `cz-vault` checks it when it changes it.
    pub fn old_passphrase(
        &mut self,
        public: &mut Vec<Gray8>,
    ) -> std::io::Result<Option<Zeroizing<String>>> {
        self.run(Purpose::LinkVault, public).map(|o| o.password)
    }

    pub fn open_vault(
        &mut self,
        public: &mut Vec<Gray8>,
    ) -> std::io::Result<Option<Result<(), String>>> {
        let outcome = self.run(Purpose::OpenVault, public)?;
        Ok(outcome.failed.map(Err).or(outcome.accepted.then_some(Ok(()))))
    }

    fn run(&mut self, purpose: Purpose, public: &mut Vec<Gray8>) -> std::io::Result<Outcome> {
        let screen = self.screen;
        let before = screen.get_screen();
        let modal = (screen.get_modal_lines(), screen.get_modal_left(), screen.get_modal_right());
        let full = Rect::new(0, 0, PANEL_W, PANEL_H);
        let vnc = purpose == Purpose::ChangeVnc;
        let title = match purpose {
            Purpose::ChangeVnc => "New VNC password",
            Purpose::WipePin => "New wipe PIN",
            p if p.vault() => "New passphrase",
            _ => "New password",
        };
        let mut entry = Entry::new(purpose);
        self.input.set_ext_passthrough(false);
        self.input.swallow_wake_and_clear();
        let mut last_key = Instant::now();
        // Lit only once the prompt is on the panel, so nothing from before shows.
        let mut lit = false;
        let mut stage = match purpose {
            Purpose::Unlock => Stage::Banner,
            Purpose::NewVault => Stage::New,
            _ => Stage::Password,
        };
        stage.show(screen);
        screen.set_kb_pressed_slot(-1);
        // Its own buffer, panel-sized from the start: sealed at boot, the shell may
        // not have drawn a frame yet, and the prompt can end before it draws one.
        let mut private = vec![Gray8::default(); usize::from(PANEL_W) * usize::from(PANEL_H)];
        let mut checking: Option<Receiver<Answer>> = None;
        let mut retry = false;
        let mut shown_wait = u64::MAX;
        let mut dirty = true;
        let mut outcome = Outcome::default();
        // A change: the current password once it is checked, the new one once typed,
        // and why the new field was emptied.
        let mut current: Option<Zeroizing<String>> = None;
        let mut first: Option<Zeroizing<String>> = None;
        let mut note: Option<&'static str> = None;
        loop {
            if purpose == Purpose::Unlock && flipper_ui::ipc::take_unseal() {
                eprintln!("lock           unlocked by root");
                outcome.accepted = true;
                break;
            }
            let now = Instant::now();
            if self.input.take_key_activity() {
                last_key = now;
            }
            if !self.input.connected()
                || (checking.is_none() && now.duration_since(last_key) >= stage.idle())
            {
                break;
            }
            let wait =
                if checking.is_some() || purpose.vault() { 0 } else { security::wait_secs() };
            if wait != shown_wait {
                shown_wait = wait;
                dirty = true;
            }
            if stage == Stage::Banner {
                // The keys that unlock a plain lock bring up the field; any other key
                // only keeps the lock screen lit.
                while self.input.poll_typed().is_some() {}
                let mut unlock = false;
                while let Some(ev) = self.input.poll() {
                    unlock |= ev.down && lock::unlocks(ev.key);
                }
                if unlock {
                    stage = Stage::Password;
                    stage.show(screen);
                    self.input.swallow_wake_and_clear();
                    last_key = now;
                    dirty = true;
                }
            } else if let Some(rx) = checking.as_ref() {
                // Repeated Enter while this answer is checked must not queue another.
                while self.input.poll_typed().is_some() {}
                match rx.try_recv() {
                    Err(TryRecvError::Empty) => {}
                    Ok(Answer::Right) if purpose == Purpose::Change || vnc => {
                        security::note_right();
                        checking = None;
                        current = Some(Zeroizing::new(std::mem::take(&mut entry.input.text)));
                        entry = Entry::titled(title);
                        stage = Stage::New;
                        stage.show(screen);
                        self.input.swallow_wake_and_clear();
                        dirty = true;
                    }
                    Ok(Answer::Right) => {
                        if !purpose.vault() {
                            security::note_right();
                        }
                        outcome.accepted = true;
                        if purpose == Purpose::Unlock {
                            eprintln!("lock           unlocked with the password");
                            let password = std::mem::take(&mut entry.input.text);
                            vault::screen_unlocked(Some(Zeroizing::new(password)));
                        }
                        if purpose == Purpose::Apply {
                            outcome.password =
                                Some(Zeroizing::new(std::mem::take(&mut entry.input.text)));
                        }
                        break;
                    }
                    Ok(Answer::Quiet) => {
                        break;
                    }
                    Ok(Answer::Failed(why)) => {
                        outcome.failed = Some(why);
                        break;
                    }
                    Ok(Answer::Wrong) | Err(TryRecvError::Disconnected) => {
                        if !purpose.vault() {
                            security::note_wrong();
                        }
                        checking = None;
                        retry = true;
                        entry.edited = false;
                        self.input.swallow_wake_and_clear();
                        dirty = true;
                    }
                }
            } else {
                // Navigation keys are typed keys too; only the typed queue is read.
                while self.input.poll().is_some() {}
                let kind = stage_kind(stage, purpose, retry, note, &entry, wait, false);
                let alt = self.input.take_alt(true, now);
                dirty |= entry.reveal.update(true, alt.tapped, alt.held);
                let mut step = Step::Edit;
                while let Some(key) = self.input.poll_typed() {
                    dirty = true;
                    step = entry.key(key, kind);
                    if step != Step::Edit {
                        break;
                    }
                }
                match step {
                    // Back to the lock screen, with the field emptied.
                    Step::Cancel if purpose == Purpose::Unlock => {
                        entry = Entry::new(purpose);
                        retry = false;
                        stage = Stage::Banner;
                        stage.show(screen);
                        self.input.swallow_wake_and_clear();
                        last_key = now;
                        dirty = true;
                    }
                    Step::Cancel => break,
                    Step::Submit if stage == Stage::New => {
                        let typed = &entry.input.text;
                        if current.as_ref().is_some_and(|c| c.as_str() == typed.as_str()) {
                            note = Some(if vnc {
                                "Choose a different password."
                            } else if purpose == Purpose::WipePin {
                                "That is the passphrase."
                            } else if purpose.vault() {
                                "That is the current passphrase."
                            } else {
                                "That is the current password."
                            });
                            entry = Entry::titled(title);
                        } else {
                            first = Some(Zeroizing::new(std::mem::take(&mut entry.input.text)));
                            entry = Entry::titled(if vnc {
                                "Repeat VNC password"
                            } else if purpose == Purpose::WipePin {
                                "Wipe PIN again"
                            } else if purpose.vault() {
                                "New passphrase again"
                            } else {
                                "New password again"
                            });
                            stage = Stage::Again;
                            note = None;
                        }
                    }
                    Step::Submit if stage == Stage::Again => {
                        if first.as_ref().is_some_and(|f| f.as_str() == entry.input.text.as_str()) {
                            match (current.take(), first.take()) {
                                (Some(current), Some(new)) => {
                                    outcome.change = Some(Change { current, new });
                                }
                                (None, new) => outcome.password = new,
                                _ => {}
                            }
                            outcome.accepted = true;
                            break;
                        }
                        first = None;
                        note = Some("They did not match. Try again.");
                        entry = Entry::titled(title);
                        stage = Stage::New;
                    }
                    Step::Submit if purpose == Purpose::LinkVault => {
                        outcome.password =
                            Some(Zeroizing::new(std::mem::take(&mut entry.input.text)));
                        break;
                    }
                    Step::Submit if matches!(purpose, Purpose::ChangeVault | Purpose::WipePin) => {
                        current = Some(Zeroizing::new(std::mem::take(&mut entry.input.text)));
                        entry = Entry::titled(title);
                        stage = Stage::New;
                        stage.show(screen);
                    }
                    Step::Submit => {
                        // A copy is checked, and cleared when it has been. The field
                        // keeps its own, so a long password with one key wrong can be
                        // put right rather than typed again; it is cleared with the
                        // entry when the prompt goes.
                        let mut secret = String::with_capacity(admin::MAX_PASSWORD + 4);
                        secret.push_str(&entry.input.text);
                        let (tx, rx) = mpsc::channel();
                        std::thread::spawn(move || {
                            let _ = tx.send(if purpose == Purpose::OpenVault {
                                vault::open(&mut secret)
                            } else if security::check_password(&mut secret) {
                                Answer::Right
                            } else {
                                Answer::Wrong
                            });
                        });
                        checking = Some(rx);
                    }
                    Step::Edit => {}
                }
            }
            let kind = stage_kind(stage, purpose, retry, note, &entry, wait, checking.is_some());
            let cursor = stage != Stage::Banner && entry.input.cursor_visible();
            if dirty || cursor != screen.get_kb_cursor_on() {
                kind.apply(screen, &entry.input, entry.reveal, cursor);
                self.window.request_redraw();
                dirty = false;
            }
            slint::platform::update_timers_and_animations();
            if let Some(damage) = render_into(self.window, &mut private) {
                let damage = if lit { damage } else { full };
                self.sink.commit(Frame::new(&private, PANEL_W, PANEL_H), damage)?;
                if !lit {
                    self.backlight.light_for_prompt(now);
                    lit = true;
                }
            }
            self.input.wait(Duration::from_millis(16));
        }
        // An answer still being checked is dropped with its thread's channel; the
        // secret itself is cleared by `check_password` when it is done. A change
        // left part way clears what it holds as it goes.
        drop(entry);
        drop((current, first));
        private.fill(Gray8::default());
        self.input.swallow_wake_and_clear();
        screen.set_kb_text("".into());
        screen.set_kb_secret(false);
        screen.set_kb_revealed(false);
        screen.set_kb_peeking(false);
        screen.set_curtain(false);
        screen.set_screen(before);
        screen.set_modal_lines(modal.0);
        screen.set_modal_left(modal.1);
        screen.set_modal_right(modal.2);
        self.window.request_redraw();
        render_into(self.window, public);
        if outcome.accepted || purpose != Purpose::Unlock {
            // A shell that has never drawn has no frame to put back yet; its first
            // one follows.
            if public.len() == private.len() {
                self.sink.commit(Frame::new(public, PANEL_W, PANEL_H), full)?;
            }
        } else {
            // Still sealed: the panel is blanked, not left holding the prompt, and
            // goes dark.
            self.sink.commit(Frame::new(&private, PANEL_W, PANEL_H), full)?;
            self.backlight.sleep();
        }
        Ok(outcome)
    }
}

/// How the field is drawn at `stage`.
fn stage_kind(
    stage: Stage,
    purpose: Purpose,
    retry: bool,
    note: Option<&'static str>,
    entry: &Entry,
    wait: u64,
    checking: bool,
) -> Kind {
    match stage {
        Stage::New | Stage::Again => Kind::NewPassword {
            purpose,
            again: stage == Stage::Again,
            note: note.filter(|_| !entry.edited),
        },
        Stage::Banner | Stage::Password => {
            Kind::Unlock { purpose, retry: retry && !entry.edited, wait, checking }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_login_password_fits_the_panel_and_qr() {
        let password = security::random_password().unwrap();
        assert_eq!(password.len(), 12);
        assert!(password.bytes().all(|b| b.is_ascii_alphanumeric()));
        assert!(super::super::qr_scanner::encode_qr_image(&password).is_some());
    }

    #[test]
    fn password_toggle_only_changes_the_middle_softkey() {
        use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
        use flipper_ui::theme::metric as m;
        use slint::{ComponentHandle, Model};

        let window = FlipperSlintPlatform::install();
        let screen = crate::menus::build();
        screen.show().unwrap();
        screen.set_screen(Screen::Menu);
        let preview = |qr| {
            password_preview(&screen, "demo38sample", qr, Preview::Login);
            slint::platform::update_timers_and_animations();
            let pixels = render_frame(&window).unwrap();
            let bar = usize::from(PANEL_W) * m::BUTTON_H as usize;
            // Compare inside the three tabs, excluding their transparent corners.
            [0, 2, 4].map(|slot| {
                let x = flipper_ui::layout::soft_slot_x(slot) as usize;
                pixels[pixels.len() - bar..]
                    .chunks(usize::from(PANEL_W))
                    .skip(m::BUTTON_CORNER as usize)
                    .flat_map(|row| &row[x..x + m::BUTTON_W as usize])
                    .copied()
                    .collect::<Vec<_>>()
            })
        };
        let plain = preview(false);
        assert_eq!(screen.get_modal_center(), "Show QR");
        let qr = preview(true);
        assert_eq!(screen.get_qr_modal_buttons().row_data(2).unwrap(), "Hide QR");
        assert_eq!(plain[0], qr[0]);
        assert_ne!(plain[1], qr[1]);
        assert_eq!(plain[2], qr[2]);
        assert_eq!(plain, preview(false));
        assert_eq!(screen.get_qr_modal_image().size().width, 0);
        assert_eq!(screen.get_qr_modal_lines().row_count(), 0);
    }

    #[test]
    fn vnc_preview_distinguishes_read_only_and_pending_passwords() {
        use flipper_ui::slint_render::FlipperSlintPlatform;
        use slint::Model;
        let _window = FlipperSlintPlatform::install();
        let screen = crate::menus::build();
        let sample = "abcdefghijklmnop1234567890123456";
        password_preview(&screen, sample, false, Preview::CurrentVnc);
        assert_eq!(screen.get_modal_left(), "Back");
        assert_eq!(screen.get_modal_right(), "");
        let lines = screen.get_modal_lines();
        assert_eq!(lines.row_data(1).unwrap(), &sample[..16]);
        assert_eq!(lines.row_data(2).unwrap(), &sample[16..]);
        password_preview(&screen, sample, true, Preview::CurrentVnc);
        assert_eq!(screen.get_qr_modal_buttons().row_data(4).unwrap(), "");
        password_preview(&screen, "demo38sample", false, Preview::NewVnc);
        assert_eq!(screen.get_modal_left(), "Cancel");
        assert_eq!(screen.get_modal_right(), "Apply");
    }

    #[test]
    fn vnc_entry_is_secret_and_uses_the_vnc_policy() {
        let mut entry = Entry::titled("New VNC password");
        let kind = stage_kind(Stage::New, Purpose::ChangeVnc, false, None, &entry, 0, false);
        assert!(kind.secret());
        entry.input.text = "short123".into();
        assert_eq!(entry.key(TypedEvent::Enter, kind), Step::Edit);
        assert_eq!(entry.key(TypedEvent::Esc, kind), Step::Cancel);
        entry.input.text = "demo38sample".into();
        assert_eq!(entry.key(TypedEvent::Enter, kind), Step::Submit);
    }

    fn kind(wait: u64) -> Kind {
        Kind::Unlock { purpose: Purpose::Unlock, retry: false, wait, checking: false }
    }

    #[test]
    fn enter_needs_a_password_and_no_wait_and_esc_always_cancels() {
        let mut entry = Entry::new(Purpose::Unlock);
        assert_eq!(entry.key(TypedEvent::Enter, kind(0)), Step::Edit, "empty");
        for c in "kali".chars() {
            entry.key(TypedEvent::Char(c), kind(0));
        }
        assert_eq!(entry.key(TypedEvent::Enter, kind(30)), Step::Edit, "waiting");
        assert_eq!(entry.key(TypedEvent::Enter, kind(0)), Step::Submit);
        assert_eq!(entry.key(TypedEvent::Esc, kind(30)), Step::Cancel);
    }

    /// Checking an answer, or paused after too many, is not an error: Enter waits,
    /// and nothing is drawn as a warning, so the text is not shown in red.
    #[test]
    fn a_check_or_a_pause_holds_enter_without_a_warning() {
        let checking =
            Kind::Unlock { purpose: Purpose::Confirm, retry: false, wait: 0, checking: true };
        for k in [checking, kind(30)] {
            assert!(k.busy());
            assert_eq!(k.warning("kali"), "");
        }
        assert!(!kind(0).busy());
        let mut entry = Entry::new(Purpose::Confirm);
        for c in "kali".chars() {
            entry.key(TypedEvent::Char(c), kind(0));
        }
        assert_eq!(entry.key(TypedEvent::Enter, checking), Step::Edit);
    }

    /// A wrong answer stays in the field to be put right; once it is typed into,
    /// the hint no longer calls it wrong.
    #[test]
    fn typing_after_a_wrong_answer_counts_as_an_edit() {
        let mut entry = Entry::new(Purpose::Unlock);
        assert!(!entry.edited);
        entry.key(TypedEvent::Enter, kind(0));
        assert!(!entry.edited, "Enter is not an edit");
        entry.key(TypedEvent::Char('k'), kind(0));
        assert!(entry.edited);
    }

    #[test]
    fn the_field_takes_no_more_than_a_password_can_be() {
        let mut entry = Entry::new(Purpose::Confirm);
        for _ in 0..admin::MAX_PASSWORD + 10 {
            entry.key(TypedEvent::Char('z'), kind(0));
        }
        assert_eq!(entry.input.text.len(), admin::MAX_PASSWORD + 1);
        assert_eq!(entry.key(TypedEvent::Enter, kind(0)), Step::Edit, "too long");
        entry.key(TypedEvent::CtrlChar('u'), kind(0));
        assert!(entry.input.text.is_empty());
    }

    #[test]
    fn the_prompt_draws_nothing_of_the_shell_around_it() {
        use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
        use slint::{ComponentHandle, Model};
        let window = FlipperSlintPlatform::install();
        let screen = crate::menus::build();
        screen.show().unwrap();
        screen.set_screen(Screen::TextInput);
        // Where the status bar would be: battery, network, the clock.
        let top = |frame: &[Gray8]| {
            let rows = &frame[..usize::from(PANEL_W) * 16];
            rows.iter().all(|p| *p == rows[0])
        };
        let input = TextInput::draft("Device locked", "secret");
        kind(0).apply(&screen, &input, Reveal::Masked, false);
        assert_eq!(screen.get_kb_text(), "******");
        assert!(top(&render_frame(&window).unwrap()), "nothing above the field");
        // The same field over the idle screen has the status bar above it.
        Kind::Text.apply(&screen, &input, Reveal::Masked, false);
        assert!(!top(&render_frame(&window).unwrap()));
        // The lock screen hides that too: the banner and its soft key, and nothing else.
        Stage::Banner.show(&screen);
        assert_eq!(screen.get_modal_lines().row_count(), lock::BANNER.len());
        assert_eq!(screen.get_modal_right(), "Unlock");
        assert!(top(&render_frame(&window).unwrap()), "nothing behind the banner");
        screen.set_curtain(false);
        assert!(!top(&render_frame(&window).unwrap()));
    }
}
