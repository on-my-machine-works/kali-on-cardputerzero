//! A sudo question has a private local frame and input queue. The shell's frame
//! remains safe for Web KVM, app cards and screen recording, even during Alt peek.
use super::{
    backlight::Backlight,
    direct_kbd::apply_typed_to_text_input,
    fb_handoff::PanelOut,
    lock::Lock,
    prompt::{Kind, Reveal},
};
use flipper_ui::{
    admin::{self, Action, Request},
    evdev::{EvdevSource, TypedEvent},
    keyboard::TextInput,
    pixel::Gray8,
    slint_render::render_into,
    ui::{Root, Screen},
    FlipperKey, Frame, InputSource, Rect, PANEL_H, PANEL_W,
};
use slint::{platform::software_renderer::MinimalSoftwareWindow, ModelRc, VecModel};
use std::time::{Duration, Instant};

struct Entry {
    input: TextInput,
    kind: Kind,
    reveal: Reveal,
}

impl Drop for Entry {
    fn drop(&mut self) {
        admin::clear(&mut self.input.text);
    }
}

#[derive(Debug, PartialEq)]
enum Decision {
    Edit,
    Submit,
    Cancel,
}

impl Entry {
    fn new(action: Action, retry: bool) -> Self {
        let mut input = TextInput::draft(action.labels().0, "");
        // Avoid reallocating a partially entered secret.
        input.text.reserve(admin::MAX_PASSWORD + 4);
        Self { input, kind: Kind::Admin { action, retry }, reveal: Reveal::Masked }
    }

    fn key(&mut self, key: TypedEvent) -> Decision {
        match key {
            TypedEvent::Esc => return Decision::Cancel,
            TypedEvent::Enter if self.kind.warning(&self.input.text).is_empty() => {
                return Decision::Submit
            }
            TypedEvent::Enter | TypedEvent::F8 => {}
            TypedEvent::Char(c)
                if c.is_control() || self.input.text.len() > admin::MAX_PASSWORD => {}
            TypedEvent::CtrlChar('u') => {
                admin::clear(&mut self.input.text);
                self.input.clear_line();
                self.input.text.reserve(admin::MAX_PASSWORD + 4);
            }
            _ => {
                apply_typed_to_text_input(&mut self.input, key, false);
            }
        }
        Decision::Edit
    }
}

pub struct Panel<'a> {
    pub screen: &'a Root,
    pub window: &'a MinimalSoftwareWindow,
    pub input: &'a mut EvdevSource,
    pub sink: &'a mut PanelOut,
    pub backlight: &'a mut Backlight,
    pub lock: &'a mut Lock,
    #[cfg(feature = "remote")]
    pub web: Option<&'a mut flipper_ui::remote::RemoteView>,
    /// Over a hosted app: the prompt is shown on a plain panel.
    pub backdrop: bool,
}

fn lines(text: &[&str]) -> ModelRc<slint::SharedString> {
    ModelRc::new(VecModel::from(text.iter().map(|s| (*s).into()).collect::<Vec<_>>()))
}

