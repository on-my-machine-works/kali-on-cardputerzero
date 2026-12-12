//! Made-up values for `czctl --png --demo`, so the screenshots in the docs show the
//! same device every time, and never a real address, network name or PIN.

use std::sync::atomic::{AtomicBool, Ordering};

use flipper_ui::net::{Connectivity, Net};
use flipper_ui::status::{Idle, Link};
use flipper_ui::{Ethernet, Status};

use super::menus::Stat;

static ON: AtomicBool = AtomicBool::new(false);

pub fn enable() {
    ON.store(true, Ordering::Relaxed);
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// The status bar: a charged battery, Wi-Fi, and the USB-C link.
pub fn status() -> Status {
    Status {
        battery: 94,
        charging: false,
        wifi_connected: true,
        wifi_quality: 80,
        ethernet: Ethernet::Usb,
        modem_available: false,
        access_tech: "",
        modem_quality: 0,
    }
}

/// The idle screen: the documented USB-C address and a private Wi-Fi one.
pub fn idle() -> Idle {
    let link =
        |name: &str, v4: &str| Link { name: name.into(), v4: vec![v4.into()], v6: Vec::new() };
    Idle {
        battery_temp: Some(314),
        cpu_temp: Some(408),
        power_mw: Some(-610),
        hostname: "kali-cardputerzero".into(),
        profile: String::new(),
        links: vec![link("USB ETH", "10.55.0.1"), link("WIFI", "192.168.42.13")],
    }
}

/// Wi-Fi on and connected to a made-up network.
pub fn net() -> Net {
    Net {
        airplane: false,
        wifi_enabled: true,
        wifi_connected: true,
        wifi_connecting: false,
        ssid: "Kali-Lab-2.4G".into(),
        connectivity: Connectivity::Full,
        portal: false,
    }
}

/// Rows whose live text would show a secret, the Web KVM PIN, or disagree with the
/// made-up status bar.
pub fn row_status(stat: &Stat) -> Option<String> {
    match stat {
        Stat::WebKvm if on() => Some("< USB: 482910 >".into()),
        Stat::KvmPin if on() => Some("482910".into()),
        Stat::Ethernet if on() => Some("Connected (USB)".into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_values_name_no_real_device() {
        let idle = idle();
        assert_eq!(idle.hostname, "kali-cardputerzero");
        assert_eq!(idle.links[0].v4, ["10.55.0.1"]);
        assert_eq!(net().ssid, "Kali-Lab-2.4G");
        assert_eq!(row_status(&Stat::WebKvm), None, "off unless enabled");
    }
}
