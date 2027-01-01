//! A check of the Cap can take long, or not end at all. The keys must not wait for it.

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cz_kit::keys::DeckKey;
use cz_kit::shot;
use slint::ComponentHandle;

/// Far more than a key needs, far less than a check that waited for.
const KEY_LIMIT: Duration = Duration::from_millis(400);
const RAIL: &str = "sys/class/leds/ext_5v_out/brightness";

/// A board without a Cap, on which every read of the 5 V rail blocks until [`StuckRail::free`].
struct StuckRail {
    dir: PathBuf,
    freed: Arc<AtomicBool>,
}

fn free(dir: &Path) {
    // The next reads find a plain file. The one that blocks now gets its answer from here.
    fs::write(dir.join("rail"), "0").unwrap();
    fs::rename(dir.join("rail"), dir.join(RAIL)).unwrap();
    let pipe = fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc_nonblock())
        .open(dir.join("pipe"));
    if let Ok(mut pipe) = pipe {
        let _ = pipe.write_all(b"0");
    }
}

/// `O_NONBLOCK`: without a reader the open fails and does not wait for one.
const fn libc_nonblock() -> i32 {
    0o4000
}

impl StuckRail {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cz-stuck-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for led in [
            "ext_5v_out",
            "ext_usb_gpio_fun",
            "grove_5v_out",
            "grove_fun",
        ] {
            let led = dir.join("sys/class/leds").join(led);
            fs::create_dir_all(&led).unwrap();
            fs::write(led.join("brightness"), "0").unwrap();
        }
        let pipe = dir.join("pipe");
        assert!(Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success());
        fs::remove_file(dir.join(RAIL)).unwrap();
        fs::hard_link(&pipe, dir.join(RAIL)).unwrap();

        // The real check, and not the recorded one of the other tests.
        for k in [
            "CZ_FIXTURE_DIR",
            "CZ_MOCK_HW",
            "CZ_MOCK_CAP",
            "CZ_MOCK_PREFLIGHT",
        ] {
            std::env::remove_var(k);
        }
        std::env::set_var("CZ_CAP_SYSFS_ROOT", &dir);
        std::env::set_var("CZ_CAP_LOCK", dir.join("cz-cap.lock"));
        std::env::set_var("CZ_CAP_BOOT_CFG", dir.join("config.txt"));
        std::env::set_var("CZ_CAP_SUDO", "/bin/true");
        // Nothing listens on port 9 of this host.
        std::env::set_var("CZ_GPSD_ADDR", "127.0.0.1:9");
        std::env::set_var("CZ_HUB_PATH", dir.join("cz-targets.json"));
        std::env::set_var("CZ_CAPTURES_DIR", dir.join("captures"));
        std::env::set_var("CZ_LOOT_TMPFS_DIR", dir.join("tmpfs"));
        std::env::set_var("CZ_MOCK_VAULT", "locked");
        std::env::set_var("CZ_STEALTH", "off");

        // An app that waits must fail the test, not hang it.
        let freed = Arc::new(AtomicBool::new(false));
        let (late, at) = (Arc::clone(&freed), dir.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(5));
            if !late.swap(true, Ordering::SeqCst) {
                free(&at);
            }
        });
        Self { dir, freed }
    }

    fn is_stuck(&self) -> bool {
        !self.freed.load(Ordering::SeqCst)
    }

    fn free(&self) {
        if !self.freed.swap(true, Ordering::SeqCst) {
            free(&self.dir);
        }
    }
}

impl Drop for StuckRail {
    fn drop(&mut self) {
        self.free();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn press(name: &str, window: &slint::Window, key: DeckKey) {
    let start = Instant::now();
    shot::press(window, key);
    shot::pump();
    let took = start.elapsed();
    assert!(took < KEY_LIMIT, "{name}: {key:?} took {took:?}");
}

/// Opens an app, presses `keys` while the check is stuck, and closes it with `[4]`.
macro_rules! mash {
    ($name:literal, $app:path, $keys:expr) => {{
        let _shot = shot::install();
        let rail = StuckRail::new($name);
        let app = <$app>::new().unwrap();
        app.ui.show().unwrap();
        shot::pump_for(Duration::from_millis(100));
        for key in $keys {
            press($name, app.ui.window(), key);
        }
        for _ in 0..4 {
            if !shot::quit_requested() {
                press($name, app.ui.window(), DeckKey::Soft(0));
            }
        }
        assert!(
            shot::quit_requested(),
            "{}: [4] did not close the app",
            $name
        );
        assert!(rail.is_stuck(), "{}: the check ended too early", $name);
        rail.free();
        let start = Instant::now();
        drop(app);
        let took = start.elapsed();
        assert!(
            took < Duration::from_secs(2),
            "{}: the end took {took:?}",
            $name
        );
        // The Cap is free again for the next app. The check of Mesh ends on its own, a moment later.
        while cz_cap::lock_status().locked {
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "{}: the lock stayed",
                $name
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }};
}

fn retry() -> impl Iterator<Item = DeckKey> {
    std::iter::repeat_n(DeckKey::Soft(4), 10)
}

#[test]
fn subghz_keys_do_not_wait() {
    mash!("subghz", cz_subghz::App, retry());
}

#[test]
fn loramon_keys_do_not_wait() {
    mash!("loramon", cz_loramon::App, retry());
}

#[test]
fn timesync_keys_do_not_wait() {
    mash!("timesync", cz_timesync_ui::App, retry());
}

#[test]
fn mesh_keys_do_not_wait() {
    mash!("mesh", cz_mesh::App, retry());
}

/// NFC looks at the Cap only for a read: start one, leave it, start the next.
#[test]
fn nfc_keys_do_not_wait() {
    let keys = (0..5).flat_map(|_| [DeckKey::Soft(4), DeckKey::Back]);
    mash!("nfc", cz_nfc::App, keys);
}
