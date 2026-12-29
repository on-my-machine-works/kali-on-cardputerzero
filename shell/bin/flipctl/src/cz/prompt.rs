//! Presentation and validation for all shell-owned, single-line questions.
use flipper_ui::{
    font,
    keyboard::{self, TextInput},
    theme::metric::{KB_INPUT_MAX_W, KB_INPUT_PAD},
    ui::{Root, Screen},
    wifi::{self, form::Input},
};

/// Why the login password is asked for.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Purpose {
    /// To open a sealed lock.
    Unlock,
    /// To turn the password lock on: whoever does so shows they know it.
    Confirm,
    /// To change it: the current one first.
    Change,
    /// Authenticate the login, then enter a separate native VNC password twice.
    ChangeVnc,
    /// Before a change that rests on it, such as sudo asking for it: whoever makes
    /// the change shows they know it.
    Apply,
    OpenVault,
    NewVault,
    ChangeVault,
    /// The current passphrase, before the login password takes its place.
    LinkVault,
    WipePin,
}

impl Purpose {
    pub fn vault(self) -> bool {
        matches!(
            self,
            Self::OpenVault | Self::NewVault | Self::ChangeVault | Self::LinkVault | Self::WipePin
        )
    }
}

/// The fewest characters a new login password may have: what `passwd` asks of a
/// user (pam_unix `obscure`).
pub const MIN_PASSWORD: usize = 6;

#[derive(Clone, Copy)]
pub enum Kind {
    Setting(Input, Screen),
    /// A `hidden` network may be open, so it can have a blank one.
    Password {
        hidden: bool,
        retry: Option<&'static str>,
    },
    NetworkName {
        retry: bool,
    },
    Admin {
        action: flipper_ui::admin::Action,
        retry: bool,
    },
    /// The login password, for a sealed lock or to turn one on. Over nothing, so a
    /// locked device shows no status, address or menu around it.
    Unlock {
        purpose: Purpose,
        retry: bool,
        wait: u64,
        checking: bool,
    },
    /// A new password, typed twice. `note` says why the field was emptied,
    /// until it is typed into.
    NewPassword {
        purpose: Purpose,
        again: bool,
        note: Option<&'static str>,
    },
    Pin,
    SessionName,
    DateTime(super::datetime::Edit),
    Text,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reveal {
    #[default]
    Masked,
    Shown,
    Peeking,
}

impl Reveal {
    /// A hold never changes the latched choice. Leaving cancels both.
    pub fn update(&mut self, focused: bool, tapped: bool, held: bool) -> bool {
        let shown = (*self == Self::Shown) ^ tapped;
        let next = if !focused {
            Self::Masked
        } else if shown {
            Self::Shown
        } else if held {
            Self::Peeking
        } else {
            Self::Masked
        };
        let changed = *self != next;
        *self = next;
        changed
    }
}

impl Kind {
    pub fn secret(self) -> bool {
        matches!(
            self,
            Self::Password { .. }
                | Self::Pin
                | Self::Admin { .. }
                | Self::Unlock { .. }
                | Self::NewPassword { .. }
        )
    }

    /// Enter has to wait, with nothing wrong with the text: see `busy` in
    /// keyboard.slint. The hint says why, and is not drawn as an error.
    pub fn busy(self) -> bool {
        matches!(self, Self::Unlock { checking: true, .. })
            || matches!(self, Self::Unlock { wait, .. } if wait > 0)
    }

    /// The key handler and the Enter keycap must always agree.
    pub fn warning(self, text: &str) -> &'static str {
        match self {
            Self::Setting(input, _) => input.warning(text),
            Self::Pin => super::kvm_pin::warning(text),
            Self::SessionName => super::session::session_name_warning(text),
            Self::Password { hidden: true, .. } if text.is_empty() => "",
            Self::Password { .. } => wifi::passphrase_warning(text),
            Self::NetworkName { .. } => wifi::ssid_warning(text),
            Self::Admin { .. } if text.is_empty() => "Enter a password.",
            Self::Admin { .. } if text.len() > flipper_ui::admin::MAX_PASSWORD => {
                "Password too long."
            }
            Self::Unlock { .. } if text.is_empty() => "Enter a password.",
            Self::Unlock { .. } if text.len() > flipper_ui::admin::MAX_PASSWORD => {
                "Password too long."
            }
            Self::NewPassword { purpose: Purpose::ChangeVnc, .. } => {
                super::vnc_password::warning(text)
            }
            Self::NewPassword { .. } if text.is_empty() => "Enter a password.",
            Self::NewPassword { purpose: Purpose::WipePin, .. } => {
                if text.chars().count() < super::vault::MIN_WIPE_PIN {
                    "Use 4 or more characters."
                } else if text.len() > flipper_ui::admin::MAX_PASSWORD {
                    "PIN too long."
                } else {
                    ""
                }
            }
            Self::NewPassword { purpose, .. }
                if purpose.vault() && text.chars().count() < super::vault::MIN_PASSPHRASE =>
            {
                "Use 8 or more characters."
            }
            Self::NewPassword { .. } if text.chars().count() < MIN_PASSWORD => {
                "Use 6 or more characters."
            }
            Self::NewPassword { .. } if text.len() > flipper_ui::admin::MAX_PASSWORD => {
                "Password too long."
            }
            Self::Admin { .. }
            | Self::Unlock { .. }
            | Self::NewPassword { .. }
            | Self::DateTime(_)
            | Self::Text => "",
        }
    }

