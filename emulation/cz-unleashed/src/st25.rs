// SPDX-License-Identifier: MIT
//! The Cap's `ST25R3916` (the Flipper Zero's own NFC front end) as a raw
//! ISO14443A reader: frames go out and come back as bits on the air, parity
//! included, so the emulated firmware's frames (MIFARE Classic's encrypted
//! parity too) pass through unchanged.
//!
//! The bring-up (IO and MISO pull-downs for the CardputerZero's level-shifted
//! SPI bus, the overheat errata, regulators, the NFC-A receiver settings,
//! field-on with collision avoidance) follows M5Stack's Cap-CC1101-NFC driver
//! (`src/nfc/st25r3916_driver.cpp`, MIT, (c) 2025 M5Stack Technology CO LTD),
//! which is tuned to this antenna.
//!
//! Wiring: `/dev/spidev0.2` (SPI0, CS2 = GPIO22 by the `spi0-spidev2-gpio22`
//! overlay), mode 1; IRQ on GPIO23 (active high while an unmasked interrupt is
//! pending; reading the interrupt registers clears them).

use std::io;
use std::thread;
use std::time::{Duration, Instant};

use crate::cap::{GpioLine, GpioV2LineEvent, LineMode, Spi};

pub const ST25_SPI: &str = "/dev/spidev0.2";
pub const GPIO_NFC_IRQ: u32 = 23;
const SPI_HZ: u32 = 5_000_000;

// space A
const REG_IO_CONF1: u8 = 0x00;
const REG_OP_CONTROL: u8 = 0x02;
const REG_MODE: u8 = 0x03;
const REG_BIT_RATE: u8 = 0x04;
const REG_ISO14443A: u8 = 0x05;
const REG_PASSIVE_TARGET: u8 = 0x08;
const REG_AUX: u8 = 0x0A;
const REG_RX_CONF1: u8 = 0x0B;
const REG_NRT1: u8 = 0x10;
const REG_TIMER_EMV: u8 = 0x12;
const REG_IRQ_MASK_MAIN: u8 = 0x16;
const REG_IRQ_MAIN: u8 = 0x1A; // .. 0x1D: main, timer/NFC, error/wake-up, target
const REG_FIFO_STATUS1: u8 = 0x1E;
const REG_NUM_TX1: u8 = 0x22;
const REG_ANT_TUNE1: u8 = 0x26;
const REG_TX_DRIVER: u8 = 0x28;
const REG_PT_MOD: u8 = 0x29;
const REG_EXT_FIELD_ON: u8 = 0x2A;
const REG_EXT_FIELD_OFF: u8 = 0x2B;
const REG_AUX_DISPLAY: u8 = 0x31;
const REG_IC_IDENTITY: u8 = 0x3F;
// space B
const REGB_EMD_SUPPRESSION: u8 = 0x05;
const REGB_FIELD_ON_GT: u8 = 0x15; // (space A 0x15 is PPON2)
const REGB_CORR_CONF1: u8 = 0x0C;
const REGB_RES_AM_MOD: u8 = 0x2A;
const REGB_OVERSHOOT1: u8 = 0x30;

const CMD_SET_DEFAULT: u8 = 0xC1;
const CMD_STOP_ALL: u8 = 0xC2;
const CMD_TRANSMIT_WITHOUT_CRC: u8 = 0xC5;
const CMD_INITIAL_FIELD_ON: u8 = 0xC8;
const CMD_RESET_RX_GAIN: u8 = 0xD5;
const CMD_ADJUST_REGULATORS: u8 = 0xD6;
const CMD_CLEAR_FIFO: u8 = 0xDB;
const CMD_SPACE_B: u8 = 0xFB;
const CMD_TEST_ACCESS: u8 = 0xFC;
const OP_READ: u8 = 0x40;
const OP_FIFO_LOAD: u8 = 0x80;
const OP_FIFO_READ: u8 = 0x9F;

const OP_EN: u8 = 0x80;
const OP_RX_EN: u8 = 0x40;
const OP_TX_EN: u8 = 0x08;
const OP_WU: u8 = 0x04;
const OP_EN_FD_MASK: u8 = 0x03;
const OP_EN_FD_CA: u8 = 0x01;
const ISO14443A_NO_TX_PAR: u8 = 0x80;
const ISO14443A_NO_RX_PAR: u8 = 0x40;
const AUX_NO_CRC_RX: u8 = 0x80;
const AUX_DIS_CORR: u8 = 0x04;
const AUX_DISPLAY_OSC_OK: u8 = 0x10;
const TIMER_NRT_STEP_4096: u8 = 0x01;
const TIMER_NRT_EMV: u8 = 0x02;

