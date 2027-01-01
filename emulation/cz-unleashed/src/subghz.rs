// SPDX-License-Identifier: MIT
//! `panel --cap-bridge DIR ENGINE_PID`: the Cap's CC1101 as the emulated
//! Flipper's Sub-GHz antenna, over the board's radio link (`subghz.sock`).
//!
//! The emulated CC1101 announces every receive set-up it is given
//! (`cc1101 epoch=N state=rx freq=... regs=<47 bytes> pa=<8 bytes>`). In RX the
//! bridge loads those registers into the real chip (GDO0 forced to the
//! asynchronous data output, the Cap's antenna path for the band), timestamps
//! GDO0's edges with the kernel's GPIO events, and sends the demodulated
//! timeline back (`rx N +high -low ...` µs) every `FLUSH_MS`. It also measures
//! the RSSI at each new set-up (`rssi N dBm`, which the emulator waits for:
//! "sync rssi") and every `RSSI_MS` after that.
//!
//! In TX ("sync tx") the emulator streams the firmware's GDO0 timeline as it
//! goes (`txd ID +high -low ...`, then `txend ID`). The bridge loads the
//! transmit set-up into the real chip, drives GDO0 (the asynchronous TX data
//! input) from a thread of its own that keeps each level to an absolute
//! schedule `TX_LEAD_NS` behind the stream, and answers `txdone ID` once all
//! of it is on the air: the emulator waits for that, so the firmware does not
//! go back to RX while the real radio is still sending.
//!
//! The bridge runs in a session of its own: czctl freezes the app's process
//! group with `SIGSTOP`, and a frozen bridge could not take the radio out of
//! RX. Instead it watches the engine, and while the engine is stopped, or the
//! Cap has no power (its pins go to the USB hub), the chip sleeps.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use crate::cap::{self, Cc1101, GpioLine, GpioV2LineEvent, LineMode, CC1101_NREGS};

const FLUSH_MS: u64 = 20;
/// Edges are delivered after the fact: the timeline is closed this far
/// behind "now", so an edge still on its way is not cut into.
const SETTLE_NS: u64 = 5_000_000;
const RSSI_MS: u64 = 100;
const CHECK_MS: u64 = 250;
/// Between two tries to reach the emulator's socket.
pub(crate) const RETRY: Duration = Duration::from_millis(250);
const RSSI_FLOOR: f64 = -120.0;
/// A transmission goes on the air this far behind its first chunk (the
/// emulator streams every 10 ms of its time): the jitter buffer. At 50 ms
/// the device ran dry once or twice in a 0.5 s transmission (a silence put
/// into the signal); the cost is only the firmware's wait after `txend`.
const TX_LEAD_NS: u64 = 120_000_000;
/// A stream that stops this long mid-transmission (the engine frozen, gone)
/// ends it: the carrier is never left on.
const TX_STALL_NS: u64 = 1_000_000_000;
/// Waits up to this long are spun; longer ones slept until then.
const TX_SPIN_NS: u64 = 1_500_000;

static QUIT: AtomicBool = AtomicBool::new(false);

/// Ready to read once the bridge winds down. Nobody reads it, so it stays ready
/// and wakes every thread, not only the one that got the signal.
static QUIT_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_quit(_: libc::c_int) {
    quit();
}

/// Called by a signal handler: only what is safe there.
fn quit() {
    QUIT.store(true, Ordering::Relaxed);
    let one = 1u64;
    // SAFETY: eight bytes that outlive the call. Without an eventfd it fails.
    unsafe {
        libc::write(QUIT_FD.load(Ordering::Relaxed), (&raw const one).cast(), 8);
    }
}

/// For a `poll` that must not hold up the end of the bridge.
pub(crate) fn quit_pollfd() -> libc::pollfd {
    libc::pollfd {
        fd: QUIT_FD.load(Ordering::Relaxed),
        events: libc::POLLIN,
        revents: 0,
    }
}

/// A sleep that the end of the bridge cuts short.
pub(crate) fn pause(limit: Duration) {
    let mut p = quit_pollfd();
    // SAFETY: one valid `pollfd`.
    unsafe { libc::poll(&mut p, 1, limit.as_millis() as i32) };
}

/// SIGTERM/INT/HUP came: every part of the bridge winds down.
pub(crate) fn quitting() -> bool {
    QUIT.load(Ordering::Relaxed)
}

#[derive(Clone, Debug, PartialEq)]
pub struct RadioCfg {
    pub epoch: u32,
    pub state: String,
    pub freq: u32,
    pub regs: [u8; CC1101_NREGS],
    pub pa: [u8; 8],
}

fn hex_into(s: &str, out: &mut [u8]) -> bool {
    if s.len() != out.len() * 2 {
        return false;
    }
    for (i, b) in out.iter_mut().enumerate() {
        match u8::from_str_radix(&s[2 * i..2 * i + 2], 16) {
            Ok(v) => *b = v,
            Err(_) => return false,
        }
    }
    true
}

