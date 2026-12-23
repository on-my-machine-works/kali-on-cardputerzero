//! The terminal on a real PTY: the size a program sees, and queries it sends faster than it
//! reads the answers.

include!("support/crate_root.rs");
#[path = "support/pty.rs"]
mod pty;
#[allow(dead_code)]
#[path = "support/screen.rs"]
mod screen;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use pty::Session;
use term::Term;

/// A folder for one test, removed at its end.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("cz-term-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temporary folder");
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sh(script: &str, dir: &Path) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script]).current_dir(dir);
    cmd
}

/// 64 KiB of text with a CPR and a DA1 query after each word.
fn queries() -> Vec<u8> {
    let unit = b"flood \x1b[6n\x1b[c";
    unit.iter().copied().cycle().take(65536 / unit.len() * unit.len()).collect()
}

#[test]
fn a_program_sees_the_grid_and_gets_its_answers() {
    let dir = Scratch::new("size");
    let script = "stty size > size; stty raw -echo; printf 'abc\\033[6n'; head -c 6 > reply";
    let mut s = Session::start(53, 12, sh(script, &dir.0)).expect("a PTY");
    let status = s.run(Duration::from_secs(3)).expect("a child");
    assert!(status.is_some_and(|s| s.success()), "{status:?}");
    let read = |name| std::fs::read_to_string(dir.0.join(name)).unwrap();
    assert_eq!((read("size").trim(), read("reply").as_str()), ("12 53", "\x1b[1;4R"));
    assert_eq!(screen::text(&s.term, 0), "abc");
}

/// The program writes everything before it reads. If the terminal waits to write an answer
/// while the program waits to write a query, both hang.
#[test]
fn a_flood_of_queries_does_not_deadlock() {
    let dir = Scratch::new("deadlock");
    std::fs::write(dir.0.join("flood"), queries()).unwrap();
    let script = "stty raw -echo; cat flood; printf '\\033[2J\\033[Hdone'";
    let mut s = Session::start(53, 12, sh(script, &dir.0)).expect("a PTY");
    let status = s.run(Duration::from_secs(3)).expect("a child");
    assert!(status.is_some_and(|s| s.success()), "the program hangs: {status:?}");
    assert_eq!(screen::text(&s.term, 0), "done");
}

/// The answers a program has not read yet must wait for it. xterm and VTE keep them in a
/// buffer of their own when the PTY is full.
#[test]
#[ignore = "BUG(pty): replies are lost when the PTY is full, sys.rs:390"]
fn a_flood_of_queries_gets_every_answer() {
    let dir = Scratch::new("answers");
    std::fs::write(dir.0.join("flood"), queries()).unwrap();
    let mut t = Term::new(53, 12);
    t.feed(&queries());
    let want = t.replies.len();
    let script = format!("stty raw -echo; cat flood; head -c {want} > replies");
    let mut s = Session::start(53, 12, sh(&script, &dir.0)).expect("a PTY");
    let status = s.run(Duration::from_secs(3)).expect("a child");
    let got = std::fs::read(dir.0.join("replies")).unwrap_or_default().len();
    assert!(status.is_some(), "{got} of {want} bytes of answers came");
    assert_eq!(got, want);
}
