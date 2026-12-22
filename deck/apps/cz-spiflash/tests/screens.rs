//! Headless 320x170 renders of the four cz-spiflash steps over recorded runs.
use std::time::Duration;

use cz_kit::keys::DeckKey;
use cz_kit::shot;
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
    assert_eq!(app.inspect(|s| s.toast.clone()).unwrap(), "Verify dump first");

    shot::press(w, DeckKey::Left);
    save("unprobed");
    shot::press(w, DeckKey::Soft(4));
    assert!(shot::pump_until(|| idle() && app.inspect(|s| s.chip_info().is_some()).unwrap(), Duration::from_secs(5)));
    save("probe");

    shot::press(w, DeckKey::Enter);
    shot::press(w, DeckKey::Enter);
    assert!(shot::pump_until(|| idle() && app.inspect(|s| s.dual_read.is_some()).unwrap(), Duration::from_secs(5)));
    assert!(app.inspect(|s| s.step4_unlocked()).unwrap(), "{:?}", app.inspect(|s| s.dual_read_error.clone()));
    save("verified");

    shot::press(w, DeckKey::Enter);
    assert!(shot::pump_until(|| idle() && app.inspect(|s| !s.partitions.is_empty()).unwrap(), Duration::from_secs(5)));
    assert_eq!(app.inspect(|s| s.step).unwrap(), Step::Map);
    save("map");
    shot::press(w, DeckKey::Enter);
    save("detail");

    shot::press(w, DeckKey::Soft(4));
    let saved = std::fs::read_dir(dir.join("captures/firmware")).unwrap().next().unwrap().unwrap().path();
    assert_eq!(std::fs::metadata(saved.join("firmware.bin")).unwrap().len(), 393_216);
    assert!(std::fs::read_to_string(saved.join("partition_map.json")).unwrap().contains("Squashfs"));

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
