//! Sends captured frames and pulses again. The crystal of the chip clocks the bits out of its
//! TX FIFO, so their timing does not depend on this process, only that the FIFO never runs dry.

use std::fmt;

use cz_cap::{antenna_path, in_cc1101_band, TxInterlock};

use crate::bands::{format_mhz, FifoPacket};
use crate::cc1101::{
    PKTCTRL0_FIXED, PKTCTRL0_INFINITE, REG_PKTCTRL0, REG_PKTLEN, SCAL, SFTX, SIDLE, STX,
};
use crate::ook::{OokBurst, PulsePair};

/// The length of one bit with the data rate of [`crate::FifoPreset::ook_tx_registers`].
pub const BIT_US: u64 = 25;
pub const MAX_REPLAY_DURATION_MS: u64 = 1_500;
/// What is left of the silence after the last mark.
const MAX_LAST_GAP_US: u64 = 2_000;
/// The longest payload that the receiver takes too: the FIFO also holds its length and status.
pub const MAX_FRAME_LEN: usize = 61;
const FIFO_LEN: usize = 64;
/// Smaller refills only cost bus time.
const MIN_REFILL: usize = 12;
/// How long the chip can need for its calibration and for the last bytes.
const END_MS: u64 = 250;

#[derive(Clone, Debug, PartialEq)]
pub enum Capture {
    Frame(FifoPacket),
    Burst(Box<OokBurst>),
}

impl Capture {
    pub fn freq_hz(&self) -> u32 {
        match self {
            Self::Frame(p) => p.freq_hz,
            Self::Burst(b) => b.freq_hz,
        }
    }

    /// The antenna that the frequency needs, by the name that [`TxInterlock`] knows.
    pub fn antenna(&self) -> &'static str {
        antenna_path(self.freq_hz()).band.antenna_label()
    }

    /// Why it cannot be sent, in a few words.
    pub fn sendable(&self) -> Result<(), &'static str> {
        if !in_cc1101_band(self.freq_hz()) {
            return Err("Outside the CC1101 bands");
        }
        match self {
            Self::Frame(p) if p.preset.is_ook() => Err("Not an FSK frame"),
            Self::Frame(p) if p.payload.is_empty() => Err("The frame is empty"),
            Self::Frame(p) if p.payload.len() > MAX_FRAME_LEN => Err("The frame is too long"),
            Self::Burst(b) if b.pulses.iter().all(|p| p.mark_us == 0) => Err("No pulses to send"),
            _ => Ok(()),
        }
    }

    pub fn summary(&self) -> String {
        let what = match self {
            Self::Frame(p) => format!("{} bytes", p.payload.len()),
            Self::Burst(b) => format!("{} pulses", b.pulses.len()),
        };
        format!("{what} at {} MHz", format_mhz(self.freq_hz()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TxError {
    Blocked(String),
    Radio(String),
    Passive,
    Stopped,
    RanDry,
    NoEnd,
}

impl TxError {
    pub fn toast(&self) -> &'static str {
        match self {
            Self::Blocked(_) => "TX blocked",
            Self::Radio(_) => "Radio unavailable",
            Self::Passive => "Stopped by Passive",
            Self::Stopped => "TX stopped",
            Self::RanDry => "TX cut short",
            Self::NoEnd => "TX did not end",
        }
    }
}

impl fmt::Display for TxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blocked(why) | Self::Radio(why) => f.write_str(why),
            Self::Passive => f.write_str("TX stopped: Passive is on"),
            Self::Stopped => f.write_str("TX stopped: another view needs the radio"),
            Self::RanDry => f.write_str("TX cut short: the display kept the SPI bus too long"),
            Self::NoEnd => f.write_str("TX did not end: the CC1101 does not answer"),
        }
    }
}

/// The checks before every transmission, by the frequency that is really sent.
pub fn check_tx(
    freq_hz: u32,
    interlock: &TxInterlock,
    passive: bool,
    uart_active: bool,
) -> Result<(), TxError> {
    let blocked = |why: String| Err(TxError::Blocked(why));
    if !in_cc1101_band(freq_hz) {
        return blocked(format!(
            "TX blocked: {} MHz is outside the CC1101 bands",
            format_mhz(freq_hz)
        ));
    }
    if let Err(e) = interlock.check_tx(antenna_path(freq_hz).band.antenna_label(), passive) {
        return blocked(e.to_string());
    }
    if uart_active {
        return blocked("TX blocked: disable 14P Cap UART (GPIO14 RF_SW0 conflict)".into());
    }
    Ok(())
}

