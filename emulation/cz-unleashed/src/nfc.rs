// SPDX-License-Identifier: MIT
//! The Cap's ST25R3916 as the emulated Flipper's NFC antenna, as a reader,
//! over the board's NFC link (`nfc.sock`, a thread of `panel --cap-bridge`).
//!
//! The emulated ST25R3916 sends each ISO14443A frame the firmware transmits
//! (`poll NBITS DATA PARITY mode=a nrt=US`) and stops the machine until the
//! card's turn is over: the bridge sends the frame through the real chip, bits
//! and parity as they are, and answers with what came back (`answer NBITS DATA
//! PARITY`) or `silence`. `field on`/`field off` follow the firmware's; the
//! real field is switched on at the first frame (the firmware also turns it on
//! for the technologies the link does not carry), and off at once.
//!
//! When the firmware emulates a card, the model says so (`listen a
//! sense|sleep 4|7 PT`: the passive-target memory it loaded, `listen off`):
//! the real chip then listens as that card, answers anticollision by itself
//! as the Flipper's own chip does, and is a reader on the link for the
//! firmware (`reader on`, `reader activate`, `reader send NBITS DATA`, then
//! `reader answer ...` sent back out on the air, or `reader silence`;
//! `reader off`). How fast the firmware answers decides which real readers
//! accept the card: phones wait long, some readers only a few ms.
//!
//! While the engine is frozen or the Cap has no power, the field stays off
//! and nothing answers a reader.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::{Duration, Instant};

use crate::cap;
use crate::st25::{St25, I_EOF, I_EON, I_RXE, I_WU_A, I_WU_A_X};
use crate::subghz::{engine_state, pause, quit_pollfd, quitting, RETRY};

const CHECK_MS: u64 = 250;
/// No answer from a short frame (REQA/WUPA) after this: no card.
const SHORT_NRT_US: u64 = 1_000;
/// ... from any other frame whose timeout the firmware keeps to itself (its
/// MCU timer, started after the frame is out: the poll cannot say it). An
/// ISO14443-3 card answers ~0.1 ms after a frame, or after an EEPROM write
/// (an NTAG's ~4 ms); waiting longer costs every frame that gets none
/// (HLTA, RATS to an NTAG, a wrong MIFARE Classic key) its time in full.
const DEFAULT_NRT_US: u64 = 6_000;
/// The emulator takes silence after 1 s of host time: stay well inside.
const MAX_NRT_US: u64 = 800_000;
const RETRY_OPEN: Duration = Duration::from_secs(3);

/// Data bits and their parity (one bit per full byte, LSB first) -> the
/// frame on the air: LSB first, each full byte followed by its parity bit.
pub fn air_join(data: &[u8], nbits: usize, par: &[u8]) -> (Vec<u8>, usize) {
    let full = nbits / 8;
    let total = nbits + full;
    let mut air = vec![0u8; total.div_ceil(8)];
    let mut n = 0;
    let mut put = |v: bool| {
        if v {
            air[n / 8] |= 1 << (n % 8);
        }
        n += 1;
    };
    for (i, &byte) in data.iter().enumerate().take(full) {
        for b in 0..8 {
            put(byte >> b & 1 != 0);
        }
        put(par.get(i / 8).is_some_and(|p| p >> (i % 8) & 1 != 0));
    }
    for b in 0..nbits % 8 {
        put(data[full] >> b & 1 != 0);
    }
    (air, total)
}

