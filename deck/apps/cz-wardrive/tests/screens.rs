use std::fs;
use std::time::Duration;

use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_wardrive::state::{Gps, View};
use slint::ComponentHandle;

fn assert_native_softkeys(app: &cz_wardrive::App) {
    let sk = app.inspect(|m| m.render().softkeys).unwrap();
    assert_eq!(sk.len(), 5);
    assert!(matches!(sk[0].label.as_str(), "Close" | "Back"));
    let primary = match app.inspect(|m| m.view()).unwrap() {
        View::Preflight => "Retry",
        View::Survey => "Record",
        View::Channels => "Scan",
        View::Captures => "Convert",
        View::Targets | View::TargetDetail | View::Raw => "Save",
        View::Help => "",
    };
    assert_eq!(sk[4].label, primary);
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

    // Without a GNSS Cap the survey starts at once, without positions.
    std::env::set_var("CZ_MOCK_PREFLIGHT", "wrong-cap");
    {
        let app = cz_wardrive::App::new().unwrap();
        app.ui.show().unwrap();
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Survey);
        assert!(shot::pump_until(
            || app.inspect(|m| m.gps == Gps::Off && m.running).unwrap(),
            Duration::from_secs(2)
        ));
        let sync = app.inspect(|m| m.render().softkeys[3].clone()).unwrap();
        assert!(!sync.usable());
        save(&app, "1a_no_gps_survey");
        shot::press(app.ui.window(), DeckKey::Soft(1));
        shot::press(app.ui.window(), DeckKey::Soft(3));
        let raw = app.inspect(|m| m.render().text()).unwrap();
        assert!(raw.contains("Cap CC1101 + NFC (no GPS)"), "{raw}");
    }

    std::env::set_var("CZ_MOCK_PREFLIGHT", "no-wifi");

    let app = cz_wardrive::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();

    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
    save(&app, "0_preflight");

    // live survey, here with demo data
    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Survey);
    assert!(shot::pump_until(
        || app
            .inspect(|m| m.wifi_count() == 6 && m.ble_count() == 4)
            .unwrap(),
        Duration::from_secs(2)
    ));
    let survey_txt = app.inspect(|m| m.render().text()).unwrap();
    assert!(!survey_txt.contains("VAULT LOCKED"), "{survey_txt}");
    assert!(!survey_txt.contains("HDOP"), "{survey_txt}");
    assert!(app.inspect(|m| m.render().softkeys[3].usable()).unwrap());
    save(&app, "1_home");

    let old_xdg = std::env::var_os("XDG_RUNTIME_DIR");
    std::env::set_var("XDG_RUNTIME_DIR", &dir);
    std::env::set_var("FLIPCTL_HOSTED", "1");
    let hidden_note = dir.join(format!("hidden-{}", std::process::id()));
    let active_note = dir.join(format!("active-{}", std::process::id()));

    // Recording, then the file: the vault is locked, so it goes to tmpfs only
    shot::press(w, DeckKey::Soft(4));
    assert!(app.inspect(|m| m.recording).unwrap());
    assert!(
        active_note.exists(),
        "recording marks app background-active"
    );
    fs::write(&hidden_note, "").unwrap();
    assert!(
        !shot::pump_until(
            || app.inspect(|m| !m.running).unwrap(),
            Duration::from_millis(60)
        ),
        "recording survey keeps running while hidden"
    );
    fs::remove_file(&hidden_note).unwrap();
    shot::capture().save_png(shot::shot_dir().join("cz-wardrive_2_active.png"));
    shot::press(w, DeckKey::Soft(4));
    assert!(!app.inspect(|m| m.recording).unwrap());
    assert!(
        !active_note.exists(),
        "stopping recording clears active note"
    );
    let ram_names: Vec<String> = fs::read_dir(tmpfs.join("cz-wardrive"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        ram_names.len(),
        2,
        "expected WiGLE CSV and GPX in RAM loot: {ram_names:?}"
    );
    assert!(ram_names.iter().any(|n| n.ends_with(".wiglecsv")));
    assert!(ram_names.iter().any(|n| n.ends_with(".gpx")));
    assert!(!captures.join("cz-wardrive").exists());
    assert!(!captures.join("wardrive").exists());

    fs::write(&hidden_note, "").unwrap();
    assert!(
        shot::pump_until(
            || app.inspect(|m| !m.running).unwrap(),
            Duration::from_millis(80)
        ),
        "idle survey pauses promptly when hidden"
    );
    fs::remove_file(&hidden_note).unwrap();
    assert!(
        shot::pump_until(
            || app.inspect(|m| m.running).unwrap(),
            Duration::from_millis(80)
        ),
        "idle survey resumes when brought back in front"
    );

    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Channels);
    save(&app, "2a_channels");
    for _ in 0..13 {
        shot::press(w, DeckKey::Down);
    }
    save(&app, "2a_channels_5g");

    fs::write(
        tmpfs.join("cz-wardrive/hs_20261221-101500.pcapng"),
        b"PCAPNG_HANDSHAKE",
    )
    .unwrap();
    fs::write(
        tmpfs.join("cz-wardrive/hs_20261221-101400.pcapng"),
        b"NO_HANDSHAKES",
    )
    .unwrap();
    shot::press(w, DeckKey::Soft(1));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Captures);
    assert_eq!(app.inspect(|m| m.captures.len()).unwrap(), 2);
    save(&app, "2c_captures");

    shot::press(w, DeckKey::Soft(4));
    assert!(shot::pump_until(
        || app.inspect(|m| !m.converting).unwrap(),
        Duration::from_secs(3)
    ));
    let conv_txt = app.inspect(|m| m.render().text()).unwrap();
    assert!(conv_txt.contains("1 PMKID, 1 EAPOL"), "{conv_txt}");
    assert!(tmpfs
        .join("cz-wardrive/hs_20261221-101500.hc22000")
        .is_file());
    assert!(!captures.join("cz-wardrive").exists());
    let hub_items = cz_hub::Hub::open().read().recent_targets;
    assert!(
        hub_items
            .iter()
            .any(|t| t.value.ends_with("hs_20261221-101500.hc22000")),
        "{hub_items:?}"
    );
    save(&app, "2d_captures_converted");

    shot::press(w, DeckKey::Down);
    shot::press(w, DeckKey::Enter);
    assert!(shot::pump_until(
        || app.inspect(|m| !m.converting).unwrap(),
        Duration::from_secs(3)
    ));
    let zero_txt = app.inspect(|m| m.render().text()).unwrap();
    assert!(
        zero_txt.contains("0 handshakes in hs_20261221-101400.pcapng"),
        "{zero_txt}"
    );
    assert!(!tmpfs
        .join("cz-wardrive/hs_20261221-101400.hc22000")
        .exists());

    shot::press(w, DeckKey::Soft(0));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Channels);
    shot::press(w, DeckKey::Soft(0));

    // Detail card from the list
    shot::press(w, DeckKey::Soft(1));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Targets);
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::TargetDetail);
    save(&app, "2b_detail");

    // Raw/Advanced drawer via [7] Raw
    shot::press(w, DeckKey::Soft(3));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Raw);
    assert!(app.inspect(|m| m.render().text()).unwrap().contains("HDOP"));
    save(&app, "3_advanced");

    // Help card via '?' (DeckKey::Help)
    shot::press(w, DeckKey::Help);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Help);
    save(&app, "4_help");

    std::env::remove_var("FLIPCTL_HOSTED");
    match old_xdg {
        Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
        None => std::env::remove_var("XDG_RUNTIME_DIR"),
    }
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
