#![allow(unused_imports)]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::net_util::*;
use crate::passive;
use flipctl_app::{heading, item, pair, redraw, rule, text, App, Item, Key, Page, Row, Ui};

// ── LIRC Infrared Remote & Learner (`--ir-deck`) ───────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IrSignal {
    pub(crate) name: String,
    pub(crate) carrier_hz: u32,
    pub(crate) duty_cycle: u32,
    /// Empty for a signal that this app cannot make.
    pub(crate) pulses: Vec<u32>,
    pub(crate) label: String,
}

impl IrSignal {
    fn unsupported(name: String, label: &str) -> Self {
        Self { name, carrier_hz: 0, duty_cycle: 0, pulses: Vec::new(), label: label.into() }
    }

    fn can_send(&self) -> bool {
        !self.pulses.is_empty()
    }
}

/// A saved signal: whether it is in the RAM folder, and its name.
type Learned = (bool, String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IrFile {
    pub(crate) path: PathBuf,
    pub(crate) in_ram: bool,
}

impl IrFile {
    fn display_label(&self) -> String {
        let name = file_label(&self.path);
        if self.in_ram {
            format!("{name} [TMP]")
        } else {
            name
        }
    }
}

pub struct IrArsenal {
    files: Vec<IrFile>,
    file_idx: usize,
    signals: Vec<IrSignal>,
    status_msg: Arc<Mutex<String>>,
    busy: Arc<Mutex<bool>>,
    learned: Arc<Mutex<Option<Learned>>>,
    tx_dev: Option<String>,
    rx_dev: Option<String>,
    passive: fn() -> bool,
}

fn user_ir_dir() -> PathBuf {
    std::env::var_os("CZ_IR_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| flipctl_app::xdg::user_home().join("ir"))
}

fn list_ir_in(dir: &Path, in_ram: bool, dedup_names: bool, out: &mut Vec<IrFile>) {
    if !dedup_names
        && fs::symlink_metadata(dir)
            .map(|m| m.file_type().is_symlink() || !m.is_dir())
            .unwrap_or(true)
    {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut local = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let ok_ext =
            path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("ir"));
        if !ok_ext {
            continue;
        }
        if dedup_names && out.iter().any(|f| !f.in_ram && f.path.file_name() == path.file_name()) {
            continue;
        }
        local.push(IrFile { path, in_ram });
    }
    local.sort_by(|a, b| a.path.cmp(&b.path));
    out.extend(local);
}

pub(crate) fn discover_ir_files_from(
    ram_ir: &Path,
    home_ir: &Path,
    sys_dirs: &[&Path],
) -> Vec<IrFile> {
    let mut out = Vec::new();
    list_ir_in(ram_ir, true, false, &mut out);
    list_ir_in(home_ir, false, false, &mut out);
    for sys_dir in sys_dirs {
        list_ir_in(sys_dir, false, true, &mut out);
    }
    out
}

pub(crate) fn save_learned_pulses(
    pulses: &[u32],
    ts: u64,
) -> std::io::Result<(PathBuf, String, bool)> {
    let in_ram = cz_hub::loot::is_vault_locked();
    let target_dir = if in_ram { cz_hub::loot::tmpfs_base().join("ir") } else { user_ir_dir() };
    let name = format!("Learned_{ts}");
    let data: Vec<String> = pulses.iter().map(u32::to_string).collect();
    let block = format!(
        "#\nname: {name}\ntype: raw\nfrequency: 38000\nduty_cycle: 0.330000\ndata: {}\n",
        data.join(" ")
    );
    let hdr = "Filetype: IR signals file\nVersion: 1\n";
    let out_path = target_dir.join("learned.ir");
    let content = match std::fs::symlink_metadata(&out_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(std::io::Error::from_raw_os_error(libc::ELOOP));
        }
        Ok(meta) if meta.is_file() => {
            let prev = cz_hub::loot::read_nofollow_to_string(&out_path)?;
            let body = prev.strip_prefix(hdr).unwrap_or(&prev).trim_start_matches('\n');
            format!("{hdr}{block}{body}")
        }
        _ => format!("{hdr}{block}"),
    };
    let path = cz_hub::loot::atomic_write_private(&target_dir, "learned.ir", content.as_bytes())?;
    Ok((path, name, in_ram))
}

use std::fs;

