//! `czctl desktop-bar`: the status line of the HDMI desktop, in the i3bar protocol that
//! `swaybar` reads. `/usr/bin/cz-desktop-bar` starts it, as sway's `status_command`.
//!
//! A line goes out every 5 seconds, and at once when `cz-tunnel` changes its state. A
//! click on a block arrives on stdin. The colours are the Kali Dark tokens whatever
//! theme the panel has, because the sway bar around them is always Kali Dark.

use std::ffi::CString;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use cz_hub::posture::Posture;
use flipper_ui::clock;
use flipper_ui::theme::palette::DEFAULT as KALI_DARK;

const HEADER: &str = "{\"version\": 1, \"click_events\": true}\n[\n";
const REFRESH: Duration = Duration::from_secs(5);
/// How long after a click the line is drawn again: the helper needs a moment.
const AFTER_CLICK: Duration = Duration::from_millis(150);
const AUDIO_CACHE: Duration = Duration::from_secs(15);
const WPCTL_WAIT: Duration = Duration::from_millis(600);
/// A click is a few hundred bytes. More than this with no end is not a click.
const MAX_PENDING: usize = 64 * 1024;

const CTL: &str = "/usr/bin/cz-desktop-ctl";
const WPCTL: &str = "/usr/bin/wpctl";
const SINK: &str = "@DEFAULT_AUDIO_SINK@";
/// `cz-desktop-ctl` keeps the chosen output here.
const AUDIO_STATE_FILE: &str = "/run/user/1000/cz-desktop-audio";

type Rgb = (u8, u8, u8);

struct Block {
    name: &'static str,
    text: String,
    color: Rgb,
    background: Option<Rgb>,
    /// The gap after the block, or `None` for no separator.
    gap: Option<u8>,
}

impl Block {
    fn new(name: &'static str, text: impl Into<String>, color: Rgb, gap: u8) -> Self {
        Self { name, text: text.into(), color, background: None, gap: Some(gap) }
    }

    fn on(mut self, background: Rgb) -> Self {
        self.background = Some(background);
        self
    }

    fn json(&self) -> String {
        let hex = |(r, g, b): Rgb| format!("#{r:02x}{g:02x}{b:02x}");
        let mut out = format!(
            "{{\"name\": \"{}\", \"full_text\": {}, \"color\": \"{}\"",
            self.name,
            quoted(&format!(" {} ", self.text)),
            hex(self.color)
        );
        if let Some(background) = self.background {
            out += &format!(", \"background\": \"{}\"", hex(background));
        }
        match self.gap {
            Some(gap) => {
                out += &format!(", \"separator\": true, \"separator_block_width\": {gap}}}");
            }
            None => out += ", \"separator\": false}",
        }
        out
    }
}

/// A JSON string in plain ASCII.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for unit in text.encode_utf16() {
        match unit {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x20..=0x7e => out.push(unit as u8 as char),
            _ => out += &format!("\\u{unit:04x}"),
        }
    }
    out.push('"');
    out
}

type Pill = (String, Rgb);

struct Readings {
    audio: String,
    /// The badge and the tone of `cz-tunnel`; no badge, no block.
    tunnel: (String, String),
    net: Pill,
    ram: Pill,
    temp: Pill,
    battery: Pill,
    clock: String,
}

fn line(now: &Readings) -> String {
    let c = &KALI_DARK;
    let mut blocks = vec![
        Block::new("apps", "[Apps: Alt+Space]", c.kali_cyan, 8).on(c.kali_sel_bg),
        Block::new("term", "[Term: Alt+Enter]", c.bar_fg, 8).on(c.kali_panel),
        Block::new("guide", "[? Guide: Fn+H]", c.tun_ok_fg, 12).on(c.tun_ok_bg),
        Block::new("audio", now.audio.as_str(), c.bar_fg, 10),
    ];
    let (badge, tone) = &now.tunnel;
    if !badge.is_empty() {
        let (ink, ground) = match tone.as_str() {
            "crit" => (c.tun_crit_fg, c.tun_crit_bg),
            "warn" => (c.tun_warn_fg, c.tun_warn_bg),
            _ => (c.tun_ok_fg, c.tun_ok_bg),
        };
        blocks.push(Block::new("tunnel", badge.as_str(), ink, 8).on(ground));
    }
    for (name, (text, color)) in
        [("net", &now.net), ("ram", &now.ram), ("temp", &now.temp), ("bat", &now.battery)]
    {
        blocks.push(Block::new(name, text.as_str(), *color, 10));
    }
    blocks.push(Block { gap: None, ..Block::new("clock", now.clock.as_str(), c.press_fg, 0) });
    let blocks: Vec<String> = blocks.iter().map(Block::json).collect();
    format!("[{}]", blocks.join(", "))
}