/// `cc1101 epoch=N state=S freq=F ... regs=HEX pa=HEX`
pub fn parse_announce(line: &str) -> Option<RadioCfg> {
    let rest = line.strip_prefix("cc1101 ")?;
    let mut epoch = None;
    let mut state = None;
    let mut freq = None;
    let mut regs = [0u8; CC1101_NREGS];
    let mut pa = [0u8; 8];
    let (mut have_regs, mut have_pa) = (false, false);
    for kv in rest.split_ascii_whitespace() {
        let Some((k, v)) = kv.split_once('=') else {
            continue;
        };
        match k {
            "epoch" => epoch = v.parse().ok(),
            "state" => state = Some(v.to_string()),
            "freq" => freq = v.parse().ok(),
            "regs" => have_regs = hex_into(v, &mut regs),
            "pa" => have_pa = hex_into(v, &mut pa),
            _ => {}
        }
    }
    if !have_regs || !have_pa {
        return None; // an emulator without the CardputerZero announcement
    }
    Some(RadioCfg {
        epoch: epoch?,
        state: state?,
        freq: freq?,
        regs,
        pa,
    })
}

/// GDO0's edges as a +high/-low µs timeline.
pub struct Timeline {
    level: bool,
    last_ns: u64,
    pending: Vec<i64>,
}

impl Timeline {
    pub fn new(level: bool, now_ns: u64) -> Self {
        Timeline {
            level,
            last_ns: now_ns,
            pending: Vec::with_capacity(512),
        }
    }

    fn push(&mut self, level: bool, dur_ns: u64) {
        let us = (dur_ns / 1000) as i64;
        let v = if level { us } else { -us };
        match self.pending.last_mut() {
            Some(last) if (*last > 0) == level => *last += v,
            _ if us > 0 => self.pending.push(v),
            _ => {}
        }
    }

    pub fn edge(&mut self, rising: bool, ts_ns: u64) {
        let dur = ts_ns.saturating_sub(self.last_ns);
        self.push(self.level, dur);
        self.level = rising;
        self.last_ns = self.last_ns.max(ts_ns);
    }

    /// Close the timeline up to `until_ns` at the present level.
    pub fn close_until(&mut self, until_ns: u64) {
        if until_ns > self.last_ns {
            self.push(self.level, until_ns - self.last_ns);
            self.last_ns = until_ns;
        }
    }

    /// The link line for what is pending, if anything.
    pub fn take_line(&mut self, epoch: u32) -> Option<String> {
        if self.pending.is_empty() {
            return None;
        }
        let mut s = format!("rx {epoch}");
        for v in self.pending.drain(..) {
            let v = v.clamp(-9_999_999, 9_999_999);
            if v > 0 {
                s.push_str(&format!(" +{v}"));
            } else if v < 0 {
                s.push_str(&format!(" {v}"));
            }
        }
        s.push('\n');
        Some(s)
    }
}

struct Capture {
    line: GpioLine,
    tl: Timeline,
    epoch: u32,
    events: Vec<GpioV2LineEvent>,
}

impl Capture {
    fn start(epoch: u32) -> io::Result<Capture> {
        let line = GpioLine::request(cap::GPIO_GDO0, LineMode::InputBothEdges, "cz-cap-gdo0")?;
        let level = line.get().unwrap_or(false);
        Ok(Capture {
            line,
            tl: Timeline::new(level, cap::monotonic_ns()),
            epoch,
            events: Vec::with_capacity(64),
        })
    }

    fn drain(&mut self) {
        loop {
            self.events.clear();
            match self.line.read_events(&mut self.events) {
                Ok(n) if n > 0 => {
                    for ev in &self.events {
                        self.tl
                            .edge(ev.id == cap::GPIO_EVENT_RISING, ev.timestamp_ns);
                    }
                    if n < 64 {
                        break;
                    }
                }
                _ => break,
            }
        }
    }

    /// Restart the timeline for a new set-up (what was pending: the caller's).
    fn retune(&mut self, epoch: u32) {
        self.drain();
        self.epoch = epoch;
        self.tl = Timeline::new(self.line.get().unwrap_or(false), cap::monotonic_ns());
    }
}

// ── transmit ────────────────────────────────────────────────────────────────

/// `txd ID +high -low ...` / `txend ID`
pub enum TxLine {
    Data(u32, Vec<i32>),
    End(u32),
}

pub fn parse_tx_line(line: &str) -> Option<TxLine> {
    if let Some(rest) = line.strip_prefix("txd ") {
        let mut it = rest.split_ascii_whitespace();
        let id = it.next()?.parse().ok()?;
        let levels = it
            .filter_map(|v| v.parse::<i32>().ok())
            .filter(|&v| v != 0)
            .collect();
        return Some(TxLine::Data(id, levels));
    }
    line.strip_prefix("txend ")?
        .trim()
        .parse()
        .ok()
        .map(TxLine::End)
}

enum TxMsg {
    Levels(Vec<i32>),
    End,
}