impl IrArsenal {
    pub fn new() -> Self {
        let (tx_dev, rx_dev) = discover_lirc_nodes();
        let mut app = Self {
            files: Vec::new(),
            file_idx: 0,
            signals: Vec::new(),
            status_msg: Arc::new(Mutex::new(String::new())),
            busy: Arc::new(Mutex::new(false)),
            learned: Arc::new(Mutex::new(None)),
            tx_dev,
            rx_dev,
            passive: passive::active,
        };
        app.rescan();
        app
    }

    fn rescan(&mut self) {
        let ram_ir = cz_hub::loot::tmpfs_base().join("ir");
        let home_ir = user_ir_dir();
        self.files = discover_ir_files_from(
            &ram_ir,
            &home_ir,
            &[Path::new("/usr/share/czctl/payloads"), Path::new("/usr/share/flipctl/payloads")],
        );
        if self.file_idx >= self.files.len() {
            self.file_idx = 0;
        }
        self.signals = self
            .files
            .get(self.file_idx)
            .and_then(|f| cz_hub::loot::read_nofollow_to_string(&f.path).ok())
            .map(|s| parse_flipper_ir(&s))
            .unwrap_or_default();
    }

    fn is_busy(&self) -> bool {
        self.busy.lock().is_ok_and(|b| *b)
    }

    fn say(&self, note: impl Into<String>) {
        if let Ok(mut m) = self.status_msg.lock() {
            *m = note.into();
        }
    }

    fn next_file(&mut self) {
        if !self.files.is_empty() {
            self.file_idx = (self.file_idx + 1) % self.files.len();
            self.say("");
            self.rescan();
        }
    }

    fn send_signal(&mut self, idx: usize) {
        if (self.passive)() {
            return self.say("Passive: TX locked");
        }
        if self.is_busy() {
            return;
        }
        let Some(sig) = self.signals.get(idx).cloned() else { return };
        if !sig.can_send() {
            return self.say(format!("{}: cannot send {}", sig.name, sig.label));
        }
        let Some(tx_path) = self.tx_dev.clone() else {
            return self.say("No IR TX node (/dev/lirc0)");
        };
        if let Ok(mut b) = self.busy.lock() {
            *b = true;
        }
        let busy = Arc::clone(&self.busy);
        let msg = Arc::clone(&self.status_msg);
        std::thread::spawn(move || {
            let res = lirc_transmit(&tx_path, sig.carrier_hz, sig.duty_cycle, &sig.pulses);
            if let Ok(mut m) = msg.lock() {
                *m = match res {
                    Ok(()) => format!("TX OK: {} ({}kHz)", sig.name, sig.carrier_hz / 1000),
                    Err(e) => format!("TX err: {e}"),
                };
            }
            if let Ok(mut b) = busy.lock() {
                *b = false;
            }
            redraw();
        });
    }

    fn learn_raw(&mut self) {
        if self.is_busy() {
            return;
        }
        let Some(rx_path) = self.rx_dev.clone() else {
            return self.say("No IR RX node (/dev/lirc1)");
        };
        if let Ok(mut b) = self.busy.lock() {
            *b = true;
        }
        self.say("Point remote at IR RX (6s)..");
        let busy = Arc::clone(&self.busy);
        let msg = Arc::clone(&self.status_msg);
        let learned = Arc::clone(&self.learned);
        std::thread::spawn(move || {
            match lirc_capture_raw(&rx_path, Duration::from_secs(6)) {
                Ok(pulses) => {
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() % 100_000)
                        .unwrap_or(0);
                    let note = match save_learned_pulses(&pulses, ts) {
                        Ok((_, name, in_ram)) => {
                            let tag = if in_ram { " [TMP]" } else { "" };
                            let note = format!("Saved {name}{tag}");
                            if let Ok(mut l) = learned.lock() {
                                *l = Some((in_ram, name));
                            }
                            note
                        }
                        Err(_) => "Save err".into(),
                    };
                    if let Ok(mut m) = msg.lock() {
                        *m = note;
                    }
                }
                Err(e) => {
                    if let Ok(mut m) = msg.lock() {
                        *m = e;
                    }
                }
            }
            if let Ok(mut b) = busy.lock() {
                *b = false;
            }
            redraw();
        });
    }
}

