//! `shutdown()` is process-global, so it gets its own test binary.
use std::time::{Duration, Instant};

use cz_runner::{register_temp, running_pgids, shutdown, spawn, Event, Spec};

#[test]
fn shutdown_reaps_everything_within_300ms_and_removes_temps() {
    std::env::remove_var("CZ_FIXTURE_DIR");
    std::env::set_var("CZ_RUNNER_SCOPE", "0");

    let tmp = std::env::temp_dir().join(format!("cz-runner-shutdown-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let sock = tmp.join("cz-test.sock");
    std::fs::write(&sock, b"x").unwrap();
    register_temp(&tmp);

    let (tx, rx) = std::sync::mpsc::channel();
    let mut jobs = Vec::new();
    for script in [
        "echo ready; exec sleep 30",
        "trap '' TERM; echo ready; sleep 30",           // ignores SIGTERM -> SIGKILL path
        "sleep 30 & sleep 30 & echo ready; wait",       // grandchildren
    ] {
        let tx = tx.clone();
        jobs.push(spawn(Spec::new("sh").args(["-c", script]), move |ev| {
            let _ = tx.send(ev);
        }));
    }
    let mut ready = 0;
    while ready < 3 {
        if let Event::Line(l) = rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            if l == "ready" {
                ready += 1;
            }
        }
    }
    let pgids = running_pgids();
    assert_eq!(pgids.len(), 3);

    let t = Instant::now();
    shutdown();
    let took = t.elapsed();
    assert!(took <= Duration::from_millis(320), "shutdown took {took:?}"); // not-a-panel-dimension
    for g in pgids {
        assert!(unsafe { libc::kill(-g, 0) } != 0, "group {g} survived shutdown");
    }
    assert!(!tmp.exists(), "temp dir not removed");
    std::thread::sleep(Duration::from_millis(50));
    assert!(running_pgids().is_empty());
    drop(jobs);
}
