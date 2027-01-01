use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use cz_cap::io::{
    monotonic_ns, release_as_input, GpioLine, GpioV2LineEvent, LineMode, Spi, EVENTS_PER_READ,
};
use cz_cap::pins::{GPIO_CC1101_GDO0, GPIO_CC1101_RF_SW0, SPI_CAP_PRIMARY};
use cz_cap::{
    antenna_path, is_cap_uart_enabled, passive_enabled, read_uart, CapSession, TxInterlock,
};

use crate::bands::{
    encode_hex, freq_to_regs, rssi_byte_to_dbm, BandPreset, FifoPacket, FifoPreset, SweepSample,
    CC1101_NREGS, SWEEP_BINS,
};
use crate::listen::{Air, Caught, Listener};
use crate::ook::{OokBurst, PulsePair};
use crate::replay::{check_tx, send_bits, send_frame, OokBits, TxError, TxFifo};

const MARC_IDLE: u8 = 0x01;
const MARC_RX: u8 = 0x0D;
const SRES: u8 = 0x30;
pub(crate) const SCAL: u8 = 0x33;
const SRX: u8 = 0x34;
pub(crate) const STX: u8 = 0x35;
pub(crate) const SIDLE: u8 = 0x36;
const SPWD: u8 = 0x39;
const SFRX: u8 = 0x3A;
pub(crate) const SFTX: u8 = 0x3B;
const SNOP: u8 = 0x3D;

const REG_IOCFG2: u8 = 0x00;
const REG_IOCFG0: u8 = 0x02;
const IOCFG_ASYNC_SERIAL: u8 = 0x0D;
const IOCFG_HIZ: u8 = 0x2E;
pub(crate) const REG_PKTLEN: u8 = 0x06;
pub(crate) const REG_PKTCTRL0: u8 = 0x08;
pub(crate) const PKTCTRL0_FIXED: u8 = 0x00;
pub(crate) const PKTCTRL0_INFINITE: u8 = 0x02;
const REG_FREQ2: u8 = 0x0D;
const REG_FIFO: u8 = 0x3F;
const STATUS_PARTNUM: u8 = 0x30;
const STATUS_VERSION: u8 = 0x31;
const STATUS_RSSI: u8 = 0x34;
const STATUS_MARCSTATE: u8 = 0x35;
const STATUS_RXBYTES: u8 = 0x3B;
const STATUS_TXBYTES: u8 = 0x3A;

/// About 0 dBm (datasheet, table 39).
const PA_MODERATE: u8 = 0x50;
/// OOK sends a 0 with the first level and a 1 with the second. FSK has only the first one.
const PA_OOK: [u8; 8] = [0x00, PA_MODERATE, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
const PA_FSK: [u8; 8] = [PA_MODERATE, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
const PA_SILENT: [u8; 8] = [0u8; 8];

fn read_status(spi: &Spi, addr: u8) -> u8 {
    let mut b = [0xC0 | addr, 0];
    let _ = spi.xfer(&mut b);
    b[1]
}

struct Gdo0Air<'a> {
    spi: &'a Spi,
    line: &'a mut GpioLine,
}

impl Air for Gdo0Air<'_> {
    fn now_ns(&self) -> u64 {
        monotonic_ns()
    }

    fn pause(&mut self, time: Duration) {
        thread::sleep(time);
    }

    fn rssi_dbm(&mut self) -> i16 {
        rssi_byte_to_dbm(read_status(self.spi, STATUS_RSSI))
    }

    fn read_edges(&mut self, out: &mut Vec<GpioV2LineEvent>) -> Result<bool, String> {
        match self.line.read_events(out) {
            Ok(n) => Ok(n == EVENTS_PER_READ),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(format!("read GPIO15 (GDO0): {e}")),
        }
    }
}

trait Cc1101TeardownBus {
    fn write_cc_reg(&mut self, addr: u8, val: u8);
    fn strobe_cc(&mut self, cmd: u8);
    fn wait_cc_idle(&mut self);
    fn release_gdo0_line(&mut self);
}

trait Cc1101OokBus: Cc1101TeardownBus {
    fn claim_gdo0_nonblocking(&mut self) -> Result<(), String>;
    fn stage_ook_rx(&mut self, band: BandPreset);
    fn wait_cc_rx(&mut self) -> bool;
}

