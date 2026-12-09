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
//! While the engine is frozen or the Cap has no power, the field stays off.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::{Duration, Instant};

use crate::cap;
use crate::st25::St25;
use crate::subghz::{engine_state, quitting};

const CHECK_MS: u64 = 250;
/// No answer from a short frame (REQA/WUPA) after this: no card.
const SHORT_NRT_US: u64 = 1_000;
/// ... from any other frame whose timeout the firmware keeps to itself.
const DEFAULT_NRT_US: u64 = 100_000;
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
    for i in 0..full {
        for b in 0..8 {
            put(data[i] >> b & 1 != 0);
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
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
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
    let mut it = line.strip_prefix("poll ")?.split_ascii_whitespace().peekable();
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

/// How long the real chip waits for the card.
pub fn wait_us(p: &Poll) -> u64 {
    if p.nrt_us > 0 {
        (p.nrt_us + 500).min(MAX_NRT_US)
    } else if p.nbits < 8 {
        SHORT_NRT_US
    } else {
        DEFAULT_NRT_US
    }
}

fn write_status(s: &str) {
    if fs::read_to_string("nfc.status").ok().as_deref() != Some(s) {
        let _ = fs::write("nfc.status", s);
    }
}

struct NfcBridge {
    sock: UnixStream,
    chip: Option<St25>,
    next_open: Instant,
    frozen: bool,
    answered: u64,
}

impl NfcBridge {
    fn send(&mut self, line: &str) {
        let _ = self.sock.write_all(line.as_bytes());
    }

    fn chip(&mut self) -> Option<&mut St25> {
        if cap::usb_device_mode() {
            self.chip = None;
            write_status("USB");
            return None;
        }
        if self.chip.is_none() && Instant::now() >= self.next_open {
            cap::ensure_ext5v();
            match St25::open().and_then(|mut c| c.init().map(|_| c)) {
                Ok(c) => {
                    eprintln!("cz-cap: ST25R3916 identity 0x{:02X} on {}", c.identity, crate::st25::ST25_SPI);
                    self.chip = Some(c);
                    write_status("IDLE");
                }
                Err(e) => {
                    eprintln!("cz-cap: ST25R3916: {e}");
                    self.next_open = Instant::now() + RETRY_OPEN;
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
        let Some(chip) = self.chip() else {
            return "silence\n".into();
        };
        if !chip.field() && !chip.field_on() {
            write_status("FIELD?"); // another reader's field, or none came up
            return "silence\n".into();
        }
        let (air, abits) = air_join(&p.data, p.nbits, &p.par);
        match chip.transceive_raw(&air, abits, wait_us(&p)) {
            Some((rx, rbits)) => {
                let (data, dbits, par) = air_split(&rx, rbits);
                self.answered += 1;
                write_status("CARD");
                format!("answer {dbits} {} {}\n", hex(&data), hex(&par))
            }
            None => {
                write_status("FIELD");
                "silence\n".into()
            }
        }
    }

    fn line(&mut self, text: &str) {
        if let Some(p) = parse_poll(text) {
            let reply = self.poll(p);
            self.send(&reply);
        } else if text == "field off" {
            self.field_off();
            if self.chip.is_some() {
                write_status("IDLE");
            }
        }
        // ("field on": the first frame turns it on)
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
            write_status("PAUSED");
        } else if !stopped && self.frozen {
            self.frozen = false;
            write_status(if self.chip.is_some() { "IDLE" } else { "" });
        }
        if self.chip.is_some() && cap::usb_device_mode() {
            eprintln!("cz-cap: the Cap lost power (NFC)");
            self.chip = None;
            write_status("USB");
        }
        true
    }

    fn session(&mut self, engine_pid: i32) -> io::Result<bool> {
        self.send("hello cz-cap st25r3916 1\n");
        let mut inbuf: Vec<u8> = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        let mut next_check = Instant::now();
        while !quitting() {
            let ms = next_check.saturating_duration_since(Instant::now()).as_millis() as i32;
            let mut p = libc::pollfd {
                fd: self.sock.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut p, 1, ms.max(1)) };
            if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(io::Error::last_os_error());
            }
            if p.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                let n = self.sock.read(&mut chunk)?;
                if n == 0 {
                    return Ok(true);
                }
                inbuf.extend_from_slice(&chunk[..n]);
                while let Some(i) = inbuf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = inbuf.drain(..=i).collect();
                    let text = String::from_utf8_lossy(&line);
                    self.line(text.trim_end());
                }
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
    while !quitting() {
        if engine_state(engine_pid).is_none_or(|s| s == 'Z') {
            break;
        }
        let Ok(sock) = UnixStream::connect("nfc.sock") else {
            thread::sleep(Duration::from_millis(250));
            continue;
        };
        let _ = sock.set_write_timeout(Some(Duration::from_millis(250)));
        let mut b = NfcBridge {
            sock,
            chip: chip.take(),
            next_open: Instant::now(),
            frozen: false,
            answered: 0,
        };
        let again = match b.session(engine_pid) {
            Ok(again) => again,
            Err(e) => {
                eprintln!("cz-cap: NFC link error: {e}");
                true
            }
        };
        b.field_off();
        chip = b.chip.take();
        if !again {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    drop(chip); // (field off, oscillator stopped)
    let _ = fs::remove_file("nfc.status");
}

/// `panel --cap-nfc-probe`: bring the ST25R3916 up, field on, WUPA and the
/// first cascade level through the same raw path the bridge uses, field off.
pub fn probe() -> i32 {
    cap::ensure_ext5v();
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
    let tx = |c: &mut St25, data: &[u8], nbits: usize, par: &[u8], what: &str| {
        let (air, n) = air_join(data, nbits, par);
        let t0 = Instant::now();
        let r = c.transceive_raw(&air, n, if nbits < 8 { SHORT_NRT_US } else { 5_000 });
        let us = t0.elapsed().as_micros();
        match r {
            Some((rx, rbits)) => {
                let (d, dbits, p) = air_split(&rx, rbits);
                println!("{what}: answer {dbits} bits {} parity {} ({us} us)", hex(&d), hex(&p));
                Some(d)
            }
            None => {
                println!("{what}: silence ({us} us)");
                None
            }
        }
    };
    let mut ok = 0;
    for _ in 0..3 {
        if tx(&mut c, &[0x52], 7, &[], "WUPA").is_some() {
            ok += 1;
            // SEL CL1, NVB 0x20: odd parity of 0x93 is 1, of 0x20 is 0
            tx(&mut c, &[0x93, 0x20], 16, &[0b01], "SEL CL1 anticollision");
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    c.field_off();
    println!("field: off");
    if ok > 0 { 0 } else { 2 }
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
        assert_eq!((p.nbits, p.data.clone(), p.par.len(), p.mode.as_str()), (7, vec![0x52], 0, "a"));
        assert_eq!(wait_us(&p), SHORT_NRT_US);
        let p = parse_poll("poll 16 9320 01 mode=a nrt=2000").unwrap();
        assert_eq!((p.par.clone(), p.nrt_us), (vec![0x01], 2000));
        assert_eq!(wait_us(&p), 2500);
        let p = parse_poll("poll 32 30040000 0B mode=a").unwrap();
        assert_eq!(wait_us(&p), DEFAULT_NRT_US);
        assert!(parse_poll("poll 16 93 01 mode=a").is_none());
    }
}
