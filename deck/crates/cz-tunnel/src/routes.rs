//! Policy routing. Packets with the mark of a tunnel program take the normal routes, and all
//! others the tunnel. A rule, a route or an interface of somebody else is never replaced.

use super::device::Device;
use super::error::{failed, Error, Result};
use super::faults;
use super::net::Net;
use super::network::IP;
use super::nft::TAP_MARK;
use super::share::Share;
use super::state::{Route, Routing, SavedRoute, State};
use super::text::quoted;
use super::wireguard::MARK;

const V4: &str = "-4";
const V6: &str = "-6";
const TUNNEL_TABLE: u32 = 155;
const TAP_TABLE: u32 = 166;
pub const TAP_LINK: &str = "tun66";
const USB_LINK: &str = "usb0";

/// What `ip route show` adds and `ip route replace` does not accept.
const ONLY_SHOWN: [&str; 7] = [
    "linkdown",
    "dead",
    "offload",
    "rt_trap",
    "trap",
    "pervasive",
    "unresolved",
];

/// The rules and routes of one session.
pub struct Wanted {
    link: String,
    table: u32,
    has_ipv6: bool,
    /// Priority and rule.
    rules_v4: Vec<(u32, String)>,
    rules_v6: Vec<(u32, String)>,
    /// The proxy on the USB host, which stays outside the tunnel.
    usb_host: Option<String>,
}

impl Wanted {
    /// All traffic of the device goes into the tunnel.
    pub fn device(state: &State, share: Option<&Share>, usb_host: Option<&str>) -> Wanted {
        let in_grace = state.status == "portal-grace" || state.switches.in_grace();
        let marked = format!("fwmark {MARK:#x} lookup main");
        let others = format!("not fwmark {MARK:#x} lookup {TUNNEL_TABLE}");
        let mut rules_v4 = vec![(150, "to 10.55.0.0/24 lookup main".into())];
        if let Some(share) = share {
            rules_v4.push((151, format!("to {} lookup main", share.subnet)));
        }
        rules_v4.push((152, marked.clone()));
        if let Some(uid) = state.bypass_uid {
            rules_v4.push((154, format!("uidrange {uid}-{uid} lookup main")));
        }
        if state.switches.lan_bypass == "on" {
            rules_v4.push((153, "lookup main suppress_prefixlength 0".into()));
        }
        let mut rules_v6 = Vec::new();
        if !in_grace {
            rules_v4.push((155, others.clone()));
        }
        if state.has_ipv6_tun {
            rules_v6.push((152, marked));
            if !in_grace {
                rules_v6.push((155, others));
            }
        } else if state.switches.is_strict() && !in_grace {
            // Programs get an error at once, and do not wait for a tunnel that has no IPv6.
            rules_v6 = vec![
                (150, "to ::1/128 lookup main".into()),
                (151, "to fe80::/10 lookup main".into()),
                (152, marked),
                (155, "unreachable".into()),
            ];
        }
        Wanted {
            link: state.iface().into(),
            table: TUNNEL_TABLE,
            has_ipv6: state.has_ipv6_tun,
            rules_v4,
            rules_v6,
            usb_host: usb_host.map(str::to_string),
        }
    }

    /// Only the marked packets of the device under test go into the tunnel.
    pub fn tap() -> Wanted {
        Wanted {
            link: TAP_LINK.into(),
            table: TAP_TABLE,
            has_ipv6: false,
            rules_v4: vec![(166, format!("fwmark {TAP_MARK:#x} lookup {TAP_TABLE}"))],
            rules_v6: Vec::new(),
            usb_host: None,
        }
    }
}

/// The proxy on the USB host in the routes of a session.
pub fn usb_host_of(routing: &Routing) -> Option<String> {
    let mut pinned = routing.pinned_routes.iter();
    let (prefix, _) = pinned.find(|(_, link)| link == USB_LINK)?;
    prefix.split('/').next().map(str::to_string)
}