fn read(path: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|text| text.trim().to_string())
}

/// Quiet, then yellow, then red.
fn level(value: i64, warn: i64, crit: i64) -> Rgb {
    if value >= crit {
        KALI_DARK.kali_red
    } else if value >= warn {
        KALI_DARK.kali_yellow
    } else {
        KALI_DARK.status_dim
    }
}

/// Memory in use, and the compressed swap (`/proc/swaps`) while there is some in it.
fn memory(meminfo: Option<&str>, swaps: &str) -> Pill {
    let Some(meminfo) = meminfo else { return ("Mem --".into(), KALI_DARK.status_dim) };
    let mib = |key: &str| {
        meminfo
            .lines()
            .find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<i64>().ok())
            .unwrap_or(0)
            / 1024
    };
    let total = mib("MemTotal:");
    let used = (total - mib("MemAvailable:")).max(0);
    let percent = if total > 0 { used * 100 / total } else { 0 };
    let zram = swaps
        .lines()
        .filter(|l| l.starts_with("/dev/zram"))
        .filter_map(|l| l.split_whitespace().nth(3)?.parse::<i64>().ok())
        .sum::<i64>()
        / 1024;
    let mut text = format!("RAM {used}/{total}M");
    if zram > 0 {
        text += &format!(" ZRAM {zram}M");
    }
    (text, level(percent, 75, 88))
}

#[cfg(test)]
fn cpu_temp(millidegrees: Option<&str>) -> Pill {
    cpu_temp_in(millidegrees, flipper_ui::status::TempUnit::Celsius)
}

fn cpu_temp_in(millidegrees: Option<&str>, unit: flipper_ui::status::TempUnit) -> Pill {
    use flipper_ui::status::TempUnit;
    let suffix = unit.label();
    match millidegrees.and_then(|t| t.parse::<i64>().ok()) {
        Some(t) => {
            let c = t.div_euclid(1000);
            let shown = match unit {
                TempUnit::Celsius => c,
                TempUnit::Fahrenheit => (t * 9).div_euclid(5000) + 32,
            };
            (format!("{shown}\u{b0}{suffix}"), level(c, 65, 75))
        }
        None => (format!("--\u{b0}{suffix}"), KALI_DARK.status_dim),
    }
}

fn battery(supplies: &Path) -> Pill {
    let mut found: Vec<PathBuf> =
        std::fs::read_dir(supplies).into_iter().flatten().flatten().map(|e| e.path()).collect();
    found.sort();
    for supply in found {
        let get = |name: &str| read(supply.join(name));
        if !get("type").is_some_and(|t| t.eq_ignore_ascii_case("battery")) {
            continue;
        }
        let Some(percent) = get("capacity").and_then(|c| c.parse::<i64>().ok()) else { continue };
        // A full battery on USB does not say Charging, but no current leaves it. One that
        // discharges can have no reading, or a 0 between two of them.
        let status = get("status").unwrap_or_default().to_ascii_lowercase();
        let current = get("current_now").unwrap_or_else(|| "0".into());
        let no_loss = current.parse::<i64>().is_ok_and(|ua| ua >= 0);
        let on_usb = status == "charging" || (status != "discharging" && no_loss);
        let color = if on_usb {
            KALI_DARK.kali_green
        } else if percent <= 20 {
            KALI_DARK.kali_red
        } else {
            KALI_DARK.bar_fg
        };
        let icon = if on_usb { "\u{26a1}" } else { "" };
        return (format!("Bat {percent}%{icon}"), color);
    }
    ("USB".into(), KALI_DARK.kali_green)
}

