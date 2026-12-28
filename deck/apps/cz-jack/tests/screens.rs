//! Headless 320x170 renders of every cz-jack view over recorded passive frames.
use std::time::Duration;

use cz_jack::state::{Mode, View};
use cz_kit::keys::DeckKey;
use cz_kit::shot;
use slint::ComponentHandle;

/// A link in use keeps its addresses: the app only watches it.
#[test]
fn a_live_link_opens_in_observe_mode() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-jack-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("CZ_JACK_DIR", dir.join("snip"));
    std::env::set_var("CZ_JACK_IFACE", "lan0");
    std::env::set_var("CZ_STEALTH", "off");
    std::env::set_var("CZ_LINK_LIVE", "on");

    let app = cz_jack::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let save = |name: &str| {
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-jack_{name}.png")));
    };
    let chip = || app.inspect(|m| m.render().chips[0].text.clone()).unwrap();
    assert_eq!(chip(), "[OBSERVE]", "on the first frame");
    save("observe_idle");
    app.start();
    assert!(shot::pump_until(|| app.inspect(|m| !m.capturing && m.items().len() > 5).unwrap(), Duration::from_secs(10)));
    assert_eq!(app.inspect(|m| (m.mode, m.guard)).unwrap(), (Mode::Observe, None));
    save("observe");
    shot::press(w, DeckKey::Left);
    save("observe_health");

    shot::press(w, DeckKey::Soft(4));
    assert!(shot::pump_until(|| app.inspect(|m| m.guard == Some(true)).unwrap(), Duration::from_secs(5)));
    assert_eq!(chip(), "[SILENT]");
    save("isolated");
    cz_runner::shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_view_renders_inside_chrome() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-jack-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("CZ_CAPTURES_DIR", dir.join("captures"));
    std::env::set_var("CZ_JACK_DIR", dir.join("snip"));
    std::env::set_var("CZ_JACK_IFACE", "lan0");
    std::env::set_var("CZ_STEALTH", "off");
    std::env::set_var("CZ_LINK_LIVE", "off");
    assert!(cz_runner::fixture_mode());

    let app = cz_jack::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let save = |name: &str| {
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-jack_{name}.png")));
    };
    save("idle");
    let runtime = std::env::var_os("XDG_RUNTIME_DIR");
    std::env::set_var("XDG_RUNTIME_DIR", &dir);
    std::env::set_var("FLIPCTL_HOSTED", "1");
    let awake = dir.join(format!("active-{}", std::process::id()));
    app.start();
    assert!(awake.exists(), "czctl freezes an app nobody sees, but not during a capture");
    assert!(shot::pump_until(
        || app.inspect(|m| !m.capturing && m.guard == Some(true) && m.items().len() > 5).unwrap(),
        Duration::from_secs(10)
    ));
    assert!(!awake.exists());
    std::env::remove_var("FLIPCTL_HOSTED");
    match runtime {
        Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
        None => std::env::remove_var("XDG_RUNTIME_DIR"),
    }
    assert!(app.inspect(|m| m.error.clone()).unwrap().is_none());
    for (view, name) in [
        (View::Switch, "switch"),
        (View::Vlans, "vlans"),
        (View::Neighbors, "neighbors"),
        (View::Health, "health"),
    ] {
        assert_eq!(app.inspect(|m| m.view).unwrap(), view);
        save(name);
        shot::press(w, DeckKey::Right);
    }

    // ToHub shares subnet, gateway, switch.
    shot::press(w, DeckKey::Right);
    shot::press(w, DeckKey::Soft(1));
    let hub = cz_hub::Hub::open().read();
    assert_eq!(hub.recent_targets[0].value, "10.0.20.0/24", "{hub:?}");
    assert!(hub.recent_targets.iter().all(|t| t.source == "cz-jack"));

    // Clone a neighbour (the fixture answers 10.0.20.77).
    shot::press(w, DeckKey::Right);
    assert_eq!(app.inspect(|m| m.view).unwrap(), View::Neighbors);
    assert!(app.inspect(|m| !m.endpoints.is_empty()).unwrap());
    shot::press(w, DeckKey::Soft(4));
    assert!(shot::pump_until(
        || app.inspect(|m| m.mode == Mode::Clone && m.active_lease_ip() == Some("10.0.20.77")).unwrap(),
        Duration::from_secs(5)
    ));
    save("cloned");
    let hub = cz_hub::Hub::open().read();
    assert!(
        hub.recent_targets.iter().any(|t| t.source == "cz-jack" && t.value == "10.0.20.1"),
        "expected verified gateway in hub: {hub:?}"
    );
    assert!(
        hub.recent_targets.iter().any(|t| t.source == "cz-jack" && t.value == "10.0.20.77"),
        "expected verified lease host in hub: {hub:?}"
    );

    shot::press(w, DeckKey::Soft(4));
    assert!(shot::pump_until(
        || app.inspect(|m| m.mode == Mode::Passive && m.guard == Some(true)).unwrap(),
        Duration::from_secs(5)
    ));
    save("restored");

    // Lease (the fixture answers 10.0.20.77).
    shot::press(w, DeckKey::Left);
    shot::press(w, DeckKey::Left);
    assert_eq!(app.inspect(|m| m.view).unwrap(), View::Switch);
    shot::press(w, DeckKey::Soft(2));
    assert!(shot::pump_until(|| app.inspect(|m| m.render().toast == "Lease 10.0.20.77").unwrap(), Duration::from_secs(5)));
    shot::press(w, DeckKey::Left);
    assert_eq!(app.inspect(|m| m.view).unwrap(), View::Health);
    save("lease");

    shot::press(w, DeckKey::Soft(3));
    assert!(app.inspect(|m| m.toast.starts_with("Saved jack_lan0_")).unwrap());
    assert_eq!(std::fs::read_dir(dir.join("captures/jack")).unwrap().count(), 1);

    shot::press(w, DeckKey::Soft(0));
    assert!(shot::quit_requested());
    cz_runner::shutdown();
    assert!(cz_runner::running_pgids().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
