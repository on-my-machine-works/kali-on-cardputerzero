//! Renders the screens of `cz-probe` without a display.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use cz_hub::{Hub, Kind};
use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_probe::state::View;
use slint::ComponentHandle;

fn set_common_env(dir: &std::path::Path) {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
    std::env::set_var("CZ_FIXTURE_DIR", fixtures);
    std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
    std::env::set_var("CZ_CAPTURES_DIR", dir.join("captures"));
    std::env::set_var("CZ_STEALTH", "off");
    std::env::set_var("CZ_THEME", "kali-dark");
    std::env::set_var("CZ_PROBE_UART_FIXTURE", "1");
    std::env::remove_var("CZ_PROBE_MOCK_CAP_LOCK");
    std::env::remove_var("CZ_PROBE_MOCK_GPSD_DEVS");
    std::env::remove_var("CZ_PROBE_MOCK_CONSOLES");
    // The machine that runs the tests can have serial ports of its own.
    let dev = dir.join("dev");
    fs::create_dir_all(&dev).unwrap();
    fs::write(dev.join("ttyUSB0"), "").unwrap();
    std::env::set_var("CZ_PROBE_DEV_ROOT", dev);
    std::env::set_var("CZ_PROBE_SYSFS_ROOT", dir.join("sys"));
    std::env::set_var("CZ_PROBE_TIO_BIN", "none");
    for (led, value) in [
        ("ext_5v_out", "1"),
        ("ext_usb_gpio_fun", "0"),
        ("grove_5v_out", "0"),
        ("grove_fun", "0"),
    ] {
        let led = dir.join("sys/class/leds").join(led);
        fs::create_dir_all(&led).unwrap();
        fs::write(led.join("brightness"), value).unwrap();
    }
    std::env::set_var("CZ_CAP_SYSFS_ROOT", dir);
    std::env::set_var("CZ_CAP_LOCK", dir.join("cz-cap.lock"));
}

