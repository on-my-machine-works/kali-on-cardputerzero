//! Headless 320x170 renders of every cz-netmap level over recorded nmap XML.
use std::time::Duration;

use cz_hub::{Hub, Kind, Target};
use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_netmap::state::Level;
use slint::ComponentHandle;

#[test]
fn every_level_renders_inside_chrome() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-netmap-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("CZ_CAPTURES_DIR", dir.join("captures"));
    std::env::set_var("CZ_STEALTH", "off");
    std::env::set_var("CZ_NMAP_PRIVILEGED", "1");
    assert!(cz_runner::fixture_mode());

    // A previous snapshot of the subnet, and the subnet on the hub (from cz-jack).
    let prev = cz_runner::fixture::read_fixture("netmap/nmap_F_10.0.20.0_24_prev.xml").unwrap();
    let (hosts, _) = cz_netmap::scan::parse_document(&prev);
    cz_netmap::db::Store::default()
        .with(|d| d.save_scan("10.0.20.0/24", "F", 1_796_000_000, "nmap -F 10.0.20.0/24", &hosts))
        .unwrap();
    Hub::open().push(Target::new(Kind::Cidr, "10.0.20.0/24", "cz-jack", "VLAN 20 Corp")).unwrap();

    let app = cz_netmap::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let save = |name: &str| {
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-netmap_{name}.png")));
    };
    save("profiles");
    shot::press(w, DeckKey::Soft(1));
    save("profiles_cmd");
    shot::press(w, DeckKey::Soft(1));

    // Pick the hub's subnet (after local presets) and scan it.
    let idx = app.inspect(|m| m.picker.shown().iter().position(|t| t.value == "10.0.20.0/24")).unwrap().unwrap();
    for _ in 0..idx {
        shot::press(w, DeckKey::Down);
    }
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.level()).unwrap(), Level::Hosts);
    assert!(shot::pump_until(|| !app.inspect(|m| m.running()).unwrap(), Duration::from_secs(10)), "scan hung");
    let s = app.inspect(|m| m.render()).unwrap();
    assert!(s.text().contains("+1 -1 Δ1") && s.text().contains("[-GONE]"), "{}", s.text());
    save("hosts");

    // The finished scan is on the hub for cz-lookglass.
    let hub = Hub::open().read();
    assert!(hub.recent_targets.iter().any(|t| t.source == "cz-netmap" && t.kind == Kind::Ip), "{hub:?}");

    shot::press(w, DeckKey::Enter);
    save("services");
    shot::press(w, DeckKey::Soft(3));
    assert_eq!(Hub::open().read().recent_targets[0].value, "10.0.20.1");
    shot::press(w, DeckKey::Back);
    shot::press(w, DeckKey::Soft(2));
    save("hosts_changed");
    shot::press(w, DeckKey::Soft(4));
    assert_eq!(app.inspect(|m| m.level()).unwrap(), Level::History);
    shot::press(w, DeckKey::Down);
    shot::press(w, DeckKey::Soft(3));
    save("history");

    for _ in 0..3 {
        shot::press(w, DeckKey::Esc);
    }
    assert!(shot::quit_requested());
    assert!(cz_runner::running_pgids().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
