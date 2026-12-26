//! Shared UI component library for the CardputerZero 320x170 SPI panel (`czctl` & `flipctl-app`).

pub mod admin;
pub mod anim;
pub mod app;
pub mod audio;
pub mod battery;
pub mod bundle;
pub mod cap_lock;
pub mod catalogue;
pub mod claim;
pub mod clock;
pub mod cz_hw;
pub mod desktop;
pub mod dropdown;
#[cfg(feature = "device")]
pub mod evdev;
pub mod fetch;
pub mod font;
pub mod i2c_bus;
pub mod ipc;
pub mod key;
pub mod keyboard;
#[cfg(feature = "device")]
pub mod kms;
pub mod layout;
pub mod leds;
pub mod log;
pub mod m5;
#[cfg(feature = "remote")]
pub mod m5_store;
pub mod mascot;
pub mod mm;
pub mod modem;
pub mod net;
pub mod net_leds;
pub mod netlink;
pub mod nl80211;
pub mod ota;
pub mod paint;
pub mod pixel;
pub mod platform;
#[cfg(feature = "remote")]
pub mod remote;
pub mod route_watch;
pub mod scale;
pub mod screen_rec;
pub mod script;
pub mod settings;
pub mod simsel;
#[cfg(feature = "slint")]
pub mod slint_render;
pub mod status;
#[cfg(feature = "wayland")]
pub mod sway;
pub mod switcher;
pub mod sysinfo;
pub mod system;
pub mod theme_choice;
#[cfg(feature = "device")]
pub mod uinput;
pub mod watch;
pub mod wifi;
pub mod wifi_qr;
#[cfg(feature = "wayland")]
pub mod wl;
#[cfg(feature = "wayland")]
pub mod wl_sink;
pub mod xdg;
pub mod xkb;

/// The compiled .slint components.
#[cfg(feature = "screens")]
pub mod ui {
    slint::include_modules!();
}

/// Design tokens, generated from tokens.toml at build time.
#[allow(dead_code)]
pub mod theme {
    include!(concat!(env!("OUT_DIR"), "/theme.rs"));
}

pub use app::{AppEntry, Rotate};
pub use font::BitmapFont;
pub use key::{FlipperKey, KeyEvent};
pub use paint::Surface;
pub use pixel::{Gray8, Rect};
pub use platform::{Frame, FrameSink, InputSource};
pub use status::{Ethernet, Status, StatusSource};
pub use theme::{PANEL_H, PANEL_W};
