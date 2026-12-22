//! Live run with the real nmap against localhost (not in CI):
//!   CZ_FIXTURE_DIR= cargo test -p cz-netmap --test live -- --ignored --nocapture
use std::time::Duration;

use cz_kit::keys::DeckKey;
use cz_kit::shot;
use slint::ComponentHandle;

#[test]
#[ignore = "runs the real nmap"]
fn live_localhost_scan_and_stop() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-netmap-live-{}", std::process::id()));
    std::env::set_var("CZ_FIXTURE_DIR", "");
    std::env::set_var("CZ_STEALTH", "off");
    std::env::set_var("CZ_HUB_PATH", dir.join("hub.json"));
    std::env::set_var("CZ_CAPTURES_DIR", &dir);
    let app = cz_netmap::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    shot::press_ctrl(w, 'k');
    shot::type_text(w, "127.0.0.1");
    shot::press(w, DeckKey::Enter);
    assert!(shot::pump_until(|| !app.inspect(|m| m.running()).unwrap(), Duration::from_secs(60)), "scan hung");
    let s = app.inspect(|m| m.render()).unwrap();
    println!("{}\n{}", s.toast, s.text());
    assert!(s.toast.starts_with("Saved: 1 up"), "{}", s.toast);

    // A slow scan, stopped: nmap must be gone within the budget.
    shot::press(w, DeckKey::Back);
    shot::press_ctrl(w, 'k');
    shot::type_text(w, "127.0.0.0/20");
    shot::press(w, DeckKey::Enter);
    shot::pump_for(Duration::from_millis(800));
    assert!(!cz_runner::running_pgids().is_empty(), "scan should be running");
    shot::press(w, DeckKey::Soft(4));
    shot::pump_for(Duration::from_millis(400));
    assert!(cz_runner::running_pgids().is_empty(), "stopped nmap left a process group");
    let out = std::process::Command::new("pgrep").args(["-f", "nmap 127.0.0.0/20"]).output().unwrap();
    assert!(out.stdout.is_empty(), "orphan nmap: {}", String::from_utf8_lossy(&out.stdout));

    // The quick sweep of this host.
    shot::press(w, DeckKey::Back);
    shot::press(w, DeckKey::Left);
    shot::press(w, DeckKey::Left);
    shot::press_ctrl(w, 'k');
    shot::type_text(w, "127.0.0.0/29");
    shot::press(w, DeckKey::Enter);
    let began = std::time::Instant::now();
    assert!(shot::pump_until(|| !app.inspect(|m| m.running()).unwrap(), Duration::from_secs(20)), "sweep hung");
    let s = app.inspect(|m| m.render()).unwrap();
    println!("{:?} {}\n{}", began.elapsed(), s.toast, s.text());
    assert!(s.toast.starts_with("Saved: 6 up"), "{}", s.toast);
    let _ = std::fs::remove_dir_all(&dir);
}
