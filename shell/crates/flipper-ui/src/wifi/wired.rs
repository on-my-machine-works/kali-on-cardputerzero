use super::{
    card_list, drow, family_lines, field, field_lines, is_yes, metric, parse_details, place_cards,
    DetailRow, DetailView, Details,
};
use crate::sysinfo::{format_bytes, format_speed, output, Iface};

/// Not `known` for a port that NetworkManager leaves alone, such as the USB-C link.
pub fn details(port: &str) -> Details {
    Details { port: port.into(), ..profile(port).unwrap_or_default() }
}

fn profile(port: &str) -> Option<Details> {
    let device =
        output(&["nmcli", "-g", "GENERAL.NM-MANAGED,GENERAL.CON-UUID", "device", "show", port])?;
    let mut lines = device.lines();
    if lines.next() != Some("yes") {
        return None;
    }
    let read = |uuid: &str| output(&["nmcli", "-t", "connection", "show", "uuid", uuid]);
    if let Some(uuid) = lines.next().filter(|uuid| !uuid.is_empty()) {
        return Some(parse_details(port, &read(uuid)?));
    }
    let mac = std::fs::read_to_string(format!("/sys/class/net/{port}/address")).unwrap_or_default();
    let list = output(&["nmcli", "-t", "-f", "UUID,TYPE,DEVICE", "connection", "show"])?;
    let idle = list.lines().filter_map(|l| l.strip_suffix(":802-3-ethernet:")).filter_map(read);
    Some(choose(idle, port, mac.trim()))
}

/// Ranks the profiles as NetworkManager does when a cable is plugged in. Without one it
/// uses automatic addresses.
fn choose(profiles: impl Iterator<Item = String>, port: &str, mac: &str) -> Details {
    let best = profiles
        .filter_map(|text| {
            let fields = field_lines(&text);
            let number = |key| field(&fields, key).parse::<i64>().unwrap_or(0);
            let bound = |key, to: &str| {
                let value = field(&fields, key);
                value.is_empty() || value.eq_ignore_ascii_case(to)
            };
            let fits = bound("connection.interface-name", port)
                && bound("802-3-ethernet.mac-address", mac);
            let rank = (
                is_yes(&field(&fields, "connection.autoconnect")),
                number("connection.autoconnect-priority"),
                number("connection.timestamp"),
            );
            fits.then_some((rank, text))
        })
        .max();
    let text = best.map_or("ipv4.method:auto\nipv6.method:auto".into(), |(_, text)| text);
    parse_details(port, &text)
}

pub fn rows(port: &Iface, details: Option<&Details>) -> DetailView {
    let mut rows = Vec::new();
    let speed = format_speed(port.speed);
    let link = match port.mtu {
        _ if !port.connected => "Not connected".into(),
        Some(mtu) if !speed.is_empty() => format!("{speed}, MTU {mtu}"),
        _ => "Connected".into(),
    };
    let traffic =
        format!("{} in, {} out", format_bytes(port.rx_bytes), format_bytes(port.tx_bytes));
    for (label, value) in [("Link:", link), ("Traffic:", traffic), ("MAC:", port.mac.clone())] {
        card_list(&mut rows, label, &[value]);
    }
    let note = |text: &str| DetailRow { value: text.into(), ..drow(6, metric::WIFI_KV_H) };
    let cards = match details {
        None => vec![vec![note("Loading..")]],
        Some(d) if d.known => vec![family_lines("IPv4", &d.ipv4), family_lines("IPv6", &d.ipv6)],
        Some(_) => {
            card_list(&mut rows, "IPv4:", &port.ipv4);
            card_list(&mut rows, "IPv6:", &port.ipv6);
            rows.push(note("Another program controls this port."));
            Vec::new()
        }
    };
    if !cards.is_empty() {
        rows.push(drow(0, metric::WIFI_SECTION_H));
    }
    place_cards(rows, &cards)
}

#[cfg(test)]
mod tests {
    use super::super::{ip::Version, DetailAct};
    use super::*;

    fn port() -> Iface {
        Iface {
            name: "lan0".into(),
            connected: true,
            speed: Some(100),
            rx_bytes: 103_000_000,
            tx_bytes: 20_000_000,
            mac: "00:e0:a1:07:6a:8d".into(),
            mtu: Some(1500),
            ..Iface::default()
        }
    }

    fn values(view: &DetailView, label: &str) -> Vec<String> {
        view.rows.iter().filter(|r| r.label == label).map(|r| r.value.clone()).collect()
    }

    #[test]
    fn the_card_shows_the_gateway_and_dns_of_the_lease() {
        let lease = parse_details(
            "lan0",
            "ipv4.method:auto\nipv4.gateway:\nIP4.ADDRESS[1]:192.0.2.9/24\n\
             IP4.GATEWAY:192.0.2.1\nIP4.DNS[1]:192.0.2.53\nipv6.method:disabled",
        );
        let view = rows(&port(), Some(&lease));
        assert_eq!(values(&view, "Link:"), ["100Mb/s, MTU 1500"]);
        assert_eq!(values(&view, "Traffic:"), ["103 MB in, 20.0 MB out"]);
        assert_eq!(values(&view, "Gateway:"), ["192.0.2.1"]);
        assert_eq!(values(&view, "DNS:"), ["192.0.2.53"]);
        let opens: Vec<_> = view.rows.iter().filter(|r| r.selectable).map(|r| r.act).collect();
        assert_eq!(opens, [DetailAct::Card(Version::V4), DetailAct::Card(Version::V6)]);
    }

    #[test]
    fn a_port_of_another_program_shows_its_addresses_and_opens_nothing() {
        let usb = Iface { ipv4: vec!["10.55.0.1".into()], ..port() };
        let view = rows(&usb, Some(&Details::default()));
        assert_eq!(values(&view, "IPv4:"), ["10.55.0.1"]);
        assert_eq!(view.rows.last().unwrap().value, "Another program controls this port.");
        assert!(view.rows.iter().all(|r| !r.selectable));
    }

    #[test]
    fn an_unplugged_port_offers_the_profile_that_would_start() {
        let profile = |port: &str, auto: &str, priority: i32, time: i32, method: &str| {
            format!(
                "connection.interface-name:{port}\nconnection.autoconnect:{auto}\n\
                 connection.autoconnect-priority:{priority}\nconnection.timestamp:{time}\n\
                 ipv4.method:{method}"
            )
        };
        let pick = |profiles: &[String]| {
            choose(profiles.iter().cloned(), "lan0", "00:e0:a1:07:6a:8d").ipv4.method
        };
        let any = profile("", "yes", 0, 10, "auto");
        let recent = profile("lan0", "yes", 0, 20, "manual");
        assert_eq!(pick(&[any.clone(), recent.clone()]), "manual");
        assert_eq!(pick(&[any.clone(), profile("eth0", "yes", 9, 90, "manual")]), "auto");
        assert_eq!(pick(&[any.clone(), profile("lan0", "no", 9, 90, "manual")]), "auto");
        assert_eq!(pick(&[recent, profile("lan0", "yes", -999, 90, "auto")]), "manual");
        let bound = |mac: &str| format!("802-3-ethernet.mac-address:{mac}\nipv4.method:manual");
        assert_eq!(pick(&[bound(r"00\:E0\:A1\:07\:6A\:8D")]), "manual");
        assert_eq!(pick(&[bound(r"02\:00\:00\:00\:00\:01")]), "auto");
        assert_eq!(pick(&[]), "auto");
    }
}
