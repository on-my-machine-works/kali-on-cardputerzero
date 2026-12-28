use std::thread;
use std::time::{Duration, Instant};

use cz_cap::io::{release_as_input, GpioLine, I2cDev, LineMode, Spi};
use cz_cap::pi4ioe::{is_valid_chip_id, ExpanderRegs, Pi4ioe};
use cz_cap::pins::{
    GPIO_LORA_BUSY, GPIO_LORA_DIO1, GPIO_LORA_RST, I2C_BUS, PI4IOE_ADDR, SPI_CAP_PRIMARY,
};
use cz_cap::{CapSession, TxInterlock};
use serde::{Deserialize, Serialize};

use crate::decoder::{decode_payload, encode_hex, LoraPacket};

pub const FREQ_PRESETS_MHZ: &[f32] = &[
    868.1, 869.525, 869.618, 903.9, 906.875, 910.525, 915.0, 923.2,
];
pub const SF_PRESETS: &[u8] = &[7, 8, 9, 10, 11, 12];
pub const BW_PRESETS_KHZ: &[f32] = &[62.5, 125.0, 250.0, 500.0];
pub const SYNC_PRESETS: &[(u8, &str)] = &[(0x12, "Priv/MC"), (0x34, "LoRaWAN"), (0x2B, "Mesh")];

pub const US915_FSB2_HOP_HZ: [u32; 8] = [
    903_900_000,
    904_100_000,
    904_300_000,
    904_500_000,
    904_700_000,
    904_900_000,
    905_100_000,
    905_300_000,
];

pub const EU868_MULTI_HOP_HZ: [u32; 8] = [
    868_100_000,
    868_300_000,
    868_500_000,
    867_100_000,
    867_300_000,
    867_500_000,
    867_700_000,
    867_900_000,
];

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HopPlan {
    #[default]
    Off,
    Us915Fsb2,
    Eu868Multi,
}

impl HopPlan {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Us915Fsb2,
            Self::Us915Fsb2 => Self::Eu868Multi,
            Self::Eu868Multi => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off (Fixed)",
            Self::Us915Fsb2 => "US915 FSB2 (8ch)",
            Self::Eu868Multi => "EU868 Multi (8ch)",
        }
    }

    pub fn spark_label(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Us915Fsb2 => Some("HOP 903.9-905.3M"),
            Self::Eu868Multi => Some("HOP 867.1-868.5M"),
        }
    }

    pub fn channels_hz(self) -> Option<&'static [u32; 8]> {
        match self {
            Self::Off => None,
            Self::Us915Fsb2 => Some(&US915_FSB2_HOP_HZ),
            Self::Eu868Multi => Some(&EU868_MULTI_HOP_HZ),
        }
    }

    pub fn base_config(self) -> Option<RadioConfig> {
        match self {
            Self::Off => None,
            Self::Us915Fsb2 => Some(RadioConfig {
                freq_mhz: 903.9,
                sf: 7,
                bw_khz: 125.0,
                sync_word: 0x34,
            }),
            Self::Eu868Multi => Some(RadioConfig {
                freq_mhz: 868.1,
                sf: 7,
                bw_khz: 125.0,
                sync_word: 0x34,
            }),
        }
    }
}

