//! Scenes for proxies, tunnels and VPNs, with a kill switch.

mod base64;
mod ca;
mod cli;
mod commands;
mod device;
mod dns;
mod endpoint;
mod engines;
mod error;
#[cfg(feature = "test-faults")]
mod faults;
#[cfg(not(feature = "test-faults"))]
#[path = "no_faults.rs"]
mod faults;
mod files;
mod health;
mod hooks;
mod json;
mod net;
mod network;
mod nft;
mod out;
mod plan;
mod portal;
mod process;
mod profile;
mod routes;
mod scenes;
mod session;
mod share;
mod signals;
mod singbox;
mod state;
mod store;
mod switches;
mod text;
mod units;
mod uri;
mod usb;
mod users;
mod verify;
mod wireguard;
mod workers;

#[cfg(test)]
mod golden;
#[cfg(test)]
mod temp;

use std::ffi::OsString;
use std::process::ExitCode;

/// Runs `cz-tunnel` with the arguments after the program name.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = args.into_iter().collect();
    commands::run(&device::Device::new(std::env::vars_os()), &args)
}

pub fn run_from_env() -> ExitCode {
    run(std::env::args_os().skip(1))
}
