//! Headless 320x170 renders of the four cz-spiflash steps over recorded runs.
use std::path::Path;
use std::time::Duration;

use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_spiflash::parse_flashrom::ProbeResult;
use cz_spiflash::state::Step;
use slint::ComponentHandle;

#[test]
fn guided_read_verify_map_flow() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-spiflash-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::env::set_var("CZ_CAPTURES_DIR", dir.join("captures"));
    std::env::set_var("CZ_SPIFLASH_DIR", dir.join("work"));
    assert!(cz_runner::fixture_mode());

    let app = cz_spiflash::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let save = |name: &str| {
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-spiflash_{name}.png")));
    };
    let idle = || app.inspect(|s| !s.busy).unwrap();
    save("bus");

    // Step 4 stays locked until two reads match.
    shot::press(w, DeckKey::Right);
    shot::press(w, DeckKey::Right);
    shot::press(w, DeckKey::Right);
    assert_eq!(app.inspect(|s| s.step).unwrap(), Step::DualRead);
    save("locked");
    shot::press(w, DeckKey::Soft(1));
    assert_eq!(
        app.inspect(|s| s.toast.clone()).unwrap(),
        "Verify dump first"
    );

    shot::press(w, DeckKey::Left);
    save("unprobed");
    shot::press(w, DeckKey::Soft(4));
    assert!(shot::pump_until(
        || idle() && app.inspect(|s| s.chip_info().is_some()).unwrap(),
        Duration::from_secs(5)
    ));
    save("probe");

    shot::press(w, DeckKey::Enter);
    shot::press(w, DeckKey::Enter);
    assert!(shot::pump_until(
        || idle() && app.inspect(|s| s.dual_read.is_some()).unwrap(),
        Duration::from_secs(5)
    ));
    assert!(
        app.inspect(|s| s.step4_unlocked()).unwrap(),
        "{:?}",
        app.inspect(|s| s.dual_read_error.clone())
    );
    save("verified");

    shot::press(w, DeckKey::Enter);
    assert!(shot::pump_until(
        || idle() && app.inspect(|s| !s.partitions.is_empty()).unwrap(),
        Duration::from_secs(5)
    ));
    assert_eq!(app.inspect(|s| s.step).unwrap(), Step::Map);
    save("map");
    shot::press(w, DeckKey::Enter);
    save("detail");

    shot::press(w, DeckKey::Soft(4));
    let saved = std::fs::read_dir(dir.join("captures/firmware"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        std::fs::metadata(saved.join("firmware.bin")).unwrap().len(),
        393_216
    );
    assert!(std::fs::read_to_string(saved.join("partition_map.json"))
        .unwrap()
        .contains("Squashfs"));

    // Out of the detail, then back through the steps.
    for _ in 0..4 {
        shot::press(w, DeckKey::Soft(0));
    }
    assert_eq!(app.inspect(|s| s.step).unwrap(), Step::Bus);
    assert!(!shot::quit_requested());
    shot::press(w, DeckKey::Soft(0));
    assert!(shot::quit_requested());
    cz_runner::shutdown();
    assert!(cz_runner::running_pgids().is_empty());
    assert!(!dir.join("work").exists(), "dumps are temporary");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ext_spi_takes_the_header_and_gives_it_back() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-spiflash-header-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let rail = dir.join("sys/class/leds/ext_5v_out/brightness");
    std::fs::create_dir_all(rail.parent().unwrap()).unwrap();
    std::fs::write(&rail, "0").unwrap();
    std::env::set_var("CZ_CAP_SYSFS_ROOT", &dir);
    std::env::set_var("CZ_CAP_LOCK", dir.join("cz-cap.lock"));
    std::env::set_var("CZ_SPIFLASH_DIR", dir.join("work"));

    let app = cz_spiflash::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let save = |name: &str| {
        let f = shot::capture();
        f.assert_chrome();
        f.save_png(shot::shot_dir().join(format!("cz-spiflash_{name}.png")));
    };
    let busy = || app.inspect(|s| s.busy).unwrap();
    // The rail and the lock, which go together.
    let held = || {
        (
            std::fs::read_to_string(&rail).unwrap() == "1",
            cz_cap::lock_status().locked,
        )
    };
    let finish = || assert!(shot::pump_until(|| !busy(), Duration::from_secs(5)));
    // czctl freezes an app nobody sees, but not during a run.
    let runtime = std::env::var_os("XDG_RUNTIME_DIR");
    std::env::set_var("XDG_RUNTIME_DIR", &dir);
    std::env::set_var("FLIPCTL_HOSTED", "1");
    let awake = || dir.join(format!("active-{}", std::process::id())).exists();
    let refused = |why: &str| {
        assert_eq!(
            app.inspect(|s| s.probe.clone()).unwrap(),
            Some(ProbeResult::Error(why.into()))
        );
        assert!(!busy(), "flashrom did not start");
    };
    shot::press(w, DeckKey::Soft(3));
    save("header_pins");
    shot::press(w, DeckKey::Soft(0));

    let other = cz_cap::CapLock::acquire("cz-loramon").unwrap();
    shot::press(w, DeckKey::Soft(4));
    refused("Header in use by cz-loramon");
    assert_eq!(held(), (false, true), "the rail is the other app's");
    save("header_busy");
    drop(other);

    shot::press(w, DeckKey::Soft(4));
    assert!(busy() && awake());
    assert_eq!(held(), (true, true));
    finish();
    assert!(app.inspect(|s| s.chip_info().is_some()).unwrap());
    assert_eq!(held(), (false, false));
    assert!(!awake());

    // Both reads use the header, and the picker stays on it.
    shot::press(w, DeckKey::Enter);
    shot::press(w, DeckKey::Enter);
    assert!(busy());
    save("reading");
    shot::press(w, DeckKey::Left);
    shot::press(w, DeckKey::Left);
    shot::press(w, DeckKey::Down);
    assert_eq!(app.inspect(|s| s.bus_nav.sel).unwrap(), 0);
    assert!(shot::pump_until(
        || app.inspect(|s| s.progress == "read 2/2").unwrap(),
        Duration::from_secs(5)
    ));
    assert_eq!(held(), (true, true));
    assert!(awake());
    finish();
    assert!(app.inspect(|s| s.step4_unlocked()).unwrap());
    assert_eq!(held(), (false, false));

    // Stop: flashrom is gone, then the rail goes off, and nothing of the run arrives later.
    let bin = dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let (pid_file, late) = (dir.join("pid"), dir.join("late"));
    let script = format!(
        "#!/bin/sh\necho $$ > '{}'\ntrap 'cat \"{}\" > \"{}\"; exit 1' TERM\nwhile :; do sleep 0.05; done\n",
        pid_file.display(),
        rail.display(),
        late.display()
    );
    std::fs::write(bin.join("flashrom"), script).unwrap();
    std::fs::set_permissions(
        bin.join("flashrom"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let env = ["PATH", "CZ_FIXTURE_DIR", "CZ_RUNNER_SCOPE"].map(|k| (k, std::env::var_os(k)));
    let path = env[0].1.clone().unwrap();
    std::env::set_var("PATH", format!("{}:{}", bin.display(), path.display()));
    std::env::set_var("CZ_FIXTURE_DIR", "");
    std::env::set_var("CZ_RUNNER_SCOPE", "0");
    for step in [Step::Probe, Step::DualRead] {
        let _ = std::fs::remove_file(&pid_file);
        shot::press(w, DeckKey::Right);
        assert_eq!(app.inspect(|s| s.step).unwrap(), step);
        shot::press(w, DeckKey::Soft(4));
        let pid = || std::fs::read_to_string(&pid_file).unwrap_or_default();
        assert!(shot::pump_until(
            || pid().ends_with('\n'),
            Duration::from_secs(5)
        ));
        assert!(busy());
        assert_eq!(held(), (true, true));
        shot::press(w, DeckKey::Soft(4));
        assert!(!busy() && !awake());
        assert_eq!(held(), (false, false));
        assert!(!Path::new("/proc").join(pid().trim()).exists());
        assert_eq!(std::fs::read_to_string(&late).unwrap(), "1");
        shot::pump_for(Duration::from_millis(200));
        assert_eq!(app.inspect(|s| s.toast.clone()).unwrap(), "Stopped");
        assert!(app.inspect(|s| s.dual_read_error.is_none()).unwrap());
    }
    save("stopped");
    for (k, v) in env {
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
    }
    shot::press(w, DeckKey::Left);

    // The CC1101 has the chip select of the header. The rail goes back to what it was.
    std::env::set_var("CZ_MOCK_CAP", "cc1101-nfc");
    for before in ["0", "1"] {
        std::fs::write(&rail, before).unwrap();
        shot::press(w, DeckKey::Soft(4));
        refused("CC1101 + NFC Cap is on the header");
        assert_eq!(held(), (before == "1", false));
    }

    drop(app);
    cz_runner::shutdown();
    for k in [
        "CZ_CAP_SYSFS_ROOT",
        "CZ_CAP_LOCK",
        "CZ_MOCK_CAP",
        "FLIPCTL_HOSTED",
    ] {
        std::env::remove_var(k);
    }
    match runtime {
        Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
        None => std::env::remove_var("XDG_RUNTIME_DIR"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
