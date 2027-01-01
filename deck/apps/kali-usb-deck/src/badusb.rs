//! `kali-usb-deck --badusb`: types a DuckyScript 1.0 payload on the computer at the other
//! end of the USB-C cable. `/usr/bin/cz-badusb` starts it.
//!
//! The whole script is read before the first key, so a mistake in it types nothing. The
//! keys go to `/dev/hidg0` as boot keyboard reports. Without that device, the USB port
//! is switched to Combo mode, which keeps its network, and SSH over it, alive.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use flipctl_app::xdg;

use crate::bt_hid::hid;
use crate::net_util::{file_label, libc_euid, scan_files};
use crate::usb_arsenal::{scan_isos, SYSTEM_PAYLOADS};

const USAGE: &str = "Usage: cz-badusb [--dry-run] <payload.duck> | --menu";
const DEVICE: &str = "/dev/hidg0";

/// How long a key is down, the pause after it, and one more after each typed character.
const HOLD: Duration = Duration::from_millis(12);
const GAP: Duration = Duration::from_millis(8);
const TYPING_GAP: Duration = Duration::from_millis(8);

/// Limits for numbers that can only be a mistake: a payload waits up to an hour in one
/// DELAY and a minute between lines, and repeats a line 10,000 times. Larger numbers
/// count as these.
const MAX_DELAY_MS: u64 = 60 * 60 * 1000;
const MAX_DEFAULT_DELAY_MS: u64 = 60 * 1000;
const MAX_REPEAT: u64 = 10_000;

const TAB: u8 = 0x2b;

/// The modifier bit that a word stands for.
fn modifier(word: &str) -> Option<u8> {
    Some(match word {
        "CTRL" | "CONTROL" => 0x01,
        "SHIFT" => 0x02,
        "ALT" => 0x04,
        "GUI" | "WINDOWS" | "COMMAND" | "META" => 0x08,
        "RCTRL" => 0x10,
        "RSHIFT" => 0x20,
        "RALT" => 0x40,
        _ => return None,
    })
}

/// The usage of a key that has a name.
fn named_key(word: &str) -> Option<u8> {
    Some(match word {
        "ENTER" | "RETURN" => hid::ENTER,
        "ESC" | "ESCAPE" => 0x29,
        "BACKSPACE" | "BKSP" => hid::BACKSPACE,
        "TAB" => TAB,
        "SPACE" => 0x2c,
        "CAPSLOCK" => 0x39,
        "PRINTSCREEN" => 0x46,
        "SCROLLLOCK" => 0x47,
        "PAUSE" => 0x48,
        "INSERT" => 0x49,
        "HOME" => hid::HOME,
        "PAGEUP" => 0x4b,
        "DELETE" | "DEL" => hid::DELETE,
        "END" => hid::END,
        "PAGEDOWN" => 0x4e,
        "RIGHT" | "RIGHTARROW" => hid::RIGHT,
        "LEFT" | "LEFTARROW" => hid::LEFT,
        "DOWN" | "DOWNARROW" => hid::DOWN,
        "UP" | "UPARROW" => hid::UP,
        "APP" | "MENU" => 0x65,
        _ => {
            let n = word.strip_prefix('F').filter(|n| !n.starts_with(['0', '+']))?;
            0x39 + n.parse::<u8>().ok().filter(|n| (1..=12).contains(n))?
        }
    })
}

/// How a character is typed on a US keyboard: modifiers and key.
fn typed(c: char) -> Option<(u8, u8)> {
    if c == '\t' {
        return Some((0, TAB));
    }
    hid::usage(c)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    /// Only modifiers, or one key with its modifiers. `shown` is for the log.
    Keys {
        modifiers: u8,
        key: u8,
        shown: String,
    },
    Type {
        text: String,
        enter: bool,
    },
    Delay(u64),
    DefaultDelay(u64),
    /// A line that is not DuckyScript. The payload goes on without it.
    Unknown(String),
}

