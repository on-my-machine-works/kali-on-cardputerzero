use std::fs;

use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_mesh::state::View;
use slint::ComponentHandle;

fn assert_native_softkeys(app: &cz_mesh::App) {
    let sk = app.inspect(|m| m.render().softkeys).unwrap();
    assert_eq!(sk.len(), 5);
    assert!(matches!(sk[0].label.as_str(), "Close" | "Back"));
    let primary = match app.inspect(|m| m.view()).unwrap() {
        View::SetupGuide => "Setup",
        View::Preflight => match app.inspect(|m| m.preflight.mesh_stage).unwrap() {
            cz_cap::MeshStage0::SetupNeeded => "Setup",
            cz_cap::MeshStage0::ServiceStopped => "Start",
            _ => "Retry",
        },
        View::Chat | View::ChatDetail | View::NodeDetail => "Msg",
        View::Nodes => "Detail",
        View::Qr => "Save",
        View::AlertPipe => "Disable",
        View::Compose => "Send",
        View::TxConfirm => "Arm TX",
        View::Region => "Apply",
        View::Advanced => "Refresh",
        View::Help => "",
    };
    assert_eq!(sk[4].label, primary);
}

#[test]
fn mesh_progressive_chat_nodes_pipe_and_shots() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-mesh-loot-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let captures = dir.join("captures");
    let tmpfs = dir.join("tmpfs");
    fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("CZ_RUNTIME_DIR", &dir);
    std::env::set_var("CZ_CAPTURES_DIR", &captures);
    std::env::set_var("CZ_LOOT_TMPFS_DIR", &tmpfs);
    std::env::set_var("CZ_MOCK_VAULT", "locked");
    std::env::set_var("CZ_STEALTH", "off");
    std::env::set_var("CZ_THEME", "kali-dark");

    // 0a. Wrong Cap Attached (Cap CC1101 + NFC): no Start or Guide offered.
    std::env::set_var("CZ_MOCK_PREFLIGHT", "wrong-cap");
    {
        let app = cz_mesh::App::new().unwrap();
        app.ui.show().unwrap();
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
        let sk = app.inspect(|m| m.render().softkeys).unwrap();
        assert_eq!(sk[2].label, "Demo");
        assert_eq!(sk[3].label, "");
        assert_native_softkeys(&app);
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join("cz-mesh_0a_wrong_cap.png"));
    }

    // 0b. Setup Needed (LoRa Cap present, meshtasticd missing) + [7] Guide drill-down.
    std::env::set_var("CZ_MOCK_PREFLIGHT", "setup-needed");
    {
        let app = cz_mesh::App::new().unwrap();
        app.ui.show().unwrap();
        let w = app.ui.window();
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
        let sk = app.inspect(|m| m.render().softkeys).unwrap();
        assert_eq!(sk[1].label, "Retry");
        assert_eq!(sk[3].label, "Guide");
        assert_native_softkeys(&app);
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join("cz-mesh_0b_setup_needed.png"));

        shot::press(w, DeckKey::Soft(3));
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::SetupGuide);
        assert_native_softkeys(&app);
        let fg = shot::capture();
        fg.assert_chrome();
        fg.save_png(shot::shot_dir().join("cz-mesh_0c_setup_guide.png"));

        shot::press(w, DeckKey::Soft(0));
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);

        // [8] Setup says why it cannot open the terminal.
        std::env::set_var("CZ_MESH_TERM_BIN", "none");
        for (online, why) in [
            ("off", "Connect Wi-Fi first"),
            ("on", "cz-term not installed"),
        ] {
            std::env::set_var("CZ_NETWORK_ONLINE", online);
            shot::press(w, DeckKey::Soft(4));
            assert_eq!(app.inspect(|m| m.toast.clone()).unwrap(), why);
        }
        shot::capture().save_png(shot::shot_dir().join("cz-mesh_0d_setup_toast.png"));

        std::env::set_var("CZ_STEALTH", "passive");
        shot::press(w, DeckKey::Soft(4));
        assert_eq!(
            app.inspect(|m| m.toast.clone()).unwrap(),
            "Locked by Passive"
        );
        assert!(app.inspect(|m| m.render().softkeys[4].locked).unwrap());
        shot::capture().save_png(shot::shot_dir().join("cz-mesh_0e_setup_passive.png"));
        std::env::set_var("CZ_STEALTH", "off");
    }

    // [6] Stop Svc, also in Passive, and the way back to Start. Only without the demo.
    let fixtures = std::env::var_os("CZ_FIXTURE_DIR");
    std::env::remove_var("CZ_FIXTURE_DIR");
    std::env::set_var("CZ_MOCK_PREFLIGHT", "ready");
    {
        let app = cz_mesh::App::new().unwrap();
        app.ui.show().unwrap();
        let w = app.ui.window();
        let save = |name: &str| {
            assert_native_softkeys(&app);
            let f = shot::capture();
            f.assert_chrome();
            f.save_png(shot::shot_dir().join(format!("cz-mesh_{name}.png")));
        };
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Chat);
        std::env::set_var("CZ_STEALTH", "passive");
        shot::press(w, DeckKey::Soft(3));
        assert_eq!(
            app.inspect(|m| m.render().softkeys[2].label.clone())
                .unwrap(),
            "Stop Svc"
        );
        save("6_service");
        std::env::set_var("CZ_MOCK_PREFLIGHT", "service-stopped");
        shot::press(w, DeckKey::Soft(2));
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
        save("6b_service_stopped");
        std::env::set_var("CZ_STEALTH", "off");
        shot::press(w, DeckKey::Soft(4));
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::TxConfirm);
    }
    if let Some(dir) = fixtures {
        std::env::set_var("CZ_FIXTURE_DIR", dir);
    }

    // The region in the demo, with an app of its own: the antenna check is asked once.
    std::env::set_var("CZ_MOCK_PREFLIGHT", "service-stopped");
    {
        let app = cz_mesh::App::new().unwrap();
        app.ui.show().unwrap();
        let w = app.ui.window();
        let save = |name: &str| {
            assert_native_softkeys(&app);
            let f = shot::capture();
            f.assert_chrome();
            f.save_png(shot::shot_dir().join(format!("cz-mesh_{name}.png")));
        };
        shot::press(w, DeckKey::Soft(2));
        // Region via [5]: the current one, then a change behind the antenna check.
        shot::press(w, DeckKey::Soft(1));
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Region);
        save("5_region");
        shot::press(w, DeckKey::Down);
        shot::press(w, DeckKey::Down);
        save("5b_region_antenna");
        shot::press(w, DeckKey::Soft(4));
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::TxConfirm);
        save("5c_region_confirm");
        shot::press(w, DeckKey::Soft(0));
        shot::press(w, DeckKey::Up);
        save("5d_region_eu_uk");
        shot::press(w, DeckKey::Soft(4));
        shot::press(w, DeckKey::Soft(4));
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Chat);
        assert_eq!(app.inspect(|m| m.region).unwrap(), Some(3));
        assert_eq!(app.inspect(|m| m.toast.clone()).unwrap(), "Region: EU_868");
        save("5e_region_set");
        shot::press(w, DeckKey::Soft(1));
        std::env::set_var("CZ_STEALTH", "passive");
        shot::press(w, DeckKey::Up);
        assert!(app.inspect(|m| m.render().softkeys[4].locked).unwrap());
        save("5f_region_passive");
        std::env::set_var("CZ_STEALTH", "off");
        shot::press(w, DeckKey::Soft(0));
        assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Chat);
    }

    // 0c. Service Stopped (hardware + binary ready; [8] Start requires TxConfirm).
    let app = cz_mesh::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let save = |name: &str| {
        assert_native_softkeys(&app);
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-mesh_{name}.png")));
    };

    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);
    assert_eq!(
        app.inspect(|m| m.render().softkeys[4].label.clone())
            .unwrap(),
        "Start"
    );
    save("0_preflight");

    // Pressing [8] Start requires RP-SMA antenna confirmation first.
    shot::press(w, DeckKey::Soft(4));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::TxConfirm);
    shot::press(w, DeckKey::Soft(0));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Preflight);

    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Chat);
    assert_eq!(app.inspect(|m| m.messages.len()).unwrap(), 3);
    save("1_home");
    shot::press(w, DeckKey::Enter);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::ChatDetail);
    save("1b_message");
    shot::press(w, DeckKey::Soft(1));
    assert!(app.inspect(|m| m.render().qr().is_some()).unwrap());
    shot::press(w, DeckKey::Soft(0));
    shot::press(w, DeckKey::Soft(0));

    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Nodes);
    save("2_active_or_detail");

    shot::press(w, DeckKey::Soft(1)); // [5] Save
    let tmp_mesh = tmpfs.join("cz-mesh");
    let tmp_files: Vec<_> = fs::read_dir(&tmp_mesh)
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(tmp_files.len(), 1);
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            tmp_files[0].metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        let body = fs::read_to_string(tmp_files[0].path()).unwrap();
        assert!(
            body.contains("\"type\":\"meta\"") && body.contains("\"region\":\"US\""),
            "{body}"
        );
        assert!(
            body.contains("\"type\":\"node\"") && body.contains("\"KALI-2\""),
            "{body}"
        );
        assert!(
            body.contains("\"type\":\"chat\"") && body.contains("Ridge relay"),
            "{body}"
        );
    }
    assert!(!captures.join("cz-mesh").exists());

    shot::press(w, DeckKey::Enter); // NodeDetail
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::NodeDetail);
    shot::press(w, DeckKey::Soft(1)); // [5] QR
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Qr);
    assert!(app.inspect(|m| m.render().qr().is_some()).unwrap());
    save("2a_node_qr");

    std::env::set_var("CZ_MOCK_VAULT", "open");
    shot::press(w, DeckKey::Soft(4));
    let cap_files: Vec<_> = fs::read_dir(captures.join("cz-mesh"))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(cap_files.len(), 1);
    shot::press(w, DeckKey::Soft(0)); // -> NodeDetail
    shot::press(w, DeckKey::Soft(0)); // -> Nodes

    // Alert Pipe tab via [6] View softkey + RP-SMA antenna confirm + enable.
    shot::press(w, DeckKey::Soft(2));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::AlertPipe);
    shot::press(w, DeckKey::Soft(4));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::TxConfirm);
    shot::press(w, DeckKey::Soft(4));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::AlertPipe);
    assert!(app.inspect(|m| m.pipe.enabled).unwrap());
    save("2b_secondary");

    // Advanced tuning via [7] Adv.
    shot::press(w, DeckKey::Soft(3));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Advanced);
    save("3_advanced");
    shot::press(w, DeckKey::Up);
    shot::press(w, DeckKey::Enter);
    assert!(app.inspect(|m| m.popup.is_some()).unwrap());
    shot::press(w, DeckKey::Enter);

    // Quick Help via '?' (DeckKey::Help).
    shot::press(w, DeckKey::Help);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Help);
    save("4_help");
    shot::press(w, DeckKey::Soft(0));
    shot::press(w, DeckKey::Soft(0));
    shot::press(w, DeckKey::Left);
    shot::press(w, DeckKey::Left);
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Chat);

    // Fn+V arrives as Ctrl+Shift+V.
    let chrome = app.ui.global::<cz_mesh::DeckChrome>();
    let shift: slint::SharedString = char::from(slint::platform::Key::Shift).to_string().into();
    w.dispatch_event(slint::platform::WindowEvent::KeyPressed {
        text: shift.clone(),
    });
    shot::press_ctrl(w, 'V');
    w.dispatch_event(slint::platform::WindowEvent::KeyReleased {
        text: shift.clone(),
    });
    assert!(chrome.get_input_active());
    assert_eq!(chrome.get_input_prompt(), "Msg>");
    assert_eq!(chrome.get_recent_filter(), "all");
    shot::press(w, DeckKey::Esc);
    shot::press(w, DeckKey::Esc);
    assert!(!chrome.get_input_active());
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Chat);

    cz_kit::cz_hub::Hub::open()
        .push(cz_kit::cz_hub::Target::new(
            cz_kit::cz_hub::Kind::Bssid,
            "AA:BB:CC:11:22:33",
            "cz-wardrive",
            "KaliDeckLab",
        ))
        .unwrap();
    let t0 = std::time::Instant::now();
    w.dispatch_event(slint::platform::WindowEvent::KeyPressed {
        text: shift.clone(),
    });
    shot::press_ctrl(w, 'V');
    w.dispatch_event(slint::platform::WindowEvent::KeyReleased { text: shift });
    assert!(t0.elapsed() < std::time::Duration::from_millis(50));
    assert!(chrome.get_input_active());
    assert_eq!(chrome.get_recent_filter(), "all");
    shot::press(w, DeckKey::Enter);
    assert_eq!(chrome.get_recent_filter(), "");
    assert_eq!(chrome.get_input_text(), "aa:bb:cc:11:22:33");
    shot::press(w, DeckKey::Esc);
    assert!(!chrome.get_input_active());

    for k in [
        "CZ_HUB_PATH",
        "CZ_CAPTURES_DIR",
        "CZ_LOOT_TMPFS_DIR",
        "CZ_MOCK_VAULT",
        "CZ_MOCK_PREFLIGHT",
        "CZ_STEALTH",
        "CZ_THEME",
        "CZ_MESH_TERM_BIN",
        "CZ_NETWORK_ONLINE",
    ] {
        std::env::remove_var(k);
    }
    let _ = fs::remove_dir_all(&dir);
}
