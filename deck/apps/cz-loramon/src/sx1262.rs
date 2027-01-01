use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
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

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct HopStop {
    pub hz: u32,
    /// The spreading factor that is used there. `None` takes the one of the base config.
    pub sf: Option<u8>,
}

/// Where the 250 kHz presets of Meshtastic meet by default. The firmware takes the slot from a
/// hash of the preset's name, and each preset has its own spreading factor.
pub const MESH_US915_HOP: [HopStop; 5] = [
    mesh_stop(906_875_000, 11), // LongFast
    mesh_stop(914_875_000, 10), // MediumSlow
    mesh_stop(913_125_000, 9),  // MediumFast
    mesh_stop(920_625_000, 8),  // ShortSlow
    mesh_stop(918_875_000, 7),  // ShortFast
];

/// The band of the EU has room for one slot of 250 kHz, which all presets share.
pub const MESH_EU868_HOP: [HopStop; 5] = [
    mesh_stop(869_525_000, 11),
    mesh_stop(869_525_000, 10),
    mesh_stop(869_525_000, 9),
    mesh_stop(869_525_000, 8),
    mesh_stop(869_525_000, 7),
];

const fn mesh_stop(hz: u32, sf: u8) -> HopStop {
    HopStop { hz, sf: Some(sf) }
}

const fn uplink_stops(hz: [u32; 8]) -> [HopStop; 8] {
    let mut out = [HopStop { hz: 0, sf: None }; 8];
    let mut i = 0;
    while i < 8 {
        out[i].hz = hz[i];
        i += 1;
    }
    out
}

pub const US915_FSB2_HOP: [HopStop; 8] = uplink_stops([
    903_900_000,
    904_100_000,
    904_300_000,
    904_500_000,
    904_700_000,
    904_900_000,
    905_100_000,
    905_300_000,
]);

pub const EU868_MULTI_HOP: [HopStop; 8] = uplink_stops([
    868_100_000,
    868_300_000,
    868_500_000,
    867_100_000,
    867_300_000,
    867_500_000,
    867_700_000,
    867_900_000,
]);

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HopPlan {
    #[default]
    Off,
    MeshUs915,
    MeshEu868,
    Us915Fsb2,
    Eu868Multi,
}

impl HopPlan {
    pub const ALL: [Self; 5] = [
        Self::Off,
        Self::MeshUs915,
        Self::MeshEu868,
        Self::Us915Fsb2,
        Self::Eu868Multi,
    ];

    pub fn next(self, delta: i32) -> Self {
        let at = Self::ALL.iter().position(|p| *p == self).unwrap_or(0) as i32;
        Self::ALL[(at + delta).rem_euclid(Self::ALL.len() as i32) as usize]
    }

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "off" => Self::Off,
            "mesh-us" => Self::MeshUs915,
            "mesh-eu" => Self::MeshEu868,
            "lorawan-us" => Self::Us915Fsb2,
            "lorawan-eu" => Self::Eu868Multi,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off (Fixed)",
            Self::MeshUs915 => "Mesh US915",
            Self::MeshEu868 => "Mesh EU868",
            Self::Us915Fsb2 => "LoRaWAN US915",
            Self::Eu868Multi => "LoRaWAN EU868",
        }
    }

    /// What the plan covers, for the line under the signal graph.
    pub fn span_label(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::MeshUs915 => Some("906-921M"),
            Self::MeshEu868 => Some("869.525M"),
            Self::Us915Fsb2 => Some("903.9-905.3M"),
            Self::Eu868Multi => Some("867.1-868.5M"),
        }
    }

    pub fn stops(self) -> &'static [HopStop] {
        match self {
            Self::Off => &[],
            Self::MeshUs915 => &MESH_US915_HOP,
            Self::MeshEu868 => &MESH_EU868_HOP,
            Self::Us915Fsb2 => &US915_FSB2_HOP,
            Self::Eu868Multi => &EU868_MULTI_HOP,
        }
    }

    pub fn has_own_sf(self) -> bool {
        self.stops().iter().any(|s| s.sf.is_some())
    }

    /// The radio settings of stop `step`, which counts on and on. All that the plan does not say
    /// comes from `base`.
    pub fn config_at(self, step: usize, base: RadioConfig) -> RadioConfig {
        let stops = self.stops();
        let Some(stop) = stops.get(step % stops.len().max(1)) else {
            return base;
        };
        RadioConfig {
            sf: stop.sf.unwrap_or(base.sf),
            ..base.on_hz(stop.hz)
        }
    }

    pub fn base_config(self) -> Option<RadioConfig> {
        let first = self.stops().first()?;
        let base = if self.has_own_sf() {
            RadioConfig {
                freq_mhz: 0.0,
                sf: 11,
                bw_khz: 250.0,
                sync_word: 0x2B,
            }
        } else {
            RadioConfig {
                freq_mhz: 0.0,
                sf: 7,
                bw_khz: 125.0,
                sync_word: 0x34,
            }
        };
        Some(base.on_hz(first.hz))
    }
}