fn quiet_gdo0_teardown(bus: &mut impl Cc1101TeardownBus) {
    // Before GPIO15 is given back: it is also RXD0, which must not see the edges of the slicer.
    bus.write_cc_reg(REG_IOCFG0, IOCFG_HIZ);
    bus.strobe_cc(SIDLE);
    bus.wait_cc_idle();
    bus.release_gdo0_line();
}

fn enter_ook_rx_on(bus: &mut impl Cc1101OokBus, band: BandPreset) -> Result<(), String> {
    bus.write_cc_reg(REG_IOCFG0, IOCFG_HIZ);
    if let Err(e) = bus.claim_gdo0_nonblocking() {
        quiet_gdo0_teardown(bus);
        return Err(e);
    }
    bus.stage_ook_rx(band);
    bus.write_cc_reg(REG_IOCFG0, IOCFG_ASYNC_SERIAL);
    bus.strobe_cc(SRX);
    if !bus.wait_cc_rx() {
        quiet_gdo0_teardown(bus);
        return Err("CC1101 did not enter OOK async RX".into());
    }
    Ok(())
}

pub fn check_ook_uart_preflight(uart_active: bool) -> Result<(), String> {
    if uart_active {
        Err("OOK RX blocked: disable 14P Cap UART (GPIO15 GDO0 / RXD0 conflict)".into())
    } else {
        Ok(())
    }
}

/// What a transmission needs, and what ends it early.
pub struct TxPermit<'a> {
    pub interlock: &'a TxInterlock,
    pub passive: bool,
    pub stop: &'a AtomicBool,
}

/// The receiver that comes back after a transmission.
pub type RxMode = (BandPreset, FifoPreset);

pub struct Cc1101Radio {
    _session: CapSession,
    spi: Spi,
    rf_sw0: Option<GpioLine>,
    gdo0: Option<GpioLine>,
    ook_active: bool,
    pub version: u8,
    pub uart_conflict: bool,
}

impl Cc1101Radio {
    /// The header has power only while the radio exists. An error can be a `BusFault`.
    pub fn open() -> io::Result<Self> {
        let mut session = CapSession::acquire_for("cz-subghz", "cc1101-nfc")?;
        if session.usb_mux_otg() {
            return Err(io::Error::other(
                "14P USB Mux is on USB (GPIO23/GPIO26 disconnected); set it to GPIO in Cardputer HW",
            ));
        }
        session.enable_ext_5v(true)?;
        if !cz_cap::spidev_nfc_present() && cz_cap::lora1262_expander_present() {
            return Err(io::Error::other(
                "Cap LoRa-1262 attached (expected Cap CC1101 + NFC)",
            ));
        }
        session.power_off_at_end();
        let uart_conflict = read_uart().live;

        let spi = Spi::open(SPI_CAP_PRIMARY, 0, 4_000_000)
            .map_err(|e| io::Error::other(format!("open {SPI_CAP_PRIMARY}: {e}")))?;
        let mut ver = probe_version(&spi);
        if ver == 0 && session.assert_power_en()? {
            ver = probe_version(&spi);
        }
        if ver == 0 {
            return Err(io::Error::other("no CC1101 answered on /dev/spidev0.1"));
        }

        let radio = Self {
            _session: session,
            spi,
            rf_sw0: None,
            gdo0: None,
            ook_active: false,
            version: ver,
            uart_conflict,
        };
        radio.reset();
        Ok(radio)
    }

    /// Whether the chip still answers. Without it every register reads as zeros or ones.
    pub fn answers(&self) -> bool {
        probe_version(&self.spi) != 0
    }

    fn strobe(&self, cmd: u8) -> u8 {
        let mut b = [cmd];
        let _ = self.spi.xfer(&mut b);
        b[0]
    }

    fn read_status(&self, addr: u8) -> u8 {
        read_status(&self.spi, addr)
    }

    fn write_reg(&self, addr: u8, val: u8) {
        let mut b = [addr, val];
        let _ = self.spi.xfer(&mut b);
    }

    fn write_burst(&self, addr: u8, data: &[u8]) {
        let mut b = Vec::with_capacity(data.len() + 1);
        b.push(0x40 | addr);
        b.extend_from_slice(data);
        let _ = self.spi.xfer(&mut b);
    }

