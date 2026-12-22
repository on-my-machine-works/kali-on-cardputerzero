//! Live capture with the real dumpcap/tshark (needs capture rights; not in CI):
//!   CZ_FIXTURE_DIR= cargo test -p cz-pktlens --test live -- --ignored --nocapture
use std::time::Duration;

use cz_kit::shot;
use slint::ComponentHandle;

#[test]
#[ignore = "captures on a real interface"]
fn live_capture_or_clear_error() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-pktlens-live-{}", std::process::id()));
    std::env::set_var("CZ_FIXTURE_DIR", "");
    std::env::set_var("CZ_PKTLENS_DIR", dir.join("ring"));
    std::env::set_var("CZ_HUB_PATH", dir.join("hub.json"));
    let app = cz_pktlens::App::new().unwrap();
    app.ui.show().unwrap();
    app.start();
    shot::pump_for(Duration::from_secs(4));
    println!("raw: {}", app.inspect(|m| m.render().text()).unwrap());
    shot::press(app.ui.window(), cz_kit::keys::DeckKey::Right);
    shot::pump_for(Duration::from_secs(4));
    let s = app.inspect(|m| m.render()).unwrap();
    println!("pkts={} error={:?}\n{}", app.inspect(|m| m.total_pkts()).unwrap(), app.inspect(|m| m.error.clone()).unwrap(), s.text());
    shot::capture().save_png(shot::shot_dir().join("cz-pktlens_live.png"));
    let running = app.inspect(|m| m.running).unwrap();
    let error = app.inspect(|m| m.error.clone()).unwrap();
    assert!(running || error.is_some(), "either capturing or saying why not");
    cz_runner::shutdown();
    assert!(cz_runner::running_pgids().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
