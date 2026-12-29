//! cz-hub: the shared target bus and local persistence helpers.
//!
//! ```ignore
//! let hub = cz_hub::Hub::open();                       // /run/user/1000/cz-targets.json
//! hub.push(cz_hub::Target::new(Kind::Cidr, "10.0.20.0/24", "cz-jack", "VLAN 20 Corp"))?;
//! let _w = hub.watch(|file| { /* refresh pickers */ });
//! ```

pub mod bus;
pub mod conf;
pub mod esc_hold;
pub mod loot;
pub mod posture;
pub mod recent;
pub mod session;
pub mod speaker;
pub mod target;
pub mod time;
pub mod vault;

#[cfg(feature = "store")]
pub mod store;

pub use bus::{default_path, Hub, HubFile, Watcher, CAP};
pub use target::{classify, extract, Kind, Target};