const CMD_SET_SLEEP: u8 = 0x84;
const CMD_SET_STANDBY: u8 = 0x80;
const CMD_SET_TX: u8 = 0x83;
const CMD_SET_RX: u8 = 0x82;
const CMD_SET_PACKET_TYPE: u8 = 0x8A;
const CMD_SET_RF_FREQ: u8 = 0x86;
const CMD_SET_PA_CONFIG: u8 = 0x95;
const CMD_SET_TX_PARAMS: u8 = 0x8E;
const CMD_SET_BUF_BASE_ADDR: u8 = 0x8F;
const CMD_SET_MOD_PARAMS: u8 = 0x8B;
const CMD_SET_PKT_PARAMS: u8 = 0x8C;
const CMD_SET_DIO_IRQ_PARAMS: u8 = 0x08;
const CMD_SET_DIO2_RF_SW: u8 = 0x9D;
const CMD_SET_DIO3_TCXO: u8 = 0x97;
const CMD_SET_REGULATOR_MODE: u8 = 0x96;
const CMD_CALIBRATE: u8 = 0x89;
const CMD_CALIBRATE_IMAGE: u8 = 0x98;
const CMD_WRITE_REG: u8 = 0x0D;
const CMD_WRITE_BUFFER: u8 = 0x0E;
const CMD_READ_BUFFER: u8 = 0x1E;
const CMD_GET_STATUS: u8 = 0xC0;
const CMD_GET_IRQ_STATUS: u8 = 0x12;
const CMD_CLEAR_IRQ_STATUS: u8 = 0x02;
const CMD_GET_RX_BUF_STATUS: u8 = 0x13;
const CMD_GET_PACKET_STATUS: u8 = 0x14;
const CMD_GET_RSSI_INST: u8 = 0x15;
const CMD_GET_DEVICE_ERRORS: u8 = 0x17;
const CMD_CLEAR_DEVICE_ERRORS: u8 = 0x07;

const IRQ_TX_DONE: u16 = 0x0001;
const IRQ_RX_DONE: u16 = 0x0002;
const IRQ_CRC_ERR: u16 = 0x0040;
const IRQ_TIMEOUT: u16 = 0x0200;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RadioConfig {
    pub freq_mhz: f32,
    pub sf: u8,
    pub bw_khz: f32,
    pub sync_word: u8,
}

impl Default for RadioConfig {
    fn default() -> Self {
        Self {
            freq_mhz: 915.0,
            sf: 7,
            bw_khz: 125.0,
            sync_word: 0x12,
        }
    }
}

impl RadioConfig {
    pub fn freq_hz(self) -> u32 {
        (self.freq_mhz * 1_000_000.0).round() as u32
    }

    pub fn bw_label(self) -> String {
        if (self.bw_khz - self.bw_khz.round()).abs() < 0.05 {
            format!("{:.0} kHz", self.bw_khz)
        } else {
            format!("{:.1} kHz", self.bw_khz)
        }
    }

    pub fn sync_label(self) -> &'static str {
        SYNC_PRESETS
            .iter()
            .find(|(w, _)| *w == self.sync_word)
            .map(|(_, l)| *l)
            .unwrap_or("Custom")
    }

    pub fn rf_freq_reg(self) -> u32 {
        (((self.freq_hz() as u64) << 25) / 32_000_000) as u32
    }

    pub fn cal_image_range(self) -> (u8, u8) {
        if self.freq_hz() < 890_000_000 {
            (0xD7, 0xDB)
        } else {
            (0xE1, 0xE9)
        }
    }

    /// SX1262 `SetModulationParams` LoRa BW byte (`0x03` = 62.5 kHz, `0x04` = 125 kHz,
    /// `0x05` = 250 kHz, `0x06` = 500 kHz).
    pub fn bw_param(self) -> u8 {
        if self.bw_khz < 90.0 {
            0x03
        } else if self.bw_khz < 190.0 {
            0x04
        } else if self.bw_khz < 375.0 {
            0x05
        } else {
            0x06
        }
    }

    /// Enable LDRO whenever LoRa symbol time >= 16.38 ms (`SF10+` @ 62.5 kHz,
    /// `SF11+` @ 125 kHz, `SF12` @ 250 kHz).
    pub fn ldro(self) -> u8 {
        let low = (self.bw_khz < 90.0 && self.sf >= 10)
            || ((90.0..190.0).contains(&self.bw_khz) && self.sf >= 11)
            || ((190.0..375.0).contains(&self.bw_khz) && self.sf >= 12);
        u8::from(low)
    }

    pub fn sync_word_bytes(self) -> [u8; 2] {
        [
            (self.sync_word & 0xF0) | 0x04,
            ((self.sync_word & 0x0F) << 4) | 0x04,
        ]
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct HardwareStatus {
    pub legacy_no_expander: bool,
    pub pi4ioe_before: Option<ExpanderRegs>,
    pub pi4ioe_enabled: Option<ExpanderRegs>,
    pub p0_only_preserved: bool,
    pub status_byte: u8,
    pub mode: String,
    pub device_errors: u16,
    pub rssi_inst_dbm: i16,
}

fn mode_name(status: u8) -> &'static str {
    match (status >> 4) & 0x07 {
        2 => "STDBY_RC",
        3 => "STDBY_XOSC",
        4 => "FS",
        5 => "RX",
        6 => "TX",
        _ => "UNKNOWN",
    }
}