    fn read_burst(&self, addr: u8, len: usize) -> Vec<u8> {
        let mut b = vec![0u8; len + 1];
        b[0] = 0xC0 | addr;
        let _ = self.spi.xfer(&mut b);
        b[1..].to_vec()
    }

    pub fn marcstate(&self) -> u8 {
        self.read_status(STATUS_MARCSTATE) & 0x1F
    }

    fn wait_ready(&self) -> bool {
        for _ in 0..40 {
            if self.strobe(SNOP) & 0x80 == 0 {
                return true;
            }
            thread::sleep(Duration::from_micros(250));
        }
        false
    }

    fn wait_state(&self, want: u8, max: Duration) -> bool {
        let start = Instant::now();
        loop {
            if self.marcstate() == want {
                return true;
            }
            if start.elapsed() > max {
                return false;
            }
            thread::sleep(Duration::from_micros(100));
        }
    }

    fn reset(&self) {
        self.wait_ready();
        self.strobe(SRES);
        thread::sleep(Duration::from_millis(1));
        self.wait_ready();
    }

    /// For a receiver: also a wrong strobe sends nothing.
    fn apply_regs(&self, regs: &[u8; CC1101_NREGS]) {
        self.apply_regs_with_pa(regs, &PA_SILENT);
    }

    fn apply_regs_with_pa(&self, regs: &[u8; CC1101_NREGS], pa: &[u8; 8]) {
        // Skip 0x29..=0x2B (FSTEST/PTEST/AGCTEST).
        self.write_burst(0x00, &regs[..0x29]);
        self.write_burst(0x2C, &regs[0x2C..CC1101_NREGS]);
        self.write_burst(0x3E, pa);
    }

    fn apply_rf_switch(&mut self, freq_hz: u32) -> cz_cap::RfSwitchPath {
        let path = antenna_path(freq_hz);
        if self.rf_sw0.is_none() {
            self.rf_sw0 = GpioLine::request(
                GPIO_CC1101_RF_SW0,
                LineMode::Output(path.rf_sw0_gpio14),
                "cz-subghz-rfsw",
            )
            .ok();
        }
        if let Some(line) = &self.rf_sw0 {
            let _ = line.set(path.rf_sw0_gpio14);
        }
        self.write_reg(REG_IOCFG2, path.iocfg2_gdo2);
        path
    }

    pub fn idle(&self) {
        self.strobe(SIDLE);
        let _ = self.wait_state(MARC_IDLE, Duration::from_millis(5));
    }

    pub fn leave_ook_rx(&mut self) {
        if self.ook_active || self.gdo0.is_some() {
            quiet_gdo0_teardown(self);
            self.ook_active = false;
        }
    }

    pub fn sweep_band(&mut self, band: BandPreset) -> Result<SweepSample, String> {
        self.leave_ook_rx();
        self.wait_ready();
        self.idle();
        let regs = FifoPreset::sweep_registers(band);
        self.apply_regs(&regs);
        let switch_path = self.apply_rf_switch(band.center_hz());

        let mut bins_dbm = Vec::with_capacity(SWEEP_BINS);
        let mut peak_bin = 0usize;
        let mut peak_dbm = i16::MIN;
        let mut reached_rx = false;

        for i in 0..SWEEP_BINS {
            let f = band.bin_freq_hz(i);
            let fregs = freq_to_regs(f);
            self.strobe(SIDLE);
            let _ = self.wait_state(MARC_IDLE, Duration::from_millis(3));
            self.write_burst(REG_FREQ2, &fregs);
            self.strobe(SRX);
            if self.wait_state(MARC_RX, Duration::from_millis(4)) {
                reached_rx = true;
            }
            thread::sleep(Duration::from_micros(2500));
            let dbm = rssi_byte_to_dbm(self.read_status(STATUS_RSSI));
            bins_dbm.push(dbm);
            if dbm > peak_dbm {
                peak_dbm = dbm;
                peak_bin = i;
            }
        }
        self.idle();
        if !reached_rx {
            return Err(format!(
                "CC1101 failed to enter RX during {} sweep",
                band.antenna_label()
            ));
        }
        Ok(SweepSample {
            band,
            bins_dbm,
            peak_bin,
            peak_freq_hz: band.bin_freq_hz(peak_bin),
            peak_dbm,
            switch_path,
        })
    }