/// The frame on the air -> (data, data bits, parity bits).
pub fn air_split(air: &[u8], nbits: usize) -> (Vec<u8>, usize, Vec<u8>) {
    let get = |i: usize| air[i / 8] >> (i % 8) & 1;
    let bytes = nbits / 9;
    let rest = (nbits % 9).min(8);
    let dbits = bytes * 8 + rest;
    let mut data = vec![0u8; dbits.div_ceil(8)];
    let mut par = vec![0u8; bytes.div_ceil(8)];
    for i in 0..bytes {
        for b in 0..8 {
            data[i] |= get(i * 9 + b) << b;
        }
        par[i / 8] |= get(i * 9 + 8) << (i % 8);
    }
    for b in 0..rest {
        data[bytes] |= get(bytes * 9 + b) << b;
    }
    (data, dbits, par)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

pub struct Poll {
    pub nbits: usize,
    pub data: Vec<u8>,
    pub par: Vec<u8>,
    pub mode: String,
    pub nrt_us: u64,
}

/// `poll NBITS DATA [PARITY] mode=M [nrt=US]` (PARITY is absent for a frame
/// shorter than a byte)
pub fn parse_poll(line: &str) -> Option<Poll> {
    let mut it = line
        .strip_prefix("poll ")?
        .split_ascii_whitespace()
        .peekable();
    let nbits: usize = it.next()?.parse().ok()?;
    let data = unhex(it.next()?)?;
    if data.len() < nbits.div_ceil(8) {
        return None;
    }
    let par = match it.peek() {
        Some(t) if !t.contains('=') => unhex(it.next()?)?,
        _ => Vec::new(),
    };
    let (mut mode, mut nrt_us) = (String::new(), 0);
    for kv in it {
        match kv.split_once('=') {
            Some(("mode", v)) => mode = v.to_string(),
            Some(("nrt", v)) => nrt_us = v.parse().unwrap_or(0),
            _ => {}
        }
    }
    Some(Poll {
        nbits,
        data,
        par,
        mode,
        nrt_us,
    })
}

/// How long the real chip waits for the card: the firmware's no-response
/// time if it set one; else 1 ms for a short frame and for HLTA (never
/// answered); after RATS the frame waiting time the card's ATS gave
/// (`iso_dep_us`); else DEFAULT_NRT_US.
pub fn wait_us(p: &Poll, iso_dep_us: u64) -> u64 {
    if p.nrt_us > 0 {
        (p.nrt_us + 500).min(MAX_NRT_US)
    } else if p.nbits < 8 || p.data.starts_with(&[0x50, 0x00]) {
        SHORT_NRT_US
    } else if iso_dep_us > 0 {
        iso_dep_us.min(MAX_NRT_US)
    } else {
        DEFAULT_NRT_US
    }
}

/// An ATS (`TL T0 [TA] [TB] [TC] ...`): its frame waiting time in µs (FWI
/// in TB, 4 without it: 256 x 16 x 2^FWI carrier cycles), plus a margin.
pub fn ats_fwt_us(ats: &[u8]) -> u64 {
    let fwi = match ats {
        [_, t0, rest @ ..] if t0 & 0x20 != 0 => {
            let tb = rest
                .get(usize::from(t0 & 0x10 != 0))
                .copied()
                .unwrap_or(0x40);
            u32::from((tb >> 4).min(14))
        }
        _ => 4,
    };
    ((4096u64 << fwi) * 1_000_000).div_ceil(13_560_000) + 1_000
}

/// Whether an ST25R3916 answers, said in `nfc.status` ("IDLE", or why not:
/// `cap::absent`), before the firmware first uses it. Its identity is read
/// only: the chip stays off till then.
fn probe_status() -> bool {
    let ok = !cap::header_on_usb_hub()
        && cap::power_up(&mut None)
        && cap::ensure_nfc_spidev()
        && St25::open().is_ok();
    write_status(if ok { "IDLE" } else { cap::absent() });
    ok
}

fn write_status(s: &str) {
    if fs::read_to_string("nfc.status").ok().as_deref() != Some(s) {
        let _ = fs::write("nfc.status", s);
    }
}

/// What the firmware listens as (`listen a sense|sleep 4|7 PT`).
#[derive(Clone, Debug, PartialEq)]
pub struct Listen {
    pub sleep: bool,
    pub id7: bool,
    pub pt: [u8; 15],
}

pub fn parse_listen(line: &str) -> Option<Listen> {
    let mut it = line.strip_prefix("listen a ")?.split_ascii_whitespace();
    let sleep = match it.next()? {
        "sense" => false,
        "sleep" => true,
        _ => return None,
    };
    let id7 = match it.next()? {
        "4" => false,
        "7" => true,
        _ => return None,
    };
    let pt: [u8; 15] = unhex(it.next()?)?.try_into().ok()?;
    Some(Listen { sleep, id7, pt })
}

/// `reader answer NBITS DATA [PARITY]` -> (data, bits, parity)
pub fn parse_answer(line: &str) -> Option<(Vec<u8>, usize, Vec<u8>)> {
    let mut it = line
        .strip_prefix("reader answer ")?
        .split_ascii_whitespace();
    let nbits: usize = it.next()?.parse().ok()?;
    let data = unhex(it.next()?)?;
    let par = it.next().and_then(unhex).unwrap_or_default();
    if nbits == 0 || data.len() < nbits.div_ceil(8) {
        return None;
    }
    Some((data, nbits, par))
}

/// The firmware's answer to a real reader's frame: the emulator gives
/// silence after 250 ms of machine time; this is the host's limit.
const REPLY_MS: u64 = 1_000;
/// While listening, the interrupts are also read this often (a lost edge).
const LISTEN_POLL_MS: u64 = 100;

#[derive(Default)]
struct ReaderStats {
    frames: u32,
    shown: Vec<String>,
    answered: u32,
    late: u32,
    sum_us: u64,
    max_us: u64,
}

/// One field session of the firmware as a reader: where its frames' time went.
#[derive(Default)]
struct PollStats {
    frames: u32,
    answered: u32,
    chip_us: u64,
    setup_us: u64,
    air_us: u64,
    fetch_us: u64,
    max_us: u64,
    /// from an answer to the firmware's next frame: the emulator's own time
    emu_us: u64,
    start: Option<Instant>,
    last_end: Option<Instant>,
}

impl PollStats {
    fn log(&self) {
        if self.answered == 0 {
            return;
        }
        let n = self.frames as f64;
        let ms = |us: u64| us as f64 / 1000.0;
        eprintln!(
            "cz-cap: NFC read: {} frames ({} answered) in {:.0} ms: chip {:.0} ms (each {:.2}: set-up {:.2}, air {:.2}, read-back {:.2}; max {:.1}), emulator between frames {:.0} ms (each {:.2})",
            self.frames,
            self.answered,
            self.start.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0),
            ms(self.chip_us),
            ms(self.chip_us) / n,
            ms(self.setup_us) / n,
            ms(self.air_us) / n,
            ms(self.fetch_us) / n,
            ms(self.max_us),
            ms(self.emu_us),
            ms(self.emu_us) / (n - 1.0).max(1.0)
        );
    }
}

