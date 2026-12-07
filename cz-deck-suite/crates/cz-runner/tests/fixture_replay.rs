//! CZ_FIXTURE_DIR replay: nothing is executed.
use std::time::Duration;

use cz_runner::job::collect_blocking;
use cz_runner::{spawn, Event, Spec};

fn fixtures() -> std::path::PathBuf {
    let d = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    std::env::set_var("CZ_FIXTURE_DIR", &d);
    d
}

#[test]
fn replays_fixture_instead_of_running() {
    let dir = fixtures();
    let want = std::fs::read_to_string(dir.join("runner/echo.txt")).unwrap();
    // The program does not exist: proof that nothing is executed.
    let c = collect_blocking(Spec::new("/nonexistent/tool").fixture("runner/echo.txt"), Duration::from_secs(5)).unwrap();
    assert_eq!(c.code, Some(0));
    assert_eq!(c.stdout, want);
}

#[test]
fn spec_without_fixture_refuses_in_fixture_mode() {
    fixtures();
    let c = collect_blocking(Spec::new("sh").args(["-c", "echo leak"]), Duration::from_secs(5)).unwrap();
    assert_eq!(c.code, Some(127));
    assert!(c.stdout.is_empty());
}

#[test]
fn paced_replay_streams_and_can_be_cancelled() {
    fixtures();
    let (tx, rx) = std::sync::mpsc::channel();
    let job = spawn(
        Spec::new("x").fixture("runner/echo.txt").pace(Duration::from_millis(200)),
        move |ev| {
            let _ = tx.send(ev);
        },
    );
    assert!(matches!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Event::Started { .. }));
    assert!(matches!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Event::Line(_)));
    job.kill();
    let mut lines = 0;
    loop {
        match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
            Event::Line(_) => lines += 1,
            Event::Exit(code) => {
                assert_eq!(code, None);
                break;
            }
            _ => {}
        }
    }
    assert!(lines <= 1);
}
