use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RfBand {
    Mhz315,
    Mhz433,
    Mhz868_915,
}

impl RfBand {
    pub fn antenna_label(self) -> &'static str {
        match self {
            Self::Mhz315 => "315 MHz",
            Self::Mhz433 => "433 MHz",
            Self::Mhz868_915 => "868/915 MHz",
        }
    }

    pub fn from_freq_hz(freq_hz: u32) -> Self {
        if freq_hz < 374_000_000 {
            Self::Mhz315
        } else if freq_hz < 650_500_000 {
            Self::Mhz433
        } else {
            Self::Mhz868_915
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RfSwitchPath {
    pub band: RfBand,
    pub rf_sw0_gpio14: bool,
    pub iocfg2_gdo2: u8,
    pub rf_sw1: bool,
}

/// Verified CC1101 dual-SP3T filter switch mapping from `emulation/cz-unleashed/src/cap.rs`:
/// RF_SW0 on GPIO14, RF_SW1 on CC1101 GDO2 (`0x6F` = high, `0x2F` = low).
pub fn antenna_path(freq_hz: u32) -> RfSwitchPath {
    let band = RfBand::from_freq_hz(freq_hz);
    match band {
        RfBand::Mhz315 => RfSwitchPath {
            band,
            rf_sw0_gpio14: false,
            iocfg2_gdo2: 0x6F,
            rf_sw1: true,
        },
        RfBand::Mhz433 => RfSwitchPath {
            band,
            rf_sw0_gpio14: true,
            iocfg2_gdo2: 0x2F,
            rf_sw1: false,
        },
        RfBand::Mhz868_915 => RfSwitchPath {
            band,
            rf_sw0_gpio14: true,
            iocfg2_gdo2: 0x6F,
            rf_sw1: true,
        },
    }
}

pub fn in_cc1101_band(freq_hz: u32) -> bool {
    matches!(
        freq_hz,
        299_000_000..=348_000_000 | 386_000_000..=464_000_000 | 778_000_000..=928_000_000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truth_table_matches_cap_hardware() {
        let p315 = antenna_path(315_000_000);
        assert_eq!(p315.band, RfBand::Mhz315);
        assert_eq!(
            (p315.rf_sw0_gpio14, p315.rf_sw1, p315.iocfg2_gdo2),
            (false, true, 0x6F)
        );

        let p433 = antenna_path(433_920_000);
        assert_eq!(p433.band, RfBand::Mhz433);
        assert_eq!(
            (p433.rf_sw0_gpio14, p433.rf_sw1, p433.iocfg2_gdo2),
            (true, false, 0x2F)
        );

        let p868 = antenna_path(868_350_000);
        assert_eq!(p868.band, RfBand::Mhz868_915);
        assert_eq!(
            (p868.rf_sw0_gpio14, p868.rf_sw1, p868.iocfg2_gdo2),
            (true, true, 0x6F)
        );

        let p915 = antenna_path(915_000_000);
        assert_eq!(p915.band, RfBand::Mhz868_915);
        assert_eq!(
            (p915.rf_sw0_gpio14, p915.rf_sw1, p915.iocfg2_gdo2),
            (true, true, 0x6F)
        );
    }

    #[test]
    fn band_boundaries_and_ranges() {
        assert_eq!(RfBand::from_freq_hz(373_999_999), RfBand::Mhz315);
        assert_eq!(RfBand::from_freq_hz(374_000_000), RfBand::Mhz433);
        assert_eq!(RfBand::from_freq_hz(650_499_999), RfBand::Mhz433);
        assert_eq!(RfBand::from_freq_hz(650_500_000), RfBand::Mhz868_915);

        assert_eq!(RfBand::Mhz315.antenna_label(), "315 MHz");
        assert_eq!(RfBand::Mhz433.antenna_label(), "433 MHz");
        assert_eq!(RfBand::Mhz868_915.antenna_label(), "868/915 MHz");

        assert!(in_cc1101_band(315_000_000));
        assert!(in_cc1101_band(433_920_000));
        assert!(in_cc1101_band(868_350_000));
        assert!(in_cc1101_band(915_000_000));
        assert!(!in_cc1101_band(370_000_000));
        assert!(!in_cc1101_band(2_400_000_000));
    }
}
