//! The `active-PID` note of the bridge: czctl does not freeze the app while it is there.
#![cfg(feature = "gui")]

use std::fs;
use std::os::fd::AsRawFd;
use std::time::Duration;

use cz_kit::keys::DeckKey;
use cz_kit::shot;
use cz_nfc::state::View;
use slint::ComponentHandle;

#[test]
fn only_a_working_bridge_runs_on_in_the_background() {
    let _g = shot::install();
    let dir = std::env::temp_dir().join(format!("cz-nfc-note-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let lock = dir.join("cz-cap.lock");
    for (key, value) in [
        ("FLIPCTL_HOSTED", "1".as_ref()),
        ("XDG_RUNTIME_DIR", dir.as_os_str()),
        ("CZ_RUNTIME_DIR", dir.as_os_str()),
        ("CZ_CAP_LOCK", lock.as_os_str()),
        ("CZ_CAPTURES_DIR", dir.as_os_str()),
        ("CZ_HUB_PATH", dir.join("hub.json").as_os_str()),
        ("CZ_NFC_PTY_PATH", dir.join("pn532").as_os_str()),
        ("CZ_MOCK_VAULT", "off".as_ref()),
        ("CZ_MOCK_PREFLIGHT", "ok".as_ref()),
        ("CZ_STEALTH", "off".as_ref()),
    ] {
        std::env::set_var(key, value);
    }
    std::env::remove_var("CZ_FIXTURE_DIR"); // (the demo opens no Cap)
    let note = dir.join(format!("active-{}", std::process::id()));

    // Another app has the Cap, so the bridge asks for it for half a second and then fails.
    let other = fs::File::create(&lock).unwrap();
    // SAFETY: `other` is open.
    assert_eq!(unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX) }, 0);

    let app = cz_nfc::App::new().unwrap();
    app.ui.show().unwrap();
    let w = app.ui.window();
    let bridging = || app.inspect(|m| m.bridging).unwrap();
    let wait = |what: &dyn Fn() -> bool| shot::pump_until(what, Duration::from_secs(5));
    assert_eq!(app.inspect(|m| m.view()).unwrap(), View::Home);
    assert!(!note.exists());

    shot::press(w, DeckKey::Soft(1));
    assert!(bridging());
    assert!(wait(&|| note.exists()));
    assert!(wait(&|| !note.exists()), "a bridge that failed");
    assert!(wait(&|| !bridging()));

    shot::press(w, DeckKey::Soft(0));
    shot::press(w, DeckKey::Soft(1));
    assert!(wait(&|| note.exists()));
    shot::press(w, DeckKey::Soft(0));
    assert_ne!(app.inspect(|m| m.view()).unwrap(), View::Bridge);
    assert!(wait(&|| !note.exists()), "a bridge that was left");

    drop(app);
    assert!(!note.exists());
    let _ = fs::remove_dir_all(&dir);
}
