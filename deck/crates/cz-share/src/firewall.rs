//! The shared side reaches DHCP, DNS and ping on the device, no more. NetworkManager makes the
//! rules for the traffic that goes through the device.

use cz_os::firewall::{load, remove_old_chains, table, SHARED, STEALTH};

const TABLE: &str = "inet cz_share";
const OLD_CHAIN: &str = "CZ_SHARE";

/// `false` when the rules did not load. Then nothing changed.
pub fn open(port: &str, allows_ssh: bool) -> bool {
    let is_loaded = load(&rules(Some(port), allows_ssh));
    if is_loaded {
        remove_old_chains(&[OLD_CHAIN]);
    }
    is_loaded
}

pub fn close() {
    load(&rules(None, false));
    remove_old_chains(&[OLD_CHAIN]);
}

fn rules(port: Option<&str>, allows_ssh: bool) -> String {
    // Stealth Mode drops everything on Wi-Fi and Ethernet, but the shared port is ours.
    let mut rules = format!("table {STEALTH} {{\n    {SHARED}\n}}\nflush set {STEALTH} shared\n");
    let Some(port) = port else {
        return rules + &format!("add table {TABLE}\ndelete table {TABLE}\n");
    };
    let ssh = if allows_ssh {
        "        tcp dport 22 accept\n"
    } else {
        ""
    };
    rules += &table(
        TABLE,
        &format!(
            "    chain input {{
        type filter hook input priority filter - 5; policy accept;
        iifname != \"{port}\" accept
        ct state established,related accept
        meta nfproto ipv4 udp dport {{ 53, 67 }} accept
        meta nfproto ipv4 tcp dport 53 accept
        meta l4proto {{ icmp, ipv6-icmp }} accept
{ssh}        drop
    }}
"
        ),
    );
    rules + &format!("add element {STEALTH} shared {{ \"{port}\" }}\n")
}

#[cfg(test)]
mod tests {
    use super::rules;

    #[test]
    fn a_port_gets_dhcp_dns_and_ping_and_ssh_only_when_allowed() {
        let on = rules(Some("wlan0"), false);
        assert!(on.contains("iifname != \"wlan0\" accept") && !on.contains("dport 22"));
        assert!(on.contains("        drop\n    }\n}\n"));
        assert!(on.ends_with("add element inet cz_stealth shared { \"wlan0\" }\n"));
        assert!(rules(Some("lan0"), true).contains("tcp dport 22 accept\n        drop"));
        let off = "table inet cz_stealth {\n    set shared { type ifname; }\n}\n\
                   flush set inet cz_stealth shared\nadd table inet cz_share\n\
                   delete table inet cz_share\n";
        assert_eq!(rules(None, true), off);
    }
}
