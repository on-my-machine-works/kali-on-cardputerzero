//! Headless 320x170 renders of every cz-jack view over recorded passive frames.
use std::time::Duration;

use cz_jack::state::View;
use cz_kit::keys::DeckKey;
use cz_kit::shot;
use slint::ComponentHandle;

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
    app.start();
    assert!(shot::pump_until(
        || app.inspect(|m| !m.capturing && m.guard == Some(true) && m.items().len() > 5).unwrap(),
        Duration::from_secs(10)
    ));
    assert!(app.inspect(|m| m.error.clone()).unwrap().is_none());
    for (view, name) in [
        (View::Switch, "switch"),
        (View::Vlans, "vlans"),
        (View::Neighbors, "neighbors"),
        (View::Health, "health"),
    ] {
        assert_eq!(app.inspect(|m| m.view).unwrap(), view);
        save(name);
        shot::press(w, DeckKey::Soft(2));
    }

    // [7] ToHub shares subnet, gateway, switch.
    shot::press(w, DeckKey::Soft(3));
    let hub = cz_hub::Hub::open().read();
    assert_eq!(hub.recent_targets[0].value, "10.0.20.0/24", "{hub:?}");
    assert!(hub.recent_targets.iter().all(|t| t.source == "cz-jack"));

    // Neighbors, [4] Clone (fixture answers 10.0.20.77).
    shot::press(w, DeckKey::Soft(2));
    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view).unwrap(), View::Neighbors);
    assert!(app.inspect(|m| !m.endpoints.is_empty()).unwrap());
    shot::press(w, DeckKey::Soft(0));
    assert!(shot::pump_until(
        || app.inspect(|m| m.mode == cz_jack::state::Mode::Clone && m.active_lease_ip() == Some("10.0.20.77")).unwrap(),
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

    shot::press(w, DeckKey::Soft(0));
    assert!(shot::pump_until(
        || app.inspect(|m| m.mode == cz_jack::state::Mode::Passive && m.guard == Some(true)).unwrap(),
        Duration::from_secs(5)
    ));
    save("restored");

    // [4] Mode -> Lease (fixture answers 10.0.20.77).
    shot::press(w, DeckKey::Left);
    shot::press(w, DeckKey::Left);
    assert_eq!(app.inspect(|m| m.view).unwrap(), View::Switch);
    shot::press(w, DeckKey::Soft(0));
    assert!(shot::pump_until(|| app.inspect(|m| m.render().toast == "Lease 10.0.20.77").unwrap(), Duration::from_secs(5)));
    shot::press(w, DeckKey::Left);
    assert_eq!(app.inspect(|m| m.view).unwrap(), View::Health);
    save("lease");

    shot::press(w, DeckKey::Soft(4));
    assert!(app.inspect(|m| m.toast.starts_with("Saved jack_lan0_")).unwrap());
    assert_eq!(std::fs::read_dir(dir.join("captures/jack")).unwrap().count(), 1);

    shot::press(w, DeckKey::Esc);
    assert!(shot::quit_requested());
    cz_runner::shutdown();
    assert!(cz_runner::running_pgids().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