struct NfcBridge {
    sock: UnixStream,
    inbuf: Vec<u8>,
    closed: bool,
    chip: Option<St25>,
    next_open: Instant,
    frozen: bool,
    answered: u64,
    /// a chip answered when last asked (the panel's NFC pill)
    present: bool,
    /// the firmware listens as this card (the chip follows unless frozen)
    listen: Option<Listen>,
    /// a real reader's field is on ("reader on" said)
    reader: bool,
    /// it selected the card ("reader activate" said)
    active: bool,
    stats: ReaderStats,
    polls: PollStats,
    /// ISO14443-4 is on (RATS answered): its frame waiting time, µs
    iso_dep_us: u64,
}

impl NfcBridge {
    fn send(&mut self, line: &str) {
        let _ = self.sock.write_all(line.as_bytes());
    }

    fn chip(&mut self) -> Option<&mut St25> {
        if cap::header_on_usb_hub() {
            self.chip = None;
            self.present = false;
            write_status("USB");
            return None;
        }
        if self.chip.is_none() && Instant::now() >= self.next_open {
            if !cap::power_up(&mut None) {
                self.present = false;
                write_status(cap::absent());
                return None;
            }
            cap::ensure_nfc_spidev();
            match St25::open().and_then(|mut c| c.init().map(|_| c)) {
                Ok(c) => {
                    eprintln!(
                        "cz-cap: ST25R3916 identity 0x{:02X} on {}",
                        c.identity,
                        crate::st25::ST25_SPI
                    );
                    self.chip = Some(c);
                    self.present = true;
                    write_status("IDLE");
                }
                Err(e) => {
                    eprintln!("cz-cap: ST25R3916: {e}");
                    self.next_open = Instant::now() + RETRY_OPEN;
                    self.present = false;
                    write_status("NONE");
                }
            }
        }
        self.chip.as_mut()
    }

    fn field_off(&mut self) {
        if let Some(c) = self.chip.as_mut() {
            if c.field() {
                c.field_off();
            }
        }
    }

