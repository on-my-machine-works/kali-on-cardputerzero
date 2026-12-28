use std::fmt::Display;

pub use cz_os::out::line;

pub fn error(text: impl Display) {
    cz_os::out::error(format!("cz-tunnel: {text}"));
}
