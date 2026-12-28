//! Output that never fails: `println!` ends the program when a pipe is closed, and in the middle
//! of a change nobody would undo it.

use std::fmt::Display;
use std::io::Write;

pub fn line(text: impl Display) {
    raw(&format!("{text}\n"));
}

/// Without a line end.
pub fn raw(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

pub fn error(text: impl Display) {
    // One write, or lines of other programs can come in between.
    let _ = std::io::stderr().write_all(format!("{text}\n").as_bytes());
}