pub struct Sx1262Radio {
    _session: CapSession,
    spi: Spi,
    busy: GpioLine,
    rst: Option<GpioLine>,
    _dio1: Option<GpioLine>,
    expander: Option<(Pi4ioe<I2cDev>, ExpanderRegs, ExpanderRegs)>,
    pub legacy_no_expander: bool,
}

impl Sx1262Radio {
    /// Never loads `spi0-spidev2-gpio22-overlay`: GPIO22 is SX1262 BUSY.
    pub fn open(cfg: RadioConfig) -> Result<Self, String> {
        let mut session =
            CapSession::acquire_for("cz-loramon", "lora1262").map_err(|e| e.to_string())?;
        if session.usb_mux_otg() {
            return Err(
                "USB-C OTG Mux is OTG (GPIO23/GPIO26 disconnected); switch to Host in Cardputer HW"
                    .into(),
            );
        }
        session.enable_ext_5v(true).map_err(|e| e.to_string())?;
        if cz_cap::spidev_nfc_present() {
            return Err("Cap CC1101 + NFC attached (expected Cap LoRa-1262)".into());
        }

        let mut expander = None;
        let mut legacy_no_expander = false;
        if let Ok(dev) = I2cDev::open(I2C_BUS, PI4IOE_ADDR) {
            let mut exp = Pi4ioe::new(dev);
            if let Ok(before) = exp.read_state() {
                if is_valid_chip_id(before.chip_id) {
                    exp.enable_lora_rf_path()
                        .map_err(|e| format!("PI4IOE P0 enable: {e}"))?;
                    let enabled = exp
                        .read_state()
                        .map_err(|e| format!("PI4IOE verify: {e}"))?;
                    expander = Some((exp, before, enabled));
                } else {
                    legacy_no_expander = true;
                }
            } else {
                legacy_no_expander = true;
            }
        } else {
            legacy_no_expander = true;
        }

        let spi = Spi::open(SPI_CAP_PRIMARY, 0, 2_000_000)
            .map_err(|e| format!("open {SPI_CAP_PRIMARY}: {e}"))?;
        if legacy_no_expander {
            let mut nop = [0x3D];
            let _ = spi.xfer(&mut nop);
            thread::sleep(Duration::from_micros(300));
            let mut part = [0xF0, 0x00];
            let mut ver = [0xF1, 0x00];
            if spi.xfer(&mut part).is_ok()
                && spi.xfer(&mut ver).is_ok()
                && part[1] == 0x00
                && ver[1] != 0x00
                && ver[1] != 0xFF
            {
                return Err("Cap CC1101 + NFC attached (expected Cap LoRa-1262)".into());
            }
        }
        // Pulled down, so that a missing radio does not look like a busy one.
        let busy = GpioLine::request(GPIO_LORA_BUSY, LineMode::InputPullDown, "cz-lora-busy")
            .map_err(|e| format!("GPIO{GPIO_LORA_BUSY} BUSY: {e}"))?;
        let rst = GpioLine::request(GPIO_LORA_RST, LineMode::Output(true), "cz-lora-rst")
            .map_err(|e| format!("GPIO{GPIO_LORA_RST} RST: {e}"))?;
        let dio1 = GpioLine::request(GPIO_LORA_DIO1, LineMode::Input, "cz-lora-dio1").ok();

        let mut radio = Self {
            _session: session,
            spi,
            busy,
            rst: Some(rst),
            _dio1: dio1,
            expander,
            legacy_no_expander,
        };
        radio.hardware_reset()?;
        let st = radio.status_byte()?;
        if st == 0x00 || st == 0xFF {
            return Err("no SX1262 LoRa radio detected on /dev/spidev0.1".into());
        }
        radio.configure(cfg)?;
        Ok(radio)
    }

