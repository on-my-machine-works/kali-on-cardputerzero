//! How long `Esc` is held to quit a full-screen app. czctl saves the choice, and
//! `cz-term` follows it.

/// The file with the choice, in `~/.config/czctl`.
pub const PREF: &str = "esc_hold";

/// The choices in milliseconds. M5's launcher acts on a held `Esc` after 3 seconds, so
/// the longest one has to come before that.
pub const STEPS: [u32; 4] = [1000, 1600, 2200, 2800];
const DEFAULT: u32 = 1600;

/// The time in milliseconds that a preference file asks for.
pub fn parse(text: Option<&str>) -> u32 {
    let ms = text.and_then(|t| t.trim().parse().ok()).unwrap_or(DEFAULT);
    ms.clamp(STEPS[0], STEPS[STEPS.len() - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_odd_value_never_quits_at_a_tap_or_after_the_m5_launcher() {
        assert_eq!(parse(Some("1600\n")), 1600);
        assert_eq!(parse(Some("0")), 1000);
        assert_eq!(parse(Some("9000")), 2800);
        for bad in [None, Some(""), Some("1.5"), Some("-1")] {
            assert_eq!(parse(bad), DEFAULT);
        }
        assert!(STEPS.contains(&DEFAULT) && STEPS.is_sorted() && STEPS[STEPS.len() - 1] < 3000);
    }
}
