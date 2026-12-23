//! Passive (`cz-stealth passive`) locks what transmits. Stealth locks nothing here, as
//! the user starts each of these actions.

/// Whether Passive is on now. It reads one small file, so ask each time it matters.
pub use cz_hub::posture::passive_enabled as active;

/// What a locked soft key and state say.
pub const LOCKED: &str = "[LOCKED]";
/// Why an action was refused.
pub const WHY: &str = "Passive is on: radio locked";
