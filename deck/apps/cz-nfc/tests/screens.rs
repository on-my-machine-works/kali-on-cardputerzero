#![cfg(feature = "gui")]

use std::fs;
use std::time::Duration;

use cz_cap::loot::VAULT_LOCKED_BANNER;
use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_nfc::state::View;
use slint::ComponentHandle;

fn assert_native_softkeys(app: &cz_nfc::App) {
    let sk = app.inspect(|m| m.render().softkeys).unwrap();
    assert_eq!(sk.len(), 5, "expected 5 bezel-aligned softkey slots");
    assert!(
        matches!(sk[0].label.as_str(), "Close" | "Back"),
        "slot 0 must be Close/Back, got {}",
        sk[0].label
    );
    let primary = match app.inspect(|m| m.view()).unwrap() {
        View::Preflight => "Retry",
        View::Home => "Read",
        View::ReadWait => "Pause",
        View::TagSummary | View::Raw | View::MfcSectors | View::Qr => "Save",
        View::Keyring => "Add Key",
        View::MfcDiffPick => "Compare",
        View::MfcDiff => app
            .inspect(|m| {
                if m.diff_report.as_ref().is_some_and(|r| !r.diffs.is_empty()) {
                    "Inspect"
                } else {
                    ""
                }
            })
            .unwrap(),
        View::MfcWrite => "Next",
        View::MfcWriteConfirm => app
            .inspect(|m| match &m.write_exec {
                cz_nfc::mfc_write_ui::MfcWriteExecState::Confirm => "Confirm",
                cz_nfc::mfc_write_ui::MfcWriteExecState::Running(_) => "Abort",
                cz_nfc::mfc_write_ui::MfcWriteExecState::Done(Ok(_)) => "Done",
                cz_nfc::mfc_write_ui::MfcWriteExecState::Done(Err(_)) => "Retry",
            })
            .unwrap(),
        View::Saved => "Open",
        View::Emulate | View::Bridge => "Stop",
        View::Help => "",
    };
    assert_eq!(sk[4].label, primary);
}