#[derive(Default)]
struct TxStats {
    levels: u64,
    edges: u64,
    signal_ns: u64,
    late_sum_ns: u64,
    late_max_ns: u64,
    late_over_50us: u64,
    underruns: u32,
    stalled: bool,
    aborted: bool,
}

/// Until `t` (monotonic ns): slept while far, spun close to it. False if
/// aborted meanwhile.
fn wait_until_with(
    t: u64,
    abort: &AtomicBool,
    mut now_ns: impl FnMut() -> u64,
    mut sleep_ns: impl FnMut(u64),
    mut spin: impl FnMut(),
) -> bool {
    loop {
        let now = now_ns();
        if now >= t {
            return true;
        }
        if abort.load(Ordering::Relaxed) {
            return false;
        }
        let left = t - now;
        if left > TX_SPIN_NS {
            sleep_ns(left - TX_SPIN_NS);
        } else {
            spin();
        }
    }
}

fn wait_until(t: u64, abort: &AtomicBool) -> bool {
    wait_until_with(
        t,
        abort,
        cap::monotonic_ns,
        |ns| thread::sleep(Duration::from_nanos(ns)),
        std::hint::spin_loop,
    )
}

/// The player: GDO0 to each level at its time. Low (no OOK carrier) where the
/// stream runs dry, and at the end.
fn play(line: GpioLine, rx: mpsc::Receiver<TxMsg>, abort: Arc<AtomicBool>) -> (GpioLine, TxStats) {
    unsafe {
        // (real-time if this user may: kali's RLIMIT_RTPRIO is 0 by default)
        let p = libc::sched_param { sched_priority: 20 };
        libc::sched_setscheduler(0, libc::SCHED_FIFO, &p);
    }
    let mut st = TxStats::default();
    let mut queue: VecDeque<i32> = VecDeque::new();
    let mut ended = false;
    let mut level = false;
    let mut t = 0u64; // when the next level begins; 0: not started
    loop {
        while let Ok(m) = rx.try_recv() {
            match m {
                TxMsg::Levels(v) => queue.extend(v),
                TxMsg::End => ended = true,
            }
        }
        let Some(d) = queue.pop_front() else {
            if ended {
                break;
            }
            if t != 0 {
                // ran dry: the level now playing runs out, then silence
                if !wait_until(t, &abort) {
                    st.aborted = true;
                    break;
                }
                if level {
                    let _ = line.set(false);
                    level = false;
                }
            }
            match rx.recv_timeout(Duration::from_nanos(TX_STALL_NS)) {
                Ok(TxMsg::Levels(v)) => {
                    queue.extend(v);
                    let now = cap::monotonic_ns();
                    if t != 0 && now > t {
                        st.underruns += 1;
                    }
                    // (re-buffered: the lead is what keeps it whole)
                    t = if t == 0 || now > t {
                        now + TX_LEAD_NS
                    } else {
                        t
                    };
                }
                Ok(TxMsg::End) => ended = true,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    st.stalled = true;
                    break;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    st.aborted = true;
                    break;
                }
            }
            if abort.load(Ordering::Relaxed) {
                st.aborted = true;
                break;
            }
            continue;
        };
        let lvl = d > 0;
        let dur = d.unsigned_abs() as u64 * 1000;
        if lvl != level {
            if !wait_until(t, &abort) {
                st.aborted = true;
                break;
            }
            let _ = line.set(lvl);
            let late = cap::monotonic_ns().saturating_sub(t);
            level = lvl;
            st.edges += 1;
            st.late_sum_ns += late;
            st.late_max_ns = st.late_max_ns.max(late);
            if late > 50_000 {
                st.late_over_50us += 1;
            }
        }
        t += dur;
        st.levels += 1;
        st.signal_ns += dur;
    }
    if !st.aborted && t != 0 {
        wait_until(t, &abort); // (the last level's time is the firmware's)
    }
    let _ = line.set(false);
    (line, st)
}

struct TxSession {
    id: Option<u32>,
    freq: u32,
    ended: Option<u32>,
    to_player: mpsc::Sender<TxMsg>,
    abort: Arc<AtomicBool>,
    player: Option<thread::JoinHandle<(GpioLine, TxStats)>>,
}

pub(crate) fn engine_state(pid: i32) -> Option<char> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = &stat[stat.rfind(')')? + 1..];
    after.trim_start().chars().next()
}

/// The CC1101, reset, if one answers: with the 5 V rail on, and POWER_EN
/// driven high (kept in `power`) if it does not answer without. If none does,
/// the header has no power again.
fn open_cc1101(power: &mut Option<GpioLine>) -> Option<Cc1101> {
    if !cap::power_up(power) {
        return None;
    }
    let mut chip = Cc1101::open().ok();
    if chip.is_none() {
        if !cap::assert_power_en(power) {
            return None;
        }
        chip = Cc1101::open().ok();
    }
    let Some(chip) = chip else {
        eprintln!("cz-cap: no CC1101 answers on {}", cap::CC1101_SPI);
        cap::no_cap(power);
        return None;
    };
    eprintln!(
        "cz-cap: CC1101 VERSION=0x{:02X} on {}",
        chip.version,
        cap::CC1101_SPI
    );
    cap::cap_seen();
    chip.reset();
    Some(chip)
}