const CMD_SET_SLEEP: u8 = 0x84;
const CMD_SET_STANDBY: u8 = 0x80;
const CMD_SET_TX: u8 = 0x83;
const CMD_SET_RX: u8 = 0x82;
const CMD_SET_CAD: u8 = 0xC5;
const CMD_SET_CAD_PARAMS: u8 = 0x88;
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
const IRQ_PREAMBLE_DETECTED: u16 = 0x0004;
const IRQ_HEADER_VALID: u16 = 0x0010;
const IRQ_HEADER_ERR: u16 = 0x0020;
const IRQ_CRC_ERR: u16 = 0x0040;
const IRQ_CAD_DONE: u16 = 0x0080;
const IRQ_CAD_DETECTED: u16 = 0x0100;
const IRQ_TIMEOUT: u16 = 0x0200;
const IRQ_RX_END: u16 = IRQ_RX_DONE | IRQ_CRC_ERR | IRQ_TIMEOUT;
/// What the chip reports at all.
const IRQ_WANTED: u16 = IRQ_TX_DONE
    | IRQ_RX_END
    | IRQ_PREAMBLE_DETECTED
    | IRQ_HEADER_VALID
    | IRQ_HEADER_ERR
    | IRQ_CAD_DONE
    | IRQ_CAD_DETECTED;
const IRQ_ON_DIO1: u16 = IRQ_TX_DONE | IRQ_RX_END;