impl Routing {
    fn owns_default(&self, family: &str, table: u32) -> bool {
        let tables = if family == V6 {
            &self.route_tables_v6
        } else {
            &self.route_tables_v4
        };
        tables.contains(&table)
    }
}

/// For a step that can fail. A stop signal still ends the command.
fn worked(done: Result<()>) -> Result<bool> {
    match done {
        Err(Error::Stopped) => Err(Error::Stopped),
        done => Ok(done.is_ok()),
    }
}

impl Device {
    pub fn check_link_is_free(&self, name: &str, ours: &[String]) -> Result<()> {
        if !self.has_link(name) || ours.iter().any(|own| own == name) {
            return Ok(());
        }
        failed(format!(
            "Network interface {} already exists and is not managed by cz-tunnel \
             (refusing to overwrite independent VPN/tunnel interface).",
            quoted(name)
        ))
    }

    /// `ours` are the rules and routes of the session that ends for this one.
    pub fn check_routes_are_free(&self, wanted: &Wanted, ours: &Routing) -> Result<()> {
        for (family, rules, own, routing) in [
            (V4, &wanted.rules_v4, &ours.rule_prios_v4, "Routing"),
            (V6, &wanted.rules_v6, &ours.rule_prios_v6, "IPv6 routing"),
        ] {
            if rules.is_empty() {
                continue;
            }
            let used = self.rule_priorities(family);
            let taken = |priority: &u32| used.contains(priority) && !own.contains(priority);
            let taken: Vec<_> = rules.iter().map(|(p, _)| *p).filter(taken).collect();
            if !taken.is_empty() {
                return failed(format!(
                    "{routing} rule priorities {taken:?} are already in use outside cz-tunnel; \
                     refusing to overwrite."
                ));
            }
        }
        for family in [V4, V6].iter().take(1 + usize::from(wanted.has_ipv6)) {
            let table = wanted.table;
            let is_ours = ours.owns_default(family, table);
            if !is_ours
                && !self
                    .routes(family, &table.to_string(), "default")
                    .is_empty()
            {
                return failed(format!(
                    "Routing table {table} ({family}) already contains an unowned default route; \
                     refusing to overwrite."
                ));
            }
        }
        Ok(())
    }

    fn rule_priorities(&self, family: &str) -> Vec<u32> {
        if self.fake_net {
            return faults::rule_priorities(self, family);
        }
        let shown = self.ask(&[IP, family, "rule", "show"]);
        let shown = shown.filter(|done| done.ok()).map(|done| done.text());
        let lines = shown.iter().flat_map(|text| text.lines());
        lines
            .filter_map(|line| line.split(':').next()?.trim().parse().ok())
            .collect()
    }

    /// Each route as the words that `ip route replace` needs to make it again.
    fn routes(&self, family: &str, table: &str, prefix: &str) -> Vec<Vec<String>> {
        if self.fake_net {
            return faults::routes(self, family, table, prefix);
        }
        let shown = self.ask(&[IP, family, "route", "show", "table", table, "exact", prefix]);
        let shown = shown.filter(|done| done.ok()).map(|done| done.text());
        let lines = shown.iter().flat_map(|text| text.lines());
        let words = |line: &str| -> Vec<String> {
            let words = line.split_whitespace().filter(|w| !ONLY_SHOWN.contains(w));
            words.map(str::to_string).collect()
        };
        lines.map(words).filter(|words| !words.is_empty()).collect()
    }

