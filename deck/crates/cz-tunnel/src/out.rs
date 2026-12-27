//! Output that never fails: `println!` ends the program when a pipe is closed, and in the middle
//! of `up` nobody would undo the changes.

use std::fmt::Display;
use std::io::Write;

pub fn line(text: impl Display) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}").and_then(|()| out.flush());
}

pub fn error(text: impl Display) {
    // One write, or lines of other programs can come in between.
    let _ = std::io::stderr().write_all(format!("cz-tunnel: {text}\n").as_bytes());
}