/// Wi-Fi and cable first, then anything else, USB networks last.
fn interface_order(name: &str) -> u8 {
    if ["wl", "lan", "en", "eth"].iter().any(|p| name.starts_with(p)) {
        0
    } else if name.starts_with("usb") {
        2
    } else {
        1
    }
}

fn network(posture: Posture) -> Pill {
    match posture {
        Posture::Passive => return ("PASSIVE".into(), KALI_DARK.kali_yellow),
        Posture::Stealth => return ("STEALTH".into(), KALI_DARK.kali_yellow),
        Posture::Off => {}
    }
    let sys = Path::new("/sys/class/net");
    let mut names: Vec<String> = std::fs::read_dir(sys)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "lo")
        .collect();
    names.sort_by(|a, b| (interface_order(a), a).cmp(&(interface_order(b), b)));
    for name in names {
        let state = read(sys.join(&name).join("operstate")).unwrap_or_default();
        if !matches!(state.as_str(), "up" | "unknown") {
            continue;
        }
        let ip = flipper_ui::status::ipv4_all(&name).into_iter().next();
        if let Some(ip) = ip.filter(|ip| !ip.starts_with("127.")) {
            return (format!("{name} {ip}"), KALI_DARK.kali_cyan);
        }
    }
    ("offline".into(), KALI_DARK.disabled_fg)
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum Sink {
    Speaker,
    Hdmi,
}

/// The default sink in `wpctl status`, and its volume as the bar writes it.
fn default_sink(status: &str) -> (Sink, String) {
    const NEXT: [&str; 4] = ["Sources:", "Filters:", "Streams:", "Video"];
    let sinks = status.lines().skip_while(|l| !l.contains("Sinks:")).skip(1);
    for line in sinks.take_while(|l| !NEXT.iter().any(|n| l.contains(n))) {
        if !line.contains('*') {
            continue;
        }
        let sink = if line.to_lowercase().contains("hdmi") { Sink::Hdmi } else { Sink::Speaker };
        let volume = line
            .split_once("[vol:")
            .and_then(|(_, rest)| rest.split(']').next())
            .and_then(|vol| {
                let level = vol.split_whitespace().next()?.parse::<f64>().ok()?;
                Some(if vol.contains("MUTED") {
                    " MUTE".into()
                } else {
                    format!(" {}%", (level * 100.0).round() as i64)
                })
            })
            .unwrap_or_default();
        return (sink, volume);
    }
    (Sink::Speaker, String::new())
}

fn audio_text((sink, volume): &(Sink, String)) -> String {
    format!("Audio: {}{volume}", if *sink == Sink::Hdmi { "HDMI" } else { "SPK" })
}