    fn poll(&mut self, p: Poll) -> String {
        if p.mode != "a" || self.frozen {
            return "silence\n".into();
        }
        if self.chip.as_ref().is_some_and(|c| c.listening()) {
            self.listen_stop(); // (a reader again, with no "listen off")
        }
        let wait = wait_us(&p, self.iso_dep_us);
        let Some(chip) = self.chip() else {
            return "silence\n".into();
        };
        if !chip.field() && !chip.field_on() {
            write_status("FIELD?"); // another reader's field, or none came up
            return "silence\n".into();
        }
        let (air, abits) = air_join(&p.data, p.nbits, &p.par);
        let t0 = Instant::now();
        let r = chip.transceive_raw(&air, abits, wait);
        let tm = chip.last;
        let st = &mut self.polls;
        let us = t0.elapsed().as_micros() as u64;
        if let Some(e) = st.last_end {
            st.emu_us += (t0 - e).as_micros() as u64;
        }
        st.start.get_or_insert(t0);
        st.frames += 1;
        st.chip_us += us;
        st.max_us = st.max_us.max(us);
        st.setup_us += tm.setup_us;
        st.air_us += tm.air_us;
        st.fetch_us += tm.fetch_us;
        st.last_end = Some(Instant::now());
        match r {
            Some((rx, rbits)) => {
                let (data, dbits, par) = air_split(&rx, rbits);
                self.answered += 1;
                self.polls.answered += 1;
                if p.data.first() == Some(&0xE0) && p.nbits == 32 {
                    self.iso_dep_us = ats_fwt_us(&data); // (RATS: the card's ATS)
                }
                write_status("CARD");
                format!("answer {dbits} {} {}\n", hex(&data), hex(&par))
            }
            None => {
                write_status("FIELD");
                "silence\n".into()
            }
        }
    }

    // ------------------------------------------------- the firmware listens

    /// Load the card the firmware listens as into the real chip, and send it
    /// to SENSE or SLEEP as the firmware did.
    fn listen_apply(&mut self) {
        let Some(l) = self.listen.clone() else {
            return;
        };
        if self.frozen {
            return;
        }
        let Some(chip) = self.chip() else {
            return;
        };
        let field = !chip.listening() && chip.listen_start();
        chip.listen_load(l.id7, &l.pt);
        chip.listen_goto(l.sleep);
        self.active = false;
        if field && !self.reader {
            self.reader_on();
        }
        write_status(if self.reader { "READER" } else { "LISTEN" });
    }

    /// The chip back to a reader's set-up; a real reader's session ends.
    fn listen_stop(&mut self) {
        self.reader_off();
        if let Some(c) = self.chip.as_mut() {
            if c.listening() {
                if let Err(e) = c.init() {
                    eprintln!("cz-cap: ST25R3916: {e}");
                    self.chip = None;
                    self.present = false;
                    write_status("NONE");
                    return;
                }
                write_status("IDLE");
            }
        }
    }

    fn reader_on(&mut self) {
        self.reader = true;
        self.stats = ReaderStats::default();
        self.send("reader on\n");
        write_status("READER");
    }

    fn reader_off(&mut self) {
        self.active = false;
        if !self.reader {
            return;
        }
        self.reader = false;
        self.send("reader off\n");
        let st = &self.stats;
        for f in &st.shown {
            eprintln!("cz-cap: NFC reader frame {f}");
        }
        if st.frames > 0 {
            eprintln!(
                "cz-cap: NFC reader gone: {} frames, {} answered, {} too late; firmware answers avg {:.1} ms, max {:.1} ms",
                st.frames,
                st.answered,
                st.late,
                st.sum_us as f64 / st.frames as f64 / 1000.0,
                st.max_us as f64 / 1000.0
            );
        }
        if self.listen.is_some() && !self.frozen {
            write_status("LISTEN");
        }
    }

    /// What the chip's interrupts say: a reader's field, its selection of
    /// the card, its frames, its field gone.
    fn on_chip(&mut self) {
        for _ in 0..8 {
            let Some(c) = self.chip.as_mut().filter(|c| c.listening()) else {
                return;
            };
            let irqs = c.take_irqs();
            if irqs == 0 {
                return;
            }
            if irqs & I_EON != 0 && !self.reader {
                self.reader_on();
            }
            if irqs & (I_WU_A | I_WU_A_X) != 0 {
                if !self.reader {
                    self.reader_on();
                }
                if let Some(c) = self.chip.as_mut() {
                    c.listen_active();
                }
                self.active = true;
                self.send("reader activate\n");
            }
            if irqs & I_RXE != 0 && irqs & I_EOF == 0 && self.active {
                self.exchange();
            }
            if irqs & I_EOF != 0 {
                self.reader_off();
            }
        }
    }