// interrupts, as one word: main << 24 | timer << 16 | error << 8 | target
pub const I_OSC: u32 = 0x8000_0000;
pub const I_RXE: u32 = 0x1000_0000;
pub const I_NRE: u32 = 0x0040_0000;
pub const I_CAC: u32 = 0x0004_0000;
pub const I_CAT: u32 = 0x0002_0000;

const FC_HZ: u64 = 13_560_000;

/// Where the last `transceive_raw` spent its time (µs): the set-up and the
/// frame's load over SPI, from TRANSMIT to the answer's (or the timeout's)
/// interrupt, and the answer's read back.
#[derive(Clone, Copy, Debug, Default)]
pub struct TxTiming {
    pub setup_us: u64,
    pub air_us: u64,
    pub fetch_us: u64,
}

pub struct St25 {
    pub last: TxTiming,
    spi: Spi,
    irq: Option<GpioLine>,
    pending: u32,
    pub identity: u8,
    field: bool,
}

/// No-response timer: (value, slow step) for a wait of `us`.
pub fn nrt_value(us: u64) -> (u16, bool) {
    let fc = us * FC_HZ / 1_000_000 + 1;
    if fc.div_ceil(64) <= 0xFFFF {
        (fc.div_ceil(64).max(1) as u16, false)
    } else {
        (fc.div_ceil(4096).min(0xFFFF) as u16, true)
    }
}

/// Wait up to `ms` for the IRQ line's rising edges and take them (the
/// registers say what they were). The line's fd blocks: read only when ready.
fn drain_events(l: &mut GpioLine, ms: i32) {
    let mut ev: Vec<GpioV2LineEvent> = Vec::new();
    let mut wait = ms;
    loop {
        let mut p = libc::pollfd {
            fd: l.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut p, 1, wait) } <= 0 || p.revents & libc::POLLIN == 0 {
            return;
        }
        ev.clear();
        if !matches!(l.read_events(&mut ev), Ok(n) if n > 0) {
            return;
        }
        wait = 0;
    }
}