/// What a command prints, or `None` when it fails or takes longer than `wait`.
fn output_within(program: &str, args: &[&str], wait: Duration) -> Option<String> {
    let deadline = Instant::now() + wait;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = Vec::new();
    let mut done = false;
    if let Some(mut pipe) = child.stdout.take() {
        let mut buf = [0u8; 4096];
        while readable([pipe.as_raw_fd()], deadline.saturating_duration_since(Instant::now()))[0] {
            match pipe.read(&mut buf) {
                Ok(0) => {
                    done = true;
                    break;
                }
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    }
    if !done {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    (done && status.success()).then(|| String::from_utf8_lossy(&out).into_owned())
}

/// `wpctl` costs a process, so its answer is kept for a while, or until a click.
struct Audio {
    text: String,
    read_at: Option<Instant>,
}

impl Audio {
    fn text(&mut self) -> String {
        if self.read_at.is_none_or(|at| at.elapsed() >= AUDIO_CACHE) {
            let sink = output_within(WPCTL, &["status"], WPCTL_WAIT).map(|s| default_sink(&s));
            if let Some((sink, _)) = &sink {
                let word = if *sink == Sink::Hdmi { "hdmi\n" } else { "speaker\n" };
                let _ = std::fs::write(AUDIO_STATE_FILE, word);
            }
            self.text = audio_text(&sink.unwrap_or((Sink::Speaker, String::new())));
            self.read_at = Some(Instant::now());
        }
        self.text.clone()
    }
}

/// An `inotify` watch on the state that `cz-tunnel` writes: no polling. While the folder
/// is not there, its parent is watched for it.
struct TunnelWatch {
    dir: PathBuf,
    fd: i32,
    dir_wd: i32,
    parent_wd: i32,
    /// Badge and tone, both as `cz-tunnel` wrote them. No badge when the tone is `off`.
    badge: (String, String),
}

impl TunnelWatch {
    fn new(dir: PathBuf) -> Self {
        // SAFETY: no pointers; a failure gives a negative number.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        let badge = Default::default();
        let mut watch = Self { dir, fd, dir_wd: -1, parent_wd: -1, badge };
        watch.attach();
        watch.badge = watch.load();
        watch
    }

    fn add(&self, path: &Path) -> i32 {
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else { return -1 };
        let mask = libc::IN_CLOSE_WRITE
            | libc::IN_MOVED_TO
            | libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_ATTRIB;
        // SAFETY: `path` is a C string that outlives the call.
        unsafe { libc::inotify_add_watch(self.fd, path.as_ptr(), mask) }
    }

    /// Watch the folder when it is there, else its parent, and not both: `/run` changes
    /// often.
    fn attach(&mut self) {
        if self.fd < 0 {
            return;
        }
        if self.dir_wd < 0 && self.parent_wd < 0 {
            // Before the folder is tried, so one made in between is still seen.
            self.parent_wd = self.dir.parent().map_or(-1, |parent| self.add(parent));
        }
        if self.dir_wd < 0 && self.dir.is_dir() {
            self.dir_wd = self.add(&self.dir);
        }
        if self.dir_wd >= 0 && self.parent_wd >= 0 {
            // SAFETY: both numbers came from the kernel and are still open.
            unsafe { libc::inotify_rm_watch(self.fd, self.parent_wd) };
            self.parent_wd = -1;
        }
    }

    fn load(&self) -> (String, String) {
        let state = std::fs::read(self.dir.join("state.json")).unwrap_or_default();
        let state: serde_json::Value = serde_json::from_slice(&state).unwrap_or_default();
        let get = |key: &str| state[key].as_str().unwrap_or_default().trim().to_string();
        let (badge, tone) = (get("badge"), get("badge_tone"));
        if badge.is_empty() || matches!(tone.as_str(), "" | "off") {
            return Default::default();
        }
        (badge.chars().take(10).collect(), tone)
    }

    /// Take the waiting events. True when the badge changed.
    fn changed(&mut self) -> bool {
        let mut any = self.fd < 0;
        let mut buf = [0u8; 4096];
        while self.fd >= 0 {
            // SAFETY: the kernel writes at most `buf.len()` bytes into `buf`.
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            let Ok(n @ 1..) = usize::try_from(n) else { break };
            any = true;
            // `struct inotify_event`: wd, mask, cookie, len, then `len` bytes of name.
            let mut events = &buf[..n];
            while let Some((head, rest)) = events.split_at_checked(16) {
                let word = |i: usize| u32::from_ne_bytes(head[i..i + 4].try_into().unwrap());
                // The folder is gone, and its watch with it.
                if word(4) & libc::IN_IGNORED != 0 && word(0) as i32 == self.dir_wd {
                    self.dir_wd = -1;
                }
                events = rest.get(word(12) as usize..).unwrap_or_default();
            }
        }
        if !any {
            return false;
        }
        self.attach();
        let was = std::mem::take(&mut self.badge);
        self.badge = self.load();
        self.badge != was
    }
}

impl Drop for TunnelWatch {
    fn drop(&mut self) {
        if self.fd >= 0 {
            // SAFETY: this owns the descriptor.
            unsafe { libc::close(self.fd) };
        }
    }
}

/// The whole `{...}` objects in `pending`, which swaybar sends as an endless array. What
/// is left of an unfinished one stays in `pending`.
fn take_objects(pending: &mut Vec<u8>) -> Vec<serde_json::Value> {
    let mut found = Vec::new();
    let (mut depth, mut start, mut in_string, mut escaped) = (0u32, 0, false, false);
    for (i, &b) in pending.iter().enumerate() {
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => {
                if depth == 0 {
                    start = i;
                }
                depth += 1;
            }
            b'}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    found.extend(serde_json::from_slice(&pending[start..=i]));
                }
            }
            _ => {}
        }
    }
    if depth == 0 || pending.len() - start > MAX_PENDING {
        pending.clear();
    } else {
        pending.drain(..start);
    }
    found
}