#[derive(Debug, PartialEq, Eq)]
struct Step {
    /// The line in the file, from 1.
    line: usize,
    times: u64,
    /// Shared: a file can hold many a REPEAT of one long line.
    action: Rc<Action>,
}

/// The number of a command, no more than `max`. A negative one counts as 0, and so does
/// none at all.
fn number(line: usize, command: &str, text: &str, max: u64) -> Result<u64, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    let (negative, digits) = match text.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("line {line}: {command} needs a whole number, not {}", quoted(text)));
    }
    // Digits that do not fit are too large, not wrong.
    Ok(if negative { 0 } else { digits.parse().unwrap_or(max).min(max) })
}

/// What one line does, or `None` for a comment or an empty line.
fn action(line: usize, text: &str) -> Result<Option<Action>, String> {
    let upper = text.to_uppercase();
    if text.is_empty()
        || text.starts_with('#')
        || upper == "REM"
        || upper.starts_with("REM ")
        || upper.starts_with("REM\t")
    {
        return Ok(None);
    }
    let (command, rest) = text.split_once(' ').unwrap_or((text, ""));
    let command = command.to_uppercase();
    Ok(Some(match command.as_str() {
        "DEFAULT_DELAY" | "DEFAULTDELAY" => {
            Action::DefaultDelay(number(line, &command, rest, MAX_DEFAULT_DELAY_MS)?)
        }
        "DELAY" => Action::Delay(number(line, &command, rest, MAX_DELAY_MS)?),
        "STRING" | "STRINGLN" => Action::Type { text: rest.into(), enter: command == "STRINGLN" },
        _ => chord(text).unwrap_or_else(|| Action::Unknown(text.into())),
    }))
}

/// `CTRL ALT t`, `GUI SPACE`, `F5` or a single character.
fn chord(text: &str) -> Option<Action> {
    let (mut modifiers, mut key) = (0, 0);
    let words: Vec<&str> = text.split_whitespace().collect();
    for word in &words {
        let upper = word.to_uppercase();
        if let Some(bit) = modifier(&upper) {
            modifiers |= bit;
        } else if let Some(usage) = named_key(&upper) {
            key = usage;
        } else {
            let mut chars = word.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else { return None };
            // The key itself: a chord says SHIFT when it wants it.
            key = typed(c.to_ascii_lowercase())?.1;
        }
    }
    Some(Action::Keys { modifiers, key, shown: words.join("+") })
}

/// The whole script, or the first mistake in it.
fn parse(script: &str) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    // What a REPEAT does again.
    let mut last: Option<Rc<Action>> = None;
    let script = script.replace("\r\n", "\n");
    let ends =
        ['\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}'];
    for (line, text) in (1..).zip(script.split(ends)) {
        let text = text.trim();
        let upper = text.to_uppercase();
        if let (true, Some(again)) = (upper.starts_with("REPEAT "), &last) {
            let count = text.split_whitespace().nth(1).unwrap_or_default();
            let times = number(line, "REPEAT", count, MAX_REPEAT)?.max(1);
            steps.push(Step { line, times, action: Rc::clone(again) });
            continue;
        }
        let Some(action) = action(line, text)?.map(Rc::new) else { continue };
        if !["REM", "DELAY", "DEFAULT"].iter().any(|p| upper.starts_with(p)) {
            last = Some(Rc::clone(&action));
        }
        steps.push(Step { line, times: 1, action });
    }
    Ok(steps)
}

/// Text in quotes, with what a terminal would act on written out.
fn quoted(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => out.extend(['\\', c]),
            ' '..='~' => out.push(c),
            c if c.escape_debug().count() == 1 => out.push(c),
            c if (c as u32) < 0x100 => out += &format!("\\x{:02x}", c as u32), // not-a-panel-dimension
            c if (c as u32) < 0x1_0000 => out += &format!("\\u{:04x}", c as u32),
            c => out += &format!("\\U{:08x}", c as u32),
        }
    }
    out.push(quote);
    out
}