impl App for IrArsenal {
    fn page(&self) -> Page {
        let (cur_file, place) = match self.files.get(self.file_idx) {
            Some(file) => {
                (file.display_label(), format!("{}/{}", self.file_idx + 1, self.files.len()))
            }
            None => ("no .ir files".into(), String::new()),
        };
        let hw = match (&self.tx_dev, &self.rx_dev) {
            (Some(_), Some(_)) => "TX+RX OK",
            (Some(_), None) => "TX ONLY",
            (None, Some(_)) => "RX ONLY",
            (None, None) => "NO LIRC",
        };
        let note = self.status_msg.lock().map(|m| m.clone()).unwrap_or_default();
        // Over the rows, so that a result is seen from every one of them.
        let head = if !note.is_empty() {
            note
        } else if cz_hub::loot::is_vault_locked() {
            format!("{hw} TMP")
        } else {
            hw.to_string()
        };
        let mut items = vec![item(format!("File: {cur_file}")).status(place)];
        if self.signals.is_empty() {
            items.push(item("No signals").off());
        } else {
            for sig in &self.signals {
                let row = item(&sig.name).status(&sig.label);
                items.push(if sig.can_send() { row } else { row.off() });
            }
        }
        Page::menu(items).id("ir-menu").head(head)
    }

    fn buttons(&self) -> [&str; 5] {
        if self.is_busy() {
            ["Close", "Wait..", "", "", ""]
        } else {
            // Learning only receives.
            let send = if (self.passive)() { passive::LOCKED } else { "Send" };
            ["Close", "Learn", "Next.ir", "Reload", send]
        }
    }

    fn every(&self) -> Option<Duration> {
        Some(Duration::from_millis(600))
    }

    fn tick(&mut self, ui: &mut Ui) {
        let Some((in_ram, name)) = self.learned.lock().ok().and_then(|mut l| l.take()) else {
            return;
        };
        self.rescan();
        let is_there = |f: &IrFile| f.in_ram == in_ram && file_label(&f.path) == "learned.ir";
        if let Some(pos) = self.files.iter().position(is_there) {
            self.file_idx = pos;
            self.rescan();
        }
        // Send is for the new signal now.
        if let Some(at) = self.signals.iter().position(|s| s.name == name) {
            ui.select(at + 1);
        }
    }

    fn key(&mut self, key: Key, ui: &mut Ui) -> bool {
        match key {
            // Their labels are blank until the signal is sent or learned.
            Key::View | Key::Power | Key::Edit | Key::Run | Key::Ok if self.is_busy() => true,
            Key::View => {
                self.learn_raw();
                true
            }
            Key::Power => {
                self.next_file();
                true
            }
            Key::Edit => {
                self.say("");
                self.rescan();
                true
            }
            Key::Run => {
                let sel = ui.selected();
                if sel >= 1 && sel - 1 < self.signals.len() {
                    self.send_signal(sel - 1);
                } else if !self.signals.is_empty() {
                    // Pressing `Send` (Key 8) while on Row 0 transmits the first signal
                    // immediately instead of unexpectedly switching `.ir` files!
                    self.send_signal(0);
                }
                true
            }
            Key::Ok => {
                let sel = ui.selected();
                if sel == 0 {
                    self.next_file();
                } else if sel >= 1 && sel - 1 < self.signals.len() {
                    self.send_signal(sel - 1);
                }
                true
            }
            _ => false,
        }
    }
}

fn lirc_query_features(path: &str) -> Option<u32> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    const LIRC_GET_FEATURES: libc::c_ulong = 0x8004_6900;
    for (rd, wr) in [(true, true), (true, false), (false, true)] {
        let Ok(file) = std::fs::OpenOptions::new()
            .read(rd)
            .write(wr)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
        else {
            continue;
        };
        let mut feat: u32 = 0;
        let rc =
            unsafe { libc::ioctl(file.as_raw_fd(), LIRC_GET_FEATURES as _, &mut feat as *mut u32) };
        if rc == 0 {
            return Some(feat);
        }
    }
    None
}

fn discover_lirc_nodes() -> (Option<String>, Option<String>) {
    const LIRC_CAN_SEND_PULSE: u32 = 0x0000_0002;
    const LIRC_CAN_REC_MODE2: u32 = 0x0004_0000;

    let mut tx = None;
    let mut rx = None;
    for idx in 0..8 {
        let node = format!("/dev/lirc{idx}");
        if !Path::new(&node).exists() {
            continue;
        }
        if let Some(feat) = lirc_query_features(&node) {
            if tx.is_none() && (feat & LIRC_CAN_SEND_PULSE) != 0 {
                tx = Some(node.clone());
            }
            if rx.is_none() && (feat & LIRC_CAN_REC_MODE2) != 0 {
                rx = Some(node.clone());
            }
            continue;
        }
        let uevent = format!("/sys/class/lirc/lirc{idx}/device/uevent");
        let text = std::fs::read_to_string(&uevent)
            .or_else(|_| {
                std::fs::read_to_string(format!("/sys/class/rc/rc{idx}/lirc{idx}/device/uevent"))
            })
            .unwrap_or_default();
        if text.contains("gpio-ir-tx") || text.contains("ir-tx") {
            tx = Some(node);
        } else if text.contains("gpio_ir_recv") || text.contains("ir_recv") {
            rx = Some(node);
        }
    }
    (tx, rx)
}