/// The program that a click starts.
fn action(name: &str, button: i64) -> Option<&'static [&'static str]> {
    Some(match (name, button) {
        ("apps", 1) => &[CTL, "launch-menu"],
        ("guide", 1) => &["/usr/bin/cz-tiling-tutorial"],
        ("term" | "tunnel", 1) => &[CTL, "launch-term"],
        ("audio", 1) => &[CTL, "audio-toggle"],
        ("audio", 3) => &[WPCTL, "set-mute", SINK, "toggle"],
        ("audio", 4) => &[WPCTL, "set-volume", SINK, "5%+"],
        ("audio", 5) => &[WPCTL, "set-volume", SINK, "5%-"],
        _ => return None,
    })
}

/// Start a helper in a session of its own, away from the pipes to swaybar.
fn start(argv: &[&str]) -> Option<Child> {
    let mut command = Command::new(argv[0]);
    command.args(&argv[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: `setsid` may be called between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command.spawn().ok()
}

/// Wait until a descriptor can be read, or until `wait` is over. Negative ones are
/// ignored.
fn readable<const N: usize>(fds: [i32; N], wait: Duration) -> [bool; N] {
    let mut polled = fds.map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
    let wait = i32::try_from(wait.as_micros().div_ceil(1000)).unwrap_or(i32::MAX);
    // SAFETY: `polled` is an array of N entries.
    if unsafe { libc::poll(polled.as_mut_ptr(), N as libc::nfds_t, wait) } <= 0 {
        return [false; N];
    }
    polled.map(|p| p.revents != 0)
}

fn bar(input: i32, out: &mut impl Write, mut audio: Audio) -> io::Result<()> {
    out.write_all(HEADER.as_bytes())?;
    out.flush()?;

    let dir = std::env::var_os("CZ_TUNNEL_RUN_DIR")
        .filter(|d| !d.is_empty())
        .map_or_else(|| PathBuf::from("/run/cz-tunnel"), PathBuf::from);
    let mut tunnel = TunnelWatch::new(dir);
    let mut helpers: Vec<Child> = Vec::new();
    let mut pending = Vec::new();
    let mut comma = "";
    let mut next = Instant::now();
    loop {
        helpers.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
        if Instant::now() >= next {
            tunnel.changed();
            let meminfo = read("/proc/meminfo");
            let shown = line(&Readings {
                audio: audio.text(),
                tunnel: tunnel.badge.clone(),
                net: network(cz_hub::posture::current()),
                ram: memory(meminfo.as_deref(), &read("/proc/swaps").unwrap_or_default()),
                temp: cpu_temp_in(
                    read("/sys/class/thermal/thermal_zone0/temp").as_deref(),
                    flipper_ui::status::load_temp_unit(),
                ),
                battery: battery(Path::new("/sys/class/power_supply")),
                clock: clock::local().map_or_else(|| "--:--".into(), |time| time.to_string()),
            });
            writeln!(out, "{comma}{shown}")?;
            out.flush()?;
            comma = ",";
            next = Instant::now() + REFRESH;
        }

        let wait = next.saturating_duration_since(Instant::now());
        let [clicked, moved] = readable([input, tunnel.fd], wait);
        if moved && tunnel.changed() {
            next = Instant::now();
        }
        if !clicked {
            continue;
        }
        let mut buf = [0u8; 4096];
        // SAFETY: the kernel writes at most `buf.len()` bytes into `buf`.
        let n = unsafe { libc::read(input, buf.as_mut_ptr().cast(), buf.len()) };
        let Ok(n @ 1..) = usize::try_from(n) else {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted && n < 0 {
                continue;
            }
            // swaybar is gone.
            return Ok(());
        };
        pending.extend_from_slice(&buf[..n]);
        for click in take_objects(&mut pending) {
            let name = click["name"].as_str().unwrap_or_default();
            if name == "audio" {
                audio.read_at = None;
            }
            helpers.extend(action(name, click["button"].as_i64().unwrap_or(1)).and_then(start));
            next = Instant::now() + AFTER_CLICK;
        }
    }
}

pub fn run() -> ExitCode {
    let audio = Audio { text: String::new(), read_at: None };
    match bar(libc::STDIN_FILENO, &mut io::stdout().lock(), audio) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("czctl: desktop-bar: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("cz-desktop-bar-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Lines of the Python program that this replaced, for the same readings.
    const GOLDEN: &str = include_str!("../../tests/data/desktop-bar.golden.jsonl");

    fn meminfo(total: u32, available: u32) -> String {
        format!("MemTotal: {total} kB\nMemFree: 1 kB\nMemAvailable: {available} kB\n")
    }

    fn wpctl(name: &str, volume: &str) -> String {
        format!(
            "Audio\n ├─ Sinks:\n │      45. Built-in Audio [vol: 0.10]\n \
             │  *   57. {name} [vol: {volume}]\n ├─ Sources:\n │  *   58. Mic [vol: 0.99]\n"
        )
    }

    fn supply(files: &[(&str, &str)]) -> Pill {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = TempDir::new(&format!("supply{n}"));
        for (path, text) in [("ax/type", "USB"), ("bq/type", "Battery")].iter().chain(files) {
            let path = dir.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("{text}\n")).unwrap();
        }
        battery(&dir.0)
    }

    fn pair(badge: &str, tone: &str) -> (String, String) {
        (badge.into(), tone.into())
    }

    #[test]
    fn lines_match_the_python_bar_byte_for_byte() {
        let up = || ("lan0 192.168.1.42".to_string(), KALI_DARK.kali_cyan);
        let calm = meminfo(440_320, 311_296);
        let flat = ("bq/current_now", "-120000");
        let readings = [
            Readings {
                audio: audio_text(&default_sink(&wpctl("Speaker", "0.55"))),
                tunnel: pair("", ""),
                net: up(),
                ram: memory(Some(&calm), ""),
                temp: cpu_temp(Some("52615")),
                battery: supply(&[("bq/capacity", "83"), ("bq/status", "Discharging"), flat]),
                clock: "09:05".into(),
            },
            Readings {
                audio: audio_text(&default_sink(&wpctl("HDMI Out", "1.00 MUTED"))),
                tunnel: pair("HPRX", "ok"),
                net: up(),
                ram: memory(Some(&meminfo(440_320, 102_400)), ""),
                temp: cpu_temp(Some("65000")),
                battery: supply(&[("bq/capacity", "20"), ("bq/status", "Discharging"), flat]),
                clock: "23:59".into(),
            },
            Readings {
                audio: audio_text(&(Sink::Speaker, String::new())),
                tunnel: pair("PORTAL", "warn"),
                net: network(Posture::Stealth),
                ram: memory(Some(&meminfo(440_320, 20_480)), ""),
                temp: cpu_temp(Some("75000")),
                battery: supply(&[("bq/capacity", "61"), ("bq/status", "Charging")]),
                clock: "00:00".into(),
            },
            Readings {
                audio: audio_text(&default_sink("Sinks:\nSources:\n")),
                tunnel: pair("KILL", "crit"),
                net: network(Posture::Passive),
                ram: memory(None, ""),
                temp: cpu_temp(Some("x")),
                battery: supply(&[
                    ("bq/capacity", "99"),
                    ("bq/status", "Not charging"),
                    ("bq/current_now", "0"),
                ]),
                clock: "12:00".into(),
            },
            Readings {
                audio: audio_text(&default_sink(&wpctl("Speaker", "bad"))),
                tunnel: pair("", ""),
                net: ("offline".into(), KALI_DARK.disabled_fg),
                ram: memory(Some(&calm), ""),
                temp: cpu_temp(None),
                battery: supply(&[("bq/capacity", ""), ("bq/status", "Unknown")]),
                clock: "12:00".into(),
            },
        ];
        assert_eq!(GOLDEN.lines().count(), readings.len());
        for (golden, readings) in GOLDEN.lines().zip(&readings) {
            assert_eq!(line(readings), golden);
        }
    }

    #[test]
    fn cpu_temp_formats_fahrenheit_and_keeps_celsius_warning_thresholds() {
        use flipper_ui::status::TempUnit::Fahrenheit;
        assert_eq!(
            cpu_temp_in(Some("52615"), Fahrenheit),
            ("126\u{b0}F".into(), KALI_DARK.status_dim)
        );
        assert_eq!(
            cpu_temp_in(Some("65000"), Fahrenheit),
            ("149\u{b0}F".into(), KALI_DARK.kali_yellow)
        );
        assert_eq!(
            cpu_temp_in(Some("75000"), Fahrenheit),
            ("167\u{b0}F".into(), KALI_DARK.kali_red)
        );
        assert_eq!(cpu_temp_in(None, Fahrenheit), ("--\u{b0}F".into(), KALI_DARK.status_dim));
    }

    #[test]
    fn a_battery_that_discharges_is_never_shown_as_charging() {
        let at = |more: &[(&str, &str)]| {
            let mut files = vec![("bq/capacity", "55")];
            files.extend(more);
            supply(&files)
        };
        let plain = ("Bat 55%".to_string(), KALI_DARK.bar_fg);
        let on_usb = ("Bat 55%\u{26a1}".to_string(), KALI_DARK.kali_green);
        for current in ["0", "-120000"] {
            let files = [("bq/status", "Discharging"), ("bq/current_now", current)];
            assert_eq!(at(&files), plain, "{current}");
        }
        assert_eq!(at(&[("bq/status", "Discharging")]), plain, "no reading");
        assert_eq!(at(&[("bq/status", "Charging"), ("bq/current_now", "-5")]), on_usb);
        assert_eq!(at(&[("bq/status", "Full"), ("bq/current_now", "0")]), on_usb);
    }

    /// The sway bar around the blocks never changes its theme.
    #[test]
    fn every_golden_colour_is_a_kali_dark_token() {
        let mut seen = 0;
        for line in GOLDEN.lines() {
            let blocks: serde_json::Value = serde_json::from_str(line).unwrap();
            for block in blocks.as_array().unwrap() {
                for color in [&block["color"], &block["background"]] {
                    let Some(color) = color.as_str() else { continue };
                    seen += 1;
                    assert!(flipper_ui::theme::ALL_COLORS.iter().any(|t| t.1 == color), "{color}");
                }
            }
        }
        assert!(seen >= 10, "only {seen} colours");
    }

    #[test]
    fn zram_shows_only_while_it_is_in_use() {
        let info = meminfo(440_320, 311_296);
        let swaps = |used: &str| {
            format!(
                "Filename Type Size Used Priority\n/dev/zram0 partition 331772 {used} 100\n\
                 /swapfile file 999999 888888 -2\n"
            )
        };
        assert_eq!(memory(Some(&info), &swaps("0")).0, "RAM 126/430M");
        assert_eq!(memory(Some(&info), &swaps("900")).0, "RAM 126/430M");
        assert_eq!(memory(Some(&info), &swaps("35840")).0, "RAM 126/430M ZRAM 35M");
    }

    #[test]
    fn json_strings_are_escaped() {
        assert_eq!(quoted("a\"b\\c\n\u{b0}\u{1f600}"), r#""a\"b\\c\u000a\u00b0\ud83d\ude00""#);
    }

    #[test]
    fn clicks_are_cut_out_of_the_endless_array() {
        let mut pending =
            b"[\n{\"name\":\"a}\\\"\",\"button\":1},\n{\"name\":\"b\"},{\"na".to_vec();
        let found = take_objects(&mut pending);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0]["name"], "a}\"");
        assert_eq!(pending, b"{\"na");
        pending.extend_from_slice(b"me\":\"x\",\"mod\":{\"a\":1},\"button\":3}\n");
        let found = take_objects(&mut pending);
        assert_eq!((&found[0]["name"], &found[0]["button"]), (&"x".into(), &3.into()));
        assert!(pending.is_empty());

        let mut bad = b"[{bad},{\"name\":\"x\"}".to_vec();
        assert_eq!(take_objects(&mut bad).len(), 1);
        let mut endless = vec![b'{'; MAX_PENDING + 2];
        assert!(take_objects(&mut endless).is_empty() && endless.is_empty());
    }

    #[test]
    fn clicks_start_the_right_helper() {
        assert_eq!(action("apps", 1), Some(&[CTL, "launch-menu"][..]));
        assert_eq!(action("term", 1), action("tunnel", 1));
        assert_eq!(action("guide", 1), Some(&["/usr/bin/cz-tiling-tutorial"][..]));
        assert_eq!(action("audio", 4).unwrap()[3], "5%+");
        assert_eq!(action("audio", 5).unwrap()[3], "5%-");
        for (name, button) in [("apps", 3), ("term", 2), ("audio", 2), ("clock", 1), ("", 1)] {
            assert_eq!(action(name, button), None, "{name} {button}");
        }
    }

    #[test]
    fn interfaces_are_tried_cable_and_wifi_first() {
        let mut names = ["usb0", "br-lan", "wlan0", "lan0", "wwan0"];
        names.sort_by(|a, b| (interface_order(a), a).cmp(&(interface_order(b), b)));
        assert_eq!(names, ["lan0", "wlan0", "br-lan", "wwan0", "usb0"]);
    }

    #[test]
    fn a_slow_or_failing_command_gives_nothing() {
        let long = Duration::from_secs(20);
        assert_eq!(output_within("/bin/echo", &["hi"], long).as_deref(), Some("hi\n"));
        assert_eq!(output_within("/bin/false", &[], long), None);
        assert_eq!(output_within("/nonexistent", &[], long), None);
        let started = Instant::now();
        assert_eq!(output_within("/bin/sleep", &["30"], Duration::from_millis(80)), None);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn the_tunnel_badge_follows_its_file() {
        let root = TempDir::new("tunnel");
        let run = root.0.join("cz-tunnel");
        let mut watch = TunnelWatch::new(run.clone());
        assert!(watch.fd >= 0);
        assert_eq!(watch.badge, pair("", ""));

        let wait = |watch: &mut TunnelWatch| {
            assert!(readable([watch.fd], Duration::from_secs(5))[0], "no event");
            watch.changed()
        };
        let write = |badge: &str, tone: &str| {
            let new = run.join("state.json.tmp");
            let text = format!("{{\"badge\": \"{badge}\", \"badge_tone\": \"{tone}\"}}");
            std::fs::write(&new, text).unwrap();
            std::fs::rename(&new, run.join("state.json")).unwrap();
        };
        // The folder comes after the watch did, and again after it was removed.
        for _ in 0..2 {
            std::fs::create_dir(&run).unwrap();
            for (badge, tone) in [("HPRX", "ok"), ("PORTAL", "warn"), ("KILL", "crit")] {
                write(badge, tone);
                assert!(wait(&mut watch), "{badge}");
                assert_eq!(watch.badge, pair(badge, tone));
                assert!(watch.dir_wd >= 0 && watch.parent_wd < 0);
            }
            write("KILL", "crit");
            assert!(!wait(&mut watch), "the same badge is no change");
            write("OFF", "off");
            assert!(wait(&mut watch));
            assert_eq!(watch.badge, pair("", ""));
            std::fs::remove_dir_all(&run).unwrap();
            // The watch ends when the last handle on the folder closes, and a child that
            // another test starts can hold a copy of one until its `exec`.
            while watch.dir_wd >= 0 {
                wait(&mut watch);
            }
            assert!(watch.parent_wd >= 0);
        }
    }

    #[test]
    fn it_speaks_the_i3bar_protocol_until_swaybar_goes() {
        let mut out = Vec::new();
        let (theirs, ours) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(theirs);
        // Fresh, so the test asks no sound server.
        let audio = Audio { text: "Audio: SPK".into(), read_at: Some(Instant::now()) };
        bar(ours.as_raw_fd(), &mut out, audio).unwrap();
        let out = String::from_utf8(out).unwrap();
        let blocks = out.strip_prefix(HEADER).expect("the header comes first");
        let blocks: serde_json::Value = serde_json::from_str(blocks).unwrap();
        let names: Vec<&str> =
            blocks.as_array().unwrap().iter().map(|b| b["name"].as_str().unwrap()).collect();
        assert_eq!(names[..4], ["apps", "term", "guide", "audio"]);
        assert_eq!(names[names.len() - 5..], ["net", "ram", "temp", "bat", "clock"]);
    }
}
