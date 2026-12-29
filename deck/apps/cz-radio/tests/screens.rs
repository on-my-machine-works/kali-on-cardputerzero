//! Renders the screens of `cz-radio` without a display.

use std::fs;
use std::time::Duration;

use cz_hub::{Hub, Kind};
use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_radio::state::{Preset, View};
use cz_radio::tcp::TcpBind;
use slint::ComponentHandle;

fn clear_env() {
    for k in [
        "CZ_FIXTURE_DIR",
        "CZ_FIXTURE_PACE_MS",
        "CZ_HUB_PATH",
        "CZ_CAPTURES_DIR",
        "CZ_LOOT_TMPFS_DIR",
        "CZ_MOCK_VAULT",
        "CZ_STEALTH",
        "CZ_THEME",
        "CZ_CAP_SYSFS_ROOT",
        "CZ_RADIO_USB_SYSFS",
        "CZ_RADIO_MOCK_SDR",
        "CZ_RADIO_MOCK_BINS",
        "CZ_RADIO_MOCK_CAP_LOCK",
        "CZ_RADIO_MOCK_IFACES",
        "CZ_MOCK_HEADPHONES",
        "CZ_RADIO_TERM_BIN",
    ] {
        std::env::remove_var(k);
    }
}

fn make_fake_sysfs(dir: &std::path::Path, mux: &str, ext5v: &str, with_spidev2: bool) {
    let leds = dir.join("sys/class/leds");
    fs::create_dir_all(leds.join("ext_usb_gpio_fun")).unwrap();
    fs::create_dir_all(leds.join("ext_5v_out")).unwrap();
    fs::create_dir_all(dir.join("sys/bus/usb/devices")).unwrap();
    fs::write(leds.join("ext_usb_gpio_fun/brightness"), mux).unwrap();
    fs::write(leds.join("ext_5v_out/brightness"), ext5v).unwrap();
    if with_spidev2 {
        fs::create_dir_all(dir.join("dev")).unwrap();
        fs::write(dir.join("dev/spidev0.2"), "").unwrap();
    }
}

