//! Headless 320x170 renders of every cz-lookglass view, driven by keys over
//! recorded fixtures (CZ_FIXTURE_DIR, set by .cargo/config.toml).
use std::time::Duration;

use cz_hub::{Hub, Kind, Target};
use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_lookglass::state::{Level, View};
use slint::ComponentHandle;

const WAIT: Duration = Duration::from_secs(10);

fn tmp(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("cz-lookglass-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn every_view_renders_inside_chrome() {
    let _g = shot::install();
    let dir = tmp("screens");
    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("CZ_CAPTURES_DIR", dir.join("captures"));
    std::env::set_var("CZ_STEALTH", "off");
    assert!(cz_runner::fixture_mode(), "CZ_FIXTURE_DIR must be set for screen tests");
    Hub::open().push(Target::new(Kind::Fqdn, "kali.org", "cz-pktlens", "TLS SNI")).unwrap();

    let app = cz_lookglass::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let save = |name: &str| {
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-lookglass_{name}.png")));
    };
    save("picker");

    // Enter on the MRU target -> DNS view (5 rows per viewport).
    shot::press(w, DeckKey::Enter);
    assert!(shot::pump_until(|| app.inspect(|m| !m.busy()).unwrap(), WAIT), "dig never finished");
    let s = app.inspect(|m| m.render()).unwrap();
    assert_eq!(s.title, "< DNS > kali.org");
    assert_eq!(s.table().unwrap().rows.len(), 5, "{}", s.text());
    save("dns");

    // Enter drills into record detail; Back returns.
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.level()).unwrap(), Level::ItemDetail);
    save("dns_detail");
    shot::press(w, DeckKey::Back);

    // DNS -> MTR (5 hops per viewport), streamed through the 15 Hz throttle.
    shot::press(w, DeckKey::Right);
    assert!(shot::pump_until(|| app.inspect(|m| !m.busy()).unwrap(), WAIT), "mtr never finished");
    let s = app.inspect(|m| m.render()).unwrap();
    assert_eq!(s.table().unwrap().rows.len(), 5, "{}", s.text());
    assert_eq!(s.table().unwrap().total, 9, "{}", s.text());
    save("mtr");

    // Right: view -> TLS & HTTP.
    shot::press(w, DeckKey::Right);
    assert!(shot::pump_until(|| app.inspect(|m| !m.busy()).unwrap(), WAIT), "tls never finished");
    assert_eq!(app.inspect(|m| m.view).unwrap(), View::Tls);
    let s = app.inspect(|m| m.render()).unwrap();
    assert!(s.text().contains("301 → 200"), "{}", s.text());
    save("tls");
    for _ in 0..12 {
        shot::press(w, DeckKey::Down);
    }
    save("tls_cert");

    for _ in 0..12 {
        shot::press(w, DeckKey::Down);
    }
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.level()).unwrap(), Level::ItemDetail);
    save("tls_detail");
    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.level()).unwrap(), Level::Pivot);
    save("pivot");
    shot::press(w, DeckKey::Soft(2));
    let hub = Hub::open().read();
    assert_eq!(hub.recent_targets[0].source, "cz-lookglass", "{hub:?}");

    // Export writes a JSON report under ~/captures/lookglass.
    shot::press(w, DeckKey::Back);
    shot::press(w, DeckKey::Back);
    shot::press(w, DeckKey::Soft(3));
    let saved: Vec<_> = std::fs::read_dir(dir.join("captures/lookglass")).unwrap().collect();
    assert_eq!(saved.len(), 1);

    // Ctrl+K opens the picker with the input bar; Esc unfocuses, Esc pops,
    // Esc at root exits.
    shot::press_ctrl(w, 'k');
    assert!(app.ui.global::<cz_lookglass::DeckChrome>().get_input_active());
    Hub::open()
        .push(Target::new(Kind::Fqdn, "cz-deck.invalid", "test", ""))
        .unwrap();
    let shift: slint::SharedString = char::from(slint::platform::Key::Shift).to_string().into();
    w.dispatch_event(slint::platform::WindowEvent::KeyPressed {
        text: shift.clone(),
    });
    shot::press_ctrl(w, 'V');
    w.dispatch_event(slint::platform::WindowEvent::KeyReleased { text: shift });
    let chrome = app.ui.global::<cz_lookglass::DeckChrome>();
    assert_eq!(chrome.get_recent_filter(), "all");
    shot::press(w, DeckKey::Right);
    assert_eq!(chrome.get_recent_filter(), "host");
    // It covers the soft row, so only its title line is checked.
    let recent = shot::capture();
    recent.save_png(shot::shot_dir().join("cz-lookglass_recent.png"));
    assert!(recent.distinct_in(0, 160, 16, 30) > 1, "the title and filter are drawn");
    shot::press(w, DeckKey::Enter);
    assert!(chrome.get_input_active());
    assert_eq!(chrome.get_input_text(), "cz-deck.invalid");
    shot::type_text(w, "x");
    assert_eq!(chrome.get_input_text(), "cz-deck.invalidx", "typed after the paste");
    shot::press(w, DeckKey::Back);
    assert_eq!(chrome.get_input_text(), "cz-deck.invalid");
    shot::press(w, DeckKey::Esc);
    assert!(!chrome.get_input_active());
    let shift: slint::SharedString = char::from(slint::platform::Key::Shift).to_string().into();
    w.dispatch_event(slint::platform::WindowEvent::KeyPressed { text: shift.clone() });
    shot::press_ctrl(w, 'V');
    w.dispatch_event(slint::platform::WindowEvent::KeyReleased { text: shift });
    assert!(chrome.get_input_active());
    assert_eq!(chrome.get_recent_filter(), "all");
    shot::press(w, DeckKey::Enter);
    assert_eq!(chrome.get_input_text(), "cz-deck.invalid");
    save("input");
    shot::press(w, DeckKey::Enter);
    // The view sticks across targets (TLS here): no fixture, so an error line.
    assert!(shot::pump_until(|| app.inspect(|m| !m.busy()).unwrap(), WAIT));
    assert!(app.inspect(|m| m.render().text()).unwrap().contains("curl: no fixture"));
    // Right wraps TLS -> DNS and queries it.
    shot::press(w, DeckKey::Right);
    assert!(shot::pump_until(|| app.inspect(|m| !m.busy()).unwrap(), WAIT));
    let s = app.inspect(|m| m.render()).unwrap();
    assert!(s.text().contains("NXDOMAIN"), "{}", s.text());
    save("nxdomain");
    assert!(!shot::quit_requested());
    shot::press(w, DeckKey::Esc);
    assert!(shot::quit_requested(), "Esc at root must exit");
    let _ = std::fs::remove_dir_all(&dir);
}
