//! Who is on the shared side now.

use std::collections::BTreeSet;
use std::path::Path;

use cz_os::{files, run::output};

/// One `address name` line for each client: the stations of the hotspot, or the live neighbors
/// on the Ethernet port. The names are from the leases of NetworkManager's dnsmasq. That file
/// alone also lists devices that left long ago.
pub fn list(mode: &str, port: &str) -> String {
    let macs = if mode == "hotspot" {
        stations(&output(&["iw", "dev", port, "station", "dump"]).unwrap_or_default())
    } else {
        neighbors(&output(&["ip", "neigh", "show", "dev", port]).unwrap_or_default())
    };
    let leases = format!("/var/lib/NetworkManager/dnsmasq-{port}.leases");
    with_leases(macs, &files::text(Path::new(&leases)))
}

fn stations(dump: &str) -> BTreeSet<String> {
    let macs = dump
        .lines()
        .filter_map(|line| line.strip_prefix("Station "));
    macs.filter_map(|rest| Some(rest.split_whitespace().next()?.to_lowercase()))
        .collect()
}

fn neighbors(list: &str) -> BTreeSet<String> {
    let is_live = |line: &&str| !line.contains("FAILED") && !line.contains("INCOMPLETE");
    let mac = |line: &str| {
        let mut words = line.split_whitespace();
        words.find(|word| *word == "lladdr")?;
        Some(words.next()?.to_lowercase())
    };
    list.lines().filter(is_live).filter_map(mac).collect()
}

/// A lease is `END MAC ADDRESS NAME ID`, and `*` is a client without a name.
fn with_leases(mut macs: BTreeSet<String>, leases: &str) -> String {
    let mut out = String::new();
    for lease in leases.lines() {
        let words: Vec<_> = lease.split_whitespace().collect();
        let [_, mac, address, name, ..] = words[..] else {
            continue;
        };
        if macs.remove(&mac.to_lowercase()) {
            let name = if name == "*" { "-" } else { name };
            out += &format!("{address} {name}\n");
        }
    }
    for mac in macs {
        out += &format!("- {mac}\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_is_there_now_and_has_the_name_of_its_lease() {
        let macs = stations(
            "Station AA:00:00:00:00:01 (on wlan0)\n\tinactive time:\t10 ms\n\
             Station aa:00:00:00:00:02 (on wlan0)\nStation aa:00:00:00:00:03 (on wlan0)\n",
        );
        let leases = "1 aa:00:00:00:00:01 10.42.0.5 phone *\n2 AA:00:00:00:00:02 10.42.0.6 * *\n\
                      3 aa:00:00:00:00:09 10.42.0.7 gone *\n4 aa:00:00:00:00:01 10.42.0.8 again *\n\
                      cut off\n";
        let want = "10.42.0.5 phone\n10.42.0.6 -\n- aa:00:00:00:00:03\n";
        assert_eq!(with_leases(macs, leases), want);

        let macs = neighbors(
            "10.42.0.5 lladdr AA:00:00:00:00:01 REACHABLE\n10.42.0.6 INCOMPLETE\n\
             10.42.0.7 lladdr aa:00:00:00:00:03 FAILED\n10.42.0.8 lladdr\n",
        );
        assert_eq!(with_leases(macs, ""), "- aa:00:00:00:00:01\n");
        assert_eq!(with_leases(BTreeSet::new(), leases), "");
    }
}
