//! The scan of an I2C bus: it asks the addresses that `i2cdetect -y <bus>` asks, in the same
//! way. Also the parser of the `i2cdetect` output that the tests use, the onboard and external
//! parts, and the address matrix.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use cz_cap::io::SmbusDev;
use cz_cap::BusFault;
use cz_hub::{Kind, Target};
use cz_kit::Tone;
use serde::{Deserialize, Serialize};

pub const MIN_PROBE_ADDR: u8 = 0x03;
pub const MAX_PROBE_ADDR: u8 = 0x77;
/// The addresses below are reserved, and `i2cdetect` leaves them out too.
const FIRST_SCAN_ADDR: u8 = 0x08;
/// The bus of the keyboard, the rails, the 14-pin header, and the Grove port of a Cap.
pub(crate) const KEYBOARD_BUS: u32 = 1;
/// A blocked bus costs a second for each address.
const MAX_TIMEOUTS: u8 = 3;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum I2cCell {
    OutOfRange,
    Empty,
    Ack(u8),
    Claimed,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResponderClass {
    Ext,
    Sys,
}

impl ResponderClass {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Ext => "[EXT]",
            Self::Sys => "[SYS]",
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            Self::Ext => Tone::Ok,
            Self::Sys => Tone::Dim,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct I2cResponder {
    pub bus: u32,
    pub addr: u8,
    pub claimed: bool,
    pub class: ResponderClass,
    pub hint: String,
}

impl I2cResponder {
    pub fn addr_hex(&self) -> String {
        format!("0x{:02x}", self.addr)
    }

    pub fn mode_label(&self) -> &'static str {
        if self.claimed {
            "UU"
        } else {
            "ACK"
        }
    }

    pub fn hub_value(&self) -> String {
        format!("i2c-{}:0x{:02x}", self.bus, self.addr)
    }

    pub fn hub_target(&self) -> Option<Target> {
        (self.class == ResponderClass::Ext)
            .then(|| Target::new(Kind::Serial, self.hub_value(), crate::APP, &self.hint))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct I2cScanResult {
    pub bus: u32,
    pub cells: Vec<I2cCell>,
    pub responders: Vec<I2cResponder>,
}

impl I2cScanResult {
    pub fn ext_count(&self) -> usize {
        self.responders
            .iter()
            .filter(|r| r.class == ResponderClass::Ext)
            .count()
    }

    pub fn sys_count(&self) -> usize {
        self.responders
            .iter()
            .filter(|r| r.class == ResponderClass::Sys)
            .count()
    }

    pub fn matrix_rows(&self) -> Vec<(String, String, Tone)> {
        let mut rows = Vec::with_capacity(8);
        for row_idx in 0..8u8 {
            let base = row_idx * 16;
            let key = format!("{base:02x}:");
            let mut cols = Vec::with_capacity(16);
            let mut has_ext = false;
            let mut has_sys = false;
            for col in 0..16u8 {
                let addr = usize::from(base + col);
                let cell = self.cells.get(addr).copied().unwrap_or(I2cCell::OutOfRange);
                let tok = match cell {
                    I2cCell::OutOfRange => "..".to_string(),
                    I2cCell::Empty => "--".to_string(),
                    I2cCell::Claimed => {
                        has_sys = true;
                        "UU".to_string()
                    }
                    I2cCell::Ack(v) => {
                        let (cls, _) = classify_i2c_address(self.bus, v, false);
                        if cls == ResponderClass::Ext {
                            has_ext = true;
                        } else {
                            has_sys = true;
                        }
                        format!("{v:02x}")
                    }
                };
                cols.push(tok);
            }
            let tone = if has_ext {
                Tone::Ok
            } else if has_sys {
                Tone::Fg
            } else {
                Tone::Dim
            };
            rows.push((key, cols.join(" "), tone));
        }
        rows
    }
}

/// Onboard or external, and a guess at the part.
pub fn classify_i2c_address(bus: u32, addr: u8, claimed: bool) -> (ResponderClass, &'static str) {
    if bus == 1 {
        match addr {
            0x10 => return (ResponderClass::Sys, "ES8389 Audio"),
            0x13 => return (ResponderClass::Sys, "BMM150 Mag"),
            0x32 => return (ResponderClass::Sys, "RX8130CE RTC"),
            0x34 => return (ResponderClass::Sys, "TCA8418 Keypad"),
            0x4f => return (ResponderClass::Sys, "M5IOE1 Power/Mux"),
            0x55 => return (ResponderClass::Sys, "BQ27220 Battery"),
            0x69 => return (ResponderClass::Sys, "BMI270 IMU"),
            0x68 if claimed => return (ResponderClass::Sys, "BMI270 IMU"),
            _ => {}
        }
    }
    if claimed {
        return (ResponderClass::Sys, "Kernel Driver");
    }
    let hint = match addr {
        0x1e => "Mag Sensor",
        0x20..=0x27 => "GPIO Exp",
        0x29 => "ToF/Light",
        0x38 | 0x39 => "Env/Touch",
        0x3c | 0x3d => "OLED",
        0x40 | 0x41 => "INA Power",
        0x42 => "GNSS I2C",
        0x43 => "PI4IOE Cap",
        0x44 | 0x45 => "Temp/Hum",
        0x48..=0x4b => "ADC/Temp",
        0x50..=0x57 => "EEPROM",
        0x60 => "Crypto/Clk",
        0x68 => "RTC/IMU",
        0x69 => "IMU",
        0x70 => "I2C Mux",
        0x76 | 0x77 => "Env",
        _ => "Ext Device",
    };
    (ResponderClass::Ext, hint)
}

fn parse_cell_token(tok: &str, addr: u8) -> Option<I2cCell> {
    if !(MIN_PROBE_ADDR..=MAX_PROBE_ADDR).contains(&addr) {
        return Some(I2cCell::OutOfRange);
    }
    let t = tok.trim();
    if t.is_empty() || t == "--" {
        return Some(I2cCell::Empty);
    }
    if t.eq_ignore_ascii_case("UU") {
        return Some(I2cCell::Claimed);
    }
    if t.len() == 2 {
        if let Ok(val) = u8::from_str_radix(t, 16) {
            if val == addr {
                return Some(I2cCell::Ack(val));
            }
        }
    }
    None
}

fn parse_row_fixed(base: u8, after_colon: &str) -> Option<[I2cCell; 16]> {
    let body = after_colon.strip_prefix(' ').unwrap_or(after_colon);
    if body.len() < 24 {
        return None;
    }
    let mut row = [I2cCell::Empty; 16];
    for (col, slot) in row.iter_mut().enumerate() {
        let start = col * 3;
        let addr = base + col as u8;
        if !(MIN_PROBE_ADDR..=MAX_PROBE_ADDR).contains(&addr) {
            *slot = I2cCell::OutOfRange;
            continue;
        }
        if start >= body.len() {
            return None;
        }
        let end = (start + 3).min(body.len());
        let slice = &body[start..end];
        *slot = parse_cell_token(slice, addr)?;
    }
    Some(row)
}

fn parse_row_tokens(base: u8, after_colon: &str) -> Option<[I2cCell; 16]> {
    let toks: Vec<&str> = after_colon.split_whitespace().collect();
    let mut row = [I2cCell::Empty; 16];
    for (col, slot) in row.iter_mut().enumerate() {
        let addr = base + col as u8;
        if !(MIN_PROBE_ADDR..=MAX_PROBE_ADDR).contains(&addr) {
            *slot = I2cCell::OutOfRange;
        }
    }
    let start_col = match (base, toks.len()) {
        (_, 16) => 0usize,
        (0x00, 13) => 3usize,
        (0x70, 8) => 0usize,
        _ => return None,
    };
    for (idx, tok) in toks.iter().enumerate() {
        let col = start_col + idx;
        if col >= 16 {
            return None;
        }
        let addr = base + col as u8;
        if !(MIN_PROBE_ADDR..=MAX_PROBE_ADDR).contains(&addr) {
            continue;
        }
        row[col] = parse_cell_token(tok, addr)?;
    }
    Some(row)
}

fn empty_cells() -> Vec<I2cCell> {
    (0..128u8)
        .map(|addr| match addr {
            MIN_PROBE_ADDR..=MAX_PROBE_ADDR => I2cCell::Empty,
            _ => I2cCell::OutOfRange,
        })
        .collect()
}

pub(crate) fn fault_text(bus: u32, fault: BusFault) -> String {
    match fault {
        BusFault::SdaStuckLow => format!("i2c-{bus} SDA held low"),
        BusFault::SclStuckOrTimeout if bus == KEYBOARD_BUS => {
            format!("i2c-{bus} SCL stuck / timeout (check Cap & Grove)")
        }
        BusFault::SclStuckOrTimeout => format!("i2c-{bus} SCL stuck / timeout"),
    }
}

fn ask(dev: &SmbusDev, quick: bool, addr: u8) -> io::Result<I2cCell> {
    match dev.select(u16::from(addr)) {
        Err(e) if e.raw_os_error() == Some(libc::EBUSY) => return Ok(I2cCell::Claimed),
        other => other?,
    }
    // An empty write can change an EEPROM, and an empty read can block some other chips.
    let answer = match addr {
        0x30..=0x37 | 0x50..=0x5f => dev.read_byte().map(drop),
        _ if quick => dev.write_quick(),
        _ => dev.read_byte().map(drop),
    };
    match answer {
        Ok(()) => Ok(I2cCell::Ack(addr)),
        Err(e) if e.raw_os_error() == Some(libc::ETIMEDOUT) => Err(e),
        Err(_) => Ok(I2cCell::Empty),
    }
}

/// Scans a bus. `None` when `stop` ended it.
pub fn scan(bus: u32, stop: &AtomicBool) -> Option<Result<I2cScanResult, String>> {
    let dev = match SmbusDev::open(&format!("/dev/i2c-{bus}")) {
        Ok(dev) => dev,
        Err(e) => return Some(Err(format!("/dev/i2c-{bus}: {e}"))),
    };
    let quick = dev.has_quick();
    sweep(bus, stop, cz_cap::check_bus, |addr| ask(&dev, quick, addr))
}

fn sweep(
    bus: u32,
    stop: &AtomicBool,
    check: impl Fn() -> Result<(), BusFault>,
    mut ask: impl FnMut(u8) -> io::Result<I2cCell>,
) -> Option<Result<I2cScanResult, String>> {
    let failed = |fault| Some(Err(fault_text(bus, fault)));
    let anchor = || if bus == KEYBOARD_BUS { check() } else { Ok(()) };
    if let Err(fault) = anchor() {
        return failed(fault);
    }
    let mut cells = empty_cells();
    let mut timeouts = 0;
    for addr in FIRST_SCAN_ADDR..=MAX_PROBE_ADDR {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        match ask(addr) {
            Ok(cell) => {
                timeouts = 0;
                cells[usize::from(addr)] = cell;
            }
            Err(_) => {
                timeouts += 1;
                if timeouts == MAX_TIMEOUTS {
                    return failed(BusFault::SclStuckOrTimeout);
                }
            }
        }
    }
    // With SDA held low every address seems to answer.
    match anchor() {
        Err(fault) => failed(fault),
        Ok(()) => Some(Ok(result_of(bus, cells))),
    }
}

pub fn parse_i2cdetect(bus: u32, stdout: &str) -> Result<I2cScanResult, String> {
    let mut cells = empty_cells();

    let mut rows_seen = 0u8;
    for line in stdout.lines() {
        let Some((prefix, rest)) = line.split_once(':') else {
            continue;
        };
        let p = prefix.trim();
        if p.len() != 2 || !p.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let Ok(base) = u8::from_str_radix(p, 16) else {
            continue;
        };
        if base > 0x70 || (base & 0x0f) != 0 {
            continue;
        }
        let parsed = parse_row_fixed(base, rest).or_else(|| parse_row_tokens(base, rest));
        let Some(row) = parsed else { continue };
        for (col, cell) in row.into_iter().enumerate() {
            let addr = base + col as u8;
            if (MIN_PROBE_ADDR..=MAX_PROBE_ADDR).contains(&addr) {
                cells[usize::from(addr)] = cell;
            }
        }
        rows_seen += 1;
    }

    if rows_seen == 0 {
        return Err("invalid i2cdetect output".into());
    }
    Ok(result_of(bus, cells))
}

fn result_of(bus: u32, cells: Vec<I2cCell>) -> I2cScanResult {
    let mut responders = Vec::new();
    for addr in MIN_PROBE_ADDR..=MAX_PROBE_ADDR {
        let cell = cells[usize::from(addr)];
        let (claimed, present) = match cell {
            I2cCell::Ack(_) => (false, true),
            I2cCell::Claimed => (true, true),
            I2cCell::Empty | I2cCell::OutOfRange => (false, false),
        };
        if !present {
            continue;
        }
        let (class, hint) = classify_i2c_address(bus, addr, claimed);
        responders.push(I2cResponder {
            bus,
            addr,
            claimed,
            class,
            hint: hint.into(),
        });
    }

    // External parts first, so they show without scrolling.
    responders.sort_by_key(|r| (u8::from(r.class == ResponderClass::Sys), r.addr));
    I2cScanResult {
        bus,
        cells,
        responders,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fixture_table_and_classifies_sys_vs_ext() {
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/probe/i2cdetect_1.txt"
        ))
        .unwrap();
        let res = parse_i2cdetect(1, &raw).unwrap();
        assert_eq!(res.cells[0x00], I2cCell::OutOfRange);
        assert_eq!(res.cells[0x02], I2cCell::OutOfRange);
        assert_eq!(res.cells[0x03], I2cCell::Empty);
        assert_eq!(res.cells[0x77], I2cCell::Empty);
        assert_eq!(res.cells[0x78], I2cCell::OutOfRange);
        assert_eq!(res.cells[0x3c], I2cCell::Ack(0x3c));
        assert_eq!(res.cells[0x55], I2cCell::Claimed);

        assert_eq!(res.ext_count(), 5);
        assert_eq!(res.sys_count(), 7);

        let exts: Vec<(String, &str)> = res
            .responders
            .iter()
            .filter(|r| r.class == ResponderClass::Ext)
            .map(|r| (r.addr_hex(), r.hint.as_str()))
            .collect();
        assert_eq!(
            exts,
            vec![
                ("0x3c".into(), "OLED"),
                ("0x48".into(), "ADC/Temp"),
                ("0x50".into(), "EEPROM"),
                ("0x68".into(), "RTC/IMU"),
                ("0x76".into(), "Env"),
            ]
        );

        let target = res.responders[0].hub_target().unwrap();
        assert_eq!(target.kind, Kind::Serial);
        assert_eq!(target.value, "i2c-1:0x3c");
        assert_eq!(target.source, crate::APP);

        let sys_0x55 = res.responders.iter().find(|r| r.addr == 0x55).unwrap();
        assert_eq!(sys_0x55.class, ResponderClass::Sys);
        assert!(sys_0x55.claimed);
        assert!(sys_0x55.hub_target().is_none());
    }

    fn timeout() -> io::Error {
        io::Error::from_raw_os_error(libc::ETIMEDOUT)
    }

    #[test]
    fn a_blocked_keyboard_bus_ends_the_scan_at_once() {
        let go = AtomicBool::new(false);
        for (fault, text) in [
            (BusFault::SdaStuckLow, "i2c-1 SDA held low"),
            (
                BusFault::SclStuckOrTimeout,
                "i2c-1 SCL stuck / timeout (check Cap & Grove)",
            ),
        ] {
            let got = sweep(1, &go, || Err(fault), |_| panic!("no address is asked"));
            assert_eq!(got, Some(Err(text.into())));
        }
        // Another bus has no keyboard to ask.
        assert!(
            sweep(2, &go, || panic!("not checked"), |_| Ok(I2cCell::Empty))
                .unwrap()
                .is_ok()
        );
    }

    #[test]
    fn three_timeouts_in_a_row_end_the_scan() {
        let go = AtomicBool::new(false);
        let mut asked = Vec::new();
        let got = sweep(
            1,
            &go,
            || Ok(()),
            |addr| {
                asked.push(addr);
                if addr < 0x10 {
                    Ok(I2cCell::Empty)
                } else {
                    Err(timeout())
                }
            },
        );
        assert_eq!(
            got,
            Some(Err("i2c-1 SCL stuck / timeout (check Cap & Grove)".into()))
        );
        assert_eq!(asked.last(), Some(&0x12));

        // Single timeouts are no fault of the bus.
        let got = sweep(
            2,
            &go,
            || Ok(()),
            |addr| match addr {
                0x3c => Ok(I2cCell::Ack(addr)),
                _ if addr % 3 == 0 => Ok(I2cCell::Empty),
                _ => Err(timeout()),
            },
        );
        let found = got.unwrap().unwrap().responders;
        assert_eq!(found.iter().map(|r| r.addr).collect::<Vec<_>>(), [0x3c]);
    }

    #[test]
    fn a_bus_that_stops_during_the_scan_gives_no_result() {
        let go = AtomicBool::new(false);
        let checks = std::cell::Cell::new(0);
        let check = || {
            checks.set(checks.get() + 1);
            if checks.get() == 1 {
                Ok(())
            } else {
                Err(BusFault::SdaStuckLow)
            }
        };
        let got = sweep(1, &go, check, |addr| Ok(I2cCell::Ack(addr)));
        assert_eq!(got, Some(Err("i2c-1 SDA held low".into())));
    }

    #[test]
    fn a_stopped_scan_has_no_result() {
        let stop = AtomicBool::new(false);
        let mut asked = 0;
        let got = sweep(
            1,
            &stop,
            || Ok(()),
            |_| {
                asked += 1;
                stop.store(true, Ordering::Release);
                Ok(I2cCell::Empty)
            },
        );
        assert_eq!((got, asked), (None, 1));
    }

    #[test]
    fn parses_edge_addresses_0x03_and_0x77_and_bus2_override() {
        let trimmed = "\
00: 03 -- -- -- -- -- -- -- -- -- -- -- --
10: -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- --
20: -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- --
30: -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- --
40: -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- --
50: -- -- -- -- -- 55 -- -- -- -- -- -- -- -- -- --
60: -- -- -- -- -- -- -- -- UU -- -- -- -- -- -- --
70: -- -- -- -- -- -- -- 77
";
        let res1 = parse_i2cdetect(1, trimmed).unwrap();
        assert_eq!(res1.cells[0x03], I2cCell::Ack(0x03));
        assert_eq!(res1.cells[0x77], I2cCell::Ack(0x77));
        assert_eq!(
            res1.responders
                .iter()
                .find(|r| r.addr == 0x55)
                .unwrap()
                .class,
            ResponderClass::Sys
        );
        assert_eq!(
            res1.responders
                .iter()
                .find(|r| r.addr == 0x68)
                .unwrap()
                .class,
            ResponderClass::Sys
        );

        let res2 = parse_i2cdetect(2, trimmed).unwrap();
        let r55 = res2.responders.iter().find(|r| r.addr == 0x55).unwrap();
        assert_eq!(r55.class, ResponderClass::Ext);
        assert_eq!(r55.hint, "EEPROM");
        assert_eq!(r55.hub_target().unwrap().value, "i2c-2:0x55");

        assert!(parse_i2cdetect(1, "not a table\n").is_err());
    }

    #[test]
    fn matrix_rows_fit_inside_320px_detail_body() {
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/probe/i2cdetect_1.txt"
        ))
        .unwrap();
        let res = parse_i2cdetect(1, &raw).unwrap();
        let rows = res.matrix_rows();
        assert_eq!(rows.len(), 8);
        for (key, val, _) in rows {
            assert_eq!(key.len(), 3);
            assert!(
                cz_kit::row_px(&val) <= 282,
                "matrix row {key} too wide: {val} ({}px)",
                cz_kit::row_px(&val)
            );
        }
    }
}
