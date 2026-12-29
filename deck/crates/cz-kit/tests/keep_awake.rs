//! The `awake-PID` note that keeps the panel lit. In a file of its own: it changes the
//! environment, and the flag in `set_keep_awake` is one for the process.

use cz_kit::system::set_keep_awake;

#[test]
fn only_a_change_writes_or_removes_the_note() {
    let dir = std::env::temp_dir().join(format!("cz-kit-awake-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("XDG_RUNTIME_DIR", &dir);
    let note = dir.join(format!("awake-{}", std::process::id()));

    std::env::remove_var("FLIPCTL_HOSTED");
    set_keep_awake(true);
    assert!(!note.exists(), "czctl did not start this app");
    set_keep_awake(false);

    std::env::set_var("FLIPCTL_HOSTED", "1");
    set_keep_awake(true);
    assert!(note.exists());
    std::fs::remove_file(&note).unwrap();
    set_keep_awake(true);
    assert!(!note.exists(), "the same again does not touch the disk");
    set_keep_awake(false);
    std::fs::write(&note, "").unwrap();
    set_keep_awake(false);
    assert!(note.exists(), "nor does this");

    set_keep_awake(true);
    cz_kit::shutdown::cleanup();
    assert!(!note.exists(), "it goes with the app");
    set_keep_awake(true);
    assert!(!note.exists(), "also when one more frame comes");
    std::fs::remove_dir_all(&dir).unwrap();
}
