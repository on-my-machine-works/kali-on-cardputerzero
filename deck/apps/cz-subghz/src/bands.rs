use cz_cap::{antenna_path, RfBand, RfSwitchPath};
use serde::{Deserialize, Serialize};

pub const SWEEP_BINS: usize = 48;
pub const CC1101_XTAL_HZ: u64 = 26_000_000;
pub const CC1101_NREGS: usize = 0x2F;
/// Above the noise of a CC1101 with its gain at maximum, which reads -82 to -90 dBm indoors.
pub const DEFAULT_SQUELCH_DBM: i16 = -78;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BandPreset {
    Mhz315,
    #[default]
    Mhz433,
    Mhz868,
    Mhz915,
}

impl BandPreset {
    pub const ALL: [BandPreset; 4] = [Self::Mhz315, Self::Mhz433, Self::Mhz868, Self::Mhz915];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "315" | "315mhz" => Some(Self::Mhz315),
            "433" | "433mhz" | "433.92" => Some(Self::Mhz433),
            "868" | "868mhz" | "868.35" => Some(Self::Mhz868),
            "915" | "915mhz" => Some(Self::Mhz915),
            _ => None,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Mhz315 => "315M",
            Self::Mhz433 => "433M",
            Self::Mhz868 => "868M",
            Self::Mhz915 => "915M",
        }
    }

    pub fn title_label(self) -> &'static str {
        match self {
            Self::Mhz315 => "315 MHz",
            Self::Mhz433 => "433 MHz",
            Self::Mhz868 => "868 MHz",
            Self::Mhz915 => "915 MHz",
        }
    }

    pub fn antenna_label(self) -> &'static str {
        antenna_path(self.center_hz()).band.antenna_label()
    }

    pub fn span_hz(self) -> (u32, u32) {
        match self {
            Self::Mhz315 => (312_000_000, 318_000_000),
            Self::Mhz433 => (432_000_000, 436_000_000),
            Self::Mhz868 => (866_000_000, 871_000_000),
            Self::Mhz915 => (902_000_000, 928_000_000),
        }
    }

    pub fn center_hz(self) -> u32 {
        match self {
            Self::Mhz315 => 315_000_000,
            Self::Mhz433 => 433_920_000,
            Self::Mhz868 => 868_350_000,
            Self::Mhz915 => 915_000_000,
        }
    }

    /// The band that has the antenna and the filters for `freq_hz`.
    pub fn of_freq(freq_hz: u32) -> Self {
        match antenna_path(freq_hz).band {
            RfBand::Mhz315 => Self::Mhz315,
            RfBand::Mhz433 => Self::Mhz433,
            RfBand::Mhz868_915 if freq_hz < 890_000_000 => Self::Mhz868,
            RfBand::Mhz868_915 => Self::Mhz915,
        }
    }

    pub fn switch_path(self) -> RfSwitchPath {
        antenna_path(self.center_hz())
    }

    pub fn bin_freq_hz(self, idx: usize) -> u32 {
        let (start, stop) = self.span_hz();
        if SWEEP_BINS <= 1 {
            return start;
        }
        let step = (stop - start) as u64;
        let i = idx.min(SWEEP_BINS - 1) as u64;
        (start as u64 + (step * i) / (SWEEP_BINS as u64 - 1)) as u32
    }

    pub fn next(self) -> Self {
        match self {
            Self::Mhz315 => Self::Mhz433,
            Self::Mhz433 => Self::Mhz868,
            Self::Mhz868 => Self::Mhz915,
            Self::Mhz915 => Self::Mhz315,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Mhz315 => Self::Mhz915,
            Self::Mhz433 => Self::Mhz315,
            Self::Mhz868 => Self::Mhz433,
            Self::Mhz915 => Self::Mhz868,
        }
    }
}