#[test]
fn nfc_four_stage_progressive_flow_and_shots() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-nfc-v2-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let captures = dir.join("captures");
    let tmpfs = dir.join("tmpfs");
    fs::create_dir_all(&dir).unwrap();

    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("CZ_CAPTURES_DIR", &captures);
    std::env::set_var("CZ_LOOT_TMPFS_DIR", &tmpfs);
    std::env::set_var("CZ_MOCK_VAULT", "locked");
    std::env::set_var("CZ_MOCK_PREFLIGHT", "wrong-cap");
    std::env::set_var("CZ_STEALTH", "off");
    std::env::set_var("CZ_THEME", "kali-dark");

    let app = cz_nfc::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let save = |name: &str| {
        assert_native_softkeys(&app);
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-nfc_{name}.png")));
    };

    // Preflight card when wrong Cap attached.
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
    save("0_preflight");

    // Enter Demo Mode via [6] Demo -> Home.
    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Home);
    let home_text = app.inspect(|m| m.render().text()).unwrap();
    assert!(!home_text.contains(VAULT_LOCKED_BANNER), "{home_text}");
    assert!(!home_text.contains("ATQA"), "{home_text}");
    save("1_home");

    // Read Tag -> waiting prompt -> Tag Summary card.
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::ReadWait);
    assert!(shot::pump_until(
        || app.inspect(|m| m.view() == View::TagSummary).unwrap(),
        Duration::from_secs(2)
    ));
    let sum = app.inspect(|m| m.render().text()).unwrap();
    assert!(sum.contains("URL: kali.org"), "{sum}");
    save("2_active_or_detail");

    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Qr);
    assert!(app.inspect(|m| m.render().qr().is_some()).unwrap());
    save("2a_qr");
    shot::press(w, DeckKey::Soft(0));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::TagSummary);

    // Save while locked -> writes to temp RAM with calm toast.
    shot::press(w, DeckKey::Soft(4));
    assert_eq!(fs::read_dir(tmpfs.join("cz-nfc")).unwrap().count(), 1);
    assert_eq!(
        app.inspect(|m| m.toast.clone()).unwrap(),
        "Saved to temp RAM"
    );

    // Secondary: Emulate view via [6] Emulate.
    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Emulate);
    save("2b_secondary");

    // Raw Hex drawer via [7] Raw.
    shot::press(w, DeckKey::Soft(3));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Raw);
    assert!(app.inspect(|m| m.render().text()).unwrap().contains("ATQA"));
    save("3_advanced");

    // Passive locks the RF keys of every view.
    std::env::set_var("CZ_STEALTH", "passive");
    shot::press(w, DeckKey::Soft(0));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Emulate);
    assert!(!app.inspect(|m| m.emulating).unwrap());
    assert!(app.inspect(|m| m.render().softkeys[4].locked).unwrap());
    let f = shot::capture();
    f.assert_chrome();
    f.save_png(shot::shot_dir().join("cz-nfc_3a_passive.png"));
    std::env::set_var("CZ_STEALTH", "off");

    // Help card via '?' (DeckKey::Help).
    shot::press(w, DeckKey::Help);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Help);
    save("4_help");

    shot::press(w, DeckKey::Soft(0));
    shot::press(w, DeckKey::Soft(0));
    shot::press(w, DeckKey::Soft(0));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Home);
    shot::press(w, DeckKey::Soft(1));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Bridge);
    assert!(app.inspect(|m| m.bridging).unwrap());
    let bridge_text = app.inspect(|m| m.render().text()).unwrap();
    assert!(bridge_text.contains("/run/cz-nfc/pn532"), "{bridge_text}");
    assert!(bridge_text.contains("Idle"), "{bridge_text}");
    assert!(bridge_text.contains("NTAG215"), "{bridge_text}");
    save("2c_bridge");

    shot::press(w, DeckKey::Soft(0));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Home);
    assert!(!app.inspect(|m| m.bridging).unwrap());

    // Fn+V arrives as Ctrl+Shift+V. A hex key takes no recent value.
    for _ in 0..4 {
        shot::press(w, DeckKey::Down);
    }
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Keyring);
    cz_hub::Hub::open()
        .push(cz_hub::Target::new(
            cz_hub::Kind::Uri,
            "https://kali.org/docs",
            "cz-lookglass",
            "",
        ))
        .unwrap();
    let chrome = app.ui.global::<cz_nfc::DeckChrome>();
    let shift: slint::SharedString = char::from(slint::platform::Key::Shift).to_string().into();
    w.dispatch_event(slint::platform::WindowEvent::KeyPressed {
        text: shift.clone(),
    });
    shot::press_ctrl(w, 'V');
    w.dispatch_event(slint::platform::WindowEvent::KeyReleased {
        text: shift.clone(),
    });
    assert!(!chrome.get_input_active());
    assert_eq!(chrome.get_recent_filter(), "");
    shot::press(w, DeckKey::Soft(4));
    assert!(chrome.get_input_active());
    assert_eq!(chrome.get_input_prompt(), "Key Hex>");
    w.dispatch_event(slint::platform::WindowEvent::KeyPressed {
        text: shift.clone(),
    });
    shot::press_ctrl(w, 'V');
    w.dispatch_event(slint::platform::WindowEvent::KeyReleased {
        text: shift.clone(),
    });
    assert_eq!(chrome.get_recent_filter(), "");
    shot::press(w, DeckKey::Esc);
    assert!(!chrome.get_input_active());
    shot::press(w, DeckKey::Soft(0));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Home);

    shot::press(w, DeckKey::Down);
    shot::press(w, DeckKey::Down);
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::MfcWrite);
    let t0 = std::time::Instant::now();
    w.dispatch_event(slint::platform::WindowEvent::KeyPressed {
        text: shift.clone(),
    });
    shot::press_ctrl(w, 'V');
    w.dispatch_event(slint::platform::WindowEvent::KeyReleased {
        text: shift.clone(),
    });
    assert!(t0.elapsed() < Duration::from_millis(50));
    assert!(chrome.get_input_active());
    assert_eq!(chrome.get_input_prompt(), "URL>");
    assert_eq!(chrome.get_recent_filter(), "all");
    shot::press(w, DeckKey::Enter);
    assert_eq!(chrome.get_recent_filter(), "");
    assert_eq!(chrome.get_input_text(), "https://kali.org/docs");
    shot::press(w, DeckKey::Enter);
    assert!(!chrome.get_input_active());
    assert!(app
        .inspect(|m| m.render().text().contains("https://kali.org/docs"))
        .unwrap());

    shot::press(w, DeckKey::Soft(1));
    w.dispatch_event(slint::platform::WindowEvent::KeyPressed {
        text: shift.clone(),
    });
    shot::press_ctrl(w, 'V');
    w.dispatch_event(slint::platform::WindowEvent::KeyReleased { text: shift });
    assert!(!chrome.get_input_active());
    assert_eq!(chrome.get_recent_filter(), "");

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