fn lirc_transmit(dev: &str, carrier_hz: u32, duty: u32, pulses: &[u32]) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    const LIRC_GET_FEATURES: libc::c_ulong = 0x8004_6900;
    const LIRC_MODE_PULSE: u32 = 0x0000_0002;
    const LIRC_CAN_SET_SEND_CARRIER: u32 = 0x0000_0100;
    const LIRC_CAN_SET_SEND_DUTY_CYCLE: u32 = 0x0000_0200;
    const LIRC_SET_SEND_MODE: libc::c_ulong = 0x4004_6911;
    const LIRC_SET_SEND_CARRIER: libc::c_ulong = 0x4004_6913;
    const LIRC_SET_SEND_DUTY_CYCLE: libc::c_ulong = 0x4004_6915;
    const LIRC_VAL_MASK: u32 = 0x00ff_ffff;

    if pulses.is_empty() {
        return Err("empty pulse train".into());
    }
    // Sanitize and clamp durations to LIRC's 24-bit microsecond limit (`0x00ff_ffff`),
    // ensuring an odd sample count (starts & ends with a pulse).
    let mut clean: Vec<u32> = pulses.iter().copied().map(|d| d.clamp(1, LIRC_VAL_MASK)).collect();
    if clean.len().is_multiple_of(2) {
        clean.pop();
    }
    if clean.is_empty() {
        return Err("short pulse train".into());
    }

    let file = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(dev)
        .map_err(|e| format!("{dev}: {e}"))?;
    let fd = file.as_raw_fd();
    let mut features: u32 = 0;
    unsafe {
        let _ = libc::ioctl(fd, LIRC_GET_FEATURES as _, &mut features as *mut u32);
    }
    let mode = LIRC_MODE_PULSE;
    let freq = carrier_hz.clamp(20_000, 60_000);
    let duty = duty.clamp(10, 90);
    unsafe {
        if libc::ioctl(fd, LIRC_SET_SEND_MODE as _, &mode as *const u32) < 0 {
            return Err(format!("SEND_MODE: {}", std::io::Error::last_os_error()));
        }
        if features == 0 || (features & LIRC_CAN_SET_SEND_CARRIER) != 0 {
            let _ = libc::ioctl(fd, LIRC_SET_SEND_CARRIER as _, &freq as *const u32);
        }
        if features == 0 || (features & LIRC_CAN_SET_SEND_DUTY_CYCLE) != 0 {
            let _ = libc::ioctl(fd, LIRC_SET_SEND_DUTY_CYCLE as _, &duty as *const u32);
        }
    }
    let byte_len = clean.len() * std::mem::size_of::<u32>();
    let written = unsafe { libc::write(fd, clean.as_ptr().cast(), byte_len) };
    if written < 0 {
        return Err(format!("write: {}", std::io::Error::last_os_error()));
    }
    if written as usize != byte_len {
        return Err(format!("short write {written}/{byte_len}"));
    }
    Ok(())
}

fn lirc_capture_raw(dev: &str, timeout: Duration) -> Result<Vec<u32>, String> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    const LIRC_MODE_MODE2: u32 = 0x0000_0004;
    const LIRC_SET_REC_MODE: libc::c_ulong = 0x4004_6912;

    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(dev)
        .map_err(|e| format!("{dev}: {e}"))?;
    let fd = file.as_raw_fd();
    let mode = LIRC_MODE_MODE2;
    unsafe {
        let _ = libc::ioctl(fd, LIRC_SET_REC_MODE as _, &mode as *const u32);
    }
    // Drain stale RX edges first.
    let mut drain = [0u8; 256]; // not-a-panel-dimension
    while file.read(&mut drain).unwrap_or(0) > 0 {}

    let deadline = std::time::Instant::now() + timeout;
    let mut burst = Burst::default();
    let mut raw_buf = [0u8; 256]; // not-a-panel-dimension

    'listen: while std::time::Instant::now() < deadline {
        let wait_ms = if burst.0.is_empty() { 200 } else { 80 };
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let rc = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
        if rc == 0 {
            if burst.is_signal() {
                break;
            }
            continue;
        }
        if rc < 0 {
            break;
        }
        let Ok(n) = file.read(&mut raw_buf) else { break };
        for &chunk in raw_buf[..n].as_chunks::<4>().0 {
            if burst.feed(u32::from_ne_bytes(chunk)) {
                break 'listen;
            }
        }
    }

    if !burst.is_signal() {
        return Err("No IR signal detected".into());
    }
    let mut pulses = burst.0;
    if pulses.len().is_multiple_of(2) {
        pulses.pop();
    }
    Ok(pulses)
}

