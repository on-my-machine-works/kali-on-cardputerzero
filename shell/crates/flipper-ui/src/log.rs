//! Log lines, written to the kernel's log and nowhere else.
//!
//! `dmesg` is where a boot gets read back: it timestamps every line and holds our
//! messages in order with the driver messages around them. So that is the only place
//! these go. No second sink, because two sinks means two formats and a boot log that
//! reads differently depending on where it was caught.
//!
//! Two rules `/dev/kmsg` imposes, both learned the hard way. It makes **one record per
//! write**, so a line must be formatted before it is written or it arrives in pieces:
//!
//! ```text
//! [3.087747] panel
//! [3.087822] 256
//! [3.088092] x
//! [3.088318] 144
//! ```
//!
//! And a failed write there panics `eprintln!`, which killed the menu mid-line. Hence
//! one write per line, and every error dropped: a log able to take the program down is
//! worse than no log at all.

use std::fs::OpenOptions;
use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, OnceLock};

enum Sink {
    Node(std::fs::File),
    Sudo(Child),
}

fn open_sink() -> Option<Sink> {
    if let Ok(f) = OpenOptions::new().write(true).open("/dev/kmsg") {
        return Some(Sink::Node(f));
    }
    Command::new("sudo")
        .args(["-n", "sh", "-c", "cat > /dev/kmsg"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
        .map(Sink::Sudo)
}

fn sender() -> &'static mpsc::Sender<String> {
    static TX: OnceLock<mpsc::Sender<String>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<String>();
        let _ = std::thread::Builder::new()
            .name("kmsg-log".into())
            .spawn(move || {
                // Wait for the first queued log line before spawning sudo/PAM,
                // keeping UI startup completely non-blocking during cold boot.
                let Ok(first) = rx.recv() else { return };
                let Some(mut sink) = open_sink() else { return };
                let mut write_one = |mut line: String| {
                    line.push('\n');
                    let bytes = line.as_bytes();
                    let _ = match &mut sink {
                        Sink::Node(f) => f.write_all(bytes),
                        Sink::Sudo(child) => match child.stdin.as_mut() {
                            Some(pipe) => pipe.write_all(bytes).and_then(|()| pipe.flush()),
                            None => Ok(()),
                        },
                    };
                };
                write_one(first);
                while let Ok(line) = rx.recv() {
                    write_one(line);
                }
            });
        tx
    })
}

/// Queue one line for `/dev/kmsg` without blocking the caller on `sudo` PAM startup.
pub fn write_line(text: &str) {
    let _ = sender().send(text.to_owned());
}

/// `eprintln!`, but as a single write, to the kernel log, and unable to panic.
///
/// Same formatting, so converting a call is only the name.
#[macro_export]
macro_rules! logline {
    ($($arg:tt)*) => { $crate::log::write_line(&format!($($arg)*)) };
}
