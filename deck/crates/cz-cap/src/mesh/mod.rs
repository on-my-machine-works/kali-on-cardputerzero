//! `meshtasticd` on `127.0.0.1:4403`: its protocol, and how the programs of this device share it.

mod frames;
pub mod link;
pub mod proto;

pub use frames::Frames;