    pub fn enter_fifo_rx(&mut self, band: BandPreset, preset: FifoPreset) -> Result<(), String> {
        if preset.is_ook() {
            return self.enter_ook_rx(band);
        }
        self.leave_ook_rx();
        self.wait_ready();
        self.idle();
        let regs = preset.registers(band);
        self.apply_regs(&regs);
        let _ = self.apply_rf_switch(band.center_hz());
        self.strobe(SFRX);
        self.strobe(SCAL);
        let _ = self.wait_state(MARC_IDLE, Duration::from_millis(5));
        self.strobe(SRX);
        if !self.wait_state(MARC_RX, Duration::from_millis(5)) {
            return Err("CC1101 did not enter FIFO RX".into());
        }
        Ok(())
    }

    pub fn enter_ook_rx(&mut self, band: BandPreset) -> Result<(), String> {
        self.leave_ook_rx();
        check_ook_uart_preflight(self.uart_conflict || is_cap_uart_enabled())?;
        enter_ook_rx_on(self, band)
    }

    pub fn poll_ook_bursts(
        &mut self,
        band: BandPreset,
        squelch_dbm: i16,
        listener: &mut Listener,
    ) -> Result<Vec<OokBurst>, String> {
        check_ook_uart_preflight(self.uart_conflict || is_cap_uart_enabled()).inspect_err(
            |_| {
                self.leave_ook_rx();
                listener.reset();
            },
        )?;
        if self.marcstate() == MARC_IDLE {
            self.strobe(SRX);
        }
        let Some(line) = self.gdo0.as_mut() else {
            return Err("CC1101 GDO0 edge line is not open".into());
        };
        let mut air = Gdo0Air { spi: &self.spi, line };
        let bursts = listener.poll(&mut air, squelch_dbm).inspect_err(|_| {
            self.leave_ook_rx();
            listener.reset();
        })?;
        let burst = |b: Caught| OokBurst {
            is_strong: b.is_strong,
            ..OokBurst::from_pulses(band, band.center_hz(), b.peak_dbm, b.pulses, utc_hms())
        };
        Ok(bursts.into_iter().map(burst).collect())
    }

    pub fn poll_fifo_packet(&mut self, band: BandPreset, preset: FifoPreset) -> Option<FifoPacket> {
        let rxbytes = self.read_status(STATUS_RXBYTES);
        if (rxbytes & 0x80) != 0 {
            self.idle();
            self.strobe(SFRX);
            self.strobe(SRX);
            return None;
        }
        let avail = (rxbytes & 0x7F) as usize;
        if avail < 3 {
            if self.marcstate() == MARC_IDLE {
                self.strobe(SRX);
            }
            return None;
        }
        let len_byte = self.read_burst(REG_FIFO, 1)[0] as usize;
        if len_byte == 0 || len_byte > 61 || avail < len_byte + 3 {
            self.idle();
            self.strobe(SFRX);
            self.strobe(SRX);
            return None;
        }
        let raw = self.read_burst(REG_FIFO, len_byte + 2);
        let payload = raw[..len_byte].to_vec();
        let rssi_dbm = rssi_byte_to_dbm(raw[len_byte]);
        let lqi_byte = raw[len_byte + 1];
        let crc_ok = (lqi_byte & 0x80) != 0;
        let lqi = lqi_byte & 0x7F;
        self.idle();
        self.strobe(SFRX);
        self.strobe(SRX);
        let payload_hex = encode_hex(&payload);
        Some(FifoPacket {
            freq_hz: band.center_hz(),
            band,
            preset,
            rssi_dbm,
            lqi,
            crc_ok,
            payload,
            payload_hex,
            ts: utc_hms(),
        })
    }

    /// One diagnostic packet. It is always FSK, also when the receiver is on OOK.
    pub fn tx_test_ping(&mut self, permit: &TxPermit, rx: RxMode) -> Result<(), TxError> {
        let (band, preset) = rx;
        let fsk = if preset.is_ook() { FifoPreset::Gfsk38k4 } else { preset };
        self.transmit(band.center_hz(), &fsk.registers(band), &PA_FSK, permit, rx, |chip| {
            send_frame(chip, b"CZ-PING")
        })
    }