/// Where the keys go, and the clock they keep to.
trait Keyboard {
    fn report(&mut self, report: [u8; 8]) -> io::Result<()>;
    fn pause(&mut self, time: Duration) -> io::Result<()>;

    fn tap(&mut self, modifiers: u8, key: u8) -> io::Result<()> {
        self.report([modifiers, 0, key, 0, 0, 0, 0, 0])?;
        self.pause(HOLD)?;
        self.report([0; 8])?;
        self.pause(GAP)
    }
}

/// `--dry-run`: says what it would do, and touches nothing.
struct DryRun;

impl Keyboard for DryRun {
    fn report(&mut self, _: [u8; 8]) -> io::Result<()> {
        Ok(())
    }
    fn pause(&mut self, _: Duration) -> io::Result<()> {
        Ok(())
    }
}

/// The signal that asked to stop, or 0.
static STOP: AtomicI32 = AtomicI32::new(0);

fn stopped() -> io::Result<()> {
    if STOP.load(Ordering::Relaxed) == 0 {
        Ok(())
    } else {
        Err(io::ErrorKind::Interrupted.into())
    }
}

/// While this is held, a signal ends the payload rather than the process, which would
/// leave a key down on the other computer.
struct Signals([(libc::c_int, libc::sigaction); 3]);

extern "C" fn on_signal(signal: libc::c_int) {
    STOP.store(signal, Ordering::Relaxed);
}

impl Signals {
    fn hold() -> Self {
        STOP.store(0, Ordering::Relaxed);
        Self([libc::SIGINT, libc::SIGTERM, libc::SIGHUP].map(|signal| {
            // SAFETY: both structs are plain data; the handler only stores to an atomic.
            unsafe {
                let mut was: libc::sigaction = std::mem::zeroed();
                let mut now: libc::sigaction = std::mem::zeroed();
                now.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
                libc::sigaction(signal, &now, &mut was);
                (signal, was)
            }
        }))
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        for (signal, was) in &self.0 {
            // SAFETY: `was` is what `sigaction` gave for this signal.
            unsafe { libc::sigaction(*signal, was, std::ptr::null_mut()) };
        }
    }
}

struct Gadget(File);

impl Gadget {
    fn open() -> Result<Self, String> {
        let open = || {
            OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(DEVICE)
        };
        let mut file = open();
        if file.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied) {
            let _ = as_root(&["chmod", "666", DEVICE]).status();
            file = open();
        }
        file.map(Self).map_err(|e| format!("{DEVICE}: {e}"))
    }

    /// Wait until the other computer has taken the report before this one.
    fn wait(&self, time: Duration) {
        let mut fd = libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
        // SAFETY: one valid pollfd.
        unsafe { libc::poll(&mut fd, 1, time.as_millis() as i32) };
    }

    /// Let every key go, also after a signal. A computer that does not listen gets half
    /// a second.
    fn release(&mut self) {
        let end = Instant::now() + Duration::from_millis(500);
        while Instant::now() < end {
            match self.0.write(&[0; 8]) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.wait(Duration::from_millis(50));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                _ => return,
            }
        }
    }
}

impl Keyboard for Gadget {
    fn report(&mut self, report: [u8; 8]) -> io::Result<()> {
        loop {
            stopped()?;
            match self.0.write(&report) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.wait(Duration::from_millis(100));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(io::Error::new(e.kind(), format!("{DEVICE}: {e}"))),
                Ok(_) => return Ok(()),
            }
        }
    }

    fn pause(&mut self, time: Duration) -> io::Result<()> {
        let end = Instant::now() + time;
        loop {
            stopped()?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(Duration::from_millis(50)));
        }
    }
}