impl Panel<'_> {
    pub fn show(&mut self, mut request: Request, public: &mut Vec<Gray8>) -> std::io::Result<()> {
        let screen = self.screen;
        let before = screen.get_screen();
        let modal = (screen.get_modal_lines(), screen.get_modal_left(), screen.get_modal_right());
        let mut entry = Entry::new(request.action, request.retry);
        self.input.set_ext_passthrough(None);
        self.input.swallow_wake_and_clear();
        self.backlight.touch(Instant::now());
        let full = Rect::new(0, 0, PANEL_W, PANEL_H);
        // Over an app: a plain panel behind the prompt, not the menu the app was
        // opened from.
        screen.set_backdrop(self.backdrop);
        screen.set_modal_left("".into());
        screen.set_modal_right("".into());
        #[cfg(feature = "remote")]
        let https = self.web.as_ref().is_some_and(|web| web.https());
        #[cfg(not(feature = "remote"))]
        let https = false;
        screen.set_modal_lines(if https {
            lines(&["Waiting for approval", "in Web KVM or on device."])
        } else {
            lines(&["Enter your password", "on the device."])
        });
        self.window.request_redraw();
        render_into(self.window, public);
        let mut private = public.clone();
        screen.set_modal_lines(ModelRc::default());
        screen.set_screen(Screen::TextInput);
        screen.set_kb_pressed_slot(-1);
        #[cfg(feature = "remote")]
        let mut ticket =
            self.web.as_ref().and_then(|web| web.offer_approval(request.action, request.retry));
        let mut start = Instant::now();
        let mut checking = None;
        let mut dirty = true;
        #[cfg(feature = "remote")]
        let mut first = true;
        loop {
            let now = Instant::now();
            #[cfg(feature = "remote")]
            if let Some(web) = self.web.as_mut() {
                use flipper_ui::FrameSink;
                if web.take_new_viewer() || first {
                    web.commit(Frame::new(public, PANEL_W, PANEL_H), full)?;
                    first = false;
                }
                while web.poll().is_some() {}
                while web.poll_raw().is_some() {}
                web.take_launch();
            }
            while let Some(event) = self.input.poll() {
                if event.key == FlipperKey::AppSwitch {
                    self.lock.tab_down_since =
                        if event.down { self.lock.tab_down_since.or(Some(now)) } else { None };
                }
            }
            if self.input.take_key_activity() {
                self.backlight.touch(now);
            }
            #[cfg(feature = "remote")]
            let browser = self.web.as_ref().is_some_and(|w| w.has_approver());
            #[cfg(not(feature = "remote"))]
            let browser = false;
            let lock_now = self.lock.tab_held(now);
            if !self.input.connected()
                || lock_now
                || (!browser
                    && (self.backlight.asleep()
                        || self.backlight.idle_due(now, false, false).is_some()))
                || start.elapsed() >= Duration::from_secs(120)
            {
                self.lock.want_now = lock_now;
                if checking.is_none() {
                    request.cancel();
                }
                break;
            }
            if let Some(sent) = checking {
                if let Some(next) = admin::poll() {
                    if request.same_job(&next) {
                        request = next;
                        entry = Entry::new(request.action, true);
                        #[cfg(feature = "remote")]
                        {
                            ticket = self
                                .web
                                .as_ref()
                                .and_then(|web| web.offer_approval(request.action, true));
                        }
                        self.input.swallow_wake_and_clear();
                        screen.set_modal_lines(ModelRc::default());
                        screen.set_screen(Screen::TextInput);
                        checking = None;
                        start = now;
                        dirty = true;
                        continue;
                    }
                    next.cancel();
                }
                // Consume repeated Enter while PAM checks this one answer.
                while self.input.poll_typed().is_some() {}
                if !request.checking() || now.duration_since(sent) >= Duration::from_secs(4) {
                    break;
                }
            } else {
                if !request.pending() {
                    break;
                }
                let alt = self.input.take_alt(true, now);
                dirty |= entry.reveal.update(true, alt.tapped, alt.held);
                let mut decision = Decision::Edit;
                while let Some(key) = self.input.poll_typed() {
                    dirty = true;
                    decision = entry.key(key);
                    if decision != Decision::Edit {
                        break;
                    }
                }
                // Remote text never enters the local editor or a shared frame.
                #[cfg(feature = "remote")]
                let mut remote = None;
                #[cfg(feature = "remote")]
                if decision == Decision::Edit {
                    use flipper_ui::remote::Answer;
                    match ticket.as_ref().and_then(|t| t.take()) {
                        Some(Answer::Password(text)) => {
                            remote = Some(text);
                            decision = Decision::Submit;
                        }
                        Some(Answer::Cancel) => decision = Decision::Cancel,
                        None => {}
                    }
                }
                match decision {
                    Decision::Cancel => {
                        request.cancel();
                        break;
                    }
                    Decision::Submit => {
                        #[cfg(feature = "remote")]
                        {
                            ticket = None;
                        }
                        #[cfg(feature = "remote")]
                        let secret = remote.as_deref_mut().unwrap_or(&mut entry.input.text);
                        #[cfg(not(feature = "remote"))]
                        let secret = &mut entry.input.text;
                        request.submit(secret);
                        admin::clear(&mut entry.input.text);
                        checking = Some(now);
                        screen.set_kb_text("".into());
                        screen.set_screen(before);
                        screen.set_modal_lines(lines(&["Checking password..."]));
                    }
                    Decision::Edit => {
                        let cursor = entry.input.cursor_visible();
                        if dirty || cursor != screen.get_kb_cursor_on() {
                            entry.kind.apply(screen, &entry.input, entry.reveal, cursor);
                        }
                    }
                }
            }
            slint::platform::update_timers_and_animations();
            if dirty {
                self.window.request_redraw();
                dirty = false;
            }
            if let Some(damage) = render_into(self.window, &mut private) {
                self.sink.commit(Frame::new(&private, PANEL_W, PANEL_H), damage)?;
            }
            self.input.wait(Duration::from_millis(16));
        }
        self.input.swallow_wake_and_clear();
        self.lock.tab_down_since = None;
        screen.set_kb_text("".into());
        screen.set_kb_secret(false);
        screen.set_kb_revealed(false);
        screen.set_kb_peeking(false);
        screen.set_screen(before);
        screen.set_modal_lines(modal.0);
        screen.set_modal_left(modal.1);
        screen.set_modal_right(modal.2);
        self.window.request_redraw();
        render_into(self.window, public);
        let frame = Frame::new(public, PANEL_W, PANEL_H);
        self.sink.commit(frame, full)?;
        #[cfg(feature = "remote")]
        if let Some(web) = self.web.as_mut() {
            use flipper_ui::FrameSink;
            web.commit(frame, full)?;
        }
        // The app's own frame follows; until it does, the panel stays plain. `public`
        // is drawn again without the backdrop, so it is the shell's screen once more.
        if self.backdrop {
            screen.set_backdrop(false);
            self.window.request_redraw();
            render_into(self.window, public);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_accepts_short_passwords_and_esc_always_cancels() {
        let mut entry = Entry::new(Action::Install, false);
        assert_eq!(entry.key(TypedEvent::Enter), Decision::Edit);
        for c in "a4 ñ".chars() {
            assert_eq!(entry.key(TypedEvent::Char(c)), Decision::Edit);
        }
        assert_eq!(entry.input.text, "a4 ñ");
        assert_eq!(entry.key(TypedEvent::Enter), Decision::Submit);
        assert_eq!(entry.key(TypedEvent::Esc), Decision::Cancel);
        let retry = Entry::new(Action::Install, true);
        assert!(retry.input.text.is_empty());
        assert_eq!(retry.reveal, Reveal::Masked);
    }

    #[test]
    fn reject_oversize_instead_of_submitting_a_truncated_password() {
        let mut entry = Entry::new(Action::Remove, false);
        for _ in 0..admin::MAX_PASSWORD {
            entry.key(TypedEvent::Char('z'));
        }
        entry.key(TypedEvent::Char('é'));
        assert_eq!(entry.key(TypedEvent::Enter), Decision::Edit);
        entry.key(TypedEvent::Backspace);
        assert_eq!(entry.key(TypedEvent::Enter), Decision::Submit);
        entry.key(TypedEvent::CtrlChar('u'));
        assert!(entry.input.text.is_empty());
        assert_eq!(entry.key(TypedEvent::Enter), Decision::Edit);
    }
}