    pub fn tx_fifo_packet(
        &mut self,
        pkt: &FifoPacket,
        permit: &TxPermit,
        rx: RxMode,
    ) -> Result<(), TxError> {
        let regs = pkt.preset.registers(pkt.band);
        self.transmit(pkt.freq_hz, &regs, &PA_FSK, permit, rx, |chip| {
            send_frame(chip, &pkt.payload)
        })
    }

    /// Returns whether the whole burst was sent, and not only its first part.
    pub fn tx_ook_burst(
        &mut self,
        freq_hz: u32,
        pulses: &[PulsePair],
        permit: &TxPermit,
        rx: RxMode,
    ) -> Result<bool, TxError> {
        let bits = OokBits::new(pulses);
        let regs = FifoPreset::ook_tx_registers(BandPreset::of_freq(freq_hz));
        self.transmit(freq_hz, &regs, &PA_OOK, permit, rx, |chip| send_bits(chip, &bits.bytes))?;
        Ok(!bits.cut)
    }

    /// The way of every transmission: the checks, the registers, `send`, and then the receiver
    /// again, also after an error.
    fn transmit(
        &mut self,
        freq_hz: u32,
        regs: &[u8; CC1101_NREGS],
        pa: &[u8; 8],
        permit: &TxPermit,
        rx: RxMode,
        send: impl FnOnce(&mut TxChip) -> Result<(), TxError>,
    ) -> Result<(), TxError> {
        let passive = permit.passive || passive_enabled();
        let uart_active = self.uart_conflict || is_cap_uart_enabled();
        check_tx(freq_hz, permit.interlock, passive, uart_active)?;
        self.leave_ook_rx();
        self.wait_ready();
        self.idle();
        self.apply_regs_with_pa(regs, pa);
        self.write_reg(REG_IOCFG0, IOCFG_HIZ);
        self.write_burst(REG_FREQ2, &freq_to_regs(freq_hz));
        self.apply_rf_switch(freq_hz);
        let sent = if self.rf_sw0.is_some() {
            send(&mut TxChip { radio: self, stop: permit.stop })
        } else {
            Err(TxError::Blocked("TX blocked: GPIO14 RF_SW0 unavailable".into()))
        };
        self.idle();
        let _ = self.enter_fifo_rx(rx.0, rx.1);
        sent
    }
}

struct TxChip<'a> {
    radio: &'a Cc1101Radio,
    stop: &'a AtomicBool,
}

impl TxFifo for TxChip<'_> {
    fn write_reg(&mut self, addr: u8, val: u8) {
        self.radio.write_reg(addr, val);
    }

    fn strobe(&mut self, cmd: u8) {
        self.radio.strobe(cmd);
    }

    fn load(&mut self, data: &[u8]) {
        self.radio.write_burst(REG_FIFO, data);
    }

    /// The count changes while the chip sends, and a read in that moment can be wrong. Two equal
    /// ones are right (errata, SPI read synchronization).
    fn waiting(&mut self) -> u8 {
        let mut last = self.radio.read_status(STATUS_TXBYTES);
        for _ in 0..4 {
            let now = self.radio.read_status(STATUS_TXBYTES);
            if now == last {
                break;
            }
            last = now;
        }
        last
    }

    fn is_idle(&mut self) -> bool {
        (0..2).all(|_| self.radio.marcstate() == MARC_IDLE)
    }

    fn interrupted(&mut self) -> Option<TxError> {
        if passive_enabled() {
            Some(TxError::Passive)
        } else {
            self.stop.load(Ordering::Relaxed).then_some(TxError::Stopped)
        }
    }

    fn pause(&mut self) {
        thread::sleep(Duration::from_millis(1));
    }
}

impl Cc1101TeardownBus for Cc1101Radio {
    fn write_cc_reg(&mut self, addr: u8, val: u8) {
        self.write_reg(addr, val);
    }

    fn strobe_cc(&mut self, cmd: u8) {
        self.strobe(cmd);
    }

    fn wait_cc_idle(&mut self) {
        let _ = self.wait_state(MARC_IDLE, Duration::from_millis(5));
    }