fn write_status(s: &str) {
    if fs::read_to_string("cap.status").ok().as_deref() != Some(s) {
        let _ = fs::write("cap.status", s);
    }
}

struct Bridge {
    sock: UnixStream,
    chip: Option<Cc1101>,
    _power: Option<GpioLine>,
    cap: Option<Capture>,
    tx: Option<TxSession>,
    /// the set-up of a transmission that is over (not to be started again)
    tx_done_epoch: Option<u32>,
    want: Option<RadioCfg>,
    frozen: bool,
    no_power: bool,
}

impl Bridge {
    fn send(&mut self, line: &str) -> bool {
        self.sock.write_all(line.as_bytes()).is_ok()
    }

    fn flush_timeline(&mut self, until_ns: u64) {
        let Some(c) = self.cap.as_mut() else { return };
        c.drain();
        c.tl.close_until(until_ns);
        if let Some(l) = c.tl.take_line(c.epoch) {
            let _ = self.sock.write_all(l.as_bytes());
        }
    }

    fn chip(&mut self) -> Option<&mut Cc1101> {
        if self.chip.is_none() {
            self.chip = open_cc1101(&mut self._power);
        }
        self.chip.as_mut()
    }

    /// The radio is idle: "IDLE" if a CC1101 answers (asleep), else why
    /// not, so that the panel's SUB pill is grey without a Cap.
    fn write_idle(&mut self) {
        if cap::header_on_usb_hub() {
            self.chip = None;
            write_status("USB");
        } else if let Some(c) = self.chip() {
            c.sleep();
            write_status("IDLE");
        } else {
            write_status(cap::absent());
        }
    }

    /// Paused: said only of a chip that is there.
    fn write_paused(&self) {
        if self.chip.is_some() {
            write_status("PAUSED");
        }
    }

    /// Out of RX: what was heard goes out, the chip sleeps.
    fn stop_rx(&mut self) {
        self.flush_timeline(cap::monotonic_ns());
        self.cap = None;
        if let Some(c) = &self.chip {
            c.sleep();
        }
    }

    /// The firmware's transmit set-up on the real chip, GDO0 ours, the player
    /// waiting for the stream. Without it (no power, a packet-mode set-up, a
    /// frequency the chip has no band for) `txend` is answered at once.
    fn start_tx(&mut self, cfg: &RadioCfg) {
        self.flush_timeline(cap::monotonic_ns());
        self.cap = None; // (GDO0's input request goes)
        if self.frozen {
            return;
        }
        if cap::header_on_usb_hub() {
            self.no_power = true;
            self.chip = None;
            write_status("USB");
            return;
        }
        if !cap::in_cc1101_band(cfg.freq) || !cap::is_async_serial(&cfg.regs) {
            eprintln!(
                "cz-cap: not transmitting at {} Hz (PKTCTRL0=0x{:02X}): outside the CC1101's bands or not asynchronous serial",
                cfg.freq, cfg.regs[0x08]
            );
            self.write_idle();
            return;
        }
        let Some(chip) = self.chip() else {
            write_status(cap::absent());
            return;
        };
        if !chip.load_tx(&cfg.regs, &cfg.pa, cfg.freq) {
            eprintln!("cz-cap: CC1101 not idle after the TX set-up");
        }
        let line = match GpioLine::request(cap::GPIO_GDO0, LineMode::Output(false), "cz-cap-tx") {
            Ok(l) => l,
            Err(e) => {
                eprintln!("cz-cap: GDO0 (GPIO{}) unavailable: {e}", cap::GPIO_GDO0);
                chip.sleep();
                write_status("BUSY");
                return;
            }
        };
        if !chip.enter_tx() {
            chip.idle();
            drop(line);
            cap::release_as_input(cap::GPIO_GDO0);
            eprintln!("cz-cap: CC1101 did not enter TX at {} Hz", cfg.freq);
            write_status("ERR");
            return;
        }
        let (to_player, rx) = mpsc::channel();
        let abort = Arc::new(AtomicBool::new(false));
        let a = Arc::clone(&abort);
        let player = thread::Builder::new()
            .name("cz-cap-tx".into())
            .spawn(move || play(line, rx, a))
            .ok();
        if player.is_none() {
            chip.idle();
            cap::release_as_input(cap::GPIO_GDO0);
            write_status("ERR");
            return;
        }
        self.tx = Some(TxSession {
            id: None,
            freq: cfg.freq,
            ended: None,
            to_player,
            abort,
            player,
        });
        write_status(&format!("TX {:.2}", cfg.freq as f64 / 1e6));
    }

