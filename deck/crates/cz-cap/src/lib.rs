pub mod bus;
pub mod emulate;
pub mod gnss;
pub mod gpsd;
pub mod gpspipe;
pub mod interlock;
pub mod io;
pub mod lcd;
pub mod loot;
pub mod mesh;
pub mod mfc;
pub mod mfc_codec;
pub mod mfc_keyring;
pub mod mfc_write;
pub mod nfc_deep;
pub mod nfc_fmt;
pub mod nfc_trace;
pub mod pi4ioe;
pub mod picc;
pub mod pins;
pub mod pn532;
mod power;
pub mod preflight;
pub mod probe;
pub mod rf_switch;
pub mod setup;
pub mod st25;
pub mod sysfs;
pub mod worker;

pub use bus::{check_bus, BusFault};
pub use cz_hub::posture::{passive_enabled, stealth_enabled};
pub use gnss::{
    app_hidden, finish_links, hardware_key, set_app_background_active, stop_gpsd_service,
    BackgroundWork, GnssLink, LinkEvent, GNSS_CAP,
};
pub use interlock::{InterlockError, TxInterlock, TxState};
pub use lcd::{check_lcd, reset_lcd_panel, LcdState};
pub use loot::{atomic_write_private, LootDir, StorageMode, VAULT_LOCKED_BANNER};
pub use pi4ioe::{ExpanderRegs, Pi4ioe};
pub use preflight::{
    check_preflight, check_preflight_until, open_gnss, passive_preflight, ExpectedHardware,
    MeshStage0, PreflightCheck,
};
pub use probe::{
    cc1101_present, collect_status, lora1262_expander_present, mock_from_env, parse_mock_value,
    run_probe, CapKind, CapStatus, LnaCheck, MockCap, ProbeOptions, ProbeReport,
};
pub use rf_switch::{antenna_path, in_cc1101_band, RfBand, RfSwitchPath};
pub use setup::{
    cardputerzero_meshtastic_dropin, cardputerzero_meshtastic_yaml, collect_setup_check, gpsd_bin,
    hcxdumptool_bins, lora_power_on, meshtasticd_bin, meshtasticd_configured, network_online,
    setup_meshtastic_root, usb_serial_nodes, LoraPowerReport, SetupCheckReport,
    MESHTASTIC_CONFIG_PATH, MESHTASTIC_DROPIN_PATH,
};
pub use sysfs::{
    emergency_teardown, ensure_nfc_spidev, exit_code_for_io, exit_code_for_msg,
    is_cap_uart_enabled, lock_path, lock_status, power_off_header, read_grove_pins, read_rails,
    read_uart, release_ext_5v, set_rail, spidev_nfc_present, uart_node_present, user_runtime_dir,
    CapLock, CapSession, LockOwner, LockStatus, Rail, RailError, RailStatus, ReleaseError,
    ReleaseReport, UartStatus,
};
pub use worker::{Worker, EXIT_WAIT};

/// Tests that set or read `CZ_*` variables hold this: the environment is shared by all test threads.
#[cfg(test)]
pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02X}");
    }
    s
}
