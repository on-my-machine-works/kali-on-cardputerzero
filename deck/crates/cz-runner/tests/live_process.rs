//! Real subprocesses (fixture mode forced off for this test binary).
use std::time::{Duration, Instant};

use cz_runner::job::collect_blocking;
use cz_runner::{spawn, Event, Spec};

fn live() {
    std::env::remove_var("CZ_FIXTURE_DIR");
    std::env::set_var("CZ_RUNNER_SCOPE", "0");
}

fn group_alive(pgid: i32) -> bool {
    unsafe { libc::kill(-pgid, 0) == 0 }
}

#[test]
fn collects_stdout_stderr_and_exit_code() {
    live();
    let c = collect_blocking(
        Spec::new("sh").args(["-c", "echo hi; echo there; echo err >&2; exit 3"]),
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(c.stdout, "hi\nthere\n");
    assert_eq!(c.stderr, "err\n");
    assert_eq!(c.code, Some(3));
}

#[test]
fn missing_binary_reports_failure() {
    live();
    let c = collect_blocking(Spec::new("/nonexistent/cz-tool"), Duration::from_secs(5)).unwrap();
    assert_eq!(c.code, None);
    assert!(c.stderr.contains("cz-tool"));
}

#[test]
fn kill_reaps_whole_group_within_budget() {
    live();
    let (tx, rx) = std::sync::mpsc::channel();
    // A tool that forks helpers (like tshark -> dumpcap) and ignores SIGTERM in one of them.
    let job = spawn(
        Spec::new("sh").args([
            "-c",
            "sleep 30 & (trap '' TERM; sleep 30) & echo ready; wait",
        ]),
        move |ev| {
            let _ = tx.send(ev);
        },
    );
    loop {
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Event::Line(l) if l == "ready" => break,
            _ => {}
        }
    }
    let pgid = job.pgid().expect("pgid");
    assert!(group_alive(pgid));
    let t = Instant::now();
    job.kill();
    let took = t.elapsed();
    assert!(took <= Duration::from_millis(350), "kill took {took:?}");
    assert!(!group_alive(pgid), "process group {pgid} survived");
    // Exit event arrives.
    let mut exited = false;
    while let Ok(ev) = rx.recv_timeout(Duration::from_secs(2)) {
        if let Event::Exit(_) = ev {
            exited = true;
            break;
        }
    }
    assert!(exited);
    assert!(!job.is_running());
}

#[test]
fn dropping_a_job_kills_it() {
    live();
    let (tx, rx) = std::sync::mpsc::channel();
    let job = spawn(
        Spec::new("sh").args(["-c", "echo up; exec sleep 30"]),
        move |ev| {
            let _ = tx.send(ev);
        },
    );
    while !matches!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        Event::Line(_)
    ) {}
    let pgid = job.pgid().unwrap();
    drop(job);
    assert!(!group_alive(pgid));
}

/// `[Right]` pressed again and again while a receiver runs.
#[test]
fn ending_a_job_does_not_wait_and_the_next_one_starts_after_it() {
    live();
    let (tx, rx) = std::sync::mpsc::channel();
    let gone = std::env::temp_dir().join(format!("cz-runner-gone-{}", std::process::id()));
    let gone = gone.to_str().unwrap().to_string();
    // It needs 200 ms to stop, like a receiver that lets go of its USB device.
    let slow = "trap 'sleep 0.2; : > \"$1\"; exit' TERM; echo up; while :; do sleep 0.01; done";
    let first = tx.clone();
    let mut job = spawn(Spec::new("sh").args(["-c", slow, "sh", &gone]), move |ev| {
        let _ = first.send(ev);
    });
    while !matches!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        Event::Line(_)
    ) {}

    let start = Instant::now();
    for n in 0..10 {
        let tx = tx.clone();
        let script = format!("[ -e \"$1\" ] && echo job {n}; exec sleep 30");
        let spec = Spec::new("sh").args(["-c", &script, "sh", &gone]);
        job = spawn(spec.after(Some(job.end())), move |ev| {
            let _ = tx.send(ev);
        });
    }
    let took = start.elapsed();
    assert!(
        took < Duration::from_millis(150),
        "ten restarts took {took:?}"
    );

    // The job says its number only when the first one is gone.
    let said = |ev| matches!(ev, Event::Line(l) if l == "job 9");
    while !said(
        rx.recv_timeout(Duration::from_secs(5))
            .expect("job 9 came too early"),
    ) {}
    drop(job);
    let _ = std::fs::remove_file(gone);
}

#[test]
fn started_event_reports_unscoped_fallback() {
    live();
    let (tx, rx) = std::sync::mpsc::channel();
    let _job = spawn(Spec::new("true"), move |ev| {
        let _ = tx.send(ev);
    });
    match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
        Event::Started { scoped, pid } => {
            assert!(!scoped);
            assert!(pid.is_some());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn scope_argv_matches_brief() {
    let s = Spec::new("nmap").args(["-sn", "10.0.20.0/24"]);
    assert_eq!(
        s.argv(true),
        [
            "systemd-run",
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "-p",
            "MemoryMax=96M",
            "-p",
            "CPUQuota=80%",
            "--",
            "nmap",
            "-sn",
            "10.0.20.0/24"
        ]
    );
    assert_eq!(s.argv(false), ["nmap", "-sn", "10.0.20.0/24"]);
    assert_eq!(
        Spec::new("tshark").args(["-f", "not port 22"]).display(),
        "tshark -f 'not port 22'"
    );
}
