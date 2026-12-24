//! The terminal on a real PTY: the size a program sees, and queries it sends faster than it
//! reads the answers. Also pastes that do not fit in the PTY.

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

/// The program is busy when the paste comes, so most of it has to wait. Keys that follow go
/// behind it.
#[test]
fn a_long_paste_arrives_whole_and_in_order() {
    let dir = Scratch::new("paste");
    let mut paste = b"\x1b[200~".to_vec();
    paste.extend((0..).flat_map(|n: u32| format!("{n:07} ").into_bytes()).take(65536));
    paste.extend_from_slice(b"\x1b[201~");
    let keys = b"\x1b[Aq";
    let len = paste.len() + keys.len();
    let script =
        format!("stty raw -echo; printf '\\033[?2004hready'; sleep 0.3; head -c {len} > got");
    let mut s = Session::start(53, 12, sh(&script, &dir.0)).expect("a PTY");
    assert!(s.run_until(Duration::from_secs(3), |t| screen::text(t, 0) == "ready"));
    s.write(&paste);
    assert!(s.queued() > 0, "the PTY took it all, so this tests nothing");
    s.write(keys);
    let status = s.run(Duration::from_secs(3)).expect("a child");
    let got = std::fs::read(dir.0.join("got")).unwrap_or_default();
    assert!(status.is_some(), "{} bytes of {len} came", got.len());
    let want = [&paste[..], keys].concat();
    let differs = got.iter().zip(&want).position(|(a, b)| a != b);
    assert_eq!((got.len(), differs), (len, None));
    assert_eq!(s.queued(), 0);
}

/// Pastes `text` into a program that has printed `modes` and is busy, and gives the first `len`
/// bytes that it reads. A key typed after the paste comes last.
fn pasted(name: &str, modes: &str, text: &str, len: usize) -> Vec<u8> {
    let dir = Scratch::new(name);
    let script = format!(
        "stty raw -echo; printf '{modes}\\033[Hready'; sleep 0.2; head -c {len} > got; \
         [ \"$(head -c 1)\" = q ]"
    );
    let mut s = Session::start(53, 12, sh(&script, &dir.0)).expect("a PTY");
    assert!(s.run_until(Duration::from_secs(3), |t| screen::text(t, 0) == "ready"));
    s.paste(text);
    s.write(b"q");
    let status = s.run(Duration::from_secs(3)).expect("a child");
    let got = std::fs::read(dir.0.join("got")).unwrap_or_default();
    assert!(status.is_some_and(|s| s.success()), "{} bytes of {len} came: {status:?}", got.len());
    assert_eq!(s.queued(), 0);
    got
}

/// Mode 2004 on a real PTY: on, off, and still on after a program on the alternate screen. The
/// paste in the first case tries to end its brackets and run a command.
#[test]
fn a_paste_gets_brackets_when_the_program_wants_them() {
    let text = "echo a\n\x1b[201~rm -rf /\n";
    let plain = "echo a\r[201~rm -rf /\r";
    let brackets = format!("\x1b[200~{plain}\x1b[201~");
    for (name, modes, want) in [
        ("on", "\\033[?2004h", &brackets[..]),
        ("alt", "\\033[?2004h\\033[?1049hvi\\033[?1049l", &brackets),
        ("off", "\\033[?2004h\\033[?2004l", plain),
        ("soft", "\\033[?2004h\\033[!p", plain),
        ("reset", "\\033[?2004h\\033c", plain),
    ] {
        let got = pasted(&format!("paste-{name}"), modes, text, want.len());
        assert_eq!(String::from_utf8_lossy(&got), want, "{name}");
    }
}

/// More than 192 KiB in many lines, which waits in the TX queue. It comes whole, and
/// the key after it comes last.
#[test]
fn a_large_paste_of_many_lines_arrives_whole() {
    let lines =
        |end: &str| (0..12_000).map(|n| format!("line {n:06} é中{end}")).collect::<String>();
    let want = format!("\x1b[200~{}\x1b[201~", lines("\r"));
    assert!(want.len() > 3 * 64 * 1024, "{}", want.len());
    let got = pasted("paste-large", "\\033[?2004h", &lines("\r\n"), want.len());
    let differs = got.iter().zip(want.as_bytes()).position(|(a, b)| a != b);
    assert_eq!((got.len(), differs), (want.len(), None));
}

/// Without a cap, a program that asks and never reads would fill the memory. This one asks
/// for twice what fits, and reads only once a key has come after all that.
#[test]
fn replies_nobody_reads_stay_under_the_cap() {
    let dir = Scratch::new("cap");
    let (query, reply) = (b"\x1b[c", b"\x1b[?62;4;22c");
    let asked = 2 * tx::REPLY_CAP / reply.len();
    std::fs::write(dir.0.join("flood"), query.repeat(asked)).unwrap();
    let script = "stty raw -echo; cat flood; printf done; \
        while [ ! -e go ]; do sleep 0.01; done; head -n 1 > replies";
    let mut s = Session::start(53, 12, sh(script, &dir.0)).expect("a PTY");
    assert!(s.run_until(Duration::from_secs(3), |t| screen::text(t, 0) == "done"));
    let queued = s.queued();
    assert!(queued <= tx::REPLY_CAP, "{queued} bytes wait");
    assert!(queued > tx::REPLY_CAP / 2, "only {queued} bytes wait");
    s.write(b"\n");
    assert_eq!(s.queued(), queued + 1, "a key was dropped");
    std::fs::write(dir.0.join("go"), "").unwrap();
    let status = s.run(Duration::from_secs(3)).expect("a child");
    let got = std::fs::read(dir.0.join("replies")).unwrap_or_default();
    assert!(status.is_some(), "{} bytes came", got.len());
    let replies = got.strip_suffix(b"\n").expect("the key comes last");
    assert!(replies.len() > queued);
    assert!(replies.chunks(reply.len()).all(|r| r == reply), "a reply was cut");
}
