//! Scenes for proxies, tunnels and VPNs, with a kill switch.

pub mod base64;
pub mod cli;
pub mod endpoint;
pub mod error;
pub mod json;
pub mod net;
pub mod nft;
pub mod profile;
pub mod share;
pub mod singbox;
pub mod state;
pub mod switches;
pub mod text;
pub mod uri;
pub mod wireguard;
pub mod workers;

#[cfg(test)]
mod golden;