pub fn freq_to_regs(freq_hz: u32) -> [u8; 3] {
    let val = ((freq_hz as u64) * 65_536 + (CC1101_XTAL_HZ / 2)) / CC1101_XTAL_HZ;
    [
        ((val >> 16) & 0xFF) as u8,
        ((val >> 8) & 0xFF) as u8,
        (val & 0xFF) as u8,
    ]
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FifoPreset {
    Fsk2_4k8,
    #[default]
    Gfsk38k4,
    Fsk2_100k,
    OokAsync,
}

impl FifoPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fsk2_4k8 => "2FSK 4.8k",
            Self::Gfsk38k4 => "GFSK 38k",
            Self::Fsk2_100k => "2FSK 100k",
            Self::OokAsync => "OOK Async",
        }
    }

    pub fn is_ook(self) -> bool {
        matches!(self, Self::OokAsync)
    }

    pub fn next(self) -> Self {
        match self {
            Self::Fsk2_4k8 => Self::Gfsk38k4,
            Self::Gfsk38k4 => Self::Fsk2_100k,
            Self::Fsk2_100k => Self::OokAsync,
            Self::OokAsync => Self::Fsk2_4k8,
        }
    }

    /// CC1101 register table (0x00..0x2F) configured for variable-length 64B hardware FIFO,
    /// APPEND_STATUS=1 (RSSI + CRC/LQI), sync 0xD391, 26 MHz crystal, or async ASK/OOK RX.
    pub fn registers(self, band: BandPreset) -> [u8; CC1101_NREGS] {
        if self.is_ook() {
            return Self::ook_async_registers(band);
        }
        let freq = freq_to_regs(band.center_hz());
        let sw = band.switch_path();
        let (fsctrl1, mdmcfg4, mdmcfg3, mdmcfg2, deviatn, fscal3, fscal2, fscal1, test2, test1) =
            match self {
                Self::Fsk2_4k8 => (0x06, 0xC7, 0x83, 0x03, 0x40, 0xE9, 0x2A, 0x00, 0x81, 0x35),
                Self::Gfsk38k4 | Self::OokAsync => {
                    (0x06, 0xCA, 0x83, 0x13, 0x35, 0xE9, 0x2A, 0x00, 0x81, 0x35)
                }
                Self::Fsk2_100k => (0x08, 0x5B, 0xF8, 0x03, 0x47, 0xEA, 0x2A, 0x00, 0x88, 0x31),
            };
        [
            sw.iocfg2_gdo2, // 0x00 IOCFG2 (RF_SW1)
            0x2E,           // 0x01 IOCFG1 (Hi-Z)
            0x06,           // 0x02 IOCFG0 (sync word / packet edge)
            0x47,           // 0x03 FIFOTHR
            0xD3,           // 0x04 SYNC1
            0x91,           // 0x05 SYNC0
            0x3D,           // 0x06 PKTLEN (max 61B leaving room for len + 2 status bytes)
            0x04,           // 0x07 PKTCTRL1 (APPEND_STATUS=1)
            0x05,           // 0x08 PKTCTRL0 (variable len, CRC on, FIFO mode)
            0x00,           // 0x09 ADDR
            0x00,           // 0x0A CHANNR
            fsctrl1,        // 0x0B FSCTRL1
            0x00,           // 0x0C FSCTRL0
            freq[0],        // 0x0D FREQ2
            freq[1],        // 0x0E FREQ1
            freq[2],        // 0x0F FREQ0
            mdmcfg4,        // 0x10 MDMCFG4
            mdmcfg3,        // 0x11 MDMCFG3
            mdmcfg2,        // 0x12 MDMCFG2
            0x22,           // 0x13 MDMCFG1
            0xF8,           // 0x14 MDMCFG0
            deviatn,        // 0x15 DEVIATN
            0x07,           // 0x16 MCSM2
            0x30,           // 0x17 MCSM1 (CCA always, IDLE after RX/TX)
            0x18,           // 0x18 MCSM0 (auto-cal on IDLE->RX/TX)
            0x16,           // 0x19 FOCCFG
            0x6C,           // 0x1A BSCFG
            0x43,           // 0x1B AGCCTRL2
            0x40,           // 0x1C AGCCTRL1
            0x91,           // 0x1D AGCCTRL0
            0x87,           // 0x1E WOREVT1
            0x6B,           // 0x1F WOREVT0
            0xFB,           // 0x20 WORCTRL
            0x56,           // 0x21 FREND1
            0x10,           // 0x22 FREND0
            fscal3,         // 0x23 FSCAL3
            fscal2,         // 0x24 FSCAL2
            fscal1,         // 0x25 FSCAL1
            0x1F,           // 0x26 FSCAL0
            0x41,           // 0x27 RCCTRL1
            0x00,           // 0x28 RCCTRL0
            0x59,           // 0x29 FSTEST (not written)
            0x7F,           // 0x2A PTEST (not written)
            0x3F,           // 0x2B AGCTEST (not written)
            test2,          // 0x2C TEST2
            test1,          // 0x2D TEST1
            0x09,           // 0x2E TEST0
        ]
    }

    /// Asynchronous OOK receive with the gain settings of TI DN022, on 270 kHz: cheap transmitters
    /// are not exactly on their frequency.
    pub fn ook_async_registers(band: BandPreset) -> [u8; CC1101_NREGS] {
        let mut r = Self::Gfsk38k4.registers(band);
        r[0x02] = 0x0D; // IOCFG0: asynchronous serial data output on GDO0 (GPIO15)
        r[0x03] = 0x07; // FIFOTHR: RX filter BW > 101 kHz
        r[0x08] = 0x32; // PKTCTRL0: async serial mode, CRC off, infinite length
        r[0x10] = 0x6A; // MDMCFG4: ~270.8 kHz RX BW, DRATE_E=10 (~3.25 us slicer step)
        r[0x11] = 0x83; // MDMCFG3: DRATE_M=131 (38.38 kBaud nominal)
        r[0x12] = 0x30; // MDMCFG2: ASK/OOK, no sync word
        r[0x15] = 0x00; // DEVIATN: unused in ASK/OOK
        r[0x17] = 0x30; // MCSM1: stay in RX during async stream
        r[0x18] = 0x18; // MCSM0: auto-cal on IDLE->RX
        r[0x19] = 0x14; // FOCCFG: disable FOC per TI DN022 for ASK/OOK
        r[0x1B] = 0x07; // AGCCTRL2: 42 dB target amplitude
        r[0x1C] = 0x10; // AGCCTRL1: LNA2 first, carrier sense at a +6 dB rise
        r[0x1D] = 0x92; // AGCCTRL0: medium hysteresis, 12 dB OOK decision boundary
        r[0x21] = 0xB6; // FREND1: RX front-end current for BW > 101 kHz
        r[0x22] = 0x11; // FREND0: OOK PA index 1 (PATABLE zeroed in RX)
        r[0x2C] = 0x88; // TEST2: RX BW > 101 kHz
        r[0x2D] = 0x31; // TEST1: RX BW > 101 kHz
        r
    }

    /// ASK/OOK out of the TX FIFO: only the bits, with no preamble, sync word, or CRC. One bit
    /// is 25.02 us (39.970 kBaud), and a `1` has the second power level.
    pub fn ook_tx_registers(band: BandPreset) -> [u8; CC1101_NREGS] {
        let mut r = Self::Gfsk38k4.registers(band);
        r[0x07] = 0x00; // PKTCTRL1
        r[0x08] = 0x00; // PKTCTRL0: FIFO mode, no whitening, CRC off
        r[0x10] = 0x6A; // MDMCFG4: DRATE_E=10
        r[0x11] = 0x93; // MDMCFG3: DRATE_M=147
        r[0x12] = 0x30; // MDMCFG2: ASK/OOK, no preamble and no sync word
        r[0x15] = 0x00; // DEVIATN: unused in ASK/OOK
        r[0x17] = 0x30; // MCSM1: IDLE after the last bit
        r[0x22] = 0x11; // FREND0: PATABLE[1] for a 1, PATABLE[0] for a 0
        r
    }

    pub fn sweep_registers(band: BandPreset) -> [u8; CC1101_NREGS] {
        let mut r = Self::Gfsk38k4.registers(band);
        // Async serial prevents noise from filling the RX FIFO and freezing AGC during sweeps.
        r[0x03] = 0x07; // FIFOTHR: RX BW > 101 kHz
        r[0x08] = 0x32; // PKTCTRL0: async serial
        r[0x10] = 0x7B; // MDMCFG4: BW ~232 kHz
        r[0x11] = 0x83; // MDMCFG3
        r[0x12] = 0x00; // MDMCFG2: 2-FSK, no sync required
        r[0x17] = 0x3F; // MCSM1: stay in RX
        r[0x18] = 0x18; // MCSM0: auto-cal on IDLE->RX
        r[0x1B] = 0x03; // AGCCTRL2: max DVGA/LNA gain
        r[0x1C] = 0x00; // AGCCTRL1
        r[0x1D] = 0x91; // AGCCTRL0
        r[0x2C] = 0x88; // TEST2: RX BW > 101 kHz
        r[0x2D] = 0x31; // TEST1: RX BW > 101 kHz
        r
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepSample {
    pub band: BandPreset,
    pub bins_dbm: Vec<i16>,
    pub peak_bin: usize,
    pub peak_freq_hz: u32,
    pub peak_dbm: i16,
    pub switch_path: RfSwitchPath,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FifoPacket {
    pub freq_hz: u32,
    pub band: BandPreset,
    pub preset: FifoPreset,
    pub rssi_dbm: i16,
    pub lqi: u8,
    pub crc_ok: bool,
    pub payload: Vec<u8>,
    #[serde(default)]
    pub payload_hex: String,
    pub ts: String,
}

pub fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl FifoPacket {
    pub fn hex_preview(&self) -> String {
        self.payload
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn ascii_preview(&self) -> String {
        self.payload
            .iter()
            .map(|&b| {
                if (0x20..=0x7E).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect()
    }
}

pub fn format_mhz(freq_hz: u32) -> String {
    format!("{:.2}", freq_hz as f64 / 1_000_000.0)
}

pub fn rssi_byte_to_dbm(raw: u8) -> i16 {
    ((raw as i8 as f32) / 2.0 - 74.0).round() as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freq_regs_match_cc1101_datasheet() {
        assert_eq!(freq_to_regs(315_000_000), [0x0C, 0x1D, 0x8A]);
        assert_eq!(freq_to_regs(433_920_000), [0x10, 0xB0, 0x71]);
        assert_eq!(freq_to_regs(868_350_000), [0x21, 0x65, 0xE8]);
        assert_eq!(freq_to_regs(915_000_000), [0x23, 0x31, 0x3B]);
    }

    #[test]
    fn the_ook_transmitter_has_bits_of_25_us() {
        let r = FifoPreset::ook_tx_registers(BandPreset::Mhz433);
        let (m, e) = (u64::from(r[0x11]), u32::from(r[0x10] & 0x0F));
        // Datasheet, section 12.
        let baud = ((256 + m) << e) as f64 * CC1101_XTAL_HZ as f64 / f64::from(1 << 28);
        let drift_us = (1e6 / baud - 25.0) / 25.0 * 100_000.0;
        assert!(drift_us.abs() < 100.0, "{drift_us} us in 100 ms");
        assert_eq!((r[0x07], r[0x08], r[0x12], r[0x17], r[0x22]), (0, 0, 0x30, 0x30, 0x11));
    }

    #[test]
    fn a_frequency_has_the_band_of_its_antenna() {
        for band in BandPreset::ALL {
            assert_eq!(BandPreset::of_freq(band.center_hz()), band);
            for idx in [0, SWEEP_BINS - 1] {
                assert_eq!(BandPreset::of_freq(band.bin_freq_hz(idx)), band);
            }
        }
        assert_eq!(BandPreset::of_freq(390_000_000), BandPreset::Mhz433);
    }

    #[test]
    fn sp3t_switch_and_band_spans() {
        let s315 = BandPreset::Mhz315.switch_path();
        assert_eq!(s315.band, RfBand::Mhz315);
        assert_eq!((s315.rf_sw0_gpio14, s315.iocfg2_gdo2), (false, 0x6F));

        let s433 = BandPreset::Mhz433.switch_path();
        assert_eq!(s433.band, RfBand::Mhz433);
        assert_eq!((s433.rf_sw0_gpio14, s433.iocfg2_gdo2), (true, 0x2F));

        let s868 = BandPreset::Mhz868.switch_path();
        assert_eq!(s868.band, RfBand::Mhz868_915);
        assert_eq!((s868.rf_sw0_gpio14, s868.iocfg2_gdo2), (true, 0x6F));

        let s915 = BandPreset::Mhz915.switch_path();
        assert_eq!(s915.band, RfBand::Mhz868_915);
        assert_eq!((s915.rf_sw0_gpio14, s915.iocfg2_gdo2), (true, 0x6F));

        assert_eq!(BandPreset::Mhz433.bin_freq_hz(0), 432_000_000);
        assert_eq!(BandPreset::Mhz433.bin_freq_hz(SWEEP_BINS - 1), 436_000_000);
        assert_eq!(rssi_byte_to_dbm(0x00), -74);
        assert_eq!(rssi_byte_to_dbm(0xC8), -102);
    }
}