/// Pulses as bits of [`BIT_US`], the first one in the highest bit. A `1` is the carrier.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OokBits {
    pub bytes: Vec<u8>,
    /// The capture is longer than [`MAX_REPLAY_DURATION_MS`], and its end is not in here.
    pub cut: bool,
    len: usize,
}

impl OokBits {
    /// Every edge goes to the nearest bit of its own time, so that rounding does not add up.
    pub fn new(pulses: &[PulsePair]) -> Self {
        const END_US: u64 = MAX_REPLAY_DURATION_MS * 1_000;
        let mut bits = Self::default();
        let mut now_us = 0u64;
        for (i, p) in pulses.iter().enumerate() {
            let mark_end = now_us + u64::from(p.mark_us);
            if mark_end > END_US {
                bits.cut = true;
                break;
            }
            let last = i + 1 == pulses.len();
            let mut gap_us = u64::from(p.gap_us);
            if last || mark_end + gap_us > END_US {
                bits.cut = !last;
                gap_us = gap_us.min(MAX_LAST_GAP_US).min(END_US - mark_end);
            }
            bits.fill_to(mark_end, true);
            now_us = mark_end + gap_us;
            bits.fill_to(now_us, false);
            if bits.cut {
                break;
            }
        }
        // PKTLEN is the length modulo 256, and the chip does not accept a 0 there.
        if bits.bytes.len() > 255 && bits.bytes.len().is_multiple_of(256) {
            bits.bytes.push(0);
        }
        bits
    }

    fn fill_to(&mut self, us: u64, carrier: bool) {
        let end = ((us + BIT_US / 2) / BIT_US) as usize;
        while self.len < end {
            if self.len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if let (true, Some(byte)) = (carrier, self.bytes.last_mut()) {
                *byte |= 0x80 >> (self.len % 8);
            }
            self.len += 1;
        }
    }
}

pub(crate) trait TxFifo {
    fn write_reg(&mut self, addr: u8, val: u8);
    fn strobe(&mut self, cmd: u8);
    fn load(&mut self, data: &[u8]);
    /// TXBYTES: how many bytes wait, and bit 7 after the FIFO ran dry.
    fn waiting(&mut self) -> u8;
    fn is_idle(&mut self) -> bool;
    /// Why the transmission has to end now.
    fn interrupted(&mut self) -> Option<TxError>;
    /// Waits for 1 ms.
    fn pause(&mut self);
}

/// Sends a frame that starts with its length, in the variable length mode.
pub(crate) fn send_frame(chip: &mut impl TxFifo, payload: &[u8]) -> Result<(), TxError> {
    let mut frame = Vec::with_capacity(payload.len() + 1);
    frame.push(payload.len() as u8);
    frame.extend_from_slice(payload);
    send(chip, &frame, false, END_MS)
}

/// Sends plain bytes of any length. Above 255 the chip starts without an end, and it gets the
/// end when fewer than 256 bytes are left (datasheet, 15.2.2).
pub(crate) fn send_bits(chip: &mut impl TxFifo, bytes: &[u8]) -> Result<(), TxError> {
    if bytes.is_empty() {
        return Err(TxError::Blocked("TX blocked: no pulse ends in the first 1.5 s".into()));
    }
    let endless = bytes.len() > 255;
    chip.write_reg(REG_PKTLEN, (bytes.len() % 256) as u8);
    chip.write_reg(REG_PKTCTRL0, if endless { PKTCTRL0_INFINITE } else { PKTCTRL0_FIXED });
    let air_ms = bytes.len() as u64 * 8 * BIT_US / 1_000;
    send(chip, bytes, endless, air_ms + END_MS)
}