impl St25 {
    /// Open and check the part (IC identity type bits 0x28). A Cap with no
    /// power reads 0x00.
    pub fn open() -> io::Result<St25> {
        let spi = Spi::open(ST25_SPI, 1, SPI_HZ)?;
        let mut c = St25 {
            last: TxTiming::default(),
            spi,
            irq: None,
            pending: 0,
            identity: 0,
            field: false,
        };
        for _ in 0..5 {
            c.identity = c.rd(REG_IC_IDENTITY);
            if c.identity & 0xF8 == 0x28 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        if c.identity & 0xF8 != 0x28 {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no ST25R3916 answers"));
        }
        c.irq = GpioLine::request(GPIO_NFC_IRQ, LineMode::InputRising, "cz-cap-nfc-irq").ok();
        Ok(c)
    }

    fn xfer(&self, b: &mut [u8]) {
        let _ = self.spi.xfer(b);
    }

    fn rd(&self, reg: u8) -> u8 {
        let mut b = [OP_READ | (reg & 0x3F), 0];
        self.xfer(&mut b);
        b[1]
    }

    fn rd_n(&self, reg: u8, out: &mut [u8]) {
        let mut b = vec![0u8; out.len() + 1];
        b[0] = OP_READ | (reg & 0x3F);
        self.xfer(&mut b);
        out.copy_from_slice(&b[1..]);
    }

    fn wr(&self, reg: u8, v: u8) {
        self.xfer(&mut [reg & 0x3F, v]);
    }

    fn wr_n(&self, reg: u8, v: &[u8]) {
        let mut b = Vec::with_capacity(v.len() + 1);
        b.push(reg & 0x3F);
        b.extend_from_slice(v);
        self.xfer(&mut b);
    }

    fn wr_b(&self, reg: u8, v: u8) {
        self.xfer(&mut [CMD_SPACE_B, reg & 0x3F, v]);
    }

    fn cmd(&self, c: u8) {
        self.xfer(&mut [c]);
    }

    fn modify(&self, reg: u8, set: u8, clear: u8) {
        let cur = self.rd(reg);
        let new = (cur & !clear) | set;
        if new != cur {
            self.wr(reg, new);
        }
    }

    /// All four interrupt registers (read: cleared).
    fn read_irqs(&self) -> u32 {
        let mut m = [0u8; 4];
        self.rd_n(REG_IRQ_MAIN, &mut m);
        (m[0] as u32) << 24 | (m[1] as u32) << 16 | (m[2] as u32) << 8 | m[3] as u32
    }

    fn clear_irqs(&mut self) {
        self.pending = 0;
        let _ = self.read_irqs();
        if let Some(l) = self.irq.as_mut() {
            drain_events(l, 0);
        }
    }

    /// Wait for any of `mask` (host time). The IRQ line wakes it; the
    /// registers are also read every 2 ms, for an edge that was missed.
    fn wait_irq(&mut self, mask: u32, timeout: Duration) -> u32 {
        let t0 = Instant::now();
        loop {
            self.pending |= self.read_irqs();
            let hit = self.pending & mask;
            if hit != 0 {
                self.pending &= !hit;
                return hit;
            }
            let left = timeout.saturating_sub(t0.elapsed());
            if left.is_zero() {
                return 0;
            }
            let slice = left.min(Duration::from_millis(2));
            match self.irq.as_mut() {
                Some(l) => drain_events(l, slice.as_millis().max(1) as i32),
                None => thread::sleep(slice.min(Duration::from_micros(500))),
            }
        }
    }

    /// The vendor's bring-up, NFC-A 106 kbit/s set up, the field off.
    pub fn init(&mut self) -> io::Result<()> {
        self.cmd(CMD_STOP_ALL);
        self.modify(REG_OP_CONTROL, 0, OP_TX_EN | OP_RX_EN);
        thread::sleep(Duration::from_millis(2));
        self.cmd(CMD_SET_DEFAULT);
        self.xfer(&mut [CMD_TEST_ACCESS, 0x04, 0x10]); // errata: right after Set Default
        // IO_CONF2: MISO pull-downs selected and deselected (the CardputerZero's
        // translated bus needs both), VDD from +5 V (sup3V = 0)
        self.wr_n(REG_IO_CONF1, &[0x07, 0x24 | 0x08 | 0x10]);
        self.wr(REG_TX_DRIVER, 0xD0);
        self.wr_b(REGB_RES_AM_MOD, 0x80);
        self.wr_b(REGB_RES_AM_MOD, 0x00);
        self.wr(REG_EXT_FIELD_ON, 0x13);
        self.wr(REG_EXT_FIELD_OFF, 0x02);
        self.modify(REG_PASSIVE_TARGET, 0x50, 0xF0);
        self.wr(REG_PT_MOD, 0x5F);
        self.wr_b(REGB_EMD_SUPPRESSION, 0x40);
        self.wr_n(REG_ANT_TUNE1, &[0x82, 0x82]);
        self.cmd(CMD_CLEAR_FIFO);

        // oscillator
        self.wr_n(REG_IRQ_MASK_MAIN, &[0x7F, 0xFF, 0xFF, 0xFF]); // only I_osc
        self.clear_irqs();
        self.modify(REG_OP_CONTROL, OP_EN, 0);
        self.wait_irq(I_OSC, Duration::from_millis(50));
        let t0 = Instant::now();
        while self.rd(REG_AUX_DISPLAY) & AUX_DISPLAY_OSC_OK == 0 {
            if t0.elapsed() > Duration::from_millis(20) {
                return Err(io::Error::other("ST25R3916 oscillator not stable"));
            }
            thread::sleep(Duration::from_millis(1));
        }
        self.wr_n(REG_IRQ_MASK_MAIN, &[0, 0, 0, 0]);
        self.cmd(CMD_ADJUST_REGULATORS);
        thread::sleep(Duration::from_millis(5));

        // NFC-A 106 kbit/s, initiator
        self.cmd(CMD_STOP_ALL);
        self.modify(REG_OP_CONTROL, 0, OP_WU);
        self.wr(REG_MODE, 0x08);
        self.wr(REG_BIT_RATE, 0x00);
        self.wr(REG_ISO14443A, 0x00);
        self.modify(REG_TIMER_EMV, 0, TIMER_NRT_EMV);
        self.modify(REG_AUX, 0, AUX_DIS_CORR); // the correlator: on (106 kbit/s needs it)
        self.xfer(&mut [CMD_SPACE_B, REGB_OVERSHOOT1, 0x40, 0x03, 0x40, 0x03]);
        self.xfer(&mut [CMD_SPACE_B, REGB_CORR_CONF1, 0x47, 0x00]);
        self.wr_n(REG_RX_CONF1, &[0x08, 0x2D, 0xD8, 0x22]);
        self.cmd(CMD_RESET_RX_GAIN);
        self.clear_irqs();
        self.field = false;
        Ok(())
    }

    pub fn field(&self) -> bool {
        self.field
    }

    /// Field on, with collision avoidance and the guard time (~5 ms) a card
    /// needs to power up. False if another field is there, or it failed.
    pub fn field_on(&mut self) -> bool {
        self.cmd(CMD_STOP_ALL);
        self.modify(REG_OP_CONTROL, OP_EN_FD_CA, OP_TX_EN | OP_RX_EN | OP_WU | OP_EN_FD_MASK);
        self.wr_b(REGB_FIELD_ON_GT, 33); // 75 us + 33 x 151 us
        self.clear_irqs();
        self.cmd(CMD_INITIAL_FIELD_ON);
        let hit = self.wait_irq(I_CAT | I_CAC, Duration::from_millis(15));
        if hit & I_CAC != 0 || hit & I_CAT == 0 {
            self.field_off();
            return false;
        }
        self.modify(REG_OP_CONTROL, OP_RX_EN, OP_WU);
        self.field = self.rd(REG_OP_CONTROL) & OP_TX_EN != 0;
        self.field
    }

    pub fn field_off(&mut self) {
        self.cmd(CMD_STOP_ALL);
        self.modify(REG_OP_CONTROL, 0, OP_TX_EN | OP_RX_EN);
        self.field = false;
    }

    /// Field off and the oscillator stopped.
    pub fn power_down(&mut self) {
        self.cmd(CMD_STOP_ALL);
        self.wr(REG_OP_CONTROL, 0);
        self.wr_n(REG_IRQ_MASK_MAIN, &[0xFF, 0xFF, 0xFF, 0xFF]);
        self.field = false;
    }

    /// One frame as bits on the air (`air`, LSB first, a parity bit after each
    /// full byte, the CRC in it), and the card's answer the same way: None if
    /// none came within `nrt_us` of the end of transmission.
    pub fn transceive_raw(&mut self, air: &[u8], nbits: usize, nrt_us: u64) -> Option<(Vec<u8>, usize)> {
        if nbits == 0 || nbits > 512 * 8 || air.len() < nbits.div_ceil(8) {
            return None;
        }
        let t0 = Instant::now();
        self.last = TxTiming::default();
        self.cmd(CMD_STOP_ALL);
        self.cmd(CMD_RESET_RX_GAIN);
        let (nrt, slow) = nrt_value(nrt_us);
        self.modify(
            REG_TIMER_EMV,
            if slow { TIMER_NRT_STEP_4096 } else { 0 },
            TIMER_NRT_EMV | if slow { 0 } else { TIMER_NRT_STEP_4096 },
        );
        self.wr_n(REG_NRT1, &nrt.to_be_bytes());
        self.wr(REG_ISO14443A, ISO14443A_NO_TX_PAR | ISO14443A_NO_RX_PAR);
        self.modify(REG_AUX, AUX_NO_CRC_RX, 0);
        self.clear_irqs();
        self.cmd(CMD_CLEAR_FIFO);
        let mut load = Vec::with_capacity(nbits.div_ceil(8) + 1);
        load.push(OP_FIFO_LOAD);
        load.extend_from_slice(&air[..nbits.div_ceil(8)]);
        self.xfer(&mut load);
        let num = ((nbits / 8) as u16) << 3 | (nbits % 8) as u16;
        self.wr_n(REG_NUM_TX1, &num.to_be_bytes());
        self.cmd(CMD_TRANSMIT_WITHOUT_CRC);
        let t1 = Instant::now();
        self.last.setup_us = (t1 - t0).as_micros() as u64;

        // (the frame's own time, then the card's wait, then its answer)
        let budget = Duration::from_micros(nrt_us + nbits as u64 * 10 + 20_000);
        let hit = self.wait_irq(I_RXE | I_NRE, budget);
        let t2 = Instant::now();
        self.last.air_us = (t2 - t1).as_micros() as u64;
        if hit & I_RXE == 0 {
            return None;
        }
        let mut st = [0u8; 2];
        self.rd_n(REG_FIFO_STATUS1, &mut st);
        let bytes = st[0] as usize | ((st[1] as usize & 0xC0) << 2);
        let last_bits = ((st[1] >> 1) & 7) as usize;
        if bytes == 0 {
            return None;
        }
        let mut rd = vec![0u8; bytes + 1];
        rd[0] = OP_FIFO_READ;
        self.xfer(&mut rd);
        rd.remove(0);
        let bits = if last_bits == 0 { bytes * 8 } else { (bytes - 1) * 8 + last_bits };
        self.last.fetch_us = t2.elapsed().as_micros() as u64;
        Some((rd, bits))
    }
}

impl Drop for St25 {
    fn drop(&mut self) {
        self.power_down();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nrt_steps() {
        // 1 ms: 13561 fc / 64 = 212 (rounded up)
        assert_eq!(nrt_value(1000), (212, false));
        // 100 ms fits the fast step (1356000 / 64 = 21188)
        assert_eq!(nrt_value(100_000).1, false);
        // 500 ms needs the slow one
        let (v, slow) = nrt_value(500_000);
        assert!(slow && v == 1656);
    }
}
