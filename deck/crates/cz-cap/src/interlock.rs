use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TxState {
    SafeRxOnly,
    Armed { band: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InterlockError {
    StealthLocked,
    AntennaUnconfirmed { expected_band: String },
    BandMismatch { armed: String, requested: String },
}

impl fmt::Display for InterlockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StealthLocked => write!(f, "TX blocked while Stealth Mode is active"),
            Self::AntennaUnconfirmed { expected_band } => {
                write!(
                    f,
                    "Confirm matched RP-SMA antenna attached ({expected_band})"
                )
            }
            Self::BandMismatch { armed, requested } => {
                write!(
                    f,
                    "Antenna confirmed for {armed}; re-confirm for {requested}"
                )
            }
        }
    }
}

impl std::error::Error for InterlockError {}

#[derive(Clone, Debug)]
pub struct TxInterlock {
    state: TxState,
}

impl Default for TxInterlock {
    fn default() -> Self {
        Self::new()
    }
}

impl TxInterlock {
    pub fn new() -> Self {
        Self {
            state: TxState::SafeRxOnly,
        }
    }

    pub fn state(&self) -> &TxState {
        &self.state
    }

    pub fn is_armed_for(&self, band: &str) -> bool {
        matches!(&self.state, TxState::Armed { band: armed } if armed == band)
    }

    pub fn select_band(&mut self, band: &str) {
        if let TxState::Armed { band: armed } = &self.state {
            if armed != band {
                self.state = TxState::SafeRxOnly;
            }
        }
    }

    pub fn confirm_antenna(&mut self, band: impl Into<String>) {
        self.state = TxState::Armed { band: band.into() };
    }

    pub fn disarm(&mut self) {
        self.state = TxState::SafeRxOnly;
    }

    pub fn prompt_text(&self, band: &str) -> String {
        format!("Confirm matched RP-SMA antenna attached ({band})")
    }

    pub fn check_tx(&self, band: &str, stealth_active: bool) -> Result<(), InterlockError> {
        if stealth_active {
            return Err(InterlockError::StealthLocked);
        }
        match &self.state {
            TxState::SafeRxOnly => Err(InterlockError::AntennaUnconfirmed {
                expected_band: band.to_string(),
            }),
            TxState::Armed { band: armed } if armed != band => Err(InterlockError::BandMismatch {
                armed: armed.clone(),
                requested: band.to_string(),
            }),
            TxState::Armed { .. } => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_safe_rx_and_requires_confirmation() {
        let mut lock = TxInterlock::new();
        assert_eq!(lock.state(), &TxState::SafeRxOnly);
        assert_eq!(
            lock.check_tx("433 MHz", false),
            Err(InterlockError::AntennaUnconfirmed {
                expected_band: "433 MHz".into()
            })
        );
        assert_eq!(
            lock.prompt_text("433 MHz"),
            "Confirm matched RP-SMA antenna attached (433 MHz)"
        );

        lock.confirm_antenna("433 MHz");
        assert!(lock.is_armed_for("433 MHz"));
        assert!(lock.check_tx("433 MHz", false).is_ok());
        assert_eq!(
            lock.check_tx("433 MHz", true),
            Err(InterlockError::StealthLocked)
        );
        assert_eq!(
            lock.check_tx("915 MHz", false),
            Err(InterlockError::BandMismatch {
                armed: "433 MHz".into(),
                requested: "915 MHz".into()
            })
        );

        lock.select_band("433 MHz");
        assert!(lock.is_armed_for("433 MHz"));

        lock.select_band("915 MHz");
        assert_eq!(lock.state(), &TxState::SafeRxOnly);
    }
}