fn send(
    chip: &mut impl TxFifo,
    data: &[u8],
    endless: bool,
    limit_ms: u64,
) -> Result<(), TxError> {
    let sent = stream(chip, data, endless, limit_ms);
    if sent.is_err() {
        chip.strobe(SIDLE);
        settle(chip);
        chip.strobe(SFTX);
    }
    sent
}

fn settle(chip: &mut impl TxFifo) {
    for _ in 0..5 {
        if chip.is_idle() {
            break;
        }
        chip.pause();
    }
}

fn stream(
    chip: &mut impl TxFifo,
    data: &[u8],
    mut endless: bool,
    limit_ms: u64,
) -> Result<(), TxError> {
    chip.strobe(SFTX);
    let (first, mut rest) = data.split_at(data.len().min(FIFO_LEN));
    chip.load(first);
    chip.strobe(SCAL);
    settle(chip);
    if let Some(why) = chip.interrupted() {
        return Err(why);
    }
    chip.strobe(STX);
    for _ in 0..limit_ms {
        if let Some(why) = chip.interrupted() {
            return Err(why);
        }
        let waiting = chip.waiting();
        if waiting & 0x80 != 0 {
            return Err(TxError::RanDry);
        }
        let mut in_fifo = usize::from(waiting).min(FIFO_LEN);
        let refill = rest.len().min(FIFO_LEN - in_fifo);
        if refill >= MIN_REFILL || (refill > 0 && refill == rest.len()) {
            let (now, later) = rest.split_at(refill);
            chip.load(now);
            rest = later;
            in_fifo += refill;
        }
        if endless && rest.len() + in_fifo < 256 {
            chip.write_reg(REG_PKTCTRL0, PKTCTRL0_FIXED);
            endless = false;
        }
        if rest.is_empty() && in_fifo == 0 && chip.is_idle() {
            return Ok(());
        }
        chip.pause();
    }
    Err(TxError::NoEnd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ook::{demo_ook_bursts, synth_pwm24_pulses};
    use crate::{mock_packets, BandPreset, FifoPreset};

    fn pairs(us: &[(u32, u32)]) -> Vec<PulsePair> {
        us.iter().map(|&(mark_us, gap_us)| PulsePair { mark_us, gap_us }).collect()
    }

    /// The lengths of the runs in `bits`, in bits: carrier, silence, carrier...
    fn runs(bits: &OokBits) -> Vec<usize> {
        let all: Vec<bool> =
            bits.bytes.iter().flat_map(|b| (0..8).map(move |i| b << i & 0x80 != 0)).collect();
        all.chunk_by(|a, b| a == b).map(<[bool]>::len).collect()
    }

    #[test]
    fn pulses_become_bits_and_rounding_does_not_add_up() {
        let bits = OokBits::new(&pairs(&[(100, 50), (25, 75), (50, 0)]));
        assert_eq!(bits.bytes, [0b1111_0010, 0b0011_0000]);
        assert!(!bits.cut);

        // 365 and 1093 us are 14.6 and 43.72 bits. Each edge stays within half a bit of its time.
        let pulses = pairs(&[(365, 1_093); 200]);
        let (mut at, mut us) = (0usize, 0u64);
        for (i, run) in runs(&OokBits::new(&pulses)).iter().take(398).enumerate() {
            at += run;
            us += if i % 2 == 0 { 365 } else { 1_093 };
            assert!((at as u64 * BIT_US).abs_diff(us) <= BIT_US / 2, "edge {i}");
        }

        // The silence at the end only has to turn the carrier off.
        let bits = OokBits::new(&pairs(&[(400, 9_999_999)]));
        assert_eq!((bits.bytes.len(), bits.cut), (12, false));
        assert!(OokBits::new(&[]).bytes.is_empty());
    }

    #[test]
    fn a_long_capture_ends_at_the_limit() {
        let long = OokBits::new(&pairs(&[(500, 500); 1_501]));
        assert_eq!((long.bytes.len(), long.cut), (7_500, true));
        assert_eq!(runs(&long).len(), 3_000);
        let exact = OokBits::new(&pairs(&[(500, 500); 1_500]));
        assert_eq!((exact.bytes.len(), exact.cut), (7_500, false));

        // A break that reaches over the limit is cut like the last one.
        let paused = OokBits::new(&pairs(&[(500, 500), (500, 3_000_000), (500, 500)]));
        assert_eq!((runs(&paused), paused.cut), (vec![20, 20, 20, 84], true));
        assert!(OokBits::new(&pairs(&[(u32::MAX, u32::MAX)])).bytes.is_empty());
    }

    #[test]
    fn the_length_register_is_never_zero() {
        for bytes in 250..=1_030u32 {
            let mut us = pairs(&[(100, 100)]).repeat(bytes as usize);
            us.last_mut().unwrap().gap_us = 100;
            let bits = OokBits::new(&us);
            let want = bytes as usize + usize::from(bytes > 255 && bytes % 256 == 0);
            assert_eq!(bits.bytes.len(), want);
            assert_ne!(bits.bytes.len() % 256, 0);
            if want != bytes as usize {
                assert_eq!(bits.bytes.last(), Some(&0), "silence");
            }
        }
    }

    #[derive(Default)]
    struct SimChip {
        fifo: Vec<u8>,
        air: Vec<u8>,
        pktlen: u8,
        pktctrl0: u8,
        frame_len: Option<usize>,
        sending: bool,
        dry: bool,
        ops: Vec<u8>,
        /// The display keeps the bus for `.1` ms at the time `.0`.
        stall: Option<(u32, u32)>,
        passive_at: Option<u32>,
        silent: bool,
        ms: u32,
    }

    impl SimChip {
        fn byte_out(&mut self) {
            if !self.sending {
                return;
            }
            if self.fifo.is_empty() {
                (self.sending, self.dry) = (false, true);
                return;
            }
            self.air.push(self.fifo.remove(0));
            let end = match self.frame_len {
                Some(len) => self.air.len() == len + 1,
                None => {
                    self.pktctrl0 == PKTCTRL0_FIXED && self.air.len() % 256 == self.pktlen as usize
                }
            };
            self.sending = !end;
        }
    }

    impl TxFifo for SimChip {
        fn write_reg(&mut self, addr: u8, val: u8) {
            match addr {
                REG_PKTLEN => self.pktlen = val,
                REG_PKTCTRL0 => self.pktctrl0 = val,
                _ => panic!("register {addr:#04x}"),
            }
        }

        fn strobe(&mut self, cmd: u8) {
            self.ops.push(cmd);
            match cmd {
                STX if !self.silent => self.sending = true,
                SIDLE => self.sending = false,
                SFTX => {
                    self.fifo.clear();
                    self.dry = false;
                }
                _ => {}
            }
        }

        fn load(&mut self, data: &[u8]) {
            self.fifo.extend_from_slice(data);
            assert!(self.fifo.len() <= FIFO_LEN, "the FIFO is too full");
        }

        fn waiting(&mut self) -> u8 {
            self.fifo.len() as u8 | if self.dry { 0x80 } else { 0 }
        }

        fn is_idle(&mut self) -> bool {
            !self.sending && !self.dry
        }

        fn interrupted(&mut self) -> Option<TxError> {
            self.passive_at.is_some_and(|at| self.ms >= at).then_some(TxError::Passive)
        }

        fn pause(&mut self) {
            let stall = self.stall.take_if(|(at, _)| self.ms >= *at).map_or(0, |(_, ms)| ms);
            for _ in 0..=stall {
                self.ms += 1;
                (0..5).for_each(|_| self.byte_out());
            }
        }
    }

    #[test]
    fn the_fifo_gets_all_bytes_and_the_chip_ends_by_itself() {
        for len in [1, 63, 64, 65, 255, 257, 300, 383, 384, 511, 513, 600, 7_500] {
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let mut chip = SimChip::default();
            assert_eq!(send_bits(&mut chip, &data), Ok(()), "{len}");
            assert!(chip.air == data && !chip.sending, "{len}");
            assert_eq!(chip.ops, [SFTX, SCAL, STX], "{len}");
            assert_eq!((chip.pktlen as usize, chip.pktctrl0), (len % 256, PKTCTRL0_FIXED));
        }
        let mut chip = SimChip::default();
        assert!(matches!(send_bits(&mut chip, &[]), Err(TxError::Blocked(_))));
        assert!(chip.ops.is_empty());

        let mut chip = SimChip { frame_len: Some(61), ..SimChip::default() };
        assert_eq!(send_frame(&mut chip, &[0xA5; MAX_FRAME_LEN]), Ok(()));
        assert_eq!((chip.air.len(), chip.air[0], chip.air[61]), (62, 61, 0xA5));
    }

    #[test]
    fn a_failed_transmission_leaves_a_quiet_chip() {
        let data = [0xF0; 600];
        // The FIFO is good for 12 ms.
        let mut chip = SimChip { stall: Some((40, 8)), ..SimChip::default() };
        assert_eq!(send_bits(&mut chip, &data), Ok(()));

        let dry = SimChip { stall: Some((40, 31)), ..SimChip::default() };
        let passive = SimChip { passive_at: Some(20), ..SimChip::default() };
        let gone = SimChip { silent: true, ..SimChip::default() };
        for (mut chip, why) in
            [(dry, TxError::RanDry), (passive, TxError::Passive), (gone, TxError::NoEnd)]
        {
            assert_eq!(send_bits(&mut chip, &data), Err(why.clone()));
            assert!(chip.air.len() < data.len() && !chip.sending, "{why}");
            assert!(chip.fifo.is_empty() && !chip.dry, "{why}");
            assert_eq!(chip.ops[chip.ops.len() - 2..], [SIDLE, SFTX], "{why}");
        }
    }

    #[test]
    fn every_transmission_needs_its_own_antenna_and_a_free_header() {
        let mut lock = TxInterlock::new();
        assert!(matches!(check_tx(433_920_000, &lock, false, false), Err(TxError::Blocked(_))));
        lock.confirm_antenna("433 MHz");
        assert_eq!(check_tx(433_920_000, &lock, false, false), Ok(()));
        for (freq_hz, passive, uart, why) in [
            (433_920_000, true, false, "Passive"),
            (433_920_000, false, true, "UART"),
            (315_000_000, false, false, "433 MHz"),
            (868_350_000, false, false, "433 MHz"),
            (500_000_000, false, false, "outside"),
            (0, false, false, "outside"),
        ] {
            let e = check_tx(freq_hz, &lock, passive, uart).unwrap_err();
            assert!(e.to_string().contains(why) && e.toast() == "TX blocked", "{e}");
        }
    }

    #[test]
    fn only_what_the_radio_can_send_is_offered() {
        let frame = mock_packets(BandPreset::Mhz433, FifoPreset::Gfsk38k4).remove(0);
        let with = |change: fn(&mut FifoPacket)| {
            let mut p = frame.clone();
            change(&mut p);
            Capture::Frame(p).sendable()
        };
        assert_eq!(with(|_| {}), Ok(()));
        assert_eq!(with(|p| p.payload = vec![1; 61]), Ok(()));
        assert!(with(|p| p.payload = vec![1; 62]).is_err());
        assert!(with(|p| p.payload.clear()).is_err());
        assert!(with(|p| p.preset = FifoPreset::OokAsync).is_err());
        assert!(with(|p| p.freq_hz = 370_000_000).is_err());

        let burst = demo_ook_bursts(BandPreset::Mhz868).remove(1);
        let burst = Capture::Burst(Box::new(burst));
        assert_eq!((burst.sendable(), burst.antenna()), (Ok(()), "868/915 MHz"));
        let mut flat = OokBurst::from_pulses(
            BandPreset::Mhz433,
            433_920_000,
            -50,
            synth_pwm24_pulses(1, 350, 2),
            String::new(),
        );
        flat.pulses.iter_mut().for_each(|p| p.mark_us = 0);
        assert!(Capture::Burst(Box::new(flat)).sendable().is_err());
    }

    #[test]
    fn passive_flip_during_scal_aborts_before_stx_strobe() {
        let mut chip = SimChip {
            passive_at: Some(0),
            ..SimChip::default()
        };
        assert_eq!(send_frame(&mut chip, b"CZ-PING"), Err(TxError::Passive));
        assert!(
            !chip.ops.contains(&crate::cc1101::STX) && chip.air.is_empty(),
            "STX must never be strobed when Passive is active: {:?}",
            chip.ops
        );
    }
}