    fn wait_busy(&self, timeout_ms: u64) -> Result<(), String> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(timeout_ms) {
            if !self.busy.get().unwrap_or(true) {
                return Ok(());
            }
            thread::sleep(Duration::from_micros(200));
        }
        Err("SX1262 BUSY timeout".into())
    }

    fn cmd(&self, buf: &mut [u8]) -> Result<(), String> {
        self.wait_busy(200)?;
        self.spi.xfer(buf).map_err(|e| format!("spi xfer: {e}"))?;
        Ok(())
    }

    fn hardware_reset(&self) -> Result<(), String> {
        let rst = self.rst.as_ref().ok_or("SX1262 RST line closed")?;
        rst.set(false).map_err(|e| e.to_string())?;
        thread::sleep(Duration::from_millis(2));
        rst.set(true).map_err(|e| e.to_string())?;
        thread::sleep(Duration::from_millis(10));
        self.wait_busy(200)
    }

    pub fn configure(&mut self, cfg: RadioConfig) -> Result<(), String> {
        // STDBY_RC
        self.cmd(&mut [CMD_SET_STANDBY, 0x00])?;
        // DC-DC regulator
        self.cmd(&mut [CMD_SET_REGULATOR_MODE, 0x01])?;
        // 1.8V TCXO on DIO3 with 5 ms delay (320 * 15.625 us = 0x000140)
        self.cmd(&mut [CMD_SET_DIO3_TCXO, 0x02, 0x00, 0x01, 0x40])?;
        thread::sleep(Duration::from_millis(6));
        self.cmd(&mut [CMD_CLEAR_DEVICE_ERRORS, 0x00, 0x00])?;
        self.cmd(&mut [CMD_CALIBRATE, 0x7F])?;
        thread::sleep(Duration::from_millis(5));
        self.wait_busy(200)?;
        // DIO2 controls internal RF TX/RX switch
        self.cmd(&mut [CMD_SET_DIO2_RF_SW, 0x01])?;
        // LoRa modem
        self.cmd(&mut [CMD_SET_PACKET_TYPE, 0x01])?;
        let (f1, f2) = cfg.cal_image_range();
        self.cmd(&mut [CMD_CALIBRATE_IMAGE, f1, f2])?;
        self.wait_busy(200)?;
        let rf = cfg.rf_freq_reg().to_be_bytes();
        self.cmd(&mut [CMD_SET_RF_FREQ, rf[0], rf[1], rf[2], rf[3]])?;
        self.cmd(&mut [CMD_SET_BUF_BASE_ADDR, 0x00, 0x00])?;
        self.cmd(&mut [
            CMD_SET_MOD_PARAMS,
            cfg.sf,
            cfg.bw_param(),
            0x01, // CR 4/5
            cfg.ldro(),
        ])?;
        self.cmd(&mut [CMD_SET_PKT_PARAMS, 0x00, 0x08, 0x00, 0xFF, 0x01, 0x00])?;
        let sw = cfg.sync_word_bytes();
        self.cmd(&mut [CMD_WRITE_REG, 0x07, 0x40, sw[0], sw[1]])?;
        let irq = IRQ_TX_DONE | IRQ_RX_DONE | IRQ_CRC_ERR | IRQ_TIMEOUT;
        let ib = irq.to_be_bytes();
        self.cmd(&mut [
            CMD_SET_DIO_IRQ_PARAMS,
            ib[0],
            ib[1],
            ib[0],
            ib[1],
            0x00,
            0x00,
            0x00,
            0x00,
        ])?;
        self.cmd(&mut [CMD_CLEAR_IRQ_STATUS, 0xFF, 0xFF])?;
        self.cmd(&mut [CMD_SET_RX, 0xFF, 0xFF, 0xFF])?;
        thread::sleep(Duration::from_millis(5));
        Ok(())
    }

    pub fn hop_to_freq_hz(&self, freq_hz: u32) -> Result<RadioConfig, String> {
        self.cmd(&mut [CMD_SET_STANDBY, 0x00])?;
        let rf = ((((freq_hz as u64) << 25) / 32_000_000) as u32).to_be_bytes();
        self.cmd(&mut [CMD_SET_RF_FREQ, rf[0], rf[1], rf[2], rf[3]])?;
        self.cmd(&mut [CMD_CLEAR_IRQ_STATUS, 0xFF, 0xFF])?;
        self.cmd(&mut [CMD_SET_RX, 0xFF, 0xFF, 0xFF])?;
        Ok(RadioConfig {
            freq_mhz: freq_hz as f32 / 1_000_000.0,
            sf: 7,
            bw_khz: 125.0,
            sync_word: 0x34,
        })
    }

    pub fn status_byte(&self) -> Result<u8, String> {
        let mut b = [CMD_GET_STATUS, 0x00];
        self.cmd(&mut b)?;
        Ok(b[1])
    }

    pub fn device_errors(&self) -> Result<u16, String> {
        let mut b = [CMD_GET_DEVICE_ERRORS, 0x00, 0x00, 0x00];
        self.cmd(&mut b)?;
        Ok(u16::from_be_bytes([b[2], b[3]]))
    }

    pub fn rssi_inst_dbm(&self) -> Result<i16, String> {
        let mut b = [CMD_GET_RSSI_INST, 0x00, 0x00];
        self.cmd(&mut b)?;
        Ok(-((b[2] as i16) / 2))
    }

    pub fn inspect(&self) -> Result<HardwareStatus, String> {
        let st = self.status_byte()?;
        let errs = self.device_errors()?;
        let rssi = self.rssi_inst_dbm()?;
        let (before, enabled, preserved) = match &self.expander {
            Some((_, b, e)) => {
                let p = (e.io_dir & 0xFE) == (b.io_dir & 0xFE)
                    && (e.out_hiz & 0xFE) == (b.out_hiz & 0xFE)
                    && (e.out_state & 0xFE) == (b.out_state & 0xFE)
                    && (e.io_dir & 0x01) == 0x01
                    && (e.out_hiz & 0x01) == 0x00
                    && (e.out_state & 0x01) == 0x01;
                (Some(*b), Some(*e), p)
            }
            None => (None, None, self.legacy_no_expander),
        };
        Ok(HardwareStatus {
            legacy_no_expander: self.legacy_no_expander,
            pi4ioe_before: before,
            pi4ioe_enabled: enabled,
            p0_only_preserved: preserved,
            status_byte: st,
            mode: mode_name(st).into(),
            device_errors: errs,
            rssi_inst_dbm: rssi,
        })
    }

    pub fn poll_rx(&self, cfg: RadioConfig) -> Option<LoraPacket> {
        let mut irq_buf = [CMD_GET_IRQ_STATUS, 0x00, 0x00, 0x00];
        if self.cmd(&mut irq_buf).is_err() {
            return None;
        }
        let irq = u16::from_be_bytes([irq_buf[2], irq_buf[3]]);
        if (irq & (IRQ_RX_DONE | IRQ_CRC_ERR | IRQ_TIMEOUT)) == 0 {
            return None;
        }
        let crc_ok = (irq & IRQ_CRC_ERR) == 0;
        let _ = self.cmd(&mut [CMD_CLEAR_IRQ_STATUS, 0xFF, 0xFF]);
        if (irq & IRQ_RX_DONE) == 0 {
            return None;
        }
        let mut rxst = [CMD_GET_RX_BUF_STATUS, 0x00, 0x00, 0x00];
        if self.cmd(&mut rxst).is_err() {
            return None;
        }
        let len = rxst[2] as usize;
        let offset = rxst[3];
        if len == 0 {
            return None;
        }
        let mut pktst = [CMD_GET_PACKET_STATUS, 0x00, 0x00, 0x00, 0x00];
        let _ = self.cmd(&mut pktst);
        let rssi_dbm = -((pktst[2] as i16) / 2);
        let snr_db = (pktst[3] as i8 as f32) / 4.0;

        let mut rbuf = vec![0u8; len + 3];
        rbuf[0] = CMD_READ_BUFFER;
        rbuf[1] = offset;
        if self.cmd(&mut rbuf).is_err() {
            return None;
        }
        let payload = rbuf[3..].to_vec();
        let payload_hex = encode_hex(&payload);
        let decoded = decode_payload(&payload, cfg.sync_word);
        Some(LoraPacket {
            ts: utc_hms(),
            freq_hz: cfg.freq_hz(),
            freq_mhz: cfg.freq_mhz,
            sf: cfg.sf,
            bw_khz: cfg.bw_khz,
            sync_word: cfg.sync_word,
            rssi_dbm,
            snr_db,
            crc_ok,
            payload,
            payload_hex,
            decoded,
        })
    }

    pub fn tx_ping(
        &mut self,
        cfg: RadioConfig,
        interlock: &TxInterlock,
        passive: bool,
    ) -> Result<(), String> {
        interlock
            .check_tx("868/915 MHz", passive)
            .map_err(|e| e.to_string())?;
        let payload = b"CZ-LORA-PING";
        self.cmd(&mut [CMD_SET_STANDBY, 0x00])?;
        self.cmd(&mut [CMD_SET_PA_CONFIG, 0x04, 0x07, 0x00, 0x01])?;
        self.cmd(&mut [CMD_SET_TX_PARAMS, 14, 0x04])?;
        self.cmd(&mut [
            CMD_SET_PKT_PARAMS,
            0x00,
            0x08,
            0x00,
            payload.len() as u8,
            0x01,
            0x00,
        ])?;
        let mut wbuf = Vec::with_capacity(payload.len() + 2);
        wbuf.push(CMD_WRITE_BUFFER);
        wbuf.push(0x00);
        wbuf.extend_from_slice(payload);
        self.cmd(&mut wbuf)?;
        self.cmd(&mut [CMD_CLEAR_IRQ_STATUS, 0xFF, 0xFF])?;
        self.cmd(&mut [CMD_SET_TX, 0x00, 0x00, 0x00])?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(800) {
            let mut irq_buf = [CMD_GET_IRQ_STATUS, 0x00, 0x00, 0x00];
            if self.cmd(&mut irq_buf).is_ok()
                && (u16::from_be_bytes([irq_buf[2], irq_buf[3]]) & IRQ_TX_DONE) != 0
            {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.cmd(&mut [CMD_CLEAR_IRQ_STATUS, 0xFF, 0xFF]);
        self.configure(cfg)
    }
}

impl Drop for Sx1262Radio {
    fn drop(&mut self) {
        let _ = self.cmd(&mut [CMD_SET_STANDBY, 0x00]);
        let _ = self.cmd(&mut [CMD_SET_SLEEP, 0x00]);
        if let Some((mut exp, before, _)) = self.expander.take() {
            let _ = exp.restore_state(&before);
        }
        drop(self.rst.take());
        release_as_input(GPIO_LORA_RST);
    }
}

pub fn utc_hms() -> String {
    format!("{}Z", cz_cap::gpsd::utc_hms_now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_sx1262_freq_sync_and_ldro() {
        let cfg = RadioConfig::default();
        assert_eq!(cfg.freq_hz(), 915_000_000);
        assert_eq!(cfg.cal_image_range(), (0xE1, 0xE9));
        assert_eq!(cfg.sync_word_bytes(), [0x14, 0x24]);
        assert_eq!(cfg.ldro(), 0);

        let lw = RadioConfig {
            freq_mhz: 868.1,
            sf: 12,
            bw_khz: 125.0,
            sync_word: 0x34,
        };
        assert_eq!(lw.cal_image_range(), (0xD7, 0xDB));
        assert_eq!(lw.sync_word_bytes(), [0x34, 0x44]);
        assert_eq!(lw.bw_param(), 0x04);
        assert_eq!(lw.ldro(), 1);

        let mc_eu = RadioConfig {
            freq_mhz: 869.618,
            sf: 8,
            bw_khz: 62.5,
            sync_word: 0x12,
        };
        assert_eq!(mc_eu.bw_param(), 0x03);
        assert_eq!(mc_eu.bw_label(), "62.5 kHz");
        assert_eq!(mc_eu.ldro(), 0);
        assert_eq!(RadioConfig { sf: 10, ..mc_eu }.ldro(), 1);
    }
}