#[test]
fn renders_all_three_presets_and_missing_hardware_state() {
    let _g = shot::install();
    clear_env();

    let dir = std::env::temp_dir().join(format!("cz-radio-screens-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let sysfs = dir.join("sysfs");
    fs::create_dir_all(&dir).unwrap();
    make_fake_sysfs(&sysfs, "0", "0", false);

    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
    std::env::set_var("CZ_FIXTURE_DIR", fixtures);
    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("XDG_CONFIG_HOME", &dir);
    std::env::set_var("CZ_CAPTURES_DIR", dir.join("captures"));
    std::env::set_var("CZ_CAP_SYSFS_ROOT", &sysfs);
    std::env::set_var("CZ_RADIO_MOCK_SDR", "1");
    std::env::set_var("CZ_RADIO_MOCK_BINS", "all");
    std::env::set_var("CZ_RADIO_MOCK_IFACES", "lan0=10.0.20.15/24,usb0=10.55.0.1/24");
    std::env::set_var("CZ_STEALTH", "off");
    std::env::set_var("CZ_THEME", "kali-dark");

    let save = |name: &str| {
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-radio_{name}.png")));
    };

    {
        let app = cz_radio::App::new().unwrap();
        app.ui.show().unwrap();
        let w = app.ui.window();

        assert_eq!(app.inspect(|m| m.view).unwrap(), View::Ism);
        assert!(app.inspect(|m| m.running.is_none()).unwrap());
        save("ism_passive");

        shot::press(w, DeckKey::Soft(4));
        assert!(shot::pump_until(
            || app.inspect(|m| m.ism.events.len() >= 4).unwrap(),
            Duration::from_secs(5)
        ));
        let txt = app.inspect(|m| m.render().text()).unwrap();
        assert!(txt.contains("Acurite-Tower") && txt.contains("x2"), "{txt}");
        assert!(txt.contains("Schrader-EG53MA4") && txt.contains("236kPa"), "{txt}");
        save("ism_active");

        shot::press(w, DeckKey::Enter);
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::IsmDetail);
        shot::press(w, DeckKey::Soft(1));
        assert!(app.inspect(|m| m.render().qr().is_some()).unwrap());
        save("ism_qr");
        shot::press(w, DeckKey::Soft(0));
        assert!(app.inspect(|m| m.qr.is_none()).unwrap());
        shot::press(w, DeckKey::Soft(2));
        let hub = Hub::open().read();
        assert_eq!(hub.recent_targets[0].kind, Kind::Serial);
        assert!(hub.recent_targets[0].value.contains("Acurite-Tower"));
        save("ism_detail");

        shot::press(w, DeckKey::Soft(3));
        let radio_dir = dir.join("captures/cz-radio");
        let saved_jsonl = fs::read_dir(&radio_dir)
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().ends_with(".jsonl"));
        assert!(saved_jsonl.is_some(), "expected JSONL capture in captures/cz-radio");

        shot::press(w, DeckKey::Soft(0));
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::Ism);
        shot::press(w, DeckKey::Soft(1));
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::Sweep);
        assert!(app.inspect(|m| m.running.is_none()).unwrap());
        save("sweep_passive");

        shot::press(w, DeckKey::Soft(4));
        assert!(shot::pump_until(
            || app.inspect(|m| m.sweep.rows_parsed >= 4).unwrap(),
            Duration::from_secs(5)
        ));
        save("sweep_active");
        shot::press(w, DeckKey::Help);
        save("help");
        shot::press(w, DeckKey::Help);

        shot::press(w, DeckKey::Enter);
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::SweepDetail);
        shot::press(w, DeckKey::Soft(2));
        let hub = Hub::open().read();
        assert!(hub.recent_targets[0].value.contains("433."));
        shot::press(w, DeckKey::Soft(3));
        let saved_csv = fs::read_dir(&radio_dir)
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().ends_with(".csv"));
        assert!(saved_csv.is_some(), "expected CSV snapshot in captures/cz-radio");
        save("sweep_detail");

        std::env::set_var("CZ_LOOT_TMPFS_DIR", dir.join("tmp-loot"));
        std::env::set_var("CZ_MOCK_VAULT", "locked");
        cz_radio::App::tick();
        assert!(app
            .inspect(|m| m.render().chips.iter().any(|c| c.text == "TMP"))
            .unwrap());
        shot::press(w, DeckKey::Soft(3));
        let ram_radio_dir = dir.join("tmp-loot/cz-radio");
        let ram_csv = fs::read_dir(&ram_radio_dir)
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().ends_with(".csv"));
        assert!(ram_csv.is_some(), "expected locked CSV snapshot in tmp-loot/cz-radio");
        std::env::remove_var("CZ_MOCK_VAULT");
        std::env::remove_var("CZ_LOOT_TMPFS_DIR");
        cz_radio::App::tick();

        std::env::set_var("CZ_MOCK_HEADPHONES", "0");
        cz_hub::speaker::save(false).unwrap();
        cz_radio::App::tick();
        shot::press(w, DeckKey::Soft(1)); // [5] Jump
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::SweepHandoff);
        save("sweep_handoff");
        shot::press(w, DeckKey::Soft(1)); // [5] Audio
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::Audio);
        assert_eq!(app.inspect(|m| m.running).unwrap(), None);
        assert!(app
            .inspect(|m| m.render().text().contains("Plug in headphones (speaker off)"))
            .unwrap());
        save("audio_no_headphones");

        std::env::set_var("CZ_MOCK_HEADPHONES", "1");
        cz_radio::App::tick();
        shot::press(w, DeckKey::Soft(4)); // [8] Listen
        assert_eq!(app.inspect(|m| m.running).unwrap(), Some(Preset::Audio));
        save("audio_live");

        std::env::set_var("CZ_MOCK_HEADPHONES", "0");
        assert!(shot::pump_until(
            || app.inspect(|m| m.running.is_none()).unwrap(),
            Duration::from_secs(2)
        ));
        assert!(app
            .inspect(|m| m.toast == "Headphones unplugged; audio stopped")
            .unwrap());

        shot::press(w, DeckKey::Soft(3)); // [7] Speaker
        assert!(cz_hub::speaker::on());
        assert!(app
            .inspect(|m| m.audio_cfg.volume_pct() == 50 && m.running.is_none())
            .unwrap());
        shot::press(w, DeckKey::Soft(4)); // [8] Listen
        assert_eq!(app.inspect(|m| m.running).unwrap(), Some(Preset::Audio));
        save("audio_speaker_live");

        // Nobody can see or stop the sound of a hidden app.
        std::env::set_var("XDG_RUNTIME_DIR", &dir);
        std::env::set_var("FLIPCTL_HOSTED", "1");
        let hidden = dir.join(format!("hidden-{}", std::process::id()));
        fs::write(&hidden, "").unwrap();
        assert!(shot::pump_until(
            || app.inspect(|m| m.running.is_none()).unwrap(),
            Duration::from_millis(500)
        ));
        assert_eq!(app.inspect(|m| m.toast.clone()).unwrap(), "Hidden: sound off");
        fs::remove_file(&hidden).unwrap();
        std::env::remove_var("FLIPCTL_HOSTED");
        shot::press(w, DeckKey::Soft(4));
        assert_eq!(app.inspect(|m| m.running).unwrap(), Some(Preset::Audio));

        std::env::set_var("CZ_STEALTH", "stealth");
        assert!(shot::pump_until(
            || app.inspect(|m| m.running.is_none()).unwrap(),
            Duration::from_secs(2)
        ));
        assert!(app
            .inspect(|m| m.toast == "Stealth/Passive: headphones only")
            .unwrap());
        std::env::set_var("CZ_STEALTH", "off");
        cz_radio::App::tick();

        shot::press(w, DeckKey::Soft(1)); // [5] Mode
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::Tcp);
        assert_eq!(app.inspect(|m| m.tcp_bind).unwrap(), TcpBind::UsbGadget);
        save("tcp_usb_idle");

        // Slow enough to capture the screen while it runs.
        std::env::set_var("CZ_FIXTURE_PACE_MS", "60");
        shot::press(w, DeckKey::Soft(4));
        assert!(shot::pump_until(
            || app.inspect(|m| m.tcp_state.listening && m.tcp_state.log_clients >= 1).unwrap(),
            Duration::from_secs(5)
        ));
        save("tcp_usb_live");
        std::env::remove_var("CZ_FIXTURE_PACE_MS");

        shot::press(w, DeckKey::Soft(4));
        assert_eq!(app.inspect(|m| m.running).unwrap(), None);
        std::env::set_var("CZ_STEALTH", "passive");
        cz_radio::App::tick();
        assert!(app.inspect(|m| m.render().softkeys[2].locked).unwrap());
        save("tcp_passive_locked");

        std::env::set_var("CZ_STEALTH", "off");
        cz_radio::App::tick();
        shot::press(w, DeckKey::Soft(2));
        assert_eq!(app.inspect(|m| m.tcp_bind).unwrap(), TcpBind::Lan(0));
        save("tcp_lan_ready");
        shot::press(w, DeckKey::Soft(3));
        assert!(app
            .inspect(|m| m.render().text().contains("rtltcp://10.0.20.15:1234"))
            .unwrap());
        save("tcp_qr");
        shot::press(w, DeckKey::Soft(0));

        shot::press(w, DeckKey::Esc);
        assert!(shot::quit_requested());
        assert_eq!(app.inspect(|m| m.running).unwrap(), None);
        let _ = Preset::Tcp;
    }

    // No dongle, and the header is not set to USB.
    {
        std::env::set_var("CZ_RADIO_MOCK_SDR", "none");
        let app = cz_radio::App::new().unwrap();
        app.ui.show().unwrap();
        let txt = app.inspect(|m| m.render().text()).unwrap();
        assert!(txt.contains("NO HOTPLUG") && txt.contains("GPIO23/26"), "{txt}");
        save("missing_hw_mux");
    }

    // No dongle, and a Cap app holds the header.
    {
        let sysfs_spi = dir.join("sysfs_spi");
        make_fake_sysfs(&sysfs_spi, "0", "1", true);
        std::env::set_var("CZ_CAP_SYSFS_ROOT", &sysfs_spi);
        std::env::set_var("CZ_RADIO_MOCK_SDR", "none");
        std::env::set_var("CZ_RADIO_MOCK_CAP_LOCK", "cz-loramon (pid 4321)");
        let app = cz_radio::App::new().unwrap();
        app.ui.show().unwrap();
        let txt = app.inspect(|m| m.render().text()).unwrap();
        assert!(txt.contains("cz-loramon") && txt.contains("untouched"), "{txt}");
        save("missing_hw_cap_locked");
    }

    clear_env();
    cz_runner::shutdown();
    let _ = fs::remove_dir_all(&dir);
}
