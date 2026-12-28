use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_timesync_ui::state::View;
use slint::ComponentHandle;

fn assert_native_softkeys(app: &cz_timesync_ui::App) {
    let sk = app.inspect(|m| m.render().softkeys).unwrap();
    assert_eq!(sk.len(), 5);
    assert!(matches!(sk[0].label.as_str(), "Close" | "Back"));
    let primary = match app.inspect(|m| m.view()).unwrap() {
        View::Preflight => "Retry",
        View::Clock | View::Signals => "Sync",
        View::Advanced => "Restart",
        View::Help => "",
    };
    assert_eq!(sk[4].label, primary);
}

#[test]
fn timesync_gui_progressive_flow_and_shots() {
    let _g = shot::install();
    std::env::set_var("CZ_STEALTH", "on");
    std::env::set_var("CZ_THEME", "kali-dark");

    // Wrong Cap attached (Cap CC1101 + NFC has no GPS).
    // With it the app is always a demo, and Restart has nothing to look for.
    std::env::remove_var("CZ_FIXTURE_DIR");
    std::env::set_var("CZ_MOCK_PREFLIGHT", "wrong-cap");
    {
        let app = cz_timesync_ui::App::new().unwrap();
        app.ui.show().unwrap();
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
        let txt = app.inspect(|m| m.render().text()).unwrap();
        assert!(txt.contains("Cap CC1101 + NFC (no GPS)"), "{txt}");
        assert_native_softkeys(&app);
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join("cz-timesync_0a_wrong_cap.png"));
    }

    std::env::set_var("CZ_MOCK_PREFLIGHT", "uart-off");
    let app = cz_timesync_ui::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let save = |name: &str| {
        assert_native_softkeys(&app);
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-timesync_{name}.png")));
    };

    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
    save("0_preflight");

    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Clock);
    let cv = app.inspect(|m| m.clock_view()).unwrap();
    assert!(cv.drift_text.contains("behind"), "{}", cv.drift_text);
    assert_eq!(cv.position, "37.77490, -122.41940");
    save("1_home");

    shot::press(w, DeckKey::Soft(4));
    assert!(app.inspect(|m| m.synced_ok).unwrap());
    save("2_active_or_detail");

    shot::press(w, DeckKey::Soft(2)); // Signals
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Signals);
    save("2b_secondary");

    shot::press(w, DeckKey::Soft(3)); // Adv
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Advanced);
    save("3_advanced");

    // Restart leaves the demo and looks for the receiver, which is not there.
    shot::press(w, DeckKey::Soft(4));
    assert_eq!(app.inspect(|m| (m.demo, m.view())).unwrap(), (false, View::Preflight));
    shot::press(w, DeckKey::Soft(2));

    shot::press(w, DeckKey::Help);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Help);
    save("4_help");

    for k in ["CZ_MOCK_PREFLIGHT", "CZ_STEALTH", "CZ_THEME"] {
        std::env::remove_var(k);
    }
}
