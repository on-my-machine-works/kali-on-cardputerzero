//! IP addresses and networks. `std` has no prefixes, no netmasks and no `%zone`.

use std::fmt;
use std::net::IpAddr;

/// An address, without its `%zone`.
pub fn address(text: &str) -> Option<IpAddr> {
    if let Some((ip, zone)) = text.split_once('%') {
        return (!zone.is_empty() && !zone.contains(['%', '/']))
            .then(|| ip.parse().ok())
            .flatten()
            .filter(IpAddr::is_ipv6);
    }
    text.parse().ok()
}

pub fn is_address(text: &str) -> bool {
    address(text).is_some()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Net {
    pub ip: IpAddr,
    pub prefix: u8,
}

fn bits(ip: IpAddr) -> u128 {
    match ip {
        IpAddr::V4(ip) => u32::from(ip).into(),
        IpAddr::V6(ip) => ip.into(),
    }
}

impl Net {
    /// `IP`, `IP/PREFIX`, and for IPv4 also `IP/NETMASK` or `IP/HOSTMASK`.
    pub fn parse(text: &str) -> Option<Net> {
        let (ip, mask) = match text.split_once('/') {
            Some((ip, mask)) => (address(ip)?, Some(mask)),
            None => (address(text)?, None),
        };
        let all = if ip.is_ipv4() { 32 } else { 128 };
        let prefix = match mask {
            None => all,
            Some(mask) => match super::text::number(mask, 0..=u32::from(all)) {
                Some(prefix) => prefix as u8,
                None if ip.is_ipv4() => prefix_of_mask(mask)?,
                None => return None,
            },
        };
        Some(Net { ip, prefix })
    }

    pub fn network(self) -> Net {
        let ip = match self.ip {
            IpAddr::V4(ip) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                IpAddr::V4((u32::from(ip) & mask).into())
            }
            IpAddr::V6(ip) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                IpAddr::V6((u128::from(ip) & mask).into())
            }
        };
        Net { ip, ..self }
    }

    pub fn contains(self, ip: IpAddr) -> bool {
        self.ip.is_ipv4() == ip.is_ipv4()
            && bits(Net { ip, ..self }.network().ip) == bits(self.network().ip)
    }
}

fn prefix_of_mask(mask: &str) -> Option<u8> {
    let mask: std::net::Ipv4Addr = mask.parse().ok()?;
    let ones_first =
        |m: u32| (m.leading_ones() + m.trailing_zeros() >= 32).then(|| m.leading_ones() as u8);
    ones_first(mask.into()).or_else(|| ones_first(!u32::from(mask)))
}

impl fmt::Display for Net {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.ip, self.prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networks() {
        for (text, want) in [
            ("10.77.0.2", "10.77.0.2/32"),
            ("10.77.0.2/24", "10.77.0.0/24"),
            ("10.43.0.1/255.255.255.0", "10.43.0.0/24"),
            ("10.43.0.1/0.0.0.255", "10.43.0.0/24"),
            ("10.43.0.1/0.0.0.0", "0.0.0.0/0"),
            ("10.43.0.1/255.255.255.255", "10.43.0.1/32"),
            ("10.43.0.1/024", "10.43.0.0/24"),
            ("0.0.0.0/0", "0.0.0.0/0"),
            ("FD00:0:0::1/64", "fd00::/64"),
            ("::/0", "::/0"),
            ("::ffff:1.2.3.4", "::ffff:1.2.3.4/128"),
            ("fe80::1%wlan0/64", "fe80::/64"),
        ] {
            assert_eq!(
                Net::parse(text).unwrap().network().to_string(),
                want,
                "{text}"
            );
        }
        for bad in [
            "",
            "/",
            "10.0.0.1/",
            "10.0.0.1/33",
            "10.0.0.1/-1",
            "10.0.0.1/24/8",
            "10.0.0.1/255.0.255.0",
            "10.0.0/24",
            "010.0.0.1",
            "10.0.0.256",
            " 10.0.0.1",
            "fd00::1/129",
            "fd00::1/ffff::",
            "fe80::1%",
            "fe80::1%a%b",
            "10.0.0.1%eth0",
            "example",
        ] {
            assert_eq!(Net::parse(bad), None, "{bad}");
        }
        assert!(
            is_address("fe80::1%wlan0")
                && !is_address("fe80::1%wlan0/64")
                && !is_address("10.0.0.1/32")
        );
    }

    #[test]
    fn contains() {
        let net = Net::parse("10.55.0.0/24").unwrap();
        assert!(net.contains("10.55.0.200".parse().unwrap()));
        assert!(!net.contains("10.55.1.1".parse().unwrap()));
        assert!(!net.contains("::a37:1".parse().unwrap()));
    }
}