    pub fn apply(self, screen: &Root, input: &TextInput, reveal: Reveal, cursor_on: bool) {
        let count = input.text.chars().count();
        let (over, verb, example, hint) = match self {
            Self::Setting(input, over) => (over, "Done", input.example(), input.hint().into()),
            Self::Password { hidden, retry } => {
                let hint = if let Some(message) = retry.filter(|_| !input.changed()) {
                    message.into()
                } else if count == 0 && hidden {
                    "Leave blank for an open network.".into()
                } else if count == 0 {
                    "Use 8 to 63 characters.".into()
                } else {
                    format!("{count} characters. Use 8 to 63.")
                };
                (Screen::Wifi, if retry.is_some() { "Retry" } else { "Join" }, "Password", hint)
            }
            Self::NetworkName { retry } => {
                let hint = if retry && !input.changed() {
                    "Not found. Check the name and password."
                } else {
                    "Upper and lower case matter."
                };
                (Screen::Wifi, "Next", "Network name", hint.into())
            }
            Self::Admin { action, retry } => {
                let hint = if retry && count == 0 {
                    "Incorrect password. Try again."
                } else {
                    "Enter your login password."
                };
                (Screen::Menu, action.labels().1, "Password", hint.into())
            }
            Self::Unlock { purpose, retry, wait, checking } => {
                // `retry` holds only until the text is edited: the field keeps a
                // wrong answer so one mistyped key can be put right.
                let hint = if checking {
                    if purpose.vault() { "Opening the vault..." } else { "Checking password..." }
                        .into()
                } else if wait > 0 {
                    format!("Too many tries. Wait {wait} s.")
                } else if retry && purpose.vault() {
                    "Incorrect passphrase. Try again.".into()
                } else if retry {
                    "Incorrect password. Try again.".into()
                } else {
                    match purpose {
                        Purpose::Unlock => "Enter your login password.",
                        Purpose::Confirm => "Confirm your login password.",
                        Purpose::Change => "Enter your current password.",
                        Purpose::ChangeVnc | Purpose::Apply => "Confirm your login password.",
                        Purpose::OpenVault | Purpose::NewVault => "Enter the vault passphrase.",
                        Purpose::ChangeVault | Purpose::LinkVault | Purpose::WipePin => {
                            "Enter the current passphrase."
                        }
                    }
                    .into()
                };
                let verb = match purpose {
                    Purpose::Unlock | Purpose::OpenVault => "Unlock",
                    Purpose::Confirm => "Turn On",
                    Purpose::Change
                    | Purpose::ChangeVnc
                    | Purpose::ChangeVault
                    | Purpose::WipePin
                    | Purpose::NewVault => "Next",
                    Purpose::Apply | Purpose::LinkVault => "Apply",
                };
                let example = if purpose.vault() { "Passphrase" } else { "Password" };
                (Screen::Detail, verb, example, hint)
            }
            Self::NewPassword { purpose, again, note } => {
                let vnc = purpose == Purpose::ChangeVnc;
                let wipe = purpose == Purpose::WipePin;
                let hint = note.unwrap_or(if again {
                    if vnc {
                        "Change disconnects viewers."
                    } else if wipe {
                        "Unlocking with it erases the vault."
                    } else if purpose.vault() {
                        "If you forget it, the files are lost."
                    } else {
                        "Type it again to make sure."
                    }
                } else if vnc {
                    "12-32 ASCII, no spaces."
                } else if wipe {
                    "Use 4 or more characters."
                } else if purpose.vault() {
                    "Use 8 or more characters."
                } else {
                    "Use 6 or more characters."
                });
                let verb = match (again, purpose) {
                    (false, _) => "Next",
                    (true, Purpose::NewVault) => "Create",
                    (true, Purpose::WipePin) => "Set",
                    (true, _) => "Change",
                };
                let example = if wipe {
                    "Wipe PIN"
                } else if purpose.vault() {
                    "New passphrase"
                } else {
                    "New password"
                };
                (Screen::Detail, verb, example, hint.into())
            }
            Self::Pin => {
                let hint = if count == 0 {
                    "Use 6 to 12 digits.".into()
                } else {
                    format!("{count} digits. Saving turns off automatic PIN changes.")
                };
                (Screen::Menu, "Save", "New PIN", hint)
            }
            Self::SessionName => {
                let hint = if count == 0 {
                    "Leave blank for ops-YYYYMMDD-HHMM.".into()
                } else {
                    "Letters, digits, -, _, . (no / or ..).".into()
                };
                (Screen::Detail, "Start", "ops-YYYYMMDD-HHMM", hint)
            }
            Self::DateTime(edit) => (Screen::Menu, "Set", "", edit.hint().into()),
            Self::Text => {
                (Screen::Idle, "Done", "Type here", "Use Left and Right to move the cursor.".into())
            }
        };
        // Fit the mask itself. Cursor positions are character indices and
        // must reveal neither the widths nor the bytes of the hidden glyphs.
        let shown = self.secret() && reveal != Reveal::Masked;
        let masked;
        let value = if self.secret() && !shown {
            masked = "*".repeat(count);
            &masked
        } else {
            &input.text
        };
        let fitted = keyboard::fit_input(value, input.cursor, KB_INPUT_MAX_W - 2 * KB_INPUT_PAD);
        match self {
            Self::DateTime(edit) => edit.apply(screen),
            _ => screen.set_kb_fields(slint::ModelRc::default()),
        }
        screen.set_kb_over(over);
        screen.set_kb_title(font::fit(&input.title, KB_INPUT_MAX_W).into());
        screen.set_kb_text(fitted.visible.into());
        screen.set_kb_cursor_dx(fitted.cursor_dx as f32);
        screen.set_kb_cursor_on(cursor_on);
        screen.set_kb_hint(font::fit(&hint, KB_INPUT_MAX_W).into());
        screen.set_kb_example(example.into());
        screen.set_kb_warning(self.warning(&input.text).into());
        screen.set_kb_busy(self.busy());
        screen.set_kb_verb(verb.into());
        screen.set_kb_secret(self.secret());
        screen.set_kb_revealed(shown);
        screen.set_kb_peeking(shown && reveal == Reveal::Peeking);
        screen.set_kb_discard(input.discard.map_or(-1, |at| at as i32));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_stays_visible_until_toggled_or_unfocused() {
        let mut reveal = Reveal::Masked;
        assert!(reveal.update(true, true, false));
        assert!(!reveal.update(true, false, false));
        assert!(!reveal.update(true, false, true));
        assert!(!reveal.update(true, false, false));
        assert_eq!(reveal, Reveal::Shown);
        assert!(reveal.update(true, true, false));
        assert_eq!(reveal, Reveal::Masked);
        assert!(reveal.update(true, false, true));
        assert_eq!(reveal, Reveal::Peeking);
        assert!(reveal.update(true, false, false));
        assert_eq!(reveal, Reveal::Masked);
        reveal.update(true, true, false);
        assert!(reveal.update(false, false, true));
        assert_eq!(reveal, Reveal::Masked);
    }

    #[test]
    fn field_changes_reset_the_chrome_and_never_send_masked_text_to_slint() {
        use flipper_ui::slint_render::{render_frame, FlipperSlintPlatform};
        use slint::{ComponentHandle, Model};
        let window = FlipperSlintPlatform::install();
        let screen = crate::menus::build();
        screen.show().unwrap();
        screen.set_screen(Screen::TextInput);
        let mut input = TextInput::draft("Password", "abé12345");
        let password = Kind::Password {
            hidden: false,
            retry: Some("Wrong password. Check it and try again."),
        };
        password.apply(&screen, &input, Reveal::Masked, true);
        assert_eq!(screen.get_kb_text(), "********");
        assert_eq!(screen.get_kb_verb(), "Retry");
        assert!(screen.get_kb_hint().starts_with("Wrong password"));
        assert!(screen.get_kb_warning().is_empty());
        let hidden = render_frame(&window).unwrap();
        password.apply(&screen, &input, Reveal::Peeking, true);
        assert_eq!(screen.get_kb_text(), input.text.as_str());
        assert!(screen.get_kb_peeking());
        assert!(render_frame(&window).unwrap() != hidden);
        input.type_backspace();
        password.apply(&screen, &input, Reveal::Masked, true);
        assert!(!screen.get_kb_warning().is_empty());
        assert!(!screen.get_kb_hint().starts_with("Wrong password"));
        let login = Kind::Admin { action: flipper_ui::admin::Action::Reboot, retry: true };
        let mut field = TextInput::draft("Reboot device", "");
        login.apply(&screen, &field, Reveal::Masked, true);
        assert!(screen.get_kb_hint().starts_with("Incorrect password"));
        assert_eq!(screen.get_kb_verb(), "Reboot");
        assert!(!screen.get_kb_warning().is_empty());
        field.type_char('é');
        login.apply(&screen, &field, Reveal::Masked, true);
        assert_eq!(screen.get_kb_text(), "*");
        assert!(screen.get_kb_warning().is_empty());
        assert!(!screen.get_kb_hint().starts_with("Incorrect password"));
        let pin = TextInput::draft("Set PIN", "004219");
        Kind::Pin.apply(&screen, &pin, Reveal::Masked, true);
        assert_eq!(screen.get_kb_text(), "******");
        assert_eq!(screen.get_kb_verb(), "Save");
        assert!(screen.get_kb_warning().is_empty());
        assert!(!screen.get_kb_peeking());
        assert_eq!(pin.text, "004219");
        Kind::Text.apply(&screen, &input, Reveal::Masked, true);
        assert_eq!(screen.get_kb_text(), input.text.as_str());
        assert!(!screen.get_kb_secret());
        assert_eq!(screen.get_kb_verb(), "Done");
        let time = super::super::datetime::Edit::demo();
        Kind::DateTime(time).apply(&screen, &input, Reveal::Masked, true);
        assert_eq!(screen.get_kb_fields().row_count(), 6);
        assert_eq!(screen.get_kb_fields().row_data(0).unwrap().row_count(), 4);
        assert_eq!(screen.get_kb_weekday(), "TUE");
        Kind::Text.apply(&screen, &input, Reveal::Masked, true);
        assert_eq!(screen.get_kb_fields().row_count(), 0);
        // Compare the same invalid state with and without its message. This
        // catches warning ink that vanishes into a light theme's background.
        let short = TextInput::draft("Set PIN", "0042");
        for choice in flipper_ui::theme_choice::ThemeChoice::ALL {
            flipper_ui::apply_slint_palette!(
                screen.global::<flipper_ui::ui::FlipperTheme>(),
                choice.palette()
            );
            Kind::Pin.apply(&screen, &short, Reveal::Masked, false);
            let with_message = render_frame(&window).unwrap();
            screen.set_kb_warning(" ".into());
            assert!(render_frame(&window).unwrap() != with_message, "{choice:?}");
        }
    }

    #[test]
    fn only_valid_drafts_can_submit_and_escape_always_cancels() {
        use flipper_ui::{keyboard::Exit, FlipperKey};
        for (kind, initial, last) in [
            (Kind::Password { hidden: false, retry: None }, "a45678b", 'c'),
            (Kind::Pin, "00421", '9'),
        ] {
            let mut field = TextInput::draft("Input", initial);
            assert_eq!(field.type_enter(kind.warning(&field.text).is_empty()), None);
            field.type_char(last);
            assert_eq!(
                field.type_enter(kind.warning(&field.text).is_empty()),
                Some(Exit::Save(format!("{initial}{last}")))
            );
            assert_eq!(field.key(FlipperKey::Back, true), Some(Exit::Cancel));
        }
        let hidden = Kind::Password { hidden: true, retry: None };
        assert!(hidden.warning("").is_empty(), "an open network has no password");
        assert!(!hidden.warning("a45678b").is_empty());
        let name = Kind::NetworkName { retry: false };
        assert!(!name.warning("").is_empty() && name.warning("My Lab").is_empty());
        let dns = Input::Ip(wifi::ip::Field::Dns2, wifi::ip::Version::V6);
        let dns = Kind::Setting(dns, Screen::Wifi);
        assert!(dns.warning("").is_empty());
        assert!(!dns.warning("192.0.2.2").is_empty());
    }
}