    fn on_tx_line(&mut self, l: TxLine) {
        match l {
            TxLine::Data(id, levels) => {
                if let Some(tx) = self.tx.as_mut() {
                    if tx.ended.is_none() && *tx.id.get_or_insert(id) == id {
                        let _ = tx.to_player.send(TxMsg::Levels(levels));
                    }
                }
            }
            TxLine::End(id) => {
                let ours = self
                    .tx
                    .as_ref()
                    .is_some_and(|tx| tx.ended.is_none() && tx.id.is_none_or(|i| i == id));
                match self.tx.as_mut() {
                    Some(tx) if ours => {
                        tx.id = Some(id);
                        tx.ended = Some(id);
                        let _ = tx.to_player.send(TxMsg::End);
                    }
                    _ => {
                        self.send(&format!("txdone {id}\n")); // nothing of it here
                    }
                }
            }
        }
    }

    /// The player is done (or is stopped, `abort`): carrier off, GDO0 back,
    /// `txdone`, and the set-up the firmware went on to.
    fn finish_tx(&mut self, abort: bool) {
        let Some(mut tx) = self.tx.take() else { return };
        if abort {
            tx.abort.store(true, Ordering::Relaxed);
            if let Some(c) = &self.chip {
                c.idle(); // (at once: the player may be mid-level)
            }
        }
        let done = tx.player.take().and_then(|h| h.join().ok());
        if let Some(c) = &self.chip {
            c.idle();
        }
        cap::release_as_input(cap::GPIO_GDO0);
        if let Some((line, st)) = done {
            drop(line);
            let avg = st.late_sum_ns.checked_div(st.edges).map_or(0, |v| v / 1000);
            eprintln!(
                "cz-cap: TX {:.3} MHz: {} levels, {:.0} ms on the air, edges late avg {} us max {} us ({} over 50 us), {} underruns{}",
                tx.freq as f64 / 1e6,
                st.levels,
                st.signal_ns as f64 / 1e6,
                avg,
                st.late_max_ns / 1000,
                st.late_over_50us,
                st.underruns,
                if st.aborted { ", stopped" } else if st.stalled { ", stream stalled" } else { "" }
            );
        }
        if let Some(id) = tx.ended {
            self.send(&format!("txdone {id}\n"));
        }
        if !abort {
            // (a freeze's abort is taken up again when the engine runs)
            self.tx_done_epoch = self
                .want
                .as_ref()
                .filter(|w| w.state == "tx")
                .map(|w| w.epoch);
        }
        if self.frozen {
            self.write_paused();
        } else {
            self.apply();
        }
    }

    fn tx_finished(&self) -> bool {
        self.tx
            .as_ref()
            .is_some_and(|t| t.player.as_ref().is_none_or(|h| h.is_finished()))
    }

    fn apply(&mut self) {
        let Some(cfg) = self.want.clone() else {
            if !self.frozen && self.tx.is_none() {
                self.write_idle(); // (no set-up yet: after a pause, say so)
            }
            return;
        };
        if self.tx.is_some() {
            return; // (what comes after the transmission waits for its end)
        }
        if cfg.state == "tx" {
            if self.tx_done_epoch == Some(cfg.epoch) {
                self.stop_rx(); // (sleeps the chip)
                self.write_idle();
            } else {
                self.start_tx(&cfg);
            }
            return;
        }
        if cfg.state != "rx" {
            self.stop_rx();
            self.write_idle();
            return;
        }
        if self.frozen {
            return;
        }
        if cap::header_on_usb_hub() {
            self.no_power = true;
            self.cap = None;
            self.chip = None;
            write_status("USB");
            self.send(&format!("rssi {} {RSSI_FLOOR}\n", cfg.epoch));
            return;
        }
        self.no_power = false;
        // what was heard at the old set-up is the old epoch's
        self.flush_timeline(cap::monotonic_ns());
        let Some(chip) = self.chip() else {
            write_status(cap::absent());
            self.send(&format!("rssi {} {RSSI_FLOOR}\n", cfg.epoch));
            return;
        };
        let ok = chip.start_rx(&cfg.regs, &cfg.pa, cfg.freq);
        thread::sleep(Duration::from_millis(1)); // RSSI settles
        let dbm = if ok { chip.rssi_dbm() } else { RSSI_FLOOR };
        match self.cap.as_mut() {
            Some(c) => c.retune(cfg.epoch),
            None => match Capture::start(cfg.epoch) {
                Ok(c) => self.cap = Some(c),
                Err(e) => {
                    eprintln!("cz-cap: GDO0 (GPIO{}) unavailable: {e}", cap::GPIO_GDO0);
                    write_status("BUSY");
                }
            },
        }
        self.send(&format!("rssi {} {dbm:.1}\n", cfg.epoch));
        if !ok {
            eprintln!("cz-cap: CC1101 did not enter RX at {} Hz", cfg.freq);
            write_status("ERR");
        } else if self.cap.is_some() {
            write_status(&format!("RX {:.2}", cfg.freq as f64 / 1e6));
        }
    }

    /// The chip was there and does not answer now.
    fn lost(&self) -> bool {
        self.chip.as_ref().is_some_and(|c| c.probe() == 0)
    }