    /// A frame from the real reader to the firmware, and its answer back.
    fn exchange(&mut self) {
        let Some((data, nbits)) = self.chip.as_mut().and_then(|c| c.listen_rx()) else {
            if let Some(c) = self.chip.as_mut() {
                c.listen_unmask_rx();
            }
            return;
        };
        let t0 = Instant::now();
        self.send(&format!(
            "reader send {nbits} {}\n",
            hex(&data[..nbits.div_ceil(8)])
        ));
        let reply = self.await_reply(Duration::from_millis(REPLY_MS));
        let us = t0.elapsed().as_micros() as u64;
        if self.stats.shown.len() < 6 {
            // the session's first frames go to the log with the bridge's summary
            let what = match reply.as_deref() {
                Some(r) => r.strip_prefix("reader ").unwrap_or(r).to_string(),
                None => "nothing".into(),
            };
            self.stats.shown.push(format!(
                "{} {} -> {what} ({:.1} ms)",
                nbits,
                hex(&data),
                us as f64 / 1000.0
            ));
        }
        self.stats.frames += 1;
        self.stats.sum_us += us;
        self.stats.max_us = self.stats.max_us.max(us);
        if !self.active {
            return; // (the firmware sent the card to SENSE or SLEEP, or the field went)
        }
        let Some(c) = self.chip.as_mut().filter(|c| c.listening()) else {
            return;
        };
        match reply.as_deref().and_then(parse_answer) {
            Some((d, n, p)) => {
                if c.peek_irqs() & (I_RXE | I_EOF) != 0 {
                    self.stats.late += 1; // a newer frame already, or no field
                    return;
                }
                let (air, an) = air_join(&d, n, &p);
                c.listen_tx(&air, an);
                self.stats.answered += 1;
            }
            None => c.listen_unmask_rx(),
        }
    }

    // ------------------------------------------------------------ the link

    /// Read what the link has; false when it closed.
    fn read_sock(&mut self) -> io::Result<bool> {
        let mut chunk = [0u8; 4096];
        let n = self.sock.read(&mut chunk)?;
        if n == 0 {
            self.closed = true;
            return Ok(false);
        }
        self.inbuf.extend_from_slice(&chunk[..n]);
        Ok(true)
    }

    fn next_line(&mut self) -> Option<String> {
        let i = self.inbuf.iter().position(|&b| b == b'\n')?;
        let line: Vec<u8> = self.inbuf.drain(..=i).collect();
        Some(String::from_utf8_lossy(&line).trim_end().to_string())
    }

    /// Wait for "reader answer" or "reader silence"; other lines are
    /// handled meanwhile (a "listen" the firmware sends first).
    fn await_reply(&mut self, timeout: Duration) -> Option<String> {
        let end = Instant::now() + timeout;
        loop {
            while let Some(l) = self.next_line() {
                if l.starts_with("reader answer") || l.starts_with("reader silence") {
                    return Some(l);
                }
                if l.starts_with("reader error") {
                    eprintln!("cz-cap: NFC link: {l}");
                    return None;
                }
                self.line(&l);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() || self.closed || quitting() {
                return None;
            }
            let mut p = [
                libc::pollfd {
                    fd: self.sock.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                quit_pollfd(),
            ];
            let ms = left.as_millis().clamp(1, i32::MAX as u128) as i32;
            let rc = unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, ms) };
            if rc > 0 && p[0].revents != 0 && self.read_sock().is_err() {
                self.closed = true;
            }
        }
    }

    fn line(&mut self, text: &str) {
        if let Some(p) = parse_poll(text) {
            let reply = self.poll(p);
            self.send(&reply);
        } else if text == "field off" {
            std::mem::take(&mut self.polls).log();
            self.iso_dep_us = 0;
            self.field_off();
            if self.chip.as_ref().is_some_and(|c| !c.listening()) {
                write_status("IDLE");
            }
        } else if let Some(l) = parse_listen(text) {
            self.listen = Some(l);
            self.listen_apply();
        } else if text == "listen off" {
            self.listen = None;
            self.listen_stop();
        } else if text.starts_with("reader error") {
            eprintln!("cz-cap: NFC link: {text}");
        }
        // ("field on": the first frame turns it on; "reader field ...",
        // "reader target ...": what was asked; an answer too late: dropped)
    }

