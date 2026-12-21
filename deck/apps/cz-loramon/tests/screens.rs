use std::fs;

use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_loramon::state::View;
use slint::ComponentHandle;

fn assert_native_softkeys(app: &cz_loramon::App) {
    let sk = app.inspect(|m| m.render().softkeys).unwrap();
    assert_eq!(sk.len(), 5);
    assert!(matches!(sk[0].label.as_str(), "Close" | "Back"));
    assert_eq!(sk[4].label, "Help");
}

fn save(app: &cz_loramon::App, name: &str) {
    assert_native_softkeys(app);
    let f = shot::capture();
    f.assert_chrome();
    f.save_png(shot::shot_dir().join(format!("cz-loramon_{name}.png")));
}

#[test]
fn loramon_progressive_screens_and_locked_tmpfs() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-loramon-w2-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let captures = dir.join("captures");
    let tmpfs = dir.join("tmpfs");
    fs::create_dir_all(&dir).unwrap();

    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("CZ_CAPTURES_DIR", &captures);
    std::env::set_var("CZ_LOOT_TMPFS_DIR", &tmpfs);
    std::env::set_var("CZ_MOCK_VAULT", "locked");
    std::env::set_var("CZ_MOCK_PREFLIGHT", "lock-busy");
    std::env::set_var("CZ_STEALTH", "off");
    std::env::set_var("CZ_THEME", "kali-dark");

    let app = cz_loramon::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();

    // Stage 0: Preflight with meshtasticd conflict -> [Pause] softkey
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
    assert_eq!(
        app.inspect(|m| m.render().softkeys[1].label.clone())
            .unwrap(),
        "Pause"
    );
    save(&app, "0_preflight");

    // Stage 1a: Presets Home via [6] Demo Mode
    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Presets);
    assert_eq!(app.inspect(|m| m.frames.len()).unwrap(), 4);
    save(&app, "1_home");

    // Verify MeshCore EU Narrow (869.618 MHz, SF8, BW 62.5 kHz, Sync 0x12) preset & Advanced view
    shot::press(w, DeckKey::Down);
    shot::press(w, DeckKey::Down);
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Stream);
    assert_eq!(app.inspect(|m| m.cfg.bw_khz).unwrap(), 62.5);
    assert_eq!(app.inspect(|m| m.cfg.sf).unwrap(), 8);
    assert_eq!(app.inspect(|m| m.cfg.sync_word).unwrap(), 0x12);
    save(&app, "2a_meshcore_stream");

    shot::press(w, DeckKey::Soft(3));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Advanced);
    assert!(app
        .inspect(|m| m.render().text())
        .unwrap()
        .contains("62.5 kHz"));
    save(&app, "3a_meshcore_adv");

    // Return to Presets and select Meshtastic Band (row 0) for standard packet stream + save test
    shot::press(w, DeckKey::Soft(0));
    shot::press(w, DeckKey::Soft(0));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Presets);
    shot::press(w, DeckKey::Up);
    shot::press(w, DeckKey::Up);

    // Stage 1b: Stream view (plain labels, no hex/register noise)
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Stream);
    let kpi = app.inspect(|m| m.monitor_view().kpi_left).unwrap();
    assert!(!kpi.contains("0x") && !kpi.contains("SF"), "{kpi}");
    assert!(!kpi.contains("VAULT LOCKED"), "{kpi}");
    save(&app, "2_active");

    // Stage 2b: Packet detail + save while vault locked -> tmpfs only
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::FrameDetail);
    save(&app, "2b_detail");
    shot::press(w, DeckKey::Soft(1));
    assert_eq!(fs::read_dir(tmpfs.join("cz-loramon")).unwrap().count(), 1);
    assert!(!captures.join("cz-loramon").exists());

    // Stage 3: Advanced tuning & raw hex drawer via [7] Adv
    shot::press(w, DeckKey::Soft(3));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Advanced);
    assert!(app.inspect(|m| m.render().text()).unwrap().contains("0x"));
    save(&app, "3_advanced");

    // Stage 4: Help card via '?' (DeckKey::Help)
    shot::press(w, DeckKey::Help);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Help);
    save(&app, "4_help");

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
