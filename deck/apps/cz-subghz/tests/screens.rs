#![cfg(feature = "gui")]

use std::fs;
use std::time::Duration;

use cz_cap::loot::VAULT_LOCKED_BANNER;
use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_subghz::state::View;
use slint::ComponentHandle;

fn assert_native_softkeys(app: &cz_subghz::App) {
    let sk = app.inspect(|m| m.render().softkeys).unwrap();
    assert_eq!(sk.len(), 5);
    assert!(matches!(sk[0].label.as_str(), "Close" | "Back"));
    let primary = match app.inspect(|m| m.view()).unwrap() {
        View::Preflight => "Retry",
        View::BandActivity => "Pause",
        View::Packets | View::PacketDetail | View::OokDetail | View::Qr => "Save",
        View::Saved | View::SavedItems => "Open",
        View::Advanced => "Preset",
        View::TxConfirm => "Confirm",
        View::Help => "",
    };
    assert_eq!(sk[4].label, primary);
}

#[test]
fn subghz_progressive_flow_and_shots() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-subghz-v2-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("CZ_CAPTURES_DIR", dir.join("captures"));
    std::env::set_var("CZ_LOOT_TMPFS_DIR", dir.join("tmpfs"));
    std::env::set_var("CZ_MOCK_VAULT", "locked");
    std::env::set_var("CZ_STEALTH", "off");
    std::env::set_var("CZ_THEME", "kali-dark");

    // 14P Cap UART conflict with GPIO14 RF_SW0.
    std::env::set_var("CZ_MOCK_PREFLIGHT", "uart-conflict");
    {
        let app = cz_subghz::App::new().unwrap();
        app.ui.show().unwrap();
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
        let txt = app.inspect(|m| m.render().text()).unwrap();
        assert!(txt.contains("14P Cap UART is ON"), "{txt}");
        assert_native_softkeys(&app);
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join("cz-subghz_0a_uart_conflict.png"));
    }

    std::env::set_var("CZ_MOCK_PREFLIGHT", "bus-scl");
    {
        let app = cz_subghz::App::new().unwrap();
        app.ui.show().unwrap();
        let txt = app.inspect(|m| m.render().text()).unwrap();
        assert!(txt.contains("SCL stuck"), "{txt}");
        assert_native_softkeys(&app);
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join("cz-subghz_0b_bus_conflict.png"));
    }

    std::env::set_var("CZ_MOCK_PREFLIGHT", "missing");

    let app = cz_subghz::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let shoot = |name: &str| {
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-subghz_{name}.png")));
    };
    let save = |name: &str| {
        assert_native_softkeys(&app);
        shoot(name);
    };

    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
    save("0_preflight");

    // Demo mode via [6]: the live spectrum is the first view.
    shot::press(w, DeckKey::Soft(2));
    assert!(shot::pump_until(
        || app
            .inspect(|m| m.view() == View::BandActivity && !m.packets.is_empty())
            .unwrap(),
        Duration::from_secs(2)
    ));
    let home = app.inspect(|m| m.render().text()).unwrap();
    assert!(!home.contains(VAULT_LOCKED_BANNER), "{home}");
    assert!(!home.contains("PKTCTRL"), "{home}");
    save("1_home");

    // [6] goes to the next band.
    shot::press(w, DeckKey::Soft(2));
    let band = app.inspect(|m| m.render().title).unwrap();
    assert_eq!(band, "868 MHz");
    save("2_active_or_detail");

    // Packet Monitor.
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Packets);
    save("2b_secondary");

    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::PacketDetail);
    shot::press(w, DeckKey::Soft(1));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Qr);
    assert!(app.inspect(|m| m.render().qr().is_some()).unwrap());
    save("2c_qr");
    shot::press(w, DeckKey::Soft(0));
    shot::press(w, DeckKey::Soft(0));

    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Packets);
    shot::press(w, DeckKey::Soft(1));
    assert!(app
        .inspect(|m| m.preset.is_ook() && !m.ook_bursts.is_empty())
        .unwrap());
    save("2d_ook_bursts");

    shot::press(w, DeckKey::Down);
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::OokDetail);
    let ook_txt = app.inspect(|m| m.render().text()).unwrap();
    assert!(ook_txt.contains("0x5A3C02"), "{ook_txt}");
    assert!(ook_txt.contains("PWM ~1:3"), "{ook_txt}");
    save("2e_ook_detail");

    shot::press(w, DeckKey::Soft(4));
    let subghz_loot = dir.join("tmpfs").join("cz-subghz");
    let entries: Vec<_> = fs::read_dir(&subghz_loot)
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert!(
        entries
            .iter()
            .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("ook")),
        "missing .ook export in {}",
        subghz_loot.display()
    );
    assert!(
        entries
            .iter()
            .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("sub")),
        "missing .sub export in {}",
        subghz_loot.display()
    );
    for entry in &entries {
        use std::os::unix::fs::PermissionsExt;
        let mode = entry.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode,
            0o600,
            "unexpected mode {:o} on {:?}",
            mode,
            entry.path()
        );
    }

    shot::press(w, DeckKey::Soft(1));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Qr);
    assert!(app.inspect(|m| m.render().qr().is_some()).unwrap());
    save("2f_ook_qr");
    shot::press(w, DeckKey::Soft(0)); // -> OokDetail
    shot::press(w, DeckKey::Enter); // the window with all timings, above the logic strip
    assert!(app.inspect(|m| m.popup.is_some()).unwrap());
    shoot("2g_ook_inspect");
    shot::press(w, DeckKey::Enter);
    shot::press(w, DeckKey::Soft(0)); // -> Packets

    // [6] Saved lists the pair, and a file opens as the capture that it was.
    let quiet = || app.inspect(|m| m.toast.is_empty()).unwrap();
    assert!(shot::pump_until(quiet, Duration::from_secs(5)));
    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| (m.view(), m.saved_files.len())).unwrap(), (View::Saved, 2));
    save("2h_saved");
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::OokDetail);
    let loaded = app.inspect(|m| m.render().text()).unwrap();
    assert!(loaded.contains("0x5A3C02") && loaded.contains("868.35 MHz"), "{loaded}");
    save("2i_saved_ook");

    // [6] Replay asks for the antenna, and the demo sends nothing.
    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::TxConfirm);
    save("2j_replay_confirm");
    shot::press(w, DeckKey::Soft(4));
    let after = app.inspect(|m| (m.view(), m.toast.clone())).unwrap();
    assert_eq!(after, (View::OokDetail, "Sent (demo)".into()));
    save("2k_replayed");
    shot::press(w, DeckKey::Soft(0)); // -> Saved
    shot::press(w, DeckKey::Soft(0)); // -> Packets
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Packets);
    shot::press(w, DeckKey::Soft(1)); // -> back to FSK mode

    // Advanced drawer via [7] Adv.
    shot::press(w, DeckKey::Soft(3));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Advanced);
    save("3_advanced");

    // Quick Help via '?' (DeckKey::Help).
    shot::press(w, DeckKey::Help);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Help);
    save("4_help");

    for k in [
        "CZ_HUB_PATH",
        "CZ_CAPTURES_DIR",
        "CZ_LOOT_TMPFS_DIR",
        "CZ_MOCK_VAULT",
        "CZ_MOCK_PREFLIGHT",
        "CZ_STEALTH",
        "CZ_THEME",
    ] {
        std::env::remove_var(k);
    }
    let _ = fs::remove_dir_all(&dir);
}
