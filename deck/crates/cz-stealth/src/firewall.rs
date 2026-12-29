//! The table of `cz-stealth`. A new one takes the place of the old one in one step, so there is
//! no moment without rules.

use cz_os::firewall::{load, remove_old_chains, table, try_load, SHARED, STEALTH};
use cz_os::{conf, run::quiet};

use super::Mode;

/// Linux accepts a packet for 10.55.0.1 on every interface, so a neighbor on Wi-Fi or Ethernet
/// could reach the USB proxy (microsocks). This guard is up in every mode.
const USB_PROXY: &str = "
    chain usb_proxy {
        type filter hook input priority filter - 10; policy accept;
        ip daddr 10.55.0.1 tcp dport 1080 iifname != { \"lo\", \"usb0\", \"flipusb0\" } drop
    }
";
/// The port of `cz-share` passes here: its own table lets DHCP, DNS and ping in, and drops the
/// rest. A ping that runs since before the mode belongs to a connection that is established, so
/// its rule comes first.
const INPUT: &str = "
    chain input {
        type filter hook input priority filter - 10; policy accept;
        iifname \"lo\" accept
        iifname \"usb0\" accept
        iifname != @shared icmp type echo-request drop
        iifname != @shared icmpv6 type echo-request drop
        ct state established,related accept
        udp sport 67 udp dport 68 meta nfproto ipv4 accept
        udp sport 547 udp dport 546 meta nfproto ipv6 accept
        iifname @shared accept
        icmpv6 type { nd-router-advert, nd-neighbor-solicit, nd-neighbor-advert } accept
";
/// The Radio IQ server (rtl_tcp) that the user started on the LAN. The port answers only while
/// it listens.
const IQ_SERVER: &str = "
        ip daddr != 10.55.0.1 tcp dport 1234 socket wildcard { 0, 1 } accept
";
const DROP: &str = "
        iifname { \"wlan*\", \"wlx*\", \"lan*\", \"eth*\", \"en*\", \"ppp*\", \"wwan*\", \"usb*\" } drop
    }
";

/// `false` when the rules did not load. The rules before that stay.
pub fn apply(mode: Mode, share: &str) -> bool {
    let shared = shared_port(share);
    // A kernel without the `socket` match cannot open the port of the IQ server.
    let is_loaded = mode == Mode::Stealth && try_load(&rules(mode, shared, IQ_SERVER))
        || load(&rules(mode, shared, ""));
    if is_loaded {
        remove_old_chains(&["CZ_STEALTH", "CZ_USB_GUARD"]);
    }
    is_loaded
}

fn rules(mode: Mode, shared: Option<&str>, iq_server: &str) -> String {
    let mut body = format!("    {SHARED}\n{USB_PROXY}");
    if mode != Mode::Off {
        body.extend([INPUT, iq_server, DROP]);
    }
    let mut rules = table(STEALTH, &body);
    if let Some(port) = shared {
        rules += &format!("add element {STEALTH} shared {{ \"{port}\" }}\n");
    }
    rules
}

fn shared_port(state: &str) -> Option<&str> {
    let port = conf::get(state, "IFACE")?;
    let is_on = matches!(conf::get(state, "MODE"), Some("hotspot" | "lan"));
    (is_on && cz_os::firewall::is_port(port)).then_some(port)
}

pub fn is_active(is_root: bool) -> bool {
    let list = [
        "sudo",
        "-n",
        "nft",
        "list",
        "chain",
        "inet",
        "cz_stealth",
        "input",
    ];
    quiet(&list[if is_root { 2 } else { 0 }..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_port_that_is_shared_now_passes() {
        for (state, want) in [
            ("MODE=hotspot\nIFACE=wlan0\n", Some("wlan0")),
            ("MODE=lan\nIFACE=lan0\n", Some("lan0")),
            ("MODE=off\nIFACE=wlan0\n", None),
            ("MODE=lan\nIFACE=\n", None),
            ("MODE=lan\nIFACE=a\" } accept #\n", None),
            ("MODE=lan\nIFACE=a234567890123456\n", None),
            ("IFACE=wlan0\n", None),
            ("", None),
        ] {
            assert_eq!(shared_port(state), want, "{state:?}");
        }
    }

    #[test]
    fn each_mode_has_its_rules() {
        let of = |mode, iq| rules(mode, Some("wlan0"), iq);
        let off = of(Mode::Off, "");
        assert!(off.contains("chain usb_proxy") && !off.contains("chain input"));
        for rules in [off, of(Mode::Passive, ""), of(Mode::Stealth, IQ_SERVER)] {
            assert!(rules.starts_with("add table inet cz_stealth\ndelete table inet cz_stealth\n"));
            assert!(rules.ends_with("}\nadd element inet cz_stealth shared { \"wlan0\" }\n"));
            assert_eq!(rules.matches('{').count(), rules.matches('}').count());
        }
        let stealth = of(Mode::Stealth, IQ_SERVER);
        let at = |text| stealth.find(text).unwrap();
        assert!(!stealth.contains("\"usb*\" accept"));
        assert!(at("@shared accept") < at("dport 1234") && at("dport 1234") < at("\"wlan*\""));
        assert!(at("\"usb0\" accept") < at("icmp type echo-request drop"));
        assert!(at("\"usb0\" accept") < at("\"usb*\" } drop"));
        assert!(at("icmpv6 type echo-request drop") < at("ct state established"));
    }
}