/// Pulses and the spaces between them, in microseconds.
#[derive(Default)]
struct Burst(Vec<u32>);

impl Burst {
    /// Room light alone gives a few pulses several times a second. An RC5 code, the
    /// shortest of the common ones, has at least 7 pulses with 6 spaces.
    const SHORTEST: usize = 13;
    const LONGEST: usize = 512;
    /// The space after a signal.
    const GAP_US: u32 = 60_000;

    /// What came since the last space, when it is no noise. Noise is dropped.
    fn is_signal(&mut self) -> bool {
        if self.0.len() < Self::SHORTEST {
            self.0.clear();
        }
        !self.0.is_empty()
    }

    /// Take a sample of the receiver. True when it ends a signal.
    fn feed(&mut self, sample: u32) -> bool {
        const VALUE: u32 = 0x00ff_ffff;
        const SPACE: u32 = 0x00;
        const PULSE: u32 = 0x01;
        const TIMEOUT: u32 = 0x03;
        let (kind, time) = (sample >> 24, sample & VALUE);
        let is_pulse = kind == PULSE;
        if time == 0 || !(is_pulse || matches!(kind, SPACE | TIMEOUT)) {
            return false;
        }
        if !is_pulse {
            if self.0.is_empty() {
                return false;
            }
            if time >= Self::GAP_US || (kind == TIMEOUT && self.0.len() < Self::SHORTEST) {
                return self.is_signal();
            }
        }
        // It starts with a pulse. Two of a kind are one that was cut.
        if self.0.len().is_multiple_of(2) == is_pulse {
            self.0.push(time);
        } else if let Some(last) = self.0.last_mut() {
            *last = last.saturating_add(time);
        }
        self.0.len() >= Self::LONGEST
    }
}

fn parse_hex_bytes4(s: &str) -> [u8; 4] {
    let mut out = [0u8; 4];
    for (i, tok) in s.split_whitespace().take(4).enumerate() {
        out[i] = u8::from_str_radix(tok, 16).unwrap_or(0);
    }
    out
}

fn encode_nec_bits(word: u32, hdr_pulse: u32, hdr_space: u32) -> Vec<u32> {
    let mut v = Vec::with_capacity(67);
    v.push(hdr_pulse);
    v.push(hdr_space);
    for bit in 0..32 {
        v.push(560);
        if ((word >> bit) & 1) != 0 {
            v.push(1690);
        } else {
            v.push(560);
        }
    }
    v.push(560);
    v
}

