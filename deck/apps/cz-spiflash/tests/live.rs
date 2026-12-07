//! Real flashrom (dummy programmer) + binwalk:
//!   CZ_FIXTURE_DIR= cargo test -p cz-spiflash --test live -- --ignored --nocapture
use std::time::Duration;

use cz_kit::keys::DeckKey;
use cz_kit::shot;
use slint::ComponentHandle;

#[test]
#[ignore = "runs flashrom and binwalk"]
fn dummy_chip_dual_read() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-spiflash-live-{}", std::process::id()));
    std::env::set_var("CZ_FIXTURE_DIR", "");
    std::env::set_var("CZ_SPIFLASH_DIR", dir.join("work"));
    let app = cz_spiflash::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    for _ in 0..3 {
        shot::press(w, DeckKey::Down); // Dummy Self-Test
    }
    shot::press(w, DeckKey::Soft(1));
    assert!(shot::pump_until(|| app.inspect(|s| !s.busy).unwrap(), Duration::from_secs(20)));
    println!("probe: {:?}", app.inspect(|s| s.probe.clone()).unwrap());
    assert!(app.inspect(|s| s.chip_info().is_some()).unwrap());
    shot::press(w, DeckKey::Enter);
    shot::press(w, DeckKey::Enter);
    assert!(shot::pump_until(|| app.inspect(|s| !s.busy).unwrap(), Duration::from_secs(60)));
    let r = app.inspect(|s| (s.dual_read.clone(), s.dual_read_error.clone())).unwrap();
    println!("read: {r:?}");
    assert!(r.0.as_ref().is_some_and(|r| r.matched && r.read1_bytes == 16 << 20));
    shot::press(w, DeckKey::Enter);
    assert!(shot::pump_until(|| app.inspect(|s| !s.busy).unwrap(), Duration::from_secs(60)));
    println!("map: {:?} err {:?}", app.inspect(|s| s.partitions.len()).unwrap(), app.inspect(|s| s.binwalk_error.clone()).unwrap());
    shot::capture().save_png(shot::shot_dir().join("cz-spiflash_live.png"));
    cz_runner::shutdown();
    assert!(cz_runner::running_pgids().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