    /// Replaces the rules and routes in `owned`. `owned` always lists what is there, so that a
    /// rollback at any step removes it.
    pub fn set_routes(&self, wanted: &Wanted, owned: &mut Routing) -> Result<()> {
        self.check_routes_are_free(wanted, owned)?;
        self.remove_routes(owned);
        if let Some(host) = &wanted.usb_host {
            self.add_route(V4, None, &format!("{host}/32"), USB_LINK, owned)?;
        }
        self.add_route(V4, Some(wanted.table), "default", &wanted.link, owned)?;
        for (priority, rule) in &wanted.rules_v4 {
            self.add_rule(V4, *priority, rule, owned)?;
        }
        // A kernel without IPv6 refuses these, and has nothing to protect.
        let table = wanted.has_ipv6.then_some(wanted.table);
        if table.is_none() || worked(self.add_route(V6, table, "default", &wanted.link, owned))? {
            for (priority, rule) in &wanted.rules_v6 {
                worked(self.add_rule(V6, *priority, rule, owned))?;
            }
        }
        Ok(())
    }

    /// The networks behind the server of a dropbox. The default route of the device stays.
    pub fn add_pivot_routes(
        &self,
        networks: &[String],
        link: &str,
        owned: &mut Routing,
    ) -> Result<()> {
        for network in networks {
            let Some(net) = Net::parse(network.trim()).map(Net::network) else {
                continue;
            };
            // `0.0.0.0/1` and `128.0.0.0/1` together are a default route too.
            if net.prefix <= 1 {
                continue;
            }
            let family = if net.ip.is_ipv6() { V6 } else { V4 };
            worked(self.add_route(family, None, &net.to_string(), link, owned))?;
        }
        Ok(())
    }

    fn add_rule(&self, family: &str, priority: u32, rule: &str, owned: &mut Routing) -> Result<()> {
        let number = priority.to_string();
        let mut argv = vec![IP, family, "rule", "add", "priority", &number];
        argv.extend(rule.split(' '));
        self.net(&argv)?;
        if family == V6 {
            owned.rule_prios_v6.push(priority);
        } else {
            owned.rule_prios_v4.push(priority);
        }
        Ok(())
    }

    /// Without a `table`, it is the main one. A route there can replace one, which is saved.
    fn add_route(
        &self,
        family: &str,
        table: Option<u32>,
        prefix: &str,
        link: &str,
        owned: &mut Routing,
    ) -> Result<()> {
        let mut saved = Vec::new();
        if table.is_none() {
            saved = self.routes(family, "main", prefix);
        }
        let number = table.map(|table| table.to_string());
        let mut argv = vec![IP, family, "route", "replace", prefix, "dev", link];
        argv.extend(number.iter().flat_map(|number| ["table", number]));
        self.net(&argv)?;
        if !saved.is_empty() {
            owned.saved_routes.push(SavedRoute {
                family: family.into(),
                table: "main".into(),
                prefix: prefix.into(),
                specs: saved,
            });
        }
        owned.added_routes.push(Route {
            family: family.into(),
            table: number.unwrap_or_else(|| "main".into()),
            prefix: prefix.into(),
            dev: link.into(),
        });
        match table {
            None => owned.pinned_routes.push((prefix.into(), link.into())),
            Some(table) if family == V6 => owned.route_tables_v6.push(table),
            Some(table) => owned.route_tables_v4.push(table),
        }
        Ok(())
    }

    pub fn remove_routes(&self, owned: &mut Routing) {
        let owned = std::mem::take(owned);
        for (family, rules) in [(V4, &owned.rule_prios_v4), (V6, &owned.rule_prios_v6)] {
            for priority in rules.iter().rev() {
                self.try_net(&[IP, family, "rule", "del", "priority", &priority.to_string()]);
            }
        }
        for route in owned.added_routes.iter().rev() {
            let mut argv = vec![IP, &route.family, "route", "del", &route.prefix];
            if !route.dev.is_empty() {
                argv.extend(["dev", &route.dev]);
            }
            if route.table != "main" {
                argv.extend(["table", &route.table]);
            }
            self.try_net(&argv);
        }
        for saved in owned.saved_routes.iter().rev() {
            for words in &saved.specs {
                let mut argv = vec![IP, &saved.family, "route", "replace"];
                argv.extend(words.iter().map(String::as_str));
                if saved.table != "main" {
                    argv.extend(["table", &saved.table]);
                }
                self.try_net(&argv);
            }
        }
    }
}