fn play(steps: &[Step], keys: &mut impl Keyboard, log: &mut impl Write) -> io::Result<()> {
    let mut default_delay = Duration::ZERO;
    for step in steps {
        for _ in 0..step.times {
            let at = format!("  L{:02}:", step.line);
            match &*step.action {
                Action::DefaultDelay(ms) => {
                    default_delay = Duration::from_millis(*ms);
                    continue;
                }
                Action::Delay(ms) => {
                    writeln!(log, "{at} DELAY {ms}ms")?;
                    keys.pause(Duration::from_millis(*ms))?;
                    continue;
                }
                Action::Unknown(text) => {
                    writeln!(log, "{at} [WARN] Unknown command: {text}")?;
                    continue;
                }
                Action::Type { text, enter } => {
                    let preview = if text.chars().count() <= 28 {
                        text.clone()
                    } else {
                        text.chars().take(25).chain("...".chars()).collect()
                    };
                    let command = if *enter { "STRINGLN" } else { "STRING" };
                    writeln!(log, "{at} {command} {}", quoted(&preview))?;
                    for (modifiers, key) in text.chars().filter_map(typed) {
                        keys.tap(modifiers, key)?;
                        keys.pause(TYPING_GAP)?;
                    }
                    if *enter {
                        keys.tap(0, hid::ENTER)?;
                    }
                }
                Action::Keys { modifiers, key, shown } => {
                    writeln!(log, "{at} KEY {shown}")?;
                    keys.tap(*modifiers, *key)?;
                }
            }
            if !default_delay.is_zero() {
                keys.pause(default_delay)?;
            }
        }
    }
    Ok(())
}

/// A command as root: as it is for root, else through `sudo`, which must not ask.
fn as_root(argv: &[&str]) -> Command {
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc_euid() } == 0 {
        let mut command = Command::new(argv[0]);
        command.args(&argv[1..]);
        return command;
    }
    let mut command = Command::new("sudo");
    command.arg("-n").args(argv);
    command
}

fn gadget(args: &[&str]) -> bool {
    let helper = xdg::cz_bin_str("cz-usb-gadget");
    let argv: Vec<&str> = std::iter::once(helper.as_str()).chain(args.iter().copied()).collect();
    as_root(&argv).status().is_ok_and(|s| s.success())
}

/// Switch the port to Combo mode when it is no keyboard yet.
fn ensure_device() -> Result<(), String> {
    let there = || Path::new(DEVICE).exists();
    if there() {
        return Ok(());
    }
    println!("[*] {DEVICE} not active; enabling composite Net+HID (combo) mode...");
    if !gadget(&["combo"]) {
        return Err("Failed to enable USB combo gadget mode".into());
    }
    for _ in 0..25 {
        if there() {
            println!("[*] Waiting 1.2s for target USB HID enumeration...");
            std::thread::sleep(Duration::from_millis(1200));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("{DEVICE} did not appear after enabling combo gadget"))
}

fn execute(name: &str, steps: &[Step], keys: &mut impl Keyboard) -> io::Result<()> {
    let mut log = io::stdout();
    writeln!(log, "[*] Executing BadUSB payload: {name}")?;
    play(steps, keys, &mut log)
}

/// Type the payload. Gives the exit status: 0, or 128 and the signal that stopped it.
fn run(path: &Path, dry_run: bool) -> Result<i32, String> {
    let name = file_label(path);
    let script = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let steps = parse(&String::from_utf8_lossy(&script)).map_err(|why| format!("{name}: {why}"))?;

    let done = if dry_run {
        execute(&name, &steps, &mut DryRun)
    } else {
        ensure_device()?;
        let _signals = Signals::hold();
        let mut keys = Gadget::open()?;
        let done = execute(&name, &steps, &mut keys);
        keys.release();
        done
    };
    match done {
        Ok(()) => {
            println!("[+] Payload {name} finished.");
            Ok(0)
        }
        Err(e) if e.kind() == io::ErrorKind::Interrupted => {
            eprintln!("[!] Payload {name} stopped.");
            Ok(128 + STOP.load(Ordering::Relaxed)) // not-a-panel-dimension
        }
        Err(e) => Err(e.to_string()),
    }
}

/// The payload that `name` is: a path, or a file in a payload folder.
fn find(name: &str) -> Option<PathBuf> {
    let home = xdg::user_home().join("payloads");
    let folders = std::iter::once(home).chain(SYSTEM_PAYLOADS.map(PathBuf::from));
    std::iter::once(PathBuf::from(name))
        .chain(folders.map(|folder| folder.join(name)))
        .find(|path| path.is_file())
}

/// Print `question` and read the answer. `None` when there is no more input.
fn ask(question: &str) -> Option<String> {
    print!("{question}");
    let _ = io::stdout().flush();
    let mut answer = String::new();
    match io::stdin().lock().read_line(&mut answer) {
        Ok(1..) => Some(answer.trim().to_string()),
        _ => None,
    }
}

/// The entry that the user typed the number of.
fn chosen<'a, T>(items: &'a [T], answer: &str) -> Option<&'a T> {
    items.get(answer.parse::<usize>().ok()?.checked_sub(1)?)
}

