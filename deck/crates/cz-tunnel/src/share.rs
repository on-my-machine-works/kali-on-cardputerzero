//! What `cz-share` says about the network that this device shares.

use std::collections::BTreeMap;

use super::net::Net;
use super::text::{lines, strip};

const DEFAULT_ADDRESS: &str = "10.42.0.1/24";
const DEFAULT_SUBNET: &str = "10.42.0.0/24";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    pub mode: String,
    pub iface: String,
    pub address: String,
    pub subnet: String,
}

impl Share {
    /// `None` when sharing is off.
    pub fn parse(text: &str) -> Option<Share> {
        let pair = |line| str::split_once(line, '=').map(|(k, v)| (strip(k), strip(v)));
        let values: BTreeMap<_, _> = lines(text).into_iter().filter_map(pair).collect();
        let mode = *values.get("MODE")?;
        let iface = *values.get("IFACE")?;
        let name = |c: char| c.is_ascii_alphanumeric() || "_.-".contains(c);
        let is_iface = (1..=15).contains(&iface.len()) && iface.chars().all(name);
        if !matches!(mode, "hotspot" | "lan") || !is_iface {
            return None;
        }
        let address = values.get("ADDR").copied().unwrap_or(DEFAULT_ADDRESS);
        let subnet = Net::parse(address).map(|net| net.network().to_string());
        Some(Share {
            mode: mode.into(),
            iface: iface.into(),
            address: address.into(),
            subnet: subnet.unwrap_or_else(|| DEFAULT_SUBNET.into()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_of_cz_share() {
        let share = Share::parse("MODE=lan\nIFACE=lan0\nADDR=10.43.0.1/255.255.255.0\nCLIENTS=2\n")
            .unwrap();
        assert_eq!(
            (share.iface.as_str(), share.subnet.as_str()),
            ("lan0", "10.43.0.0/24")
        );
        let share = Share::parse(" MODE = hotspot \nIFACE=wlan0\nADDR=nonsense\n").unwrap();
        assert_eq!(share.subnet, DEFAULT_SUBNET);
        for off in [
            "",
            "MODE=off\nIFACE=wlan0\n",
            "MODE=lan\nIFACE=\n",
            "MODE=lan\nIFACE=a\"b\n",
            "IFACE=lan0\n",
        ] {
            assert_eq!(Share::parse(off), None, "{off}");
        }
    }
}