    fn release_gdo0_line(&mut self) {
        self.gdo0 = None;
        self.ook_active = false;
    }
}

impl Cc1101OokBus for Cc1101Radio {
    fn claim_gdo0_nonblocking(&mut self) -> Result<(), String> {
        let gdo0 = GpioLine::request(GPIO_CC1101_GDO0, LineMode::InputBothEdges, "cz-subghz-gdo0")
            .map_err(|e| format!("claim GPIO15 (CC1101 GDO0): {e}"))?;
        self.gdo0 = Some(gdo0);
        if let Err(e) = self.gdo0.as_ref().expect("just set").set_nonblocking() {
            return Err(format!("GPIO15 non-blocking setup failed: {e}"));
        }
        self.ook_active = true;
        Ok(())
    }

    fn stage_ook_rx(&mut self, band: BandPreset) {
        self.wait_ready();
        self.idle();
        let mut regs = FifoPreset::ook_async_registers(band);
        regs[REG_IOCFG0 as usize] = IOCFG_HIZ;
        self.apply_regs(&regs);
        let _ = self.apply_rf_switch(band.center_hz());
        self.strobe(SFRX);
        self.strobe(SCAL);
        let _ = self.wait_state(MARC_IDLE, Duration::from_millis(5));
    }

    fn wait_cc_rx(&mut self) -> bool {
        self.wait_state(MARC_RX, Duration::from_millis(5))
    }
}

impl Drop for Cc1101Radio {
    fn drop(&mut self) {
        quiet_gdo0_teardown(self);
        self.ook_active = false;
        self.strobe(SPWD);
        // The session ends after this: the rail goes off, and then GPIO26.
        if self.rf_sw0.take().is_some() {
            release_as_input(GPIO_CC1101_RF_SW0);
        }
    }
}

fn probe_version(spi: &Spi) -> u8 {
    let mut nop = [SNOP];
    let _ = spi.xfer(&mut nop);
    thread::sleep(Duration::from_micros(300));
    let mut p = [0xC0 | STATUS_PARTNUM, 0];
    let mut v = [0xC0 | STATUS_VERSION, 0];
    let _ = spi.xfer(&mut p);
    let _ = spi.xfer(&mut v);
    if p[1] == 0x00 && v[1] != 0x00 && v[1] != 0xFF {
        v[1]
    } else {
        0
    }
}