#[test]
fn renders_all_views_and_verifies_end_to_end_flows() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-probe-screens-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    set_common_env(&dir);

    let save = |name: &str| {
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-probe_{name}.png")));
    };

    {
        let app = cz_probe::App::new().unwrap();
        app.ui.show().unwrap();
        let w = app.ui.window();
        let read = || app.inspect(|m| m.rails.is_some()).unwrap();
        assert!(shot::pump_until(read, Duration::from_secs(5)));
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::I2c);
        assert!(app
            .inspect(|m| !m.i2c_busy && m.i2c_scan.is_none())
            .unwrap());
        save("i2c_passive");

        std::env::set_var("CZ_STEALTH", "passive");
        cz_probe::App::tick();
        assert!(app.inspect(|m| m.render().softkeys[4].locked).unwrap());
        shot::press(w, DeckKey::Soft(4));
        assert!(app
            .inspect(|m| !m.i2c_busy && m.i2c_scan.is_none())
            .unwrap());
        std::env::set_var("CZ_STEALTH", "off");
        cz_probe::App::tick();

        shot::press(w, DeckKey::Soft(4));
        assert!(shot::pump_until(
            || app
                .inspect(|m| !m.i2c_busy && m.i2c_scan.is_some())
                .unwrap(),
            Duration::from_secs(5)
        ));
        let txt = app.inspect(|m| m.render().text()).unwrap();
        assert!(
            txt.contains("0x3c") && txt.contains("[EXT]") && txt.contains("OLED"),
            "{txt}"
        );
        save("i2c_scanned");

        shot::press(w, DeckKey::Soft(1));
        let hub = Hub::open().read();
        assert_eq!(hub.recent_targets[0].kind, Kind::Serial);
        assert_eq!(hub.recent_targets[0].value, "i2c-1:0x3c");

        shot::press(w, DeckKey::Soft(3));
        let probe_dir = dir.join("captures/probe");
        let entries: Vec<_> = fs::read_dir(&probe_dir).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1);
        let report_text = fs::read_to_string(entries[0].path()).unwrap();
        assert!(report_text.contains("\"i2c\"") && report_text.contains("\"OLED\""));

        shot::press(w, DeckKey::Enter);
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::I2cDetail);
        save("i2c_matrix");

        shot::press(w, DeckKey::Soft(0));
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::I2c);
        shot::press(w, DeckKey::Soft(2));
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::Uart);
        shot::press(w, DeckKey::Soft(4));
        assert!(shot::pump_until(
            || app
                .inspect(|m| m.uart_locked_baud == Some(115_200))
                .unwrap(),
            Duration::from_secs(5)
        ));
        save("uart_locked");

        let hub = Hub::open().read();
        assert_eq!(hub.recent_targets[0].kind, Kind::Serial);
        assert_eq!(hub.recent_targets[0].value, "/dev/ttyUSB0@115200");

        shot::press(w, DeckKey::Soft(3));
        assert_eq!(
            app.inspect(|m| m.toast.clone()).unwrap(),
            "tio not installed"
        );

        let fake_tio = dir.join("fake-tio");
        let fake_term = dir.join("fake-cz-term");
        let marker = dir.join("tio-launched.txt");
        fs::write(&fake_tio, "#!/bin/sh\nexit 0\n").unwrap();
        fs::write(
            &fake_term,
            format!("#!/bin/sh\necho \"$@\" > '{}'\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&fake_tio, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&fake_term, fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var("CZ_PROBE_TIO_BIN", &fake_tio);
        std::env::set_var("CZ_PROBE_TERM_BIN", &fake_term);
        shot::press(w, DeckKey::Soft(3));
        assert!(app.inspect(|m| !m.uart_scanning).unwrap());
        assert_eq!(
            app.inspect(|m| m.toast.clone()).unwrap(),
            "tio 115200 launched"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let argv = fs::read_to_string(&marker).unwrap_or_default();
        assert!(argv.contains("-b 115200 /dev/ttyUSB0"), "{argv}");

        // Give the Grove port power and connect it to I2C.
        let led = |name: &str| {
            fs::read_to_string(dir.join(format!("sys/class/leds/{name}/brightness"))).unwrap()
        };
        shot::press(w, DeckKey::Soft(2));
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::Rails);
        save("rails_off");
        let switched = || app.inspect(|m| m.rail_busy.is_none()).unwrap();
        shot::press(w, DeckKey::Soft(4));
        assert!(shot::pump_until(switched, Duration::from_secs(5)));
        assert_eq!(led("grove_5v_out"), "1");
        shot::press(w, DeckKey::Down);
        shot::press(w, DeckKey::Enter);
        assert!(shot::pump_until(switched, Duration::from_secs(5)));
        assert_eq!(led("grove_fun"), "1");
        save("rails_on");

        // The power chip: first with an older driver, then with the one that has the registers.
        let chip = |name: &str, text: &str| {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let status = "sys/devices/platform/powerfail/m5ioe1_status";
        let shows = |want: &str| {
            let found = || app.inspect(|m| m.render().text().contains(want)).unwrap();
            assert!(shot::pump_until(found, Duration::from_secs(5)), "{want}");
        };
        chip("sys/bus/i2c/devices/1-004f/driver/bind", "");
        chip("proc/cardputerzero_hw_id", "0x0A\n");
        shot::press(w, DeckKey::Soft(1));
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::Chip);
        shows("older driver");
        shows("V10 (retail)");
        shows("State: --");
        save("chip_older_driver");
        chip(status, include_str!("fixtures/probe/m5ioe1_status.txt"));
        cz_probe::App::tick();
        shows("live from the kernel");
        shows("2071 mV (~4.14 V battery/input)");
        save("chip_live");
        shot::press(w, DeckKey::End);
        shows("UID 0x1234, REV 0x5a");
        save("chip_live_end");
        chip(status, "hw_version=0x03\nready=0\npwr_state=3\npwr_off_de");
        cz_probe::App::tick();
        shot::press(w, DeckKey::Home);
        shows("V0.3 (pre-release)");
        save("chip_partial");
        shot::press(w, DeckKey::Esc);
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::Rails);

        // Another app takes the Cap. The switch stays locked, and the rail stays as it is.
        let other = cz_cap::CapLock::acquire("cz-loramon").unwrap();
        cz_probe::App::tick();
        shot::press(w, DeckKey::Soft(4));
        assert_eq!(led("grove_fun"), "1");
        save("rails_locked");
        drop(other);

        // Something holds SCL low.
        fs::write(dir.join("dev/i2c-1"), "timeout").unwrap();
        cz_probe::App::tick();
        let faulty = || app.inspect(|m| m.rail_fault.is_some()).unwrap();
        assert!(shot::pump_until(faulty, Duration::from_secs(5)));
        save("rails_bus_fault");
        fs::remove_file(dir.join("dev/i2c-1")).unwrap();

        shot::press(w, DeckKey::Soft(2));
        assert_eq!(app.inspect(|m| m.view).unwrap(), View::I2c);
        std::env::set_var("CZ_STEALTH", "passive");
        cz_probe::App::tick();
        save("i2c_locked");
        std::env::set_var("CZ_STEALTH", "off");
        shot::press(w, DeckKey::Help);
        save("help");
        shot::press(w, DeckKey::Soft(0));

        shot::press(w, DeckKey::Esc);
        assert!(shot::quit_requested());
    }

    // A Cap app holds i2c-1.
    {
        std::env::set_var("CZ_PROBE_MOCK_CAP_LOCK", "cz-loramon (pid 1234)");
        let app = cz_probe::App::new().unwrap();
        app.ui.show().unwrap();
        let txt = app.inspect(|m| m.render().text()).unwrap();
        assert!(
            txt.contains("BUS LOCKED") && txt.contains("cz-loramon (pid 1234)"),
            "{txt}"
        );
        save("i2c_cap_locked");
    }

    for k in [
        "CZ_FIXTURE_DIR",
        "CZ_HUB_PATH",
        "CZ_CAPTURES_DIR",
        "CZ_STEALTH",
        "CZ_THEME",
        "CZ_PROBE_UART_FIXTURE",
        "CZ_PROBE_MOCK_CAP_LOCK",
        "CZ_PROBE_DEV_ROOT",
        "CZ_PROBE_SYSFS_ROOT",
        "CZ_PROBE_TIO_BIN",
        "CZ_PROBE_TERM_BIN",
        "CZ_CAP_SYSFS_ROOT",
        "CZ_CAP_LOCK",
    ] {
        std::env::remove_var(k);
    }
    cz_runner::shutdown();
    let _ = fs::remove_dir_all(&dir);
}
