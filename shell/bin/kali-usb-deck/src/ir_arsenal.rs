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
    pub(crate) pulses: Vec<u32>,
    pub(crate) label: String,
}

pub struct IrArsenal {
    files: Vec<PathBuf>,
    file_idx: usize,
    signals: Vec<IrSignal>,
    status_msg: Arc<Mutex<String>>,
    busy: Arc<Mutex<bool>>,
    reload: Arc<Mutex<bool>>,
    tx_dev: Option<String>,
    rx_dev: Option<String>,
    passive: fn() -> bool,
}

impl IrArsenal {
    pub fn new() -> Self {
        let (tx_dev, rx_dev) = discover_lirc_nodes();
        let mut app = Self {
            files: Vec::new(),
            file_idx: 0,
            signals: Vec::new(),
            status_msg: Arc::new(Mutex::new(String::new())),
            busy: Arc::new(Mutex::new(false)),
            reload: Arc::new(Mutex::new(false)),
            tx_dev,
            rx_dev,
            passive: passive::active,
        };
        app.rescan();
        app
    }

    fn rescan(&mut self) {
        let home_ir = flipctl_app::xdg::user_home().join("ir").to_string_lossy().into_owned();
        self.files = scan_files(
            &[&home_ir, "/usr/share/czctl/payloads", "/usr/share/flipctl/payloads"],
            &["ir"],
        );
        if self.file_idx >= self.files.len() {
            self.file_idx = 0;
        }
        self.signals = self
            .files
            .get(self.file_idx)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| parse_flipper_ir(&s))
            .unwrap_or_default();
    }

    fn send_signal(&mut self, idx: usize) {
        if (self.passive)() {
            if let Ok(mut m) = self.status_msg.lock() {
                *m = "Passive: TX locked".into();
            }
            return;
        }
        if self.busy.lock().map(|b| *b).unwrap_or(false) {
            return;
        }
        let Some(sig) = self.signals.get(idx).cloned() else { return };
        let Some(tx_path) = self.tx_dev.clone() else {
            if let Ok(mut m) = self.status_msg.lock() {
                *m = "No IR TX node (/dev/lirc0)".into();
            }
            return;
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
        if self.busy.lock().map(|b| *b).unwrap_or(false) {
            return;
        }
        let Some(rx_path) = self.rx_dev.clone() else {
            if let Ok(mut m) = self.status_msg.lock() {
                *m = "No IR RX node (/dev/lirc1)".into();
            }
            return;
        };
        if let Ok(mut b) = self.busy.lock() {
            *b = true;
        }
        if let Ok(mut m) = self.status_msg.lock() {
            *m = "Point remote at IR RX (6s)..".into();
        }
        let busy = Arc::clone(&self.busy);
        let msg = Arc::clone(&self.status_msg);
        let reload = Arc::clone(&self.reload);
        std::thread::spawn(move || {
            match lirc_capture_raw(&rx_path, Duration::from_secs(6)) {
                Ok(pulses) => {
                    let ir_dir = flipctl_app::xdg::user_home().join("ir");
                    let _ = std::fs::create_dir_all(&ir_dir);
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() % 100_000)
                        .unwrap_or(0);
                    let name = format!("Learned_{ts}");
                    let data: Vec<String> = pulses.iter().map(u32::to_string).collect();
                    let block = format!(
                        "#\nname: {name}\ntype: raw\nfrequency: 38000\nduty_cycle: 0.330000\ndata: {}\n",
                        data.join(" ")
                    );
                    let out_path = ir_dir.join("learned.ir");
                    let hdr = "Filetype: IR signals file\nVersion: 1\n";
                    // Prepend newest learned signal so Row 1 (`signals[0]`) is always the latest capture!
                    let saved = if out_path.exists() {
                        let prev = std::fs::read_to_string(&out_path).unwrap_or_default();
                        let body = prev.strip_prefix(hdr).unwrap_or(&prev).trim_start_matches('\n');
                        std::fs::write(&out_path, format!("{hdr}{block}{body}"))
                    } else {
                        std::fs::write(&out_path, format!("{hdr}{block}"))
                    };
                    if let Ok(mut m) = msg.lock() {
                        *m = if saved.is_ok() {
                            format!("Saved {name}")
                        } else {
                            "Save err ~/ir".into()
                        };
                    }
                    if let Ok(mut r) = reload.lock() {
                        *r = true;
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
        let cur_file = self
            .files
            .get(self.file_idx)
            .map(|p| file_label(p))
            .unwrap_or_else(|| "no .ir files".into());
        let hw = match (&self.tx_dev, &self.rx_dev) {
            (Some(_), Some(_)) => "TX+RX OK",
            (Some(_), None) => "TX ONLY",
            (None, Some(_)) => "RX ONLY",
            (None, None) => "NO LIRC",
        };
        let note = self.status_msg.lock().map(|m| m.clone()).unwrap_or_default();
        // Keep header strictly 1 row (`Row 0`) so signal indices (`Row 1..N`) NEVER shift
        // when `status_msg` updates after `Learn` or `Send`!
        let top_status = if note.is_empty() { hw.to_string() } else { note };
        let mut items = vec![item(format!("File: {cur_file}")).status(top_status)];
        if self.signals.is_empty() {
            items.push(item("No signals").dim());
        } else {
            for sig in &self.signals {
                items.push(item(&sig.name).status(&sig.label));
            }
        }
        Page::menu(items).id("ir-menu")
    }

    fn buttons(&self) -> [&str; 5] {
        let busy = self.busy.lock().map(|b| *b).unwrap_or(false);
        if busy {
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

    fn tick(&mut self, _: &mut Ui) {
        let need =
            self.reload.lock().map(|mut r| std::mem::replace(&mut *r, false)).unwrap_or(false);
        if need {
            self.rescan();
            if let Some(pos) = self.files.iter().position(|p| file_label(p) == "learned.ir") {
                self.file_idx = pos;
                self.rescan();
            }
        }
    }

    fn key(&mut self, key: Key, ui: &mut Ui) -> bool {
        match key {
            Key::View => {
                self.learn_raw();
                true
            }
            Key::Power => {
                if !self.files.is_empty() {
                    self.file_idx = (self.file_idx + 1) % self.files.len();
                    if let Ok(mut m) = self.status_msg.lock() {
                        m.clear();
                    }
                    self.rescan();
                }
                true
            }
            Key::Edit => {
                if let Ok(mut m) = self.status_msg.lock() {
                    m.clear();
                }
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
                if sel == 0 && !self.files.is_empty() {
                    self.file_idx = (self.file_idx + 1) % self.files.len();
                    if let Ok(mut m) = self.status_msg.lock() {
                        m.clear();
                    }
                    self.rescan();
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
    const LIRC_VAL_MASK: u32 = 0x00ff_ffff;
    const LIRC_MODE2_MASK: u32 = 0xff00_0000;
    const LIRC_MODE2_PULSE: u32 = 0x0100_0000;
    const LIRC_MODE2_SPACE: u32 = 0x0000_0000;
    const LIRC_MODE2_TIMEOUT: u32 = 0x0300_0000;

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
    let mut pulses: Vec<u32> = Vec::new();
    let mut raw_buf = [0u8; 256]; // not-a-panel-dimension

    while std::time::Instant::now() < deadline {
        let wait_ms = if pulses.is_empty() { 200 } else { 80 };
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let rc = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
        if rc == 0 {
            if !pulses.is_empty() {
                break;
            }
            continue;
        }
        if rc < 0 {
            break;
        }
        let Ok(n) = file.read(&mut raw_buf) else { break };
        if n < 4 {
            continue;
        }
        let mut saw_gap = false;
        for &chunk in raw_buf[..n].as_chunks::<4>().0 {
            let sample = u32::from_ne_bytes(chunk);
            let kind = sample & LIRC_MODE2_MASK;
            let dur = sample & LIRC_VAL_MASK;
            if dur == 0 {
                continue;
            }
            match kind {
                LIRC_MODE2_PULSE => {
                    if pulses.len().is_multiple_of(2) {
                        pulses.push(dur);
                    } else if let Some(last) = pulses.last_mut() {
                        // Consecutive pulse -> merge
                        *last = last.saturating_add(dur);
                    }
                }
                LIRC_MODE2_SPACE | LIRC_MODE2_TIMEOUT => {
                    if pulses.is_empty() {
                        continue;
                    }
                    if dur >= 60_000 {
                        saw_gap = true;
                        break;
                    }
                    if pulses.len() % 2 == 1 {
                        pulses.push(dur);
                    } else if let Some(last) = pulses.last_mut() {
                        *last = last.saturating_add(dur);
                    }
                }
                _ => {}
            }
        }
        if saw_gap || pulses.len() >= 512 {
            break;
        }
    }

    if pulses.len().is_multiple_of(2) {
        pulses.pop();
    }
    if pulses.len() < 5 {
        return Err("No IR signal detected".into());
    }
    Ok(pulses)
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
        if kind == "raw" && !raw_data.is_empty() {
            if raw_data.len().is_multiple_of(2) {
                raw_data.pop();
            }
            if !raw_data.is_empty() {
                out.push(IrSignal {
                    name,
                    carrier_hz: freq,
                    duty_cycle: duty,
                    label: format!("RAW {}k", freq / 1000),
                    pulses: raw_data,
                });
            }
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
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