pub fn utc_hms() -> String {
    format!("{}Z", cz_cap::gpsd::utc_hms_now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    enum TeardownOp {
        ClaimGdo0,
        SetNonblocking,
        StageRx,
        WriteReg(u8, u8),
        Strobe(u8),
        WaitIdle,
        WaitRx,
        ReleaseGdo0,
    }

    struct MockTeardownBus {
        ops: Vec<TeardownOp>,
        claim_ok: bool,
        nonblock_ok: bool,
        rx_ok: bool,
    }

    impl Default for MockTeardownBus {
        fn default() -> Self {
            Self {
                ops: Vec::new(),
                claim_ok: true,
                nonblock_ok: true,
                rx_ok: true,
            }
        }
    }

    impl Cc1101TeardownBus for MockTeardownBus {
        fn write_cc_reg(&mut self, addr: u8, val: u8) {
            self.ops.push(TeardownOp::WriteReg(addr, val));
        }

        fn strobe_cc(&mut self, cmd: u8) {
            self.ops.push(TeardownOp::Strobe(cmd));
        }

        fn wait_cc_idle(&mut self) {
            self.ops.push(TeardownOp::WaitIdle);
        }

        fn release_gdo0_line(&mut self) {
            self.ops.push(TeardownOp::ReleaseGdo0);
        }
    }

    impl Cc1101OokBus for MockTeardownBus {
        fn claim_gdo0_nonblocking(&mut self) -> Result<(), String> {
            self.ops.push(TeardownOp::ClaimGdo0);
            if !self.claim_ok {
                return Err("claim GPIO15 failed".into());
            }
            self.ops.push(TeardownOp::SetNonblocking);
            if !self.nonblock_ok {
                return Err("nonblocking failed".into());
            }
            Ok(())
        }

        fn stage_ook_rx(&mut self, _band: BandPreset) {
            self.ops.push(TeardownOp::StageRx);
        }

        fn wait_cc_rx(&mut self) -> bool {
            self.ops.push(TeardownOp::WaitRx);
            self.rx_ok
        }
    }

    #[test]
    fn quiet_gdo0_teardown_tristates_iocfg0_before_sidle_and_gpio15_release() {
        let mut bus = MockTeardownBus::default();
        quiet_gdo0_teardown(&mut bus);
        assert_eq!(
            bus.ops,
            vec![
                TeardownOp::WriteReg(REG_IOCFG0, IOCFG_HIZ),
                TeardownOp::Strobe(SIDLE),
                TeardownOp::WaitIdle,
                TeardownOp::ReleaseGdo0,
            ]
        );
    }

    #[test]
    fn enter_ook_claims_gpio15_before_0x0d_and_resets_0x2e_before_release_on_every_error() {
        let mut ok = MockTeardownBus::default();
        enter_ook_rx_on(&mut ok, BandPreset::Mhz433).unwrap();
        let at = |op: TeardownOp| ok.ops.iter().position(|x| *x == op).unwrap();
        assert!(at(TeardownOp::ClaimGdo0) < at(TeardownOp::SetNonblocking));
        assert!(
            at(TeardownOp::SetNonblocking)
                < at(TeardownOp::WriteReg(REG_IOCFG0, IOCFG_ASYNC_SERIAL))
        );

        let mut claim_err = MockTeardownBus {
            claim_ok: false,
            ..Default::default()
        };
        assert!(enter_ook_rx_on(&mut claim_err, BandPreset::Mhz433).is_err());
        assert!(!claim_err
            .ops
            .contains(&TeardownOp::WriteReg(REG_IOCFG0, IOCFG_ASYNC_SERIAL)));
        assert_eq!(
            claim_err.ops[claim_err.ops.len() - 4..],
            [
                TeardownOp::WriteReg(REG_IOCFG0, IOCFG_HIZ),
                TeardownOp::Strobe(SIDLE),
                TeardownOp::WaitIdle,
                TeardownOp::ReleaseGdo0,
            ]
        );

        let mut nb_err = MockTeardownBus {
            nonblock_ok: false,
            ..Default::default()
        };
        assert!(enter_ook_rx_on(&mut nb_err, BandPreset::Mhz433).is_err());
        assert!(!nb_err
            .ops
            .contains(&TeardownOp::WriteReg(REG_IOCFG0, IOCFG_ASYNC_SERIAL)));
        assert_eq!(
            nb_err.ops[nb_err.ops.len() - 4..],
            [
                TeardownOp::WriteReg(REG_IOCFG0, IOCFG_HIZ),
                TeardownOp::Strobe(SIDLE),
                TeardownOp::WaitIdle,
                TeardownOp::ReleaseGdo0,
            ]
        );

        let mut rx_err = MockTeardownBus {
            rx_ok: false,
            ..Default::default()
        };
        assert!(enter_ook_rx_on(&mut rx_err, BandPreset::Mhz433).is_err());
        assert_eq!(
            rx_err.ops[rx_err.ops.len() - 4..],
            [
                TeardownOp::WriteReg(REG_IOCFG0, IOCFG_HIZ),
                TeardownOp::Strobe(SIDLE),
                TeardownOp::WaitIdle,
                TeardownOp::ReleaseGdo0,
            ]
        );
    }

    #[test]
    fn ook_uart_preflight_blocks_gpio15_when_14p_uart_active() {
        assert!(check_ook_uart_preflight(false).is_ok());
        let err = check_ook_uart_preflight(true).unwrap_err();
        assert!(err.contains("GPIO15"), "{err}");
    }

    #[test]
    fn ook_async_registers_configure_ask_ook_gdo0_and_all_four_band_switches() {
        for band in BandPreset::ALL {
            let r = FifoPreset::ook_async_registers(band);
            assert_eq!(r[0x00], band.switch_path().iocfg2_gdo2);
            assert_eq!(r[0x02], 0x0D);
            assert_eq!(r[0x08], 0x32);
            assert_eq!(r[0x12], 0x30);
            assert_eq!(r[0x1B], 0x07);
            assert_eq!(r[0x1C], 0x10);
            assert_eq!(r[0x1D], 0x92);
        }
    }
}
