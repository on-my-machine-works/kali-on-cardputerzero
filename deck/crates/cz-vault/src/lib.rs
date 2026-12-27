//! The parts that the storage vault is made of: checked system calls, secrets and child programs.

pub mod config;
pub mod error;
pub mod kdf;
pub mod process;
pub mod secret;
pub mod signals;
pub mod sys;

const MIB: u64 = 1 << 20;
