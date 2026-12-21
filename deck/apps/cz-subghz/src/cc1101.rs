use std::thread;
use std::time::{Duration, Instant};

use cz_cap::io::{release_as_input, GpioLine, LineMode, Spi};
use cz_cap::pins::{GPIO_CC1101_POWER_EN, GPIO_CC1101_RF_SW0, SPI_CAP_PRIMARY};
use cz_cap::{antenna_path, read_uart, CapSession, TxInterlock};

use crate::bands::{
    encode_hex, freq_to_regs, rssi_byte_to_dbm, BandPreset, FifoPacket, FifoPreset, SweepSample,
    CC1101_NREGS, SWEEP_BINS,
};

const MARC_IDLE: u8 = 0x01;
const MARC_RX: u8 = 0x0D;
const SRES: u8 = 0x30;
const SCAL: u8 = 0x33;
const SRX: u8 = 0x34;
const STX: u8 = 0x35;
const SIDLE: u8 = 0x36;
const SPWD: u8 = 0x39;
const SFRX: u8 = 0x3A;
const SFTX: u8 = 0x3B;
const SNOP: u8 = 0x3D;

const REG_IOCFG2: u8 = 0x00;
const REG_FREQ2: u8 = 0x0D;
const REG_FIFO: u8 = 0x3F;
const STATUS_PARTNUM: u8 = 0x30;
const STATUS_VERSION: u8 = 0x31;
const STATUS_RSSI: u8 = 0x34;
const STATUS_MARCSTATE: u8 = 0x35;
const STATUS_RXBYTES: u8 = 0x3B;
const STATUS_TXBYTES: u8 = 0x3A;

const PA_MODERATE: [u8; 8] = [0x00, 0x50, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];

pub struct Cc1101Radio {
    _session: CapSession,
    spi: Spi,
    rf_sw0: Option<GpioLine>,
    // Held output-high if asserted; never released back to input on CC1101+NFC Cap.
    _power_en: Option<GpioLine>,
    pub version: u8,
    pub uart_conflict: bool,
}

impl Cc1101Radio {
    pub fn open() -> Result<Self, String> {
        let mut session =
            CapSession::acquire_for("cz-subghz", "cc1101-nfc").map_err(|e| e.to_string())?;
        if session.usb_mux_otg() {
            return Err(
                "USB-C OTG Mux is OTG (GPIO23/GPIO26 disconnected); switch to Host in Cardputer HW"
                    .into(),
            );
        }
        session.enable_ext_5v(true).map_err(|e| e.to_string())?;
        if !cz_cap::spidev_nfc_present() && cz_cap::lora1262_expander_present() {
            return Err("Cap LoRa-1262 attached (expected Cap CC1101 + NFC)".into());
        }
        let uart_conflict = read_uart().live;

        let spi = Spi::open(SPI_CAP_PRIMARY, 0, 4_000_000)
            .map_err(|e| format!("open {SPI_CAP_PRIMARY}: {e}"))?;
        let mut ver = probe_version(&spi);
        let mut power_en = None;
        if ver == 0 {
            if let Ok(line) = GpioLine::request(
                GPIO_CC1101_POWER_EN,
                LineMode::Output(true),
                "cz-subghz-pwr",
            ) {
                thread::sleep(Duration::from_millis(30));
                ver = probe_version(&spi);
                power_en = Some(line);
            }
        }
        if ver == 0 {
            drop(power_en);
            if !cz_cap::spidev_nfc_present() {
                release_as_input(GPIO_CC1101_POWER_EN);
            }
            return Err("no CC1101 answered on /dev/spidev0.1".into());
        }
        session.retain_shared_spi0_rail();

        let radio = Self {
            _session: session,
            spi,
            rf_sw0: None,
            _power_en: power_en,
            version: ver,
            uart_conflict,
        };
        radio.reset();
        Ok(radio)
    }

    fn strobe(&self, cmd: u8) -> u8 {
        let mut b = [cmd];
        let _ = self.spi.xfer(&mut b);
        b[0]
    }

    fn read_status(&self, addr: u8) -> u8 {
        let mut b = [0xC0 | addr, 0];
        let _ = self.spi.xfer(&mut b);
        b[1]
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

    fn apply_regs(&self, regs: &[u8; CC1101_NREGS]) {
        // Skip 0x29..=0x2B (FSTEST/PTEST/AGCTEST).
        self.write_burst(0x00, &regs[..0x29]);
        self.write_burst(0x2C, &regs[0x2C..CC1101_NREGS]);
        self.write_burst(0x3E, &PA_MODERATE);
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

    pub fn sweep_band(&mut self, band: BandPreset) -> Result<SweepSample, String> {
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

    pub fn tx_test_beacon(
        &mut self,
        band: BandPreset,
        preset: FifoPreset,
        interlock: &TxInterlock,
        stealth_active: bool,
    ) -> Result<(), String> {
        interlock
            .check_tx(band.antenna_label(), stealth_active)
            .map_err(|e| e.to_string())?;
        if self.uart_conflict {
            return Err("TX blocked: disable 14P Cap UART (GPIO14 RF_SW0 conflict)".into());
        }
        self.wait_ready();
        self.idle();
        let regs = preset.registers(band);
        self.apply_regs(&regs);
        let _ = self.apply_rf_switch(band.center_hz());
        if self.rf_sw0.is_none() {
            return Err("TX blocked: GPIO14 RF_SW0 unavailable".into());
        }
        self.strobe(SFTX);
        let payload = b"CZ-PING";
        let mut frame = Vec::with_capacity(payload.len() + 1);
        frame.push(payload.len() as u8);
        frame.extend_from_slice(payload);
        self.write_burst(REG_FIFO, &frame);
        self.strobe(SCAL);
        let _ = self.wait_state(MARC_IDLE, Duration::from_millis(5));
        self.strobe(STX);
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(120) {
            if (self.read_status(STATUS_TXBYTES) & 0x7F) == 0 && self.marcstate() == MARC_IDLE {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        self.idle();
        self.enter_fifo_rx(band, preset)?;
        Ok(())
    }
}

impl Drop for Cc1101Radio {
    fn drop(&mut self) {
        self.idle();
        self.strobe(SPWD);
        // Release RF_SW0 (GPIO14) only; never touch GPIO26 POWER_EN.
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