/// `--menu`: what the USB Arsenal app does, as text for a terminal.
fn menu() -> Option<i32> {
    loop {
        print!("\x1b[H\x1b[2J\x1b[3J");
        println!("=== KALI CYBERDECK USB ARSENAL ===");
        println!("1) Fire BadUSB Payload (.duck)");
        println!("2) Mount Boot ISO / Loot IMG");
        println!("3) Create 64MB FAT32 Loot IMG");
        println!("4) Switch Mode: MTP (~/Public)");
        println!("5) Switch Mode: Combo (Net+HID)");
        println!("6) Disable USB Gadget (Host)");
        println!("q) Quit");
        match ask("Select [1-6/q]: ")?.to_lowercase().as_str() {
            "q" | "exit" | "" => return Some(0),
            "1" => {
                let home = xdg::user_home().join("payloads").to_string_lossy().into_owned();
                let [a, b] = SYSTEM_PAYLOADS;
                let payloads = scan_files(&[&home, a, b], &["duck", "txt"]);
                if payloads.is_empty() {
                    println!("No .duck payloads in {home}");
                } else {
                    for (i, path) in (1..).zip(&payloads) {
                        println!("  {i}) {}", file_label(path));
                    }
                    if let Some(path) = chosen(&payloads, &ask("Payload #: ")?) {
                        match run(path, false) {
                            Ok(0) => {}
                            Ok(status) => return Some(status),
                            Err(why) => println!("[ERR] {why}"),
                        }
                    }
                }
            }
            "2" => mount_image()?,
            "3" => drop(gadget(&["create-loot", "64"])),
            "4" => drop(gadget(&["mtp"])),
            "5" => drop(gadget(&["combo"])),
            "6" => drop(gadget(&["off"])),
            _ => continue,
        }
        ask("Press Enter...")?;
    }
}

fn mount_image() -> Option<()> {
    let folder = xdg::user_home().join("isos");
    // SAFETY: `geteuid` has no preconditions.
    let images = scan_isos(&folder, unsafe { libc_euid() });
    if images.is_empty() {
        println!("No .iso/.img in {} (choose 3 to create loot.img)", folder.display());
        return Some(());
    }
    for (i, (path, issue)) in (1..).zip(&images) {
        let name = file_label(path);
        match issue {
            Some(issue) => println!("  {i}) {name} [cannot mount: {}]", issue.badge()),
            None => {
                let bytes = path.metadata().map_or(0, |m| m.len());
                println!("  {i}) {name} ({}MB)", bytes >> 20);
            }
        }
    }
    let (path, issue) = match chosen(&images, &ask("Image #: ")?) {
        Some(image) => image,
        None => return Some(()),
    };
    let name = file_label(path);
    if let Some(issue) = issue {
        println!("[!] Cannot mount {name}: {}", issue.hint(&name));
    } else {
        let mode = if name.to_lowercase().contains("loot") { "loot" } else { "iso" };
        gadget(&[mode, &path.to_string_lossy()]);
    }
    Some(())
}