    /// Engine stopped or gone, Cap power, chip still there.
    fn check(&mut self, engine_pid: i32) -> bool {
        let st = engine_state(engine_pid);
        if st.is_none() || st == Some('Z') {
            return false;
        }
        let stopped = matches!(st, Some('T') | Some('t'));
        if stopped && !self.frozen {
            self.frozen = true;
            self.finish_tx(true);
            self.stop_rx();
            self.write_paused();
        } else if !stopped && (self.frozen || cap::released()) {
            self.frozen = false;
            if self.lost() || cap::taken() {
                self.chip = None; // (another app had the Cap, or has it)
            }
            self.apply();
        }
        let rx = self.cap.is_some();
        if (rx || self.no_power) && !self.frozen {
            // the bus first: on a blocked one the mux takes seconds to read
            let lost = !cap::bus_ok(&mut self._power) || cap::header_on_usb_hub() || self.lost();
            if lost && rx {
                eprintln!("cz-cap: the Cap lost power");
                self.cap = None;
                self.chip = None;
                self.no_power = true;
                write_status(cap::absent());
            } else if !lost && self.no_power {
                self.apply();
            }
        }
        true
    }

    /// A set-up announced: true if it is a new one (and was applied).
    fn take_setup(&mut self, cfg: RadioCfg) -> bool {
        if self.want.as_ref() == Some(&cfg) {
            return false;
        }
        self.want = Some(cfg);
        self.apply();
        true
    }

