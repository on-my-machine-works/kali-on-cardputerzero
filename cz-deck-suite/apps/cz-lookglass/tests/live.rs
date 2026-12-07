//! Live run against real dig/mtr/curl/openssl (needs network; not in CI):
//!   CZ_FIXTURE_DIR= cargo test -p cz-lookglass --test live -- --ignored --nocapture
use std::time::Duration;

use cz_kit::keys::DeckKey;
use cz_kit::shot;
use slint::ComponentHandle;

#[test]
#[ignore = "needs network and the real CLI tools"]
fn live_kali_org() {
    let _g = shot::install();
    std::env::set_var("CZ_FIXTURE_DIR", "");
    std::env::set_var("CZ_STEALTH", "off");
    std::env::set_var("CZ_HUB_PATH", std::env::temp_dir().join(format!("cz-lg-live-{}.json", std::process::id())));
    let target = std::env::var("CZ_LIVE_TARGET").unwrap_or_else(|_| "kali.org".into());
    let app = cz_lookglass::App::new().unwrap();
    app.ui.show().unwrap();
    app.query(&target);
    for view in ["dns", "mtr", "tls"] {
        assert!(shot::pump_until(|| app.inspect(|m| !m.busy()).unwrap(), Duration::from_secs(40)), "{view} hung");
        let s = app.inspect(|m| m.render()).unwrap();
        println!("==== {}\n{}\n", s.title, s.text());
        shot::capture().save_png(shot::shot_dir().join(format!("cz-lookglass_live_{view}.png")));
        shot::press(app.ui.window(), DeckKey::Right);
    }
    assert!(cz_runner::running_pgids().is_empty(), "no tool may outlive its view");
}