    /// False: the engine is gone.
    fn check(&mut self, engine_pid: i32) -> bool {
        let st = engine_state(engine_pid);
        if st.is_none() || st == Some('Z') {
            return false;
        }
        let stopped = matches!(st, Some('T') | Some('t'));
        if stopped && !self.frozen {
            self.frozen = true;
            self.field_off();
            self.listen_stop(); // (no card for a reader while nothing answers)
            if self.present {
                write_status("PAUSED");
            }
        } else if !stopped && (self.frozen || cap::released()) {
            self.frozen = false;
            // Set up again at the next use: another app may have had the Cap,
            // and the chip has lost its registers if the power was off.
            self.chip = None;
            self.present = probe_status();
            self.listen_apply();
        }
        // (the bus first: on a blocked one the mux takes seconds to read)
        if (self.present && cap::given_up())
            || (self.chip.is_some() && (!cap::bus_ok(&mut None) || cap::header_on_usb_hub()))
        {
            eprintln!("cz-cap: the Cap lost power (NFC)");
            self.chip = None;
            self.present = false;
            self.reader = false;
            self.active = false;
            write_status(cap::absent());
        }
        true
    }

    fn session(&mut self, engine_pid: i32) -> io::Result<bool> {
        self.send("hello cz-cap st25r3916 2\n");
        let mut next_check = Instant::now();
        let mut next_irq_read = Instant::now();
        while !quitting() {
            let listening = self.chip.as_ref().is_some_and(|c| c.listening());
            let irq_fd = if listening {
                self.chip.as_ref().and_then(|c| c.irq_fd())
            } else {
                None
            };
            let mut wake = next_check;
            if listening {
                wake = wake.min(next_irq_read);
            }
            let ms = wake.saturating_duration_since(Instant::now()).as_millis() as i32;
            let mut fds = [
                libc::pollfd {
                    fd: self.sock.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: irq_fd.unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
                quit_pollfd(),
            ];
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, ms.max(1)) };
            if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(io::Error::last_os_error());
            }
            if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                if !self.read_sock()? {
                    return Ok(true);
                }
                while let Some(l) = self.next_line() {
                    self.line(&l);
                }
            }
            if listening && (fds[1].revents & libc::POLLIN != 0 || Instant::now() >= next_irq_read)
            {
                next_irq_read = Instant::now() + Duration::from_millis(LISTEN_POLL_MS);
                self.on_chip();
            }
            if self.closed {
                return Ok(true);
            }
            if Instant::now() >= next_check {
                next_check = Instant::now() + Duration::from_millis(CHECK_MS);
                if !self.check(engine_pid) {
                    return Ok(false);
                }
            }
        }
        Ok(false)
    }
}

/// The NFC half of the bridge (a thread of it): connects to `nfc.sock` in the
/// profile directory (the process's working directory) until the engine is
/// gone or the bridge quits.
pub fn run(engine_pid: i32) {
    let mut chip: Option<St25> = None;
    let mut present = probe_status();
    while !quitting() {
        if engine_state(engine_pid).is_none_or(|s| s == 'Z') {
            break;
        }
        let Ok(sock) = UnixStream::connect("nfc.sock") else {
            pause(RETRY);
            continue;
        };
        let _ = sock.set_write_timeout(Some(Duration::from_millis(250)));
        let mut b = NfcBridge {
            sock,
            inbuf: Vec::with_capacity(4096),
            closed: false,
            chip: chip.take(),
            next_open: Instant::now(),
            frozen: false,
            answered: 0,
            present,
            listen: None,
            reader: false,
            active: false,
            stats: ReaderStats::default(),
            polls: PollStats::default(),
            iso_dep_us: 0,
        };
        let again = match b.session(engine_pid) {
            Ok(again) => again,
            Err(e) => {
                eprintln!("cz-cap: NFC link error: {e}");
                true
            }
        };
        b.field_off();
        b.reader = false; // (no one to tell)
        b.listen_stop();
        chip = b.chip.take();
        present = b.present;
        if !again {
            break;
        }
        pause(RETRY);
    }
    drop(chip); // (field off, oscillator stopped)
    let _ = fs::remove_file("nfc.status");
}

/// ISO14443A CRC_A of `d`, low byte first.
pub fn crc_a(d: &[u8]) -> [u8; 2] {
    let mut c: u16 = 0x6363;
    for &b in d {
        let mut x = b ^ c as u8;
        x ^= x << 4;
        c = (c >> 8) ^ (x as u16) << 8 ^ (x as u16) << 3 ^ (x as u16) >> 4;
    }
    c.to_le_bytes()
}

