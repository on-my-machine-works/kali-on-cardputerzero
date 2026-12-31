//! `kali-usb-deck` is a link to `cz-deck`. Its command line works as when it was a program.

use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Command, Output};

const DECK: &str = env!("CARGO_BIN_EXE_cz-deck");

fn run(program: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .output()
        .unwrap()
}

#[test]
fn the_link_and_the_flag_give_the_same_answers() {
    let dir = std::env::temp_dir().join(format!("cz-usb-deck-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let link = dir.join("kali-usb-deck");
    symlink(DECK, &link).unwrap();
    let payload = dir.join("hello.duck");
    std::fs::write(&payload, "STRING hi\nENTER\n").unwrap();
    let payload = payload.to_str().unwrap();

    for (args, code, says) in [
        (&["--badusb"][..], 0, "Usage"),
        (&["--badusb", "--help"], 0, "Usage"),
        (&["--badusb", "--dry-run", payload], 0, "hi"),
        (&["--badusb", "--dry-run"], 1, "Missing payload"),
        (&["--badusb", "/nonexistent.duck"], 1, "Payload not found"),
        // Every other mode opens a window, which needs a compositor.
        (&["--sysmon"], 1, "Error"),
        (&["--help"], 1, "Error"),
    ] {
        let by_name = run(&link, args);
        let text = [&by_name.stdout[..], &by_name.stderr].concat();
        let text = String::from_utf8_lossy(&text);
        assert_eq!(by_name.status.code(), Some(code), "{args:?}: {text}");
        assert!(text.contains(says), "{args:?}: {text}");
        for flag in ["--usb-deck", "kali-usb-deck"] {
            let by_flag = run(Path::new(DECK), &[&[flag], args].concat());
            assert_eq!(by_flag, by_name, "{flag} {args:?}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