    fn session(&mut self, engine_pid: i32) -> io::Result<()> {
        self.send("hello cz-cap cc1101 1\nsync rssi\nsync tx\n");
        self.sock.set_nonblocking(true)?;
        let mut inbuf: Vec<u8> = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        let mut next_flush = Instant::now();
        let mut next_rssi = Instant::now();
        let mut next_check = Instant::now();

        while !QUIT.load(Ordering::Relaxed) {
            let now = Instant::now();
            let mut timeout = next_check.saturating_duration_since(now);
            if self.cap.is_some() {
                timeout = timeout
                    .min(next_flush.saturating_duration_since(now))
                    .min(next_rssi.saturating_duration_since(now));
            }
            if self.tx.as_ref().is_some_and(|t| t.ended.is_some()) {
                timeout = timeout.min(Duration::from_millis(2)); // (txdone soon)
            }
            let mut pfds = [
                libc::pollfd {
                    fd: self.sock.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.cap.as_ref().map_or(-1, |c| c.line.fd()),
                    events: libc::POLLIN,
                    revents: 0,
                },
                quit_pollfd(),
            ];
            let ms = timeout.as_millis().min(1000) as i32;
            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as _, ms) };
            if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(io::Error::last_os_error());
            }

            if pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                match self.sock.read(&mut chunk) {
                    Ok(0) => return Ok(()),
                    Ok(n) => inbuf.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e),
                }
                // set-ups are taken in a batch (the latest), but before any
                // transmit line that follows them
                let mut latest = None;
                while let Some(p) = inbuf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = inbuf.drain(..=p).collect();
                    let text = String::from_utf8_lossy(&line);
                    let text = text.trim_end();
                    if let Some(cfg) = parse_announce(text) {
                        latest = Some(cfg);
                    } else if let Some(tl) = parse_tx_line(text) {
                        if let Some(cfg) = latest.take() {
                            if self.take_setup(cfg) {
                                next_rssi = Instant::now() + Duration::from_millis(RSSI_MS);
                            }
                        }
                        self.on_tx_line(tl);
                    }
                }
                if let Some(cfg) = latest {
                    if self.take_setup(cfg) {
                        next_rssi = Instant::now() + Duration::from_millis(RSSI_MS);
                    }
                }
            }
            if pfds[1].revents & libc::POLLIN != 0 {
                if let Some(c) = self.cap.as_mut() {
                    c.drain();
                }
            }

            if self.tx_finished() {
                self.finish_tx(false);
                next_rssi = Instant::now() + Duration::from_millis(RSSI_MS);
            }

            let now = Instant::now();
            if self.cap.is_some() && now >= next_flush {
                next_flush = now + Duration::from_millis(FLUSH_MS);
                self.flush_timeline(cap::monotonic_ns().saturating_sub(SETTLE_NS));
            }
            if self.cap.is_some() && now >= next_rssi {
                next_rssi = now + Duration::from_millis(RSSI_MS);
                if let (Some(chip), Some(cfg)) = (self.chip.as_ref(), self.want.as_ref()) {
                    let line = format!("rssi {} {:.1}\n", cfg.epoch, chip.rssi_dbm());
                    self.send(&line);
                }
            }
            if now >= next_check {
                next_check = now + Duration::from_millis(CHECK_MS);
                if !self.check(engine_pid) {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

pub fn run_cap_bridge(dir: &Path, engine_pid: i32) -> i32 {
    if std::env::set_current_dir(dir).is_err() {
        return 1;
    }
    unsafe {
        let fd = libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC);
        QUIT_FD.store(fd, Ordering::Relaxed);
        libc::setsid(); // out of the app's process group: czctl's SIGSTOP misses us
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(sig, on_quit as *const () as libc::sighandler_t);
        }
    }
    // Is a Cap there? Asked now for the panel's pills (the chip then sleeps
    // till the firmware uses it), and before the NFC thread starts, which
    // needs the Cap's power on too.
    let mut power = None;
    let mut chip = None;
    if cap::bus_ok(&mut power) && !cap::header_on_usb_hub() {
        chip = open_cc1101(&mut power);
        if let Some(c) = &chip {
            c.sleep();
        }
    }
    write_status(if chip.is_some() {
        "IDLE"
    } else {
        cap::absent()
    });
    // the Cap's NFC reader, on its own link and thread (its own SPI device)
    let nfc = thread::Builder::new()
        .name("cz-cap-nfc".into())
        .spawn(move || crate::nfc::run(engine_pid))
        .ok();
    while !QUIT.load(Ordering::Relaxed) {
        if engine_state(engine_pid).is_none_or(|s| s == 'Z') {
            break;
        }
        let Ok(sock) = UnixStream::connect("subghz.sock") else {
            pause(RETRY);
            continue;
        };
        let _ = sock.set_write_timeout(Some(Duration::from_millis(250)));
        let mut b = Bridge {
            sock,
            chip: chip.take(),
            _power: power.take(),
            cap: None,
            tx: None,
            tx_done_epoch: None,
            want: None,
            frozen: false,
            no_power: false,
        };
        if let Err(e) = b.session(engine_pid) {
            eprintln!("cz-cap: link error: {e}");
        }
        b.want = None; // (nothing to go on to)
        b.finish_tx(true);
        b.stop_rx();
        chip = b.chip.take();
        power = b._power.take();
        pause(RETRY);
    }
    drop(chip); // (sleeps the chip, hands RF_SW0 back)
    let _ = fs::remove_file("cap.status");
    quit(); // (the NFC thread too)
    if let Some(h) = nfc {
        let _ = h.join();
    }
    cap::close_header(&mut power);
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::OwnedFd;

    /// A capture on a line with no edges, and the end that can send some.
    fn quiet_capture() -> (Capture, UnixStream) {
        let (here, there) = UnixStream::pair().unwrap();
        let line = GpioLine::from_file(OwnedFd::from(here).into()).unwrap();
        let capture = Capture {
            line,
            tl: Timeline::new(false, 0),
            epoch: 1,
            events: Vec::new(),
        };
        (capture, there)
    }

    /// What `work` gives, unless it hangs.
    fn in_time<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (done, result) = mpsc::channel();
        thread::spawn(move || done.send(work()));
        result
            .recv_timeout(Duration::from_secs(5))
            .expect("still waiting for an edge")
    }

    #[test]
    fn a_quiet_line_does_not_hold_up_a_read() {
        let (mut c, mut pin) = quiet_capture();
        c = in_time(move || {
            c.drain();
            c
        });
        assert!(c.tl.take_line(1).is_none());

        // As many edges as one read takes, so a second read finds none.
        for i in 0..64u64 {
            let mut event = [0u8; size_of::<GpioV2LineEvent>()];
            event[..8].copy_from_slice(&((i + 1) * 500_000).to_ne_bytes());
            event[8..12].copy_from_slice(&(1 + i as u32 % 2).to_ne_bytes());
            pin.write_all(&event).unwrap();
        }
        c = in_time(move || {
            c.drain();
            c
        });
        let line = c.tl.take_line(1).unwrap();
        assert_eq!(line, format!("rx 1{}\n", " -500 +500".repeat(32)));

        c = in_time(move || {
            c.retune(2);
            c
        });
        assert_eq!(c.epoch, 2);
    }

    #[test]
    fn the_bridge_ends_at_once_on_a_quiet_line() {
        // SAFETY: a new descriptor, closed below.
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        QUIT_FD.store(fd, Ordering::Relaxed);
        let (here, link) = UnixStream::pair().unwrap();
        let (capture, _pin) = quiet_capture();
        let (done, ended) = mpsc::channel();
        thread::spawn(move || {
            let mut b = Bridge {
                sock: here,
                chip: None,
                _power: None,
                cap: Some(capture),
                tx: None,
                tx_done_epoch: None,
                want: None,
                frozen: false,
                no_power: false,
            };
            let result = b.session(std::process::id() as i32);
            b.stop_rx();
            done.send((result.is_ok(), b.cap.is_none())).unwrap();
        });
        // The silence itself is still reported, flush after flush.
        link.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let silence = std::io::BufRead::lines(io::BufReader::new(&link))
            .map(|l| l.expect("the bridge waits for an edge"))
            .filter(|l| l.starts_with("rx 1 -"));
        assert_eq!(silence.take(3).count(), 3);

        let start = Instant::now();
        quit();
        assert_eq!(ended.recv_timeout(Duration::from_secs(5)), Ok((true, true)));
        pause(Duration::from_secs(5)); // (where the NFC thread may be)
        assert!(start.elapsed() < Duration::from_millis(100));

        QUIT.store(false, Ordering::Relaxed);
        QUIT_FD.store(-1, Ordering::Relaxed);
        // SAFETY: opened above, and nobody has it now.
        unsafe { libc::close(fd) };
    }

    #[test]
    fn parses_transmit_lines() {
        match parse_tx_line("txd 3 -1066 +350 -1050 +1050") {
            Some(TxLine::Data(3, v)) => assert_eq!(v, vec![-1066, 350, -1050, 1050]),
            _ => panic!("txd"),
        }
        assert!(matches!(parse_tx_line("txend 3"), Some(TxLine::End(3))));
        assert!(parse_tx_line("tx freq=433920000 raw=+1").is_none());
        assert!(parse_tx_line("txd x +1").is_none());
    }

    #[test]
    fn wait_until_keeps_time_and_aborts() {
        use std::cell::Cell;

        let abort = AtomicBool::new(false);
        let now = Cell::new(1_000_000u64);
        let mut slept = Vec::new();
        let mut spins = 0u32;
        assert!(wait_until_with(
            3_000_000,
            &abort,
            || now.get(),
            |ns| {
                slept.push(ns);
                now.set(now.get() + ns);
            },
            || {
                spins += 1;
                now.set(now.get() + 100_000);
            },
        ));
        assert_eq!(slept, vec![2_000_000 - TX_SPIN_NS]);
        assert_eq!(spins, (TX_SPIN_NS / 100_000) as u32);
        assert_eq!(now.get(), 3_000_000);

        now.set(0);
        slept.clear();
        spins = 0;
        assert!(wait_until_with(
            5_000_000,
            &abort,
            || now.get(),
            |ns| {
                slept.push(ns);
                let step = if slept.len() == 1 { ns / 2 } else { ns };
                now.set(now.get() + step);
            },
            || {
                spins += 1;
                now.set(now.get() + 500_000);
            },
        ));
        assert_eq!(slept, vec![3_500_000, 1_750_000]);
        assert_eq!(spins, 3);
        assert_eq!(now.get(), 5_000_000);

        now.set(0);
        spins = 0;
        assert!(wait_until_with(
            3_000_000,
            &abort,
            || now.get(),
            |ns| now.set(now.get() + ns + 2_000_000),
            || spins += 1,
        ));
        assert_eq!(spins, 0);

        now.set(0);
        spins = 0;
        assert!(!wait_until_with(
            50_000_000,
            &abort,
            || now.get(),
            |ns| {
                now.set(now.get() + ns);
                abort.store(true, Ordering::Relaxed);
            },
            || spins += 1,
        ));
        assert_eq!(spins, 0);
        assert!(now.get() < 50_000_000);

        abort.store(false, Ordering::Relaxed);
        now.set(0);
        spins = 0;
        assert!(!wait_until_with(
            1_000_000,
            &abort,
            || now.get(),
            |_| panic!("should not sleep inside TX_SPIN_NS"),
            || {
                spins += 1;
                now.set(now.get() + 100_000);
                if spins == 3 {
                    abort.store(true, Ordering::Relaxed);
                }
            },
        ));
        assert_eq!(spins, 3);
        assert_eq!(now.get(), 300_000);

        abort.store(false, Ordering::Relaxed);
        let target = cap::monotonic_ns() + 200_000;
        assert!(wait_until(target, &abort));
        assert!(cap::monotonic_ns() >= target);
        abort.store(true, Ordering::Relaxed);
        assert!(!wait_until(cap::monotonic_ns() + 50_000_000, &abort));
    }

    #[test]
    fn parses_cardputer_announcement() {
        let regs = "29".repeat(CC1101_NREGS);
        let line = format!(
            "cc1101 epoch=7 state=rx freq=433919830 mod=ook bw=650000 rate=3793 dev=1586 boundary=8 regs={regs} pa=00C0000000000000"
        );
        let c = parse_announce(&line).unwrap();
        assert_eq!(c.epoch, 7);
        assert_eq!(c.state, "rx");
        assert_eq!(c.freq, 433_919_830);
        assert_eq!(c.regs[0x2E], 0x29);
        assert_eq!(c.pa[1], 0xC0);
        // the upstream announcement (no registers) is not one to act on
        assert!(parse_announce("cc1101 epoch=1 state=rx freq=433920000 mod=ook").is_none());
    }

    #[test]
    fn timeline_signs_merges_and_closes() {
        let mut t = Timeline::new(false, 0);
        t.edge(true, 1_000_000); // 1000 µs low
        t.edge(false, 1_400_000); // 400 µs high
        t.close_until(2_000_000); // 600 µs low so far
        assert_eq!(t.take_line(3).unwrap(), "rx 3 -1000 +400 -600\n");
        // the same level goes on across lines; a late edge before the close
        // point adds nothing negative
        t.edge(true, 1_900_000);
        t.close_until(2_100_000);
        assert_eq!(t.take_line(3).unwrap(), "rx 3 +100\n");
        assert!(t.take_line(3).is_none());
    }
}