/// One tick of the chip's timeouts is 15.625 us.
const TICKS_PER_MS: u64 = 64;
/// The TCXO starts again for each scan, see `configure`.
const TCXO_START_US: u64 = 5_000;
const HOLD_POLL: Duration = Duration::from_millis(2);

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
    /// An `f32` in this band is exact to about 60 Hz, and channels are multiples of 100 Hz.
    pub fn freq_hz(self) -> u32 {
        (f64::from(self.freq_mhz) * 10_000.0).round() as u32 * 100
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

    pub fn on_hz(self, freq_hz: u32) -> Self {
        Self {
            freq_mhz: (f64::from(freq_hz) / 1_000_000.0) as f32,
            ..self
        }
    }

    pub fn modem_label(self, own_sf: bool) -> String {
        let sf = if own_sf {
            "SF7-11".into()
        } else {
            format!("SF{}", self.sf)
        };
        format!("{sf} BW{} SW:0x{:02X}", self.bw_khz, self.sync_word)
    }

    pub fn symbol_us(self) -> u64 {
        ((1u64 << self.sf) as f64 * 1_000.0 / f64::from(self.bw_khz)) as u64
    }

    /// The time from a valid header to the end of the longest packet, with the strongest coding.
    fn longest_payload_us(self) -> u64 {
        let sf = i64::from(self.sf);
        let bits = 8 * 255 - 4 * sf + 44;
        let per_block = 4 * (sf - 2 * i64::from(self.ldro()));
        let blocks = (bits + per_block - 1) / per_block;
        (blocks * 8 + 8) as u64 * self.symbol_us()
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

/// How a channel is checked for a LoRa symbol, with the values that Semtech gives for this.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct CadScan {
    symbols: u8,
    det_peak: u8,
}

const CAD_DET_MIN: u8 = 10;
/// Goes on to receive when there is a symbol, else to standby.
const CAD_EXIT_RX: u8 = 0x01;

impl CadScan {
    fn of(cfg: RadioConfig) -> Self {
        if cfg.sf <= 8 {
            Self {
                symbols: 2,
                det_peak: 22,
            }
        } else {
            Self {
                symbols: 4,
                det_peak: cfg.sf + 13,
            }
        }
    }

    fn duration(self, cfg: RadioConfig) -> Duration {
        // The chip works on the last symbol for about half a symbol more.
        let half_symbols = u64::from(self.symbols) * 2 + 1;
        Duration::from_micros(TCXO_START_US + half_symbols * cfg.symbol_us() / 2)
    }

    fn command(self, cfg: RadioConfig) -> [u8; 8] {
        let hold = HopHold::new(cfg, 0);
        let ticks = ((hold.preamble_us + hold.header_us) / 1_000 + 20) * TICKS_PER_MS;
        let t = (ticks.min(0x00FF_FFFE) as u32).to_be_bytes();
        // The number of symbols is a power of two, and the chip takes the power.
        let power = self.symbols.trailing_zeros() as u8;
        [
            CMD_SET_CAD_PARAMS,
            power,
            self.det_peak,
            CAD_DET_MIN,
            CAD_EXIT_RX,
            t[1],
            t[2],
            t[3],
        ]
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HoldStep {
    /// Something is on the air: stay.
    Keep,
    Ended,
    /// It was noise, or a packet for another modem.
    Release,
}

/// Follows a transmission on a hop channel. Each sign of it gives it more time, and without the
/// next one the hopper goes on.
#[derive(Copy, Clone, Debug)]
pub struct HopHold {
    until_us: u64,
    seen: u16,
    preamble_us: u64,
    header_us: u64,
    packet_us: u64,
}

impl HopHold {
    pub fn new(cfg: RadioConfig, now_us: u64) -> Self {
        let symbol = cfg.symbol_us();
        let preamble_us = 10 * symbol + 10_000;
        Self {
            until_us: now_us + preamble_us,
            seen: 0,
            preamble_us,
            // The usual preambles have 8 or 16 symbols, and the header 8.
            header_us: 40 * symbol + 10_000,
            packet_us: cfg.longest_payload_us() + 20_000,
        }
    }

    pub fn step(&mut self, irq: u16, now_us: u64) -> HoldStep {
        if irq & IRQ_RX_END != 0 {
            return HoldStep::Ended;
        }
        if irq & IRQ_HEADER_ERR != 0 {
            return HoldStep::Release;
        }
        let new = irq & !self.seen;
        self.seen |= irq;
        if new & IRQ_HEADER_VALID != 0 {
            self.until_us = now_us + self.packet_us;
        } else if new & IRQ_PREAMBLE_DETECTED != 0 && self.seen & IRQ_HEADER_VALID == 0 {
            self.until_us = now_us + self.header_us;
        }
        if now_us < self.until_us {
            HoldStep::Keep
        } else {
            HoldStep::Release
        }
    }
}

#[derive(Debug, Default)]
pub struct HopVisit {
    /// There was a LoRa symbol, so the radio stayed for it.
    pub held: bool,
    pub packet: Option<LoraPacket>,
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
    /// The spreading factor and bandwidth that the modem has, so that a hop writes only a change.
    modem: Cell<(u8, u8)>,
}

impl Sx1262Radio {
    /// Never loads `spi0-spidev2-gpio22-overlay`: GPIO22 is SX1262 BUSY.
    pub fn open(cfg: RadioConfig) -> Result<Self, String> {
        let mut session =
            CapSession::acquire_for("cz-loramon", "lora1262").map_err(|e| e.to_string())?;
        if session.usb_mux_otg() {
            return Err(
                "14P USB Mux is on USB (GPIO23/GPIO26 disconnected); set it to GPIO in Cardputer HW"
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
            modem: Cell::new((0, 0)),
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
        self.set_modem(cfg)?;
        self.cmd(&mut [CMD_SET_PKT_PARAMS, 0x00, 0x08, 0x00, 0xFF, 0x01, 0x00])?;
        let sw = cfg.sync_word_bytes();
        self.cmd(&mut [CMD_WRITE_REG, 0x07, 0x40, sw[0], sw[1]])?;
        let wanted = IRQ_WANTED.to_be_bytes();
        let dio1 = IRQ_ON_DIO1.to_be_bytes();
        self.cmd(&mut [
            CMD_SET_DIO_IRQ_PARAMS,
            wanted[0],
            wanted[1],
            dio1[0],
            dio1[1],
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

    fn set_modem(&self, cfg: RadioConfig) -> Result<(), String> {
        self.cmd(&mut [
            CMD_SET_MOD_PARAMS,
            cfg.sf,
            cfg.bw_param(),
            0x01, // CR 4/5
            cfg.ldro(),
        ])?;
        self.cmd(&mut CadScan::of(cfg).command(cfg))?;
        self.modem.set((cfg.sf, cfg.bw_param()));
        Ok(())
    }

    /// Moves to another channel of the same band, and leaves the radio in standby there. The
    /// sync word stays as `configure` set it.
    pub fn hop_to_freq_hz(&self, freq_hz: u32, base_cfg: RadioConfig) -> Result<RadioConfig, String> {
        let cfg = base_cfg.on_hz(freq_hz);
        self.cmd(&mut [CMD_SET_STANDBY, 0x00])?;
        let rf = ((((freq_hz as u64) << 25) / 32_000_000) as u32).to_be_bytes();
        self.cmd(&mut [CMD_SET_RF_FREQ, rf[0], rf[1], rf[2], rf[3]])?;
        if self.modem.get() != (cfg.sf, cfg.bw_param()) {
            self.set_modem(cfg)?;
        }
        self.cmd(&mut [CMD_CLEAR_IRQ_STATUS, 0xFF, 0xFF])?;
        Ok(cfg)
    }

    fn irq_status(&self) -> Result<u16, String> {
        let mut buf = [CMD_GET_IRQ_STATUS, 0x00, 0x00, 0x00];
        self.cmd(&mut buf)?;
        Ok(u16::from_be_bytes([buf[2], buf[3]]))
    }

    /// Scans for a LoRa symbol. When there is one, the chip receives already.
    fn channel_active(&self, cfg: RadioConfig) -> Result<bool, String> {
        let scan = CadScan::of(cfg).duration(cfg);
        self.cmd(&mut [CMD_SET_CAD])?;
        thread::sleep(scan);
        let late = Instant::now() + scan + Duration::from_millis(10);
        loop {
            let irq = self.irq_status()?;
            if irq & IRQ_CAD_DETECTED != 0 {
                return Ok(true);
            }
            if irq & IRQ_CAD_DONE != 0 {
                return Ok(false);
            }
            if Instant::now() >= late {
                return Err("SX1262 channel scan did not end".into());
            }
            thread::sleep(Duration::from_micros(300));
        }
    }

    /// One stop of the hopper: goes on at once from a quiet channel, and receives a packet that
    /// is on the air to its end. `quit` is asked at every step.
    pub fn hop_visit(
        &self,
        cfg: RadioConfig,
        quit: &dyn Fn() -> bool,
    ) -> Result<HopVisit, String> {
        let cfg = self.hop_to_freq_hz(cfg.freq_hz(), cfg)?;
        if quit() || !self.channel_active(cfg)? {
            return Ok(HopVisit::default());
        }
        let start = Instant::now();
        let mut hold = HopHold::new(cfg, 0);
        let mut packet = None;
        while !quit() {
            let irq = self.irq_status()?;
            match hold.step(irq, start.elapsed().as_micros() as u64) {
                HoldStep::Keep => thread::sleep(HOLD_POLL),
                HoldStep::Ended => {
                    packet = self.read_packet(irq, cfg);
                    break;
                }
                HoldStep::Release => break,
            }
        }
        Ok(HopVisit { held: true, packet })
    }

    /// The signal on the current channel. The scans of the hopper do not measure it.
    pub fn hop_rssi_dbm(&self) -> Result<i16, String> {
        self.cmd(&mut [CMD_SET_RX, 0xFF, 0xFF, 0xFF])?;
        thread::sleep(Duration::from_micros(TCXO_START_US + 1_000));
        self.rssi_inst_dbm()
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
        let irq = self.irq_status().ok()?;
        if irq & IRQ_RX_END == 0 {
            return None;
        }
        self.read_packet(irq, cfg)
    }

    fn read_packet(&self, irq: u16, cfg: RadioConfig) -> Option<LoraPacket> {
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
        self.tx_ping_until(cfg, interlock, passive, None)
    }

    pub fn tx_ping_until(
        &mut self,
        cfg: RadioConfig,
        interlock: &TxInterlock,
        passive: bool,
        stop: Option<&AtomicBool>,
    ) -> Result<(), String> {
        let mut bus = LiveTxBus {
            radio: self,
            interlock,
            passive,
            stop,
        };
        tx_ping_on(&mut bus, cfg)
    }
}

pub(crate) trait Sx1262TxBus {
    fn cmd(&mut self, buf: &mut [u8]) -> Result<(), String>;
    fn irq_status(&mut self) -> Result<u16, String>;
    fn check_ready(&mut self) -> Result<(), String>;
    fn pause(&mut self);
    fn restore_rx(&mut self, cfg: RadioConfig) -> Result<(), String>;
}

struct LiveTxBus<'a> {
    radio: &'a mut Sx1262Radio,
    interlock: &'a TxInterlock,
    passive: bool,
    stop: Option<&'a AtomicBool>,
}

impl Sx1262TxBus for LiveTxBus<'_> {
    fn cmd(&mut self, buf: &mut [u8]) -> Result<(), String> {
        self.radio.cmd(buf)
    }

    fn irq_status(&mut self) -> Result<u16, String> {
        self.radio.irq_status()
    }

    fn check_ready(&mut self) -> Result<(), String> {
        if self.stop.is_some_and(|s| s.load(Ordering::Acquire)) {
            return Err("TX cancelled".into());
        }
        self.interlock
            .check_tx("868/915 MHz", self.passive || cz_cap::passive_enabled())
            .map_err(|e| e.to_string())
    }

    fn pause(&mut self) {
        thread::sleep(Duration::from_millis(10));
    }

    fn restore_rx(&mut self, cfg: RadioConfig) -> Result<(), String> {
        self.radio.configure(cfg)
    }
}

pub(crate) fn tx_ping_on(bus: &mut impl Sx1262TxBus, cfg: RadioConfig) -> Result<(), String> {
    bus.check_ready()?;
    let payload = b"CZ-LORA-PING";
    bus.cmd(&mut [CMD_SET_STANDBY, 0x00])?;
    bus.cmd(&mut [CMD_SET_PA_CONFIG, 0x04, 0x07, 0x00, 0x01])?;
    bus.cmd(&mut [CMD_SET_TX_PARAMS, 14, 0x04])?;
    bus.cmd(&mut [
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
    bus.cmd(&mut wbuf)?;
    bus.cmd(&mut [CMD_CLEAR_IRQ_STATUS, 0xFF, 0xFF])?;
    if let Err(err) = bus.check_ready() {
        let _ = bus.cmd(&mut [CMD_CLEAR_IRQ_STATUS, 0xFF, 0xFF]);
        let _ = bus.restore_rx(cfg);
        return Err(err);
    }
    bus.cmd(&mut [CMD_SET_TX, 0x00, 0x00, 0x00])?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(800) {
        if let Err(err) = bus.check_ready() {
            let _ = bus.cmd(&mut [CMD_SET_STANDBY, 0x00]);
            let _ = bus.cmd(&mut [CMD_CLEAR_IRQ_STATUS, 0xFF, 0xFF]);
            let _ = bus.restore_rx(cfg);
            return Err(err);
        }
        if bus.irq_status().is_ok_and(|irq| irq & IRQ_TX_DONE != 0) {
            break;
        }
        bus.pause();
    }
    let _ = bus.cmd(&mut [CMD_CLEAR_IRQ_STATUS, 0xFF, 0xFF]);
    bus.restore_rx(cfg)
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

    #[test]
    fn a_hop_changes_only_what_its_plan_says() {
        let base = RadioConfig {
            freq_mhz: 915.0,
            sf: 10,
            bw_khz: 62.5,
            sync_word: 0x12,
        };
        assert_eq!(HopPlan::Off.config_at(3, base), base);
        for plan in &HopPlan::ALL[1..] {
            let stops = plan.stops();
            for step in 0..stops.len() * 2 {
                let stop = stops[step % stops.len()];
                let cfg = plan.config_at(step, base);
                assert_eq!(cfg.freq_hz(), stop.hz);
                assert_eq!((cfg.bw_khz, cfg.sync_word), (62.5, 0x12));
                assert_eq!(cfg.sf, stop.sf.unwrap_or(10));
            }
            let own = plan.base_config().unwrap();
            assert_eq!(own.freq_hz(), stops[0].hz);
            assert_eq!(plan.config_at(0, own), own, "the first stop is the base");
            // One image calibration has to serve the whole plan.
            assert!(stops
                .iter()
                .all(|s| own.on_hz(s.hz).cal_image_range() == own.cal_image_range()));
        }
        let mesh = HopPlan::MeshUs915.base_config().unwrap();
        assert_eq!((mesh.bw_khz, mesh.sync_word), (250.0, 0x2B));
        let wan = HopPlan::Us915Fsb2.base_config().unwrap();
        assert_eq!((wan.bw_khz, wan.sync_word), (125.0, 0x34));
        assert_eq!(HopPlan::Off.next(-1), HopPlan::Eu868Multi);
    }

    #[test]
    fn the_mesh_slots_are_those_of_the_firmware() {
        // djb2 over the name of the preset, over the 104 slots of 250 kHz from 902 MHz.
        let slot_hz = |name: &str| {
            let hash = name
                .bytes()
                .fold(5381u32, |h, c| h.wrapping_mul(33).wrapping_add(u32::from(c)));
            902_125_000 + hash % 104 * 250_000
        };
        for (name, sf) in [
            ("LongFast", 11),
            ("MediumSlow", 10),
            ("MediumFast", 9),
            ("ShortSlow", 8),
            ("ShortFast", 7),
        ] {
            assert!(MESH_US915_HOP.contains(&mesh_stop(slot_hz(name), sf)), "{name}");
        }
    }

    #[test]
    fn a_packet_holds_the_channel_and_a_false_sign_does_not() {
        let cfg = HopPlan::Us915Fsb2.base_config().unwrap();
        assert_eq!(cfg.symbol_us(), 1_024);
        let on_air = IRQ_CAD_DONE | IRQ_CAD_DETECTED;

        // A long packet: preamble, header, and then a payload of 390 ms.
        let mut h = HopHold::new(cfg, 0);
        assert_eq!(h.step(on_air, 1_000), HoldStep::Keep);
        let heard = on_air | IRQ_PREAMBLE_DETECTED;
        assert_eq!(h.step(heard, 8_000), HoldStep::Keep);
        assert_eq!(h.step(heard, 30_000), HoldStep::Keep);
        let header = heard | IRQ_HEADER_VALID;
        assert_eq!(h.step(header, 33_000), HoldStep::Keep);
        assert_eq!(h.step(header, 420_000), HoldStep::Keep);
        assert_eq!(h.step(header | IRQ_RX_DONE, 423_000), HoldStep::Ended);

        let give_up = |irq: u16| {
            let mut h = HopHold::new(cfg, 0);
            (0..5_000)
                .map(|ms| ms * 1_000)
                .find(|&us| h.step(irq, us) == HoldStep::Release)
                .unwrap()
        };
        assert!(give_up(on_air) <= 25_000);
        assert!(give_up(heard) <= 55_000);
        assert!((400_000..1_000_000).contains(&give_up(header)));

        for end in [IRQ_TIMEOUT, IRQ_CRC_ERR] {
            assert_eq!(HopHold::new(cfg, 0).step(heard | end, 1), HoldStep::Ended);
        }
        let bad = heard | IRQ_HEADER_ERR;
        assert_eq!(HopHold::new(cfg, 0).step(bad, 1), HoldStep::Release);

        // Slow settings get more time, and the deepest one still ends.
        let slow = RadioConfig { sf: 12, ..cfg };
        assert_eq!(HopHold::new(slow, 0).step(on_air, 300_000), HoldStep::Keep);
        assert!(slow.longest_payload_us() < 17_000_000);
    }

    #[test]
    fn the_scan_uses_the_published_values() {
        let cfg = HopPlan::MeshUs915.base_config().unwrap();
        let cmd = CadScan::of(cfg).command(cfg);
        assert_eq!(cmd[..5], [0x88, 2, 24, 10, 1], "4 symbols at SF11");
        // 50 symbols of 8.2 ms and the margins, in ticks.
        let ticks = u32::from_be_bytes([0, cmd[5], cmd[6], cmd[7]]);
        assert!((400 * 64..480 * 64).contains(&ticks), "{ticks}");
        let fast = RadioConfig { sf: 7, ..cfg };
        assert_eq!(CadScan::of(fast).command(fast)[1..3], [1, 22]);
        assert!(CadScan::of(fast).duration(fast) < Duration::from_millis(8));
    }

    #[test]
    fn tx_ping_aborts_before_cmd_set_tx_when_passive_or_cancel_flips_mid_setup() {
        struct MockTxBus {
            opcodes: Vec<u8>,
            flip_passive_on_clear_irq: bool,
            flip_cancel_on_clear_irq: bool,
            passive: bool,
            cancelled: bool,
            restored: bool,
        }

        impl Sx1262TxBus for MockTxBus {
            fn cmd(&mut self, buf: &mut [u8]) -> Result<(), String> {
                let op = buf[0];
                self.opcodes.push(op);
                if op == CMD_CLEAR_IRQ_STATUS {
                    if self.flip_passive_on_clear_irq {
                        self.passive = true;
                    }
                    if self.flip_cancel_on_clear_irq {
                        self.cancelled = true;
                    }
                }
                Ok(())
            }

            fn irq_status(&mut self) -> Result<u16, String> {
                Ok(IRQ_TX_DONE)
            }

            fn check_ready(&mut self) -> Result<(), String> {
                if self.cancelled {
                    return Err("TX cancelled".into());
                }
                if self.passive {
                    return Err("TX blocked: Passive mode is active".into());
                }
                Ok(())
            }

            fn pause(&mut self) {}

            fn restore_rx(&mut self, _cfg: RadioConfig) -> Result<(), String> {
                self.restored = true;
                Ok(())
            }
        }

        let cfg = RadioConfig::default();

        let mut passive_race = MockTxBus {
            opcodes: Vec::new(),
            flip_passive_on_clear_irq: true,
            flip_cancel_on_clear_irq: false,
            passive: false,
            cancelled: false,
            restored: false,
        };
        let err = tx_ping_on(&mut passive_race, cfg).unwrap_err();
        assert!(err.contains("Passive"), "{err}");
        assert!(
            !passive_race.opcodes.contains(&CMD_SET_TX),
            "CMD_SET_TX must never be sent after Passive flips: {:?}",
            passive_race.opcodes
        );
        assert!(passive_race.restored);

        let mut cancel_race = MockTxBus {
            opcodes: Vec::new(),
            flip_passive_on_clear_irq: false,
            flip_cancel_on_clear_irq: true,
            passive: false,
            cancelled: false,
            restored: false,
        };
        let err = tx_ping_on(&mut cancel_race, cfg).unwrap_err();
        assert_eq!(err, "TX cancelled");
        assert!(!cancel_race.opcodes.contains(&CMD_SET_TX));
        assert!(cancel_race.restored);
    }
}
