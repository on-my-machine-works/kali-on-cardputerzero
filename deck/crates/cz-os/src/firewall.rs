//! The nftables rules of `cz-stealth` and `cz-share`. Each has a table of its own, so neither
//! touches the rules of the tunnel or of the user.

use std::process::Stdio;

use super::run::{self, command, quiet};

/// `cz-share` puts the port that it serves into this set, and `cz-stealth` lets it through.
pub const STEALTH: &str = "inet cz_stealth";
pub const SHARED: &str = "set shared { type ifname; }";

/// A name that is safe in the rules.
pub fn is_port(name: &str) -> bool {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"_.-".contains(&b);
    (1..=15).contains(&name.len()) && name.bytes().all(is_plain)
}

/// Loads all of the rules or none of them. Shows why it failed.
pub fn load(rules: &str) -> bool {
    run::feed(&mut command(&["nft", "-f", "-"]), rules)
}

/// `load`, without a word about a failure.
pub fn try_load(rules: &str) -> bool {
    run::feed(command(&["nft", "-f", "-"]).stderr(Stdio::null()), rules)
}

/// Rules that put a new table in the place of the old one, in one step.
pub fn table(name: &str, body: &str) -> String {
    format!("add table {name}\ndelete table {name}\ntable {name} {{\n{body}}}\n")
}

/// The chains of releases up to v0.14, which used `iptables`.
pub fn remove_old_chains(names: &[&str]) {
    for tool in ["iptables", "ip6tables"] {
        let rules = run::output(&[tool, "-S"]).unwrap_or_default();
        for args in old_chains(&rules, names) {
            let argv: Vec<_> = [tool].into_iter().chain(args).collect();
            quiet(&argv);
        }
    }
}

fn old_chains<'a>(rules: &'a str, names: &[&'a str]) -> Vec<Vec<&'a str>> {
    let mut calls = Vec::new();
    let mut found = Vec::new();
    for rule in rules.lines() {
        let words: Vec<_> = rule.split_whitespace().collect();
        match words[..] {
            ["-N", chain] if names.contains(&chain) => found.push(chain),
            ["-A", "INPUT", .., "-j", chain] if names.contains(&chain) => {
                calls.push([&["-D"], &words[1..]].concat());
            }
            _ => {}
        }
    }
    for chain in found {
        calls.push(vec!["-F", chain]);
        calls.push(vec!["-X", chain]);
    }
    calls
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_named_chains_go() {
        let rules = "-P INPUT ACCEPT\n-N CZ_STEALTH\n-N CZ_USB_GUARD\n-N MINE\n\
                     -A INPUT -d 10.55.0.1/32 -p tcp -m tcp --dport 1080 -j CZ_USB_GUARD\n\
                     -A INPUT -j MINE\n-A INPUT -j CZ_STEALTH\n-A CZ_STEALTH -i lo -j ACCEPT\n";
        let calls = old_chains(rules, &["CZ_STEALTH", "CZ_USB_GUARD"]);
        let calls: Vec<_> = calls.iter().map(|args| args.join(" ")).collect();
        let want = [
            "-D INPUT -d 10.55.0.1/32 -p tcp -m tcp --dport 1080 -j CZ_USB_GUARD",
            "-D INPUT -j CZ_STEALTH",
            "-F CZ_STEALTH",
            "-X CZ_STEALTH",
            "-F CZ_USB_GUARD",
            "-X CZ_USB_GUARD",
        ];
        assert_eq!(calls, want);
        assert!(old_chains("-P INPUT ACCEPT\n", &["CZ_STEALTH"]).is_empty());
    }
}