/// Odd parity bits of whole bytes, one bit each, LSB first.
pub fn odd_parity(d: &[u8]) -> Vec<u8> {
    let mut p = vec![0u8; d.len().div_ceil(8)];
    for (i, b) in d.iter().enumerate() {
        if b.count_ones() % 2 == 0 {
            p[i / 8] |= 1 << (i % 8);
        }
    }
    p
}

/// One bit at 106 kbit/s (128 carrier cycles), in µs.
const BIT_US: f64 = 128.0 / 13.56;

/// `panel --cap-nfc-probe`: bring the ST25R3916 up, field on, select the card
/// through the same raw path the bridge uses, and time a read of an
/// NTAG215's 135 pages (34 READs) on the chip alone; field off.
pub fn probe() -> i32 {
    let mut power = None;
    if !cap::power_up(&mut power) {
        eprintln!("i2c-1 is blocked: check the Cap's Grove port and seating");
        return 1;
    }
    let rc = read_card();
    cap::close_header(&mut power);
    rc
}

fn read_card() -> i32 {
    let mut c = match St25::open().and_then(|mut c| c.init().map(|_| c)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ST25R3916: {e}");
            return 1;
        }
    };
    println!("ST25R3916 identity 0x{:02X}", c.identity);
    if !c.field_on() {
        println!("field: did not come on (another field?)");
        return 1;
    }
    println!("field: on");
    // a frame: whole bytes with odd parity (a CRC added if asked), or a short one
    let tx = |c: &mut St25, data: &[u8], nbits: usize, crc: bool, nrt_us: u64| {
        let mut d = data.to_vec();
        if crc {
            d.extend_from_slice(&crc_a(data));
        }
        let n = if crc { d.len() * 8 } else { nbits };
        let (air, an) = air_join(&d, n, &odd_parity(&d));
        c.transceive_raw(&air, an, nrt_us)
            .map(|(rx, rbits)| air_split(&rx, rbits))
    };
    let mut atqa = None;
    for _ in 0..3 {
        atqa = tx(&mut c, &[0x52], 7, false, SHORT_NRT_US);
        if atqa.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let Some((a, _, _)) = atqa else {
        println!("WUPA: silence (no card)");
        c.field_off();
        return 2;
    };
    println!("WUPA: ATQA {}", hex(&a));
    // anticollision and SELECT, cascade level by level
    let mut uid = Vec::new();
    let mut sak = 0;
    for sel in [0x93u8, 0x95, 0x97] {
        let Some((u, 40, _)) = tx(&mut c, &[sel, 0x20], 16, false, 5_000) else {
            println!("SEL {sel:02X}: no UID");
            c.field_off();
            return 2;
        };
        let mut cmd = vec![sel, 0x70];
        cmd.extend_from_slice(&u[..5]);
        let Some((s, _, _)) = tx(&mut c, &cmd, 0, true, 5_000) else {
            println!("SEL {sel:02X}: no SAK");
            c.field_off();
            return 2;
        };
        sak = s[0];
        uid.extend_from_slice(if u[0] == 0x88 { &u[1..4] } else { &u[..4] });
        if sak & 0x04 == 0 {
            break;
        }
    }
    println!("UID {} SAK {sak:02X}", hex(&uid));

    let (mut n, mut ok) = (0u32, 0u32);
    let (mut setup, mut air, mut fetch, mut total, mut worst) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let t_all = Instant::now();
    for pg in (0u8..135).step_by(4) {
        let t = Instant::now();
        let r = tx(&mut c, &[0x30, pg], 0, true, 5_000);
        let us = t.elapsed().as_micros() as u64;
        n += 1;
        ok += u32::from(r.as_ref().is_some_and(|(_, bits, _)| *bits == 144));
        setup += c.last.setup_us;
        air += c.last.air_us;
        fetch += c.last.fetch_us;
        total += us;
        worst = worst.max(us);
    }
    let all_ms = t_all.elapsed().as_secs_f64() * 1000.0;
    c.field_off();
    println!("field: off");
    // READ on the air: 4 bytes and 18 back, a parity bit each, SOF/EOF, and the
    // card's frame delay (1236 carrier cycles: 91 µs)
    let frame_us = (4.0 * 9.0 + 2.0) * BIT_US + 1236.0 / 13.56 + (18.0 * 9.0 + 2.0) * BIT_US;
    let nf = n as f64;
    println!(
        "READ x{n} ({ok} answered): {all_ms:.1} ms; each avg {:.2} ms (SPI set-up {:.2}, TRANSMIT to answer {:.2}, read-back {:.2}), max {:.2} ms",
        total as f64 / nf / 1000.0,
        setup as f64 / nf / 1000.0,
        air as f64 / nf / 1000.0,
        fetch as f64 / nf / 1000.0,
        worst as f64 / 1000.0
    );
    println!(
        "READ on the air by ISO14443A: {:.2} ms each, {:.1} ms for all {n}",
        frame_us / 1000.0,
        frame_us * nf / 1000.0
    );
    if ok == n {
        0
    } else {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn air_round_trip_with_parity() {
        // SEL CL1 (93 20): odd parity 1 and 0
        let (air, n) = air_join(&[0x93, 0x20], 16, &[0b01]);
        assert_eq!(n, 18);
        let (d, bits, p) = air_split(&air, n);
        assert_eq!((d, bits, p), (vec![0x93, 0x20], 16, vec![0b01]));
        // a short frame: WUPA, 7 bits, no parity
        let (air, n) = air_join(&[0x52], 7, &[]);
        assert_eq!((air, n), (vec![0x52], 7));
        // a 4-bit ACK comes back as 4 bits, no parity
        assert_eq!(air_split(&[0x0A], 4), (vec![0x0A], 4, vec![]));
    }

    #[test]
    fn parses_polls() {
        let p = parse_poll("poll 7 52  mode=a nrt=0").unwrap();
        assert_eq!(
            (p.nbits, p.data.clone(), p.par.len(), p.mode.as_str()),
            (7, vec![0x52], 0, "a")
        );
        assert_eq!(wait_us(&p, 0), SHORT_NRT_US);
        let p = parse_poll("poll 16 9320 01 mode=a nrt=2000").unwrap();
        assert_eq!((p.par.clone(), p.nrt_us), (vec![0x01], 2000));
        assert_eq!(wait_us(&p, 0), 2500);
        let p = parse_poll("poll 32 30040000 0B mode=a").unwrap();
        assert_eq!(wait_us(&p, 0), DEFAULT_NRT_US);
        assert_eq!(wait_us(&p, 40_000), 40_000);
        let p = parse_poll("poll 32 500057CD 0B mode=a").unwrap(); // HLTA
        assert_eq!(wait_us(&p, 40_000), SHORT_NRT_US);
        // ATS 05 78 80 70 02: TB 0x70 -> FWI 7 (38.7 ms); no TB -> FWI 4 (4.8 ms)
        assert_eq!(ats_fwt_us(&[0x05, 0x78, 0x80, 0x70, 0x02]), 38_665 + 1_000);
        assert_eq!(ats_fwt_us(&[0x02, 0x00]), 4_834 + 1_000);
        assert!(parse_poll("poll 16 93 01 mode=a").is_none());
    }

    #[test]
    fn crc_and_parity() {
        // READ 0: 30 00 02 A8 (a known NTAG frame)
        assert_eq!(crc_a(&[0x30, 0x00]), [0x02, 0xA8]);
        // SEL CL1 93 20: parity 1 then 0
        assert_eq!(odd_parity(&[0x93, 0x20]), vec![0b01]);
    }

    #[test]
    fn parses_listen_and_answers() {
        let l = parse_listen("listen a sense 7 04A1B2C3D4E5800000004400040000").unwrap();
        assert!(!l.sleep && l.id7);
        assert_eq!(
            (l.pt[0], l.pt[10], l.pt[11], l.pt[12]),
            (0x04, 0x44, 0x00, 0x04)
        );
        assert!(
            parse_listen("listen a sleep 4 000000000000000000000000000000")
                .unwrap()
                .sleep
        );
        assert!(parse_listen("listen a sense 7 0000").is_none());
        assert!(parse_listen("listen off").is_none());
        let (d, n, p) = parse_answer("reader answer 80 0004040201001103019E E100").unwrap();
        assert_eq!((d.len(), n, p), (10, 80, vec![0xE1, 0x00]));
        // a 4-bit ACK: no parity at all
        assert_eq!(
            parse_answer("reader answer 4 0A ").unwrap(),
            (vec![0x0A], 4, vec![])
        );
    }
}
