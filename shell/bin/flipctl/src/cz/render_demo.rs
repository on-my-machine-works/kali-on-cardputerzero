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
        tunnel_badge: "",
        tunnel_tone: 0,
        clock: Some(flipper_ui::clock::Time { hour: 13, minute: 37, twelve: false }),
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
        power_ma: Some(-161),
        hostname: "kali-cardputerzero".into(),
        profile: String::new(),
        links: vec![link("USB ETH", "10.55.0.1"), link("WIFI", "192.168.42.13")],
    }
}

/// `CZ_DEMO_BADGES="MESH: 3,SHARE"` opens the strip.
pub fn idle_badges() -> Vec<String> {
    let badges = std::env::var("CZ_DEMO_BADGES").unwrap_or_default();
    badges.split(',').filter(|b| !b.is_empty()).map(Into::into).collect()
}

pub fn hdmi() -> flipper_ui::ui::HdmiInfo {
    let snap = flipper_ui::desktop::DesktopSnap {
        workspace: 2,
        output_label: "HDMI".into(),
        vnc: "off",
        cpu_pct: 12,
        ram_pct: 61,
        zram_used_mb: 52,
        zram_total_mb: 208,
        ..Default::default()
    };
    super::desktop_hud::hdmi_info(&snap, Default::default())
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

pub fn package_installed(i: usize) -> Option<bool> {
    on().then_some(matches!(i, 0 | 1 | 2 | 4))
}

/// Rows whose live text would show a secret, the Web KVM PIN, or disagree with the
/// made-up status bar.
pub fn row_status(stat: &Stat) -> Option<String> {
    match stat {
        Stat::Stealth if on() => Some("Stealth".into()),
        Stat::Bluetooth if on() => Some("OFF".into()),
        Stat::KvmMenu if on() => Some("USB / HTTPS".into()),
        Stat::WebKvm if on() => Some("< USB >".into()),
        Stat::KvmPin if on() => Some("482910".into()),
        Stat::Ethernet if on() => Some("Connected (USB)".into()),
        Stat::TextEditor if on() => Some("vim".into()),
        Stat::KbdLayout if on() => Some("< US >".into()),
        Stat::TimeZone if on() => Some("UTC".into()),
        Stat::TempUnit if on() => Some("< C >".into()),
        Stat::PowerUnit if on() => Some("< W >".into()),
        Stat::TimeFormat if on() => Some("< 24h >".into()),
        Stat::AutoTime if on() => Some("< ON >".into()),
        Stat::Date if on() => Some("2026-12-26".into()),
        Stat::Package(i) if on() => Some(if matches!(i, 0 | 1 | 2 | 4) {
            "Installed".into()
        } else {
            format!("Get, {} MB", super::packages::PACKAGES[*i].mb)
        }),
        Stat::VncPassword if on() => Some("Changed".into()),
        Stat::VncEncryption if on() => Some("Default".into()),
        Stat::Security(item) if on() => Some(
            match item {
                super::security::Item::Password => "Changed",
                super::security::Item::Sudo => "Asks password",
                super::security::Item::Ssh => "Keys only",
                super::security::Item::WebKvm => "USB / HTTPS + PIN",
            }
            .into(),
        ),
        Stat::SecuritySummary(summary) if on() => Some(
            match summary {
                super::security::Summary::Lock => "Password, 5m",
                super::security::Summary::Access => "Hardened",
                super::security::Summary::Ports => "Web KVM + USB",
                super::security::Summary::Vault => "Locked",
                super::security::Summary::Harden => "Hardened",
            }
            .into(),
        ),
        Stat::UsbGadget if on() => Some("< NET >".into()),
        Stat::UsbSummary if on() => Some("NET".into()),
        Stat::LinksSummary if on() => Some("USB".into()),
        Stat::SharingSummary if on() => Some("OFF".into()),
        Stat::TunnelSummary if on() => Some("OFF".into()),
        Stat::ShareUplink if on() => Some("Direct".into()),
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