pub(crate) fn parse_flipper_ir(text: &str) -> Vec<IrSignal> {
    let mut out = Vec::new();
    for block in text.split("\n#") {
        let mut name = String::new();
        let mut kind = String::new();
        let mut proto = String::new();
        let mut addr = [0u8; 4];
        let mut cmd = [0u8; 4];
        let mut freq: u32 = 38_000;
        let mut duty: u32 = 33;
        let mut raw_data: Vec<u32> = Vec::new();

        for line in block.lines().map(str::trim) {
            if let Some(v) = line.strip_prefix("name:") {
                name = v.trim().to_string();
            } else if let Some(v) = line.strip_prefix("type:") {
                kind = v.trim().to_ascii_lowercase();
            } else if let Some(v) = line.strip_prefix("protocol:") {
                proto = v.trim().to_string();
            } else if let Some(v) = line.strip_prefix("address:") {
                addr = parse_hex_bytes4(v);
            } else if let Some(v) = line.strip_prefix("command:") {
                cmd = parse_hex_bytes4(v);
            } else if let Some(v) = line.strip_prefix("frequency:") {
                freq = v.trim().parse().unwrap_or(38_000);
            } else if let Some(v) = line.strip_prefix("duty_cycle:") {
                if let Ok(f) = v.trim().parse::<f32>() {
                    duty = if f <= 1.0 { (f * 100.0).round() as u32 } else { f.round() as u32 };
                }
            } else if let Some(v) = line.strip_prefix("data:") {
                raw_data = v.split_whitespace().filter_map(|t| t.parse::<u32>().ok()).collect();
            }
        }

        if name.is_empty() {
            continue;
        }
        if kind == "raw" {
            if raw_data.len().is_multiple_of(2) {
                raw_data.pop();
            }
            out.push(IrSignal {
                name,
                carrier_hz: freq,
                duty_cycle: duty,
                label: if raw_data.is_empty() {
                    "RAW, no data".into()
                } else {
                    format!("RAW {}k", freq / 1000)
                },
                pulses: raw_data,
            });
        } else if kind == "parsed" {
            let p_low = proto.to_ascii_lowercase();
            if p_low == "nec" {
                let word = u32::from(addr[0])
                    | (u32::from(!addr[0]) << 8)
                    | (u32::from(cmd[0]) << 16)
                    | (u32::from(!cmd[0]) << 24);
                out.push(IrSignal {
                    name,
                    carrier_hz: 38_000,
                    duty_cycle: 33,
                    label: "NEC".into(),
                    pulses: encode_nec_bits(word, 9000, 4500),
                });
            } else if p_low == "necext" {
                let word = u32::from(addr[0])
                    | (u32::from(addr[1]) << 8)
                    | (u32::from(cmd[0]) << 16)
                    | (u32::from(cmd[1]) << 24);
                out.push(IrSignal {
                    name,
                    carrier_hz: 38_000,
                    duty_cycle: 33,
                    label: "NECext".into(),
                    pulses: encode_nec_bits(word, 9000, 4500),
                });
            } else if p_low == "samsung32" {
                let word = u32::from(addr[0])
                    | (u32::from(addr[0]) << 8)
                    | (u32::from(cmd[0]) << 16)
                    | (u32::from(!cmd[0]) << 24);
                out.push(IrSignal {
                    name,
                    carrier_hz: 38_000,
                    duty_cycle: 33,
                    label: "Samsung".into(),
                    pulses: encode_nec_bits(word, 4500, 4500),
                });
            } else if p_low == "sirc" || p_low == "sirc15" || p_low == "sirc20" {
                let (nbits, word): (u32, u32) = if p_low == "sirc20" {
                    let w = u32::from(cmd[0] & 0x7f)
                        | (u32::from(addr[0] & 0x1f) << 7)
                        | (u32::from(addr[1]) << 12);
                    (20, w)
                } else if p_low == "sirc15" {
                    let w = u32::from(cmd[0] & 0x7f) | (u32::from(addr[0]) << 7);
                    (15, w)
                } else {
                    let w = u32::from(cmd[0] & 0x7f) | (u32::from(addr[0] & 0x1f) << 7);
                    (12, w)
                };
                // Sony SIRC receivers require 3 consecutive frames separated by ~25 ms space.
                let mut frame = Vec::with_capacity((nbits as usize) * 2 + 1);
                frame.push(2400);
                for bit in 0..nbits {
                    frame.push(600);
                    frame.push(if ((word >> bit) & 1) != 0 { 1200 } else { 600 });
                }
                let mut pulses = Vec::with_capacity(frame.len() * 3 + 2);
                for rep in 0..3 {
                    if rep > 0 {
                        pulses.push(25_000);
                    }
                    pulses.extend_from_slice(&frame);
                }
                out.push(IrSignal {
                    name,
                    carrier_hz: 40_000,
                    duty_cycle: 33,
                    label: "SIRC".into(),
                    pulses,
                });
            } else {
                let label = if proto.is_empty() { "unknown" } else { &proto };
                out.push(IrSignal::unsupported(name, label));
            }
        } else {
            out.push(IrSignal::unsupported(name, "unknown"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(signals: Vec<IrSignal>) -> IrArsenal {
        IrArsenal {
            files: Vec::new(),
            file_idx: 0,
            signals,
            status_msg: Arc::default(),
            busy: Arc::default(),
            learned: Arc::default(),
            // A node that does not exist, so nothing can leave this computer.
            tx_dev: Some("/nonexistent/lirc0".into()),
            rx_dev: None,
            passive: || false,
        }
    }

    fn note(app: &IrArsenal) -> String {
        app.status_msg.lock().unwrap().clone()
    }

    #[test]
    fn signals_that_cannot_be_sent_are_listed_with_their_protocol() {
        let parsed = |name: &str, protocol: &str| {
            format!("#\nname: {name}\ntype: parsed\nprotocol: {protocol}\naddress: 01 00 00 00\ncommand: 02 00 00 00\n")
        };
        let text = format!(
            "Filetype: IR signals file\nVersion: 1\n{}{}{}{}{}",
            parsed("Power", "NEC"),
            parsed("Mute", "RC5"),
            parsed("Up", "Kaseikyo"),
            "#\nname: Broken\ntype: raw\nfrequency: 38000\nduty_cycle: 0.33\ndata:\n",
            parsed("Down", "RC6"),
        );
        let signals = parse_flipper_ir(&text);
        let seen: Vec<_> =
            signals.iter().map(|s| (s.name.as_str(), s.label.as_str(), s.can_send())).collect();
        assert_eq!(
            seen,
            [
                ("Power", "NEC", true),
                ("Mute", "RC5", false),
                ("Up", "Kaseikyo", false),
                ("Broken", "RAW, no data", false),
                ("Down", "RC6", false),
            ]
        );
        let mut app = app(signals);
        let mut ui = Ui::default();
        ui.select(2);
        app.key(Key::Run, &mut ui);
        assert_eq!(note(&app), "Mute: cannot send RC5");
        assert!(!app.is_busy());

        // The same row, once with something to send. The first row is selected.
        let [dimmed, plain] = [vec![], vec![562, 562, 562]].map(|pulses| {
            let signal = IrSignal { pulses, ..IrSignal::unsupported("Mute".into(), "RC5") };
            let frame = crate::flipctl_pages::shot(self::app(vec![signal]), Default::default());
            let (r, g, b) = flipctl_app::theme_choice::load().palette().disabled_fg;
            let (r, g, b) = flipctl_app::pixel::Gray8::from_rgb(r, g, b).to_rgb8();
            frame.as_chunks::<3>().0.iter().filter(|px| **px == [r, g, b]).count()
        });
        assert!(dimmed > plain + 20, "the label is dim: {dimmed}, {plain}");
    }

    #[test]
    fn a_busy_app_ignores_the_keys_without_a_label() {
        let mut app = app(vec![IrSignal::unsupported("A".into(), "RC5")]);
        app.files = ["a.ir", "b.ir"].map(|f| IrFile { path: f.into(), in_ram: false }).to_vec();
        *app.busy.lock().unwrap() = true;
        app.say("Point remote at IR RX (6s)..");
        assert_eq!(app.buttons(), ["Close", "Wait..", "", "", ""]);
        let mut ui = Ui::default();
        for row in [0, 1] {
            ui.select(row);
            for key in [Key::View, Key::Power, Key::Edit, Key::Run, Key::Ok] {
                assert!(app.key(key, &mut ui));
            }
        }
        assert_eq!((app.file_idx, app.signals.len()), (0, 1));
        assert_eq!(note(&app), "Point remote at IR RX (6s)..");
        assert!(!app.key(Key::Escape, &mut ui), "it can still be closed");
    }

    #[test]
    fn stray_light_does_not_end_the_learning() {
        use std::io::Write;
        const PULSE: u32 = 1 << 24;
        const TIMEOUT: u32 = 3 << 24;
        let dir = std::env::temp_dir().join(format!("cz-ir-light-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rx = dir.join("lirc1");
        let made = std::process::Command::new("mkfifo").arg(&rx).status().unwrap();
        assert!(made.success());
        // Open both ways, so that the reader never sees the end of a pipe.
        let mut light =
            std::fs::OpenOptions::new().read(true).write(true).open(&rx).expect("the pipe");
        let feed = std::thread::spawn(move || {
            let mut say = |samples: &[u32]| {
                let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_ne_bytes()).collect();
                light.write_all(&bytes).unwrap();
            };
            for _ in 0..3 {
                std::thread::sleep(Duration::from_millis(150));
                say(&[240_000, PULSE | 2000, TIMEOUT | 18_000]);
            }
            say(&[90_000, PULSE | 250, 200, PULSE | 300, 1000, PULSE | 450, TIMEOUT | 17_000]);
            // The second pulse comes in two parts, and the signal in two reads.
            say(&[90_000, PULSE | 9000, 4500, PULSE | 300, PULSE | 262, 1687]);
            say(&[PULSE | 562, 562, PULSE | 562, 562, PULSE | 562, 562, PULSE | 562, 562]);
            say(&[PULSE | 562, TIMEOUT | 17_000]);
            std::thread::sleep(Duration::from_millis(400));
            light
        });
        let learned = lirc_capture_raw(&rx.to_string_lossy(), Duration::from_secs(20));
        let bits = [562; 9];
        assert_eq!(learned, Ok([&[9000, 4500, 562, 1687][..], &bits].concat()));
        let mut light = feed.join().unwrap();

        light.write_all(&(PULSE | 900).to_ne_bytes()).unwrap();
        let started = std::time::Instant::now();
        let none = lirc_capture_raw(&rx.to_string_lossy(), Duration::from_millis(700));
        assert_eq!(none, Err("No IR signal detected".into()));
        assert!(started.elapsed() >= Duration::from_millis(700), "it listens to the end");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_learned_signal_is_selected_and_the_result_is_over_the_rows() {
        let _g = crate::TEST_ENV_LOCK.lock().unwrap();
        let base = std::env::temp_dir().join(format!("cz-ir-learn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::env::set_var("CZ_IR_DIR", base.join("ir"));
        std::env::set_var("CZ_LOOT_TMPFS_DIR", base.join("tmp"));
        std::env::set_var("CZ_MOCK_VAULT", "open");
        let mut app = app(Vec::new());
        let mut ui = Ui::default();
        for (ts, from) in [(1, 0), (2, 1), (3, 7)] {
            ui.select(from);
            let (_, name, in_ram) = save_learned_pulses(&[9000, 4500, 560], ts).unwrap();
            *app.learned.lock().unwrap() = Some((in_ram, name.clone()));
            app.tick(&mut ui);
            assert_eq!(app.signals.len(), ts as usize);
            assert_eq!(app.signals[ui.selected() - 1].name, name);
        }
        ui.select(3);
        app.tick(&mut ui);
        assert_eq!(ui.selected(), 3, "only once");
        for var in ["CZ_IR_DIR", "CZ_LOOT_TMPFS_DIR", "CZ_MOCK_VAULT"] {
            std::env::remove_var(var);
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn passive_locks_send_and_keeps_learn() {
        let mut app = IrArsenal::new();
        app.signals = vec![IrSignal {
            name: "Power".into(),
            carrier_hz: 38_000,
            duty_cycle: 33,
            pulses: vec![9000, 4500],
            label: "NEC".into(),
        }];
        // A node that does not exist, so nothing can leave this computer.
        app.tx_dev = Some("/nonexistent/lirc0".into());
        app.passive = || true;
        assert_eq!(app.buttons(), ["Close", "Learn", "Next.ir", "Reload", passive::LOCKED]);
        let mut ui = Ui::default();
        assert!(app.key(Key::Run, &mut ui));
        assert_eq!(*app.status_msg.lock().unwrap(), "Passive: TX locked");
        assert!(!*app.busy.lock().unwrap());

        app.passive = || false;
        assert_eq!(app.buttons()[4], "Send");
    }

    #[test]
    fn locked_vault_routes_learned_ir_to_tmpfs_with_0600_and_lists_both() {
        use std::os::unix::fs::PermissionsExt;

        let _g = crate::TEST_ENV_LOCK.lock().unwrap();
        let base = std::env::temp_dir().join(format!("cz-ir-loot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home_ir = base.join("home-ir");
        let tmp_loot = base.join("tmp-loot");
        std::env::set_var("CZ_IR_DIR", &home_ir);
        std::env::set_var("CZ_LOOT_TMPFS_DIR", &tmp_loot);

        std::env::set_var("CZ_MOCK_VAULT", "open");
        let (p_open, _, in_ram) = save_learned_pulses(&[9000, 4500, 560], 101).unwrap();
        assert!(!in_ram);
        assert_eq!(p_open, home_ir.join("learned.ir"));
        assert_eq!(std::fs::metadata(&p_open).unwrap().permissions().mode() & 0o777, 0o600);

        std::env::set_var("CZ_MOCK_VAULT", "locked");
        let (p_lock, _, in_ram) = save_learned_pulses(&[2400, 600, 1200], 202).unwrap();
        assert!(in_ram);
        assert_eq!(p_lock, tmp_loot.join("ir/learned.ir"));
        assert_eq!(std::fs::metadata(&p_lock).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(
            !std::fs::read_to_string(&p_open).unwrap().contains("Learned_202"),
            "persisted ~/ir/learned.ir must stay untouched while locked"
        );

        let found = discover_ir_files_from(&tmp_loot.join("ir"), &home_ir, &[]);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].display_label(), "learned.ir [TMP]");
        assert_eq!(found[1].display_label(), "learned.ir");

        std::env::remove_var("CZ_MOCK_VAULT");
        std::env::remove_var("CZ_IR_DIR");
        std::env::remove_var("CZ_LOOT_TMPFS_DIR");
        let _ = std::fs::remove_dir_all(&base);
    }
}
