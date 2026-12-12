//! `Web KVM PIN`: see the PIN, set your own, make a new one, and choose whether
//! turning the Web KVM on makes a new one.

use flipper_ui::leds::cz;

/// The title of the text field that collects a PIN.
pub const TITLE: &str = "Web KVM PIN (6-12 digits)";

/// The line under the text field: empty when the PIN can be saved.
pub fn warning(text: &str) -> &'static str {
    let text = text.trim();
    if text.chars().any(|c| !c.is_ascii_digit()) {
        "Use digits only."
    } else if text.len() < 6 {
        "Use at least 6 digits."
    } else if text.len() > 12 {
        "Use at most 12 digits."
    } else {
        ""
    }
}

/// Keep the PIN typed in. A PIN you chose stays, so turning the Web KVM on
/// stops making new ones.
pub fn save(text: &str) -> bool {
    let saved = cz::set_web_kvm_pin(text.trim());
    if saved {
        cz::set_web_kvm_pin_rotates(false);
        eprintln!("web kvm        PIN set by hand");
    }
    saved
}

/// A new random PIN now.
pub fn renew() {
    let _ = cz::new_web_kvm_pin();
    eprintln!("web kvm        new PIN");
}

pub fn step_rotate() {
    cz::set_web_kvm_pin_rotates(!cz::web_kvm_pin_rotates());
}

/// The `PIN` row: the PIN itself.
pub fn pin_status() -> String {
    cz::web_kvm_pin()
}

/// The `New PIN` row.
pub fn rotate_status() -> String {
    if cz::web_kvm_pin_rotates() { "< Each time on >" } else { "< Never >" }.into()
}

/// The `Web KVM PIN` row that opens the menu.
pub fn menu_status() -> String {
    if cz::web_kvm_pin_rotates() { "New each time" } else { "Fixed" }.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_is_6_to_12_digits() {
        assert_eq!(warning("482910"), "");
        assert_eq!(warning(" 123456789012 "), "");
        assert_eq!(warning("12345"), "Use at least 6 digits.");
        assert_eq!(warning("1234567890123"), "Use at most 12 digits.");
        assert_eq!(warning("12345a"), "Use digits only.");
        assert!(!cz::valid_web_kvm_pin("12 456"));
    }
}
