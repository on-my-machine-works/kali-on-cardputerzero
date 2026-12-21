use std::fs::{self, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

struct FakeHw {
    dir: PathBuf,
    ext5v: PathBuf,
    lock: PathBuf,
}

impl FakeHw {
    fn new(name: &str, initial_5v: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cz-cap-sig-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let leds = dir.join("sys/class/leds");
        fs::create_dir_all(leds.join("ext_5v_out")).unwrap();
        fs::create_dir_all(leds.join("ext_usb_gpio_fun")).unwrap();
        let ext5v = leds.join("ext_5v_out/brightness");
        fs::write(&ext5v, initial_5v).unwrap();
        fs::write(leds.join("ext_usb_gpio_fun/brightness"), "0").unwrap();
        let lock = dir.join("cz-cap.lock");
        Self { dir, ext5v, lock }
    }

    fn read_5v(&self) -> String {
        fs::read_to_string(&self.ext5v).unwrap().trim().to_string()
    }

    fn is_locked(&self) -> bool {
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&self.lock) else {
            return false;
        };
        // SAFETY: `flock` on a valid open fd.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            unsafe {
                libc::flock(file.as_raw_fd(), libc::LOCK_UN);
            }
            false
        } else {
            true
        }
    }

    fn wait_held(&self, timeout: Duration) {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.is_locked() && self.read_5v() == "1" {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "timed out waiting for lock & ext_5v=1 (locked={}, 5v={})",
            self.is_locked(),
            self.read_5v()
        );
    }

    fn spawn(&self, hold_ms: u64) -> std::process::Child {
        Command::new(env!("CARGO_BIN_EXE_cz-cap"))
            .args([
                "probe",
                "--mock=lora1262",
                "--hold-ms",
                &hold_ms.to_string(),
            ])
            .env("CZ_CAP_SYSFS_ROOT", &self.dir)
            .env("CZ_CAP_LOCK", &self.lock)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }
}

impl Drop for FakeHw {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn check_signal_teardown(name: &str, sig: libc::c_int) {
    let hw = FakeHw::new(name, "0");
    let mut child = hw.spawn(10_000);
    hw.wait_held(Duration::from_secs(3));

    // Concurrent caller must fail because the lock is held.
    let second = Command::new(env!("CARGO_BIN_EXE_cz-cap"))
        .args(["probe", "--mock=lora1262"])
        .env("CZ_CAP_SYSFS_ROOT", &hw.dir)
        .env("CZ_CAP_LOCK", &hw.lock)
        .output()
        .unwrap();
    assert!(!second.status.success());
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(stderr.contains("lock busy"), "unexpected stderr: {stderr}");

    // SAFETY: sending signal to our own spawned child process.
    unsafe {
        libc::kill(child.id() as libc::pid_t, sig);
    }
    let _ = child.wait().unwrap();
    assert_eq!(
        hw.read_5v(),
        "0",
        "ext_5v_out must be restored after signal"
    );
    assert!(!hw.is_locked(), "cz-cap.lock must be released after signal");
    assert!(
        Path::new(&hw.lock).exists(),
        "lock inode stays intact for flock"
    );
}

#[test]
fn sigint_restores_rail_and_releases_lock() {
    check_signal_teardown("sigint", libc::SIGINT);
}

#[test]
fn sigterm_restores_rail_and_releases_lock() {
    check_signal_teardown("sigterm", libc::SIGTERM);
}

#[test]
fn preserves_preexisting_ext_5v_on() {
    let hw = FakeHw::new("preserve", "1");
    let mut child = hw.spawn(50);
    let status = child.wait().unwrap();
    assert!(status.success());
    assert_eq!(hw.read_5v(), "1");
    assert!(!hw.is_locked());
}