/// Everything after `--badusb`. Gives the exit status.
pub fn main(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help") => {
            println!("{USAGE}");
            return 0;
        }
        Some("--menu") => return menu().unwrap_or(0),
        _ => {}
    }
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let Some(name) = args.iter().find(|a| *a != "--dry-run") else {
        eprintln!("ERROR: Missing payload file path");
        return 1;
    };
    let Some(path) = find(name) else {
        eprintln!("ERROR: Payload not found: {name}");
        return 1;
    };
    run(&path, dry_run).unwrap_or_else(|why| {
        eprintln!("ERROR: {why}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keeps the reports and the time a payload takes, and can fail after some reports.
    #[derive(Default)]
    struct Recorder {
        reports: Vec<[u8; 8]>,
        waited: Duration,
        fails_after: Option<usize>,
    }

    impl Keyboard for Recorder {
        fn report(&mut self, report: [u8; 8]) -> io::Result<()> {
            if self.fails_after == Some(self.reports.len()) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            self.reports.push(report);
            Ok(())
        }
        fn pause(&mut self, time: Duration) -> io::Result<()> {
            self.waited += time;
            Ok(())
        }
    }

    /// The presses of a payload as (modifiers, key), and the recorder.
    fn typed_by(script: &str) -> (Vec<(u8, u8)>, Recorder) {
        let mut keys = Recorder::default();
        play(&parse(script).unwrap(), &mut keys, &mut io::sink()).unwrap();
        let mut presses = Vec::new();
        for [press, release] in keys.reports.as_chunks::<2>().0 {
            assert_eq!(*release, [0; 8], "every press is let go");
            assert_eq!([press[1], press[3], press[4], press[5], press[6], press[7]], [0; 6]);
            presses.push((press[0], press[2]));
        }
        assert_eq!(keys.reports.len(), presses.len() * 2);
        (presses, keys)
    }

    fn logged(script: &str) -> String {
        let mut log = Vec::new();
        play(&parse(script).unwrap(), &mut DryRun, &mut log).unwrap();
        String::from_utf8(log).unwrap()
    }

    #[test]
    fn the_log_is_what_the_python_helper_printed() {
        assert_eq!(
            logged(include_str!("../tests/data/every-command.duck")),
            include_str!("../tests/data/every-command.log")
        );
        assert_eq!(
            logged("REPEAT\nREPEAT 3\nDELAY\nDELAY -5\nDELAY +7\nSTRING a\nREPEAT 0\nREPEAT -2\n"),
            "  L01: [WARN] Unknown command: REPEAT\n  L02: [WARN] Unknown command: REPEAT\n  \
             L02: [WARN] Unknown command: REPEAT\n  L02: [WARN] Unknown command: REPEAT\n  \
             L03: DELAY 0ms\n  L04: DELAY 0ms\n  L05: DELAY 7ms\n  L06: STRING 'a'\n  \
             L07: STRING 'a'\n  L08: STRING 'a'\n"
        );
    }

    #[test]
    fn the_reports_are_what_the_python_helper_sent() {
        let steps = parse(include_str!("../tests/data/every-command.duck")).unwrap();
        let mut keys = Recorder::default();
        play(&steps, &mut keys, &mut io::sink()).unwrap();
        let sent: String =
            keys.reports.iter().map(|r| r.map(|b| format!("{b:02x}")).concat() + "\n").collect();
        assert_eq!(sent, include_str!("../tests/data/every-command.reports"));
    }

    #[test]
    fn a_signal_ends_the_payload_and_every_key_is_let_go() {
        use std::io::Read;
        use std::os::fd::OwnedFd;
        let (mut host, port) = std::os::unix::net::UnixStream::pair().unwrap();
        port.set_nonblocking(true).unwrap();
        let mut port = Gadget(File::from(OwnedFd::from(port)));
        let signals = Signals::hold();
        port.report([1, 0, 4, 0, 0, 0, 0, 0]).unwrap();
        // SAFETY: the handler above takes it.
        unsafe { libc::raise(libc::SIGTERM) };
        assert_eq!(STOP.load(Ordering::Relaxed), libc::SIGTERM);
        let hour = Duration::from_secs(3600);
        assert_eq!(port.pause(hour).unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(port.report([9; 8]).unwrap_err().kind(), io::ErrorKind::Interrupted);
        port.release();
        drop(signals);
        STOP.store(0, Ordering::Relaxed);
        drop(port);
        let mut got = Vec::new();
        host.read_to_end(&mut got).unwrap();
        assert_eq!(got, [1, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn every_character_has_its_us_key() {
        for (c, want) in [
            ('a', (0, 0x04)),
            ('z', (0, 0x1d)),
            ('A', (2, 0x04)),
            ('1', (0, 0x1e)),
            ('0', (0, 0x27)),
            ('!', (2, 0x1e)),
            (')', (2, 0x27)),
            (' ', (0, 0x2c)),
            ('\t', (0, 0x2b)),
            ('\\', (0, 0x31)),
            ('|', (2, 0x31)),
            ('"', (2, 0x34)),
            ('~', (2, 0x35)),
            ('?', (2, 0x38)),
        ] {
            assert_eq!(typed(c), Some(want), "{c:?}");
        }
        assert!((' '..='~').all(|c| typed(c).is_some()));
        assert_eq!(typed('é'), None);
    }

    #[test]
    fn strings_are_typed_and_skip_what_has_no_key() {
        assert_eq!(typed_by("STRING aé B").0, [(0, 4), (0, 0x2c), (2, 5)]);
        assert_eq!(typed_by("STRINGLN a").0, [(0, 4), (0, 0x28)]);
        assert_eq!(typed_by("STRING").0, []);
        assert_eq!(typed_by("STRING   a").0, [(0, 0x2c), (0, 0x2c), (0, 4)]);
        assert_eq!(typed_by("string a \r\n").0, [(0, 4)]);
    }

    #[test]
    fn chords_and_named_keys() {
        for (line, want) in [
            ("CTRL ALT t", (0x05, 0x17)),
            ("CONTROL ALT DEL", (0x05, 0x4c)),
            ("GUI SPACE", (0x08, 0x2c)),
            ("WINDOWS r", (0x08, 0x15)),
            ("COMMAND SHIFT 4", (0x0a, 0x21)),
            ("META", (0x08, 0)),
            ("RCTRL RSHIFT RALT ESC", (0x70, 0x29)),
            ("shift Tab", (0x02, 0x2b)),
            ("CTRL T", (0x01, 0x17)),
            ("F1", (0, 0x3a)),
            ("ALT F4", (0x04, 0x3d)),
            ("F12", (0, 0x45)),
            ("ENTER", (0, 0x28)),
            ("BKSP", (0, 0x2a)),
            ("CAPSLOCK", (0, 0x39)),
            ("PRINTSCREEN", (0, 0x46)),
            ("SCROLLLOCK", (0, 0x47)),
            ("PAUSE", (0, 0x48)),
            ("INSERT", (0, 0x49)),
            ("HOME", (0, 0x4a)),
            ("PAGEUP", (0, 0x4b)),
            ("END", (0, 0x4d)),
            ("PAGEDOWN", (0, 0x4e)),
            ("RIGHTARROW", (0, 0x4f)),
            ("LEFT", (0, 0x50)),
            ("DOWNARROW", (0, 0x51)),
            ("UP", (0, 0x52)),
            ("MENU", (0, 0x65)),
        ] {
            assert_eq!(typed_by(line).0, [want], "{line}");
        }
    }

    #[test]
    fn an_unknown_line_warns_and_types_nothing() {
        for line in ["BOGUS thing", "CTRL-ALT DEL", "F13", "F0", "F01", "CTRL é", "DELAY\t5"] {
            let (presses, keys) = typed_by(line);
            assert!(presses.is_empty() && keys.waited.is_zero(), "{line}");
            assert!(logged(line).contains("[WARN] Unknown command:"), "{line}");
        }
    }

    #[test]
    fn comments_do_nothing_and_are_not_repeated() {
        assert_eq!(parse("REM a\nrem\tb\nREM\n# c\n\n   \n").unwrap(), []);
        assert_eq!(typed_by("a\nREM x\n\nDELAY 1\nDEFAULT_DELAY 0\nREPEAT 2").0, [(0, 4); 3]);
    }

    #[test]
    fn a_repeat_holds_no_copy_of_the_text() {
        let script = format!("STRING {}\n{}", "x".repeat(4096), "REPEAT 2\n".repeat(50));
        let steps = parse(&script).unwrap();
        assert_eq!(steps.len(), 51);
        assert!(steps.iter().all(|s| Rc::ptr_eq(&s.action, &steps[0].action)));
    }

    #[test]
    fn a_wrong_number_is_found_before_the_first_key() {
        for (script, line, command, said) in [
            ("STRING a\nDELAY abc", 2, "DELAY", "'abc'"),
            ("GUI r\n\nREPEAT x", 3, "REPEAT", "'x'"),
            ("DEFAULTDELAY 1.5", 1, "DEFAULTDELAY", "'1.5'"),
            ("DELAY -", 1, "DELAY", "'-'"),
            ("DELAY 5 5", 1, "DELAY", "'5 5'"),
        ] {
            assert_eq!(
                parse(script).unwrap_err(),
                format!("line {line}: {command} needs a whole number, not {said}")
            );
        }
    }

    #[test]
    fn numbers_stay_in_their_limits() {
        let delay = |text: &str| match &*parse(text).unwrap().remove(0).action {
            Action::Delay(ms) | Action::DefaultDelay(ms) => *ms,
            other => panic!("{other:?}"),
        };
        assert_eq!(delay("DELAY 3600000"), MAX_DELAY_MS);
        assert_eq!(delay("DELAY 3600001"), MAX_DELAY_MS);
        assert_eq!(delay("DELAY 99999999999999999999999999"), MAX_DELAY_MS);
        assert_eq!(delay("DELAY -99999999999999999999999999"), 0);
        assert_eq!(delay("DEFAULT_DELAY 900000"), MAX_DEFAULT_DELAY_MS);
        assert_eq!(parse("a\nREPEAT 999999999").unwrap()[1].times, MAX_REPEAT);
    }

    #[test]
    fn the_time_between_keys_is_kept() {
        let tap = HOLD + GAP;
        assert_eq!(typed_by("DELAY 250").1.waited, Duration::from_millis(250));
        assert_eq!(typed_by("STRING ab").1.waited, (tap + TYPING_GAP) * 2);
        // The default delay follows keys and text, not DELAY or an unknown line.
        let script = "DEFAULT_DELAY 100\nENTER\nDELAY 5\nBOGUS\nENTER\nREPEAT 2\n";
        assert_eq!(
            typed_by(script).1.waited,
            (tap + Duration::from_millis(100)) * 4 + Duration::from_millis(5)
        );
    }

    #[test]
    fn a_failing_port_ends_the_payload() {
        let mut keys = Recorder { fails_after: Some(3), ..Default::default() };
        let steps = parse("STRING abc").unwrap();
        assert!(play(&steps, &mut keys, &mut io::sink()).is_err());
        assert_eq!(keys.reports.len(), 3);
    }

    #[test]
    fn the_payloads_that_come_with_the_system_have_no_mistakes() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../overlays/payloads");
        let mut seen = 0;
        for path in scan_files(&[&folder.to_string_lossy()], &["duck"]) {
            let steps = parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert!(steps.iter().all(|s| !matches!(*s.action, Action::Unknown(_))), "{path:?}");
            seen += 1;
        }
        assert!(seen >= 3);
    }

    #[test]
    fn a_menu_choice_counts_from_one() {
        let items = ["a", "b"];
        assert_eq!(chosen(&items, "2"), Some(&"b"));
        for none in ["0", "3", "", "-1", "x"] {
            assert_eq!(chosen(&items, none), None, "{none}");
        }
    }
}
