use std::fs;
use std::time::Duration;

use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_wardrive::state::View;
use slint::ComponentHandle;

fn assert_native_softkeys(app: &cz_wardrive::App) {
    let sk = app.inspect(|m| m.render().softkeys).unwrap();
    assert_eq!(sk.len(), 5);
    assert!(matches!(sk[0].label.as_str(), "Close" | "Back"));
    assert_eq!(sk[4].label, "Help");
}

fn save(app: &cz_wardrive::App, name: &str) {
    assert_native_softkeys(app);
    let f = shot::capture();
    f.assert_chrome();
    f.save_png(shot::shot_dir().join(format!("cz-wardrive_{name}.png")));
}

#[test]
fn wardrive_progressive_screens_and_csv() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-wardrive-w2-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let captures = dir.join("captures");
    let tmpfs = dir.join("tmpfs");
    let wl = dir.join("watchlist.txt");
    let alerts = dir.join("alerts.jsonl");
    fs::create_dir_all(&dir).unwrap();
    fs::write(&wl, "LAB-WATCH\n").unwrap();

    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("CZ_CAPTURES_DIR", &captures);
    std::env::set_var("CZ_LOOT_TMPFS_DIR", &tmpfs);
    std::env::set_var("CZ_WARDRIVE_WATCHLIST", &wl);
    std::env::set_var("CZ_WARDRIVE_ALERTS", &alerts);
    std::env::set_var("CZ_WARDRIVE_EXT_IFACE", "wlan1");
    std::env::set_var("CZ_MOCK_VAULT", "locked");
    std::env::set_var("CZ_THEME", "kali-dark");

    // Stage 0a: Wrong Cap attached (Cap CC1101 + NFC) + [7] No-GPS survey mode.
    std::env::set_var("CZ_MOCK_PREFLIGHT", "wrong-cap");
    {
        let app = cz_wardrive::App::new().unwrap();
        app.ui.show().unwrap();
        let w = app.ui.window();
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
        let txt = app.inspect(|m| m.render().text()).unwrap();
        assert!(txt.contains("Cap CC1101 + NFC (no GPS)"), "{txt}");
        assert_eq!(
            app.inspect(|m| m.render().softkeys[3].label.clone())
                .unwrap(),
            "No-GPS"
        );
        save(&app, "0a_wrong_cap");

        shot::press(w, DeckKey::Soft(3));
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Ready);
        assert!(app.inspect(|m| m.no_gps).unwrap());
        let no_gps_txt = app.inspect(|m| m.render().text()).unwrap();
        assert!(
            no_gps_txt.contains("Off (Wi-Fi + BLE only)"),
            "{no_gps_txt}"
        );
        assert!(!no_gps_txt.contains("Waiting for sky view"), "{no_gps_txt}");
        save(&app, "1a_no_gps_ready");
    }

    std::env::set_var("CZ_MOCK_PREFLIGHT", "missing");

    let app = cz_wardrive::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();

    // Stage 0: Preflight
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
    save(&app, "0_preflight");

    // Stage 1a: Ready Home via [6] Demo Mode
    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Ready);
    assert!(shot::pump_until(
        || app
            .inspect(|m| m.wifi_count() == 6 && m.ble_count() == 4)
            .unwrap(),
        Duration::from_secs(2)
    ));
    let ready_txt = app.inspect(|m| m.render().text()).unwrap();
    assert!(!ready_txt.contains("VAULT LOCKED"), "{ready_txt}");
    save(&app, "1_home");

    // Stage 1b: Active Survey view
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Survey);
    let survey_txt = app.inspect(|m| m.render().text()).unwrap();
    assert!(!survey_txt.contains("HDOP"), "{survey_txt}");
    save(&app, "2_active");

    // Save while vault is locked -> tmpfs only
    shot::press(w, DeckKey::Soft(2));
    assert_eq!(fs::read_dir(tmpfs.join("cz-wardrive")).unwrap().count(), 1);
    assert!(!captures.join("cz-wardrive").exists());

    // Stage 2b: Detail card via [5] Targets
    shot::press(w, DeckKey::Soft(1));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Targets);
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::TargetDetail);
    save(&app, "2b_detail");

    // Stage 3: Raw/Advanced drawer via [7] Raw
    shot::press(w, DeckKey::Soft(3));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Raw);
    assert!(app.inspect(|m| m.render().text()).unwrap().contains("HDOP"));
    save(&app, "3_advanced");

    // Stage 4: Help card via '?' (DeckKey::Help)
    shot::press(w, DeckKey::Help);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Help);
    save(&app, "4_help");

    for k in [
        "CZ_HUB_PATH",
        "CZ_CAPTURES_DIR",
        "CZ_LOOT_TMPFS_DIR",
        "CZ_WARDRIVE_WATCHLIST",
        "CZ_WARDRIVE_ALERTS",
        "CZ_WARDRIVE_EXT_IFACE",
        "CZ_MOCK_VAULT",
        "CZ_MOCK_PREFLIGHT",
        "CZ_THEME",
    ] {
        std::env::remove_var(k);
    }
    let _ = fs::remove_dir_all(&dir);
}
