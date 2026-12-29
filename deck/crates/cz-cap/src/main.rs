use std::cell::Cell;
use std::env;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use cz_cap::emulate::{memory_text, Card, Mode, Stats};
use cz_cap::nfc_fmt::{
    convert_nfc_bytes, parse_tag_bytes, read_bounded_nofollow, write_private_output, NfcFormat,
};
use cz_cap::pn532::{
    default_pty_path, BridgeEvent, BridgeTelemetry, MockNfcBackend, MockTargetChannel, Pn532Engine,
    Pn532Pty, SignalPipe, DEFAULT_PTY_PATH,
};
use cz_cap::st25::{open_st25_session, NfcBackend};
use cz_cap::{
    check_bus, check_lcd, collect_setup_check, collect_status, exit_code_for_io, exit_code_for_msg,
    lock_status, lora_power_on, mock_from_env, parse_mock_value, passive_enabled, power_off_header,
    read_rails, reset_lcd_panel, run_probe, setup_meshtastic_root, CapKind, LcdState, LockStatus,
    MockCap, ProbeOptions, ProbeReport,
};
use serde::Serialize;

#[derive(Serialize)]
struct ProbeOkJson {
    ok: bool,
    #[serde(flatten)]
    report: ProbeReport,
}

#[derive(Serialize)]
struct ProbeErrJson {
    ok: bool,
    error: String,
    lock: LockStatus,
}

#[derive(Serialize)]
struct ReleaseJson {
    ok: bool,
    released: bool,
    ext_5v_out: Option<bool>,
    lock: LockStatus,
    message: String,
}

#[derive(Serialize)]
struct CheckLcdJson {
    ok: bool,
    state: &'static str,
}

#[derive(Serialize)]
struct ResetLcdJson {
    ok: bool,
    ext_5v_out: Option<bool>,
    message: String,
}

fn usage() {
    eprintln!(
        "Usage:
  cz-cap status        [--json] [--mock[=lora1262|lora868|cc1101-nfc|none]]
  cz-cap probe         [--json] [--mock[=lora1262|lora868|cc1101-nfc|none]] [--hold-ms N] [--verify-lna]
  cz-cap setup         --check [--json]
  cz-cap setup         meshtastic
  cz-cap lora-power-on [--json]
  cz-cap release       [--json]
  cz-cap check-lcd     [--json]
  cz-cap reset-lcd     [--json]
  cz-cap nfc-bridge    [--idle-timeout N] [--pty PATH] [--mock]
  cz-cap nfc-exec      [--pty PATH] [--mock] [--] <cmd> [args...]
  cz-cap nfc-emulate-trace <file.nfc> [--seconds N]
  cz-cap nfc-convert   <input> -o <output> [--from nfc|mfd|ndef] [--to nfc|mfd|ndef]
  cz-cap gpspipe       [-w | -r | -R] [-n count] [-x sec] [-o file] [server[:port[:device]]]"
    );
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum NfcMockProfile {
    Ntag,
    Classic1K,
    Tag4Reader,
}

fn parse_nfc_mock_profile(val: &str) -> Option<NfcMockProfile> {
    match val.trim().to_ascii_lowercase().as_str() {
        "ntag" | "ntag215" => Some(NfcMockProfile::Ntag),
        "classic" | "classic1k" => Some(NfcMockProfile::Classic1K),
        "tag4-reader" | "tag4" => Some(NfcMockProfile::Tag4Reader),
        _ => None,
    }
}

fn validate_mock_pty_path(sub: &str, explicit_pty: Option<&Path>) -> Result<PathBuf, i32> {
    // SAFETY: `geteuid` and `getuid` take no arguments and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if euid == 0 || unsafe { libc::getuid() } == 0 {
        eprintln!("cz-cap {sub}: --mock does not access hardware and refuses to run as root");
        return Err(2);
    }
    let Some(raw_pty) = explicit_pty.filter(|p| !p.as_os_str().is_empty()) else {
        eprintln!("cz-cap {sub}: --mock requires an explicit --pty <path> outside /run/cz-nfc");
        return Err(2);
    };
    let Some(file_name) = raw_pty.file_name() else {
        eprintln!("cz-cap {sub}: invalid --pty path '{}'", raw_pty.display());
        return Err(2);
    };
    let raw_parent = match raw_pty.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let canon_parent = match fs::canonicalize(raw_parent) {
        Ok(p) => p,
        Err(e) => {
            eprintln!(
                "cz-cap {sub}: --mock --pty parent '{}' must already exist: {e}",
                raw_parent.display()
            );
            return Err(2);
        }
    };
    if canon_parent.starts_with("/run/cz-nfc") {
        eprintln!(
            "cz-cap {sub}: --mock refuses production directory {}",
            canon_parent.display()
        );
        return Err(2);
    }
    let pmeta = match fs::metadata(&canon_parent) {
        Ok(m) => m,
        Err(e) => {
            eprintln!(
                "cz-cap {sub}: cannot stat '{}': {e}",
                canon_parent.display()
            );
            return Err(2);
        }
    };
    let sticky_world_tmp = (pmeta.mode() & 0o1777) == 0o1777;
    if !pmeta.is_dir() || (pmeta.uid() != euid && !sticky_world_tmp) {
        eprintln!(
            "cz-cap {sub}: --mock --pty directory '{}' must be owned by current user",
            canon_parent.display()
        );
        return Err(2);
    }
    let target = canon_parent.join(file_name);
    match fs::symlink_metadata(&target) {
        Ok(tmeta) => {
            if !tmeta.file_type().is_symlink() || tmeta.uid() != euid {
                eprintln!(
                    "cz-cap {sub}: --mock refuses existing non-symlink or foreign path '{}'",
                    target.display()
                );
                return Err(2);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            eprintln!("cz-cap {sub}: cannot inspect '{}': {e}", target.display());
            return Err(2);
        }
    }
    Ok(target)
}

fn build_mock_backend(profile: NfcMockProfile) -> (MockNfcBackend, Option<MockTargetChannel>) {
    match profile {
        NfcMockProfile::Ntag => (MockNfcBackend::default(), None),
        NfcMockProfile::Classic1K => (MockNfcBackend::classic_1k(), None),
        NfcMockProfile::Tag4Reader => {
            let chan = MockTargetChannel::new(true);
            let backend = MockNfcBackend {
                target: chan.clone(),
                ..Default::default()
            };
            (backend, Some(chan))
        }
    }
}

fn flush_bridge_events(telem: &BridgeTelemetry) {
    let mut events = [None; 16];
    let n = telem.drain_events(&mut events);
    for ev in events.into_iter().take(n).flatten() {
        match ev {
            BridgeEvent::ClientConnected => {
                eprintln!("cz-cap nfc-bridge: client connected");
            }
            BridgeEvent::TargetActive { target, emulating } => {
                let verb = if emulating { "emulating" } else { "target" };
                if let Some(meta) = target.atqa_sak_summary() {
                    eprintln!("cz-cap nfc-bridge: {verb} {} ({meta})", target.summary());
                } else {
                    eprintln!("cz-cap nfc-bridge: {verb} {}", target.summary());
                }
            }
            BridgeEvent::TargetReleased => {
                eprintln!("cz-cap nfc-bridge: target released");
            }
            BridgeEvent::Notice(notice) => {
                eprintln!("cz-cap nfc-bridge: notice: {}", notice.message());
            }
            BridgeEvent::ClientDisconnected {
                host_rx,
                host_tx,
                rf_frames,
            } => {
                eprintln!(
                    "cz-cap nfc-bridge: client disconnected (rx={host_rx} tx={host_tx} rf={rf_frames})"
                );
            }
        }
    }
}

fn run_nfc_bridge(raw_args: &[String]) -> i32 {
    let mut idle_secs: u64 = 300;
    let mut explicit_pty: Option<PathBuf> = None;
    let mut mock: Option<NfcMockProfile> = None;
    let mut it = raw_args.iter();
    while let Some(arg) = it.next() {
        if arg == "-h" || arg == "--help" {
            eprintln!("Usage: cz-cap nfc-bridge [--idle-timeout SECS] [--pty PATH] [--mock]");
            return 0;
        } else if arg == "--mock" {
            mock = Some(NfcMockProfile::Ntag);
        } else if let Some(val) = arg.strip_prefix("--mock=") {
            let Some(p) = parse_nfc_mock_profile(val) else {
                eprintln!(
                    "cz-cap nfc-bridge: unknown mock profile '{val}' (expected ntag, classic, or tag4-reader)"
                );
                return 2;
            };
            mock = Some(p);
        } else if arg == "--idle-timeout" {
            let Some(val) = it.next() else {
                eprintln!("cz-cap nfc-bridge: --idle-timeout requires seconds");
                return 2;
            };
            let Ok(v) = val.parse::<u64>() else {
                eprintln!("cz-cap nfc-bridge: invalid --idle-timeout '{val}'");
                return 2;
            };
            idle_secs = v;
        } else if let Some(val) = arg.strip_prefix("--idle-timeout=") {
            let Ok(v) = val.parse::<u64>() else {
                eprintln!("cz-cap nfc-bridge: invalid --idle-timeout '{val}'");
                return 2;
            };
            idle_secs = v;
        } else if arg == "--pty" {
            let Some(val) = it.next() else {
                eprintln!("cz-cap nfc-bridge: --pty requires a path");
                return 2;
            };
            explicit_pty = Some(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--pty=") {
            explicit_pty = Some(PathBuf::from(val));
        } else {
            eprintln!("cz-cap nfc-bridge: unknown argument '{arg}'");
            return 2;
        }
    }

    let pty_path = if mock.is_some() {
        match validate_mock_pty_path("nfc-bridge", explicit_pty.as_deref()) {
            Ok(p) => p,
            Err(code) => return code,
        }
    } else {
        explicit_pty.unwrap_or_else(default_pty_path)
    };

    if mock.is_none() && passive_enabled() {
        eprintln!("cz-cap nfc-bridge: TX blocked: Passive is on");
        return 1;
    }

    let sig_pipe = match SignalPipe::install() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cz-cap nfc-bridge: signal setup failed: {e}");
            return 1;
        }
    };
    let idle_opt = (idle_secs > 0).then(|| Duration::from_secs(idle_secs));
    let stop = AtomicBool::new(false);
    let telem = BridgeTelemetry::new_with_events(&pty_path);

    if let Some(profile) = mock {
        let mut pty = match Pn532Pty::bind(&pty_path) {
            Ok(p) => p,
            Err(e) => {
                eprintln!(
                    "cz-cap nfc-bridge: failed to bind {}: {e}",
                    pty_path.display()
                );
                return 1;
            }
        };
        eprintln!(
            "cz-cap: PN532 mock bridge ready at {} (Ctrl-C to stop)",
            pty.link_path().display()
        );
        let (backend, reader_chan) = build_mock_backend(profile);
        let mut engine = Pn532Engine::new(backend);
        let watch_done = AtomicBool::new(false);
        let res = thread::scope(|s| {
            let telem_ref = &telem;
            let done_ref = &watch_done;
            s.spawn(move || {
                while !done_ref.load(Ordering::Acquire) {
                    flush_bridge_events(telem_ref);
                    thread::sleep(Duration::from_millis(50));
                }
            });
            if let Some(chan) = reader_chan {
                let stop_ref = &stop;
                s.spawn(move || {
                    let _ = chan.drive_forum_tag4_reader(stop_ref);
                });
            }
            let out = pty.serve_loop(
                &mut engine,
                &telem,
                &stop,
                Some(sig_pipe.read_fd()),
                idle_opt,
            );
            watch_done.store(true, Ordering::Release);
            out
        });
        flush_bridge_events(&telem);
        stop.store(true, Ordering::Release);
        drop(pty);
        if let Err(e) = res {
            eprintln!("cz-cap nfc-bridge: {e}");
            return 1;
        }
        return 0;
    }

    let (mut session, st25) = match open_st25_session("cz-cap") {
        Ok(pair) => pair,
        Err(e) => {
            let code = exit_code_for_msg(&e);
            eprintln!("cz-cap nfc-bridge: {e}");
            return code;
        }
    };
    let mut engine = Pn532Engine::new(st25);
    let mut pty = match Pn532Pty::bind(&pty_path) {
        Ok(p) => p,
        Err(e) => {
            drop(engine);
            session.restore();
            eprintln!(
                "cz-cap nfc-bridge: failed to bind {}: {e}",
                pty_path.display()
            );
            return 1;
        }
    };
    eprintln!(
        "cz-cap: PN532 bridge ready at {} (Ctrl-C to stop)",
        pty.link_path().display()
    );
    let watch_done = AtomicBool::new(false);
    let res = thread::scope(|s| {
        let telem_ref = &telem;
        let done_ref = &watch_done;
        s.spawn(move || {
            while !done_ref.load(Ordering::Acquire) {
                flush_bridge_events(telem_ref);
                thread::sleep(Duration::from_millis(50));
            }
        });
        let out = pty.serve_loop(
            &mut engine,
            &telem,
            &stop,
            Some(sig_pipe.read_fd()),
            idle_opt,
        );
        watch_done.store(true, Ordering::Release);
        out
    });
    flush_bridge_events(&telem);
    drop(pty);
    drop(engine);
    session.restore();
    if let Err(e) = res {
        eprintln!("cz-cap nfc-bridge: {e}");
        return 1;
    }
    0
}

const TRACE_USAGE: &str = "Usage: cz-cap nfc-emulate-trace <file.nfc> [--seconds N]";

/// Plays a saved tag like the NFC app does, and then prints what the reader asked and how fast
/// each answer was.
fn run_nfc_emulate_trace(args: &[String]) -> i32 {
    let mut seconds = 20;
    let mut file = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let value = match arg.strip_prefix("--seconds=") {
            Some(value) => value,
            None if arg == "--seconds" => it.next().map_or("", String::as_str),
            None if arg == "-h" || arg == "--help" => {
                eprintln!("{TRACE_USAGE}");
                return 0;
            }
            None if file.is_none() && !arg.starts_with('-') => {
                file = Some(PathBuf::from(arg));
                continue;
            }
            None => {
                eprintln!("cz-cap nfc-emulate-trace: unknown argument '{arg}'");
                return 2;
            }
        };
        match value.parse::<u64>() {
            Ok(n) if (1..=600).contains(&n) => seconds = n,
            _ => {
                eprintln!("cz-cap nfc-emulate-trace: --seconds needs a number from 1 to 600");
                return 2;
            }
        }
    }
    let Some(file) = file else {
        eprintln!("{TRACE_USAGE}");
        return 2;
    };
    match emulate_trace(&file, Duration::from_secs(seconds)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("cz-cap nfc-emulate-trace: {e}");
            exit_code_for_msg(&e)
        }
    }
}

fn emulate_trace(file: &Path, time: Duration) -> Result<(), String> {
    let name = file.display();
    let raw = read_bounded_nofollow(file).map_err(|e| format!("{name}: {e}"))?;
    let (tag, _) = parse_tag_bytes(&raw, NfcFormat::from_path(file))
        .map_err(|e| format!("{name}: {e}"))?;
    let card = Card::new(&tag).ok_or_else(|| format!("{name}: the chip cannot emulate this tag"))?;
    if passive_enabled() {
        return Err("TX blocked: Passive is on".into());
    }
    let signals = SignalPipe::install().map_err(|e| format!("signal setup failed: {e}"))?;
    let (mut session, mut st25) = open_st25_session("cz-cap")?;
    println!("{} {}: {}", tag.card_type, tag.uid_hex(), Mode::text(&tag));
    if let Some(pages) = memory_text(&tag) {
        println!("Data: {pages}");
    }
    println!("Hold the reader against the Cap. Ends after {} s, or with Ctrl+C.", time.as_secs());
    if let Err(e) = st25.check_fifo() {
        drop(st25);
        session.restore();
        return Err(e);
    }
    st25.start_trace();
    let end = Instant::now() + time;
    let stats = Cell::new(Stats::default());
    let started = card.run(
        &mut st25,
        || signals.caught().is_none() && Instant::now() < end,
        |s| stats.set(s),
    );
    let trace = st25.take_trace();
    drop(st25);
    session.restore();
    if !started {
        return Err("the chip did not start".into());
    }
    if let Some(trace) = trace {
        println!("{trace}");
    }
    let Stats { taps, reads, writes, .. } = stats.get();
    println!("{taps} taps, {reads} reads, {writes} writes.");
    Ok(())
}

fn run_exec_with_backend<B: NfcBackend>(
    pty: &mut Pn532Pty,
    engine: &mut Pn532Engine<B>,
    sig_pipe: &SignalPipe,
    pty_path: &Path,
    cmd_args: &[String],
) -> Result<i32, (i32, String)> {
    let mut cmd = Command::new(&cmd_args[0]);
    cmd.args(&cmd_args[1..]);
    let devices_conf = Path::new("/etc/nfc/devices.d/cardputerzero-cap.conf").exists();
    if (pty_path != Path::new(DEFAULT_PTY_PATH) || !devices_conf)
        && env::var_os("LIBNFC_DEFAULT_DEVICE").is_none()
    {
        cmd.env(
            "LIBNFC_DEFAULT_DEVICE",
            format!("pn532_uart:{}:115200", pty_path.display()),
        );
    }

    let mut child = cmd.spawn().map_err(|e| {
        let code = if e.kind() == std::io::ErrorKind::NotFound {
            127
        } else {
            126
        };
        (code, format!("{}: {e}", cmd_args[0]))
    })?;
    let child_pid = child.id() as libc::pid_t;
    let stop = AtomicBool::new(false);
    let child_exit = AtomicI32::new(1);
    let telem = BridgeTelemetry::new(pty_path);

    let served = thread::scope(|s| {
        let waiter = s.spawn(|| {
            let code = match child.wait() {
                Ok(st) => st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(1)),
                Err(_) => 1,
            };
            child_exit.store(code, Ordering::Release);
            stop.store(true, Ordering::Release);
            sig_pipe.wake();
        });

        let served = pty.serve_loop(engine, &telem, &stop, Some(sig_pipe.read_fd()), None);

        if !stop.load(Ordering::Acquire) {
            // Without the bridge the command can wait for an answer for ever.
            let broken = served.is_err().then_some(libc::SIGTERM);
            if let Some(sig) = sig_pipe.caught().or(broken) {
                // SAFETY: `kill` takes both by value.
                unsafe {
                    let _ = libc::kill(child_pid, sig);
                }
                let t0 = Instant::now();
                while !stop.load(Ordering::Acquire) && t0.elapsed() < Duration::from_millis(500) {
                    thread::sleep(Duration::from_millis(10));
                }
                if !stop.load(Ordering::Acquire) {
                    // The rail cannot go off while the command still talks to the card.
                    // SAFETY: as above.
                    unsafe {
                        let _ = libc::kill(child_pid, libc::SIGKILL);
                    }
                }
            }
        }
        let _ = waiter.join();
        served
    });

    pty.scrub_cclaimed();
    if let Some(sig) = sig_pipe.caught() {
        Ok(128 + sig)
    } else if let Err(e) = served {
        Err((1, e.to_string()))
    } else {
        Ok(child_exit.load(Ordering::Acquire))
    }
}

fn run_nfc_exec(raw_args: &[String]) -> i32 {
    let mut explicit_pty: Option<PathBuf> = None;
    let mut mock: Option<NfcMockProfile> = None;
    let mut cmd_args = Vec::<String>::new();
    let mut idx = 0usize;
    while idx < raw_args.len() {
        let arg = &raw_args[idx];
        if arg == "--" {
            cmd_args.extend_from_slice(&raw_args[idx + 1..]);
            break;
        } else if !arg.starts_with('-') {
            cmd_args.extend_from_slice(&raw_args[idx..]);
            break;
        } else if arg == "-h" || arg == "--help" {
            eprintln!("Usage: cz-cap nfc-exec [--pty PATH] [--mock] [--] <cmd> [args...]");
            return 0;
        } else if arg == "--mock" {
            mock = Some(NfcMockProfile::Ntag);
            idx += 1;
        } else if let Some(val) = arg.strip_prefix("--mock=") {
            let Some(p) = parse_nfc_mock_profile(val) else {
                eprintln!(
                    "cz-cap nfc-exec: unknown mock profile '{val}' (expected ntag, classic, or tag4-reader)"
                );
                return 2;
            };
            mock = Some(p);
            idx += 1;
        } else if arg == "--pty" {
            let Some(val) = raw_args.get(idx + 1) else {
                eprintln!("cz-cap nfc-exec: --pty requires a path");
                return 2;
            };
            explicit_pty = Some(PathBuf::from(val));
            idx += 2;
        } else if let Some(val) = arg.strip_prefix("--pty=") {
            explicit_pty = Some(PathBuf::from(val));
            idx += 1;
        } else {
            eprintln!("cz-cap nfc-exec: unknown flag '{arg}'");
            return 2;
        }
    }

    if cmd_args.is_empty() {
        eprintln!("Usage: cz-cap nfc-exec [--pty PATH] [--mock] [--] <cmd> [args...]");
        return 2;
    }
    let pty_path = if mock.is_some() {
        match validate_mock_pty_path("nfc-exec", explicit_pty.as_deref()) {
            Ok(p) => p,
            Err(code) => return code,
        }
    } else {
        explicit_pty.unwrap_or_else(default_pty_path)
    };
    if mock.is_none() && passive_enabled() {
        eprintln!("cz-cap nfc-exec: TX blocked: Passive is on");
        return 1;
    }

    let sig_pipe = match SignalPipe::install() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cz-cap nfc-exec: signal setup failed: {e}");
            return 1;
        }
    };

    if let Some(profile) = mock {
        let mut pty = match Pn532Pty::bind(&pty_path) {
            Ok(p) => p,
            Err(e) => {
                eprintln!(
                    "cz-cap nfc-exec: failed to bind {}: {e}",
                    pty_path.display()
                );
                return 1;
            }
        };
        let (backend, reader_chan) = build_mock_backend(profile);
        let mut engine = Pn532Engine::new(backend);
        let reader_stop = AtomicBool::new(false);
        let res = thread::scope(|s| {
            if let Some(chan) = reader_chan {
                let stop_ref = &reader_stop;
                s.spawn(move || {
                    let _ = chan.drive_forum_tag4_reader(stop_ref);
                });
            }
            let out = run_exec_with_backend(&mut pty, &mut engine, &sig_pipe, &pty_path, &cmd_args);
            reader_stop.store(true, Ordering::Release);
            out
        });
        drop(pty);
        return match res {
            Ok(code) => code,
            Err((code, msg)) => {
                eprintln!("cz-cap nfc-exec: {msg}");
                code
            }
        };
    }

    let (mut session, st25) = match open_st25_session("cz-cap") {
        Ok(pair) => pair,
        Err(e) => {
            let code = exit_code_for_msg(&e);
            eprintln!("cz-cap nfc-exec: {e}");
            return code;
        }
    };
    let mut engine = Pn532Engine::new(st25);
    let mut pty = match Pn532Pty::bind(&pty_path) {
        Ok(p) => p,
        Err(e) => {
            drop(engine);
            session.restore();
            eprintln!(
                "cz-cap nfc-exec: failed to bind {}: {e}",
                pty_path.display()
            );
            return 1;
        }
    };
    let res = run_exec_with_backend(&mut pty, &mut engine, &sig_pipe, &pty_path, &cmd_args);
    drop(pty);
    drop(engine);
    session.restore();
    match res {
        Ok(code) => code,
        Err((code, msg)) => {
            eprintln!("cz-cap nfc-exec: {msg}");
            code
        }
    }
}

fn run_nfc_convert(raw_args: &[String]) -> i32 {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut in_fmt: Option<NfcFormat> = None;
    let mut out_fmt: Option<NfcFormat> = None;
    let mut it = raw_args.iter();
    while let Some(arg) = it.next() {
        if arg == "-h" || arg == "--help" {
            eprintln!(
                "Usage: cz-cap nfc-convert <input> -o <output> [--from nfc|mfd|ndef] [--to nfc|mfd|ndef]"
            );
            return 0;
        } else if arg == "-o" || arg == "--output" {
            let Some(v) = it.next() else {
                eprintln!("cz-cap nfc-convert: {arg} requires a file path");
                return 2;
            };
            output = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--output=") {
            output = Some(PathBuf::from(v));
        } else if arg == "--from" {
            let Some(v) = it.next() else {
                eprintln!("cz-cap nfc-convert: --from requires nfc, mfd, or ndef");
                return 2;
            };
            let Some(f) = NfcFormat::parse(v) else {
                eprintln!("cz-cap nfc-convert: unknown format '{v}' (expected nfc, mfd, or ndef)");
                return 2;
            };
            in_fmt = Some(f);
        } else if let Some(v) = arg.strip_prefix("--from=") {
            let Some(f) = NfcFormat::parse(v) else {
                eprintln!("cz-cap nfc-convert: unknown format '{v}' (expected nfc, mfd, or ndef)");
                return 2;
            };
            in_fmt = Some(f);
        } else if arg == "--to" || arg == "--format" {
            let Some(v) = it.next() else {
                eprintln!("cz-cap nfc-convert: {arg} requires nfc, mfd, or ndef");
                return 2;
            };
            let Some(f) = NfcFormat::parse(v) else {
                eprintln!("cz-cap nfc-convert: unknown format '{v}' (expected nfc, mfd, or ndef)");
                return 2;
            };
            out_fmt = Some(f);
        } else if let Some(v) = arg.strip_prefix("--to=").or_else(|| arg.strip_prefix("--format="))
        {
            let Some(f) = NfcFormat::parse(v) else {
                eprintln!("cz-cap nfc-convert: unknown format '{v}' (expected nfc, mfd, or ndef)");
                return 2;
            };
            out_fmt = Some(f);
        } else if arg.starts_with('-') {
            eprintln!("cz-cap nfc-convert: unknown option '{arg}'");
            return 2;
        } else if input.is_none() {
            input = Some(PathBuf::from(arg));
        } else if output.is_none() {
            output = Some(PathBuf::from(arg));
        } else {
            eprintln!("cz-cap nfc-convert: unexpected extra argument '{arg}'");
            return 2;
        }
    }

    let (Some(in_path), Some(out_path)) = (input, output) else {
        eprintln!(
            "Usage: cz-cap nfc-convert <input> -o <output> [--from nfc|mfd|ndef] [--to nfc|mfd|ndef]"
        );
        return 2;
    };
    let in_hint = in_fmt.or_else(|| NfcFormat::from_path(&in_path));
    let Some(target_fmt) = out_fmt.or_else(|| NfcFormat::from_path(&out_path)) else {
        eprintln!(
            "cz-cap nfc-convert: cannot infer target format from '{}'; pass --to nfc|mfd|ndef",
            out_path.display()
        );
        return 2;
    };

    let raw = match read_bounded_nofollow(&in_path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("cz-cap nfc-convert: {}: {e}", in_path.display());
            return 1;
        }
    };
    let (converted, warn) = match convert_nfc_bytes(&raw, in_hint, target_fmt) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("cz-cap nfc-convert: {e}");
            return 1;
        }
    };
    if let Some(msg) = warn {
        eprintln!("cz-cap nfc-convert: {msg}");
    }
    if let Err(e) = write_private_output(&out_path, &converted) {
        eprintln!("cz-cap nfc-convert: {}: {e}", out_path.display());
        return 1;
    }
    println!(
        "Converted {} -> {} ({} B, .{}).",
        in_path.display(),
        out_path.display(),
        converted.len(),
        target_fmt.ext()
    );
    0
}

fn opt_label(v: Option<bool>) -> &'static str {
    match v {
        Some(true) => "on",
        Some(false) => "off",
        None => "n/a",
    }
}

fn main() {
    let mut args = env::args().skip(1);
    let Some(cmd) = args.next() else {
        usage();
        process::exit(2);
    };
    if cmd == "-h" || cmd == "--help" {
        usage();
        return;
    }
    if cmd == "gpspipe" {
        process::exit(cz_cap::gpspipe::run(&args.collect::<Vec<_>>()));
    }
    if cmd == "nfc-bridge" {
        process::exit(run_nfc_bridge(&args.collect::<Vec<_>>()));
    }
    if cmd == "nfc-emulate-trace" {
        process::exit(run_nfc_emulate_trace(&args.collect::<Vec<_>>()));
    }
    if cmd == "nfc-convert" {
        process::exit(run_nfc_convert(&args.collect::<Vec<_>>()));
    }
    if cmd == "nfc-exec" {
        process::exit(run_nfc_exec(&args.collect::<Vec<_>>()));
    }

    let mut as_json = false;
    let mut mock = mock_from_env();
    let mut hold_ms: u64 = 0;
    let mut verify_lna = false;
    let mut check_only = false;
    let mut setup_target: Option<String> = None;

    while let Some(arg) = args.next() {
        if arg == "--json" {
            as_json = true;
        } else if arg == "--check" {
            check_only = true;
        } else if arg == "--verify-lna" {
            verify_lna = true;
        } else if arg == "--force" {
            // `release` needed it for the Cap CC1101 + NFC once.
        } else if cmd == "setup" && !arg.starts_with('-') && setup_target.is_none() {
            setup_target = Some(arg);
        } else if arg == "--mock" {
            mock = Some(MockCap::Lora1262);
        } else if let Some(val) = arg.strip_prefix("--mock=") {
            match parse_mock_value(val) {
                Some(m) => mock = Some(m),
                None => {
                    eprintln!("cz-cap: unknown mock cap '{val}'");
                    process::exit(2);
                }
            }
        } else if arg == "--hold-ms" {
            let Some(val) = args.next() else {
                eprintln!("cz-cap: --hold-ms requires a number");
                process::exit(2);
            };
            match val.parse::<u64>() {
                Ok(n) => hold_ms = n,
                Err(_) => {
                    eprintln!("cz-cap: invalid --hold-ms '{val}'");
                    process::exit(2);
                }
            }
        } else if arg == "-h" || arg == "--help" {
            usage();
            return;
        } else {
            eprintln!("cz-cap: unknown flag '{arg}'");
            usage();
            process::exit(2);
        }
    }

    match cmd.as_str() {
        "status" => {
            let st = collect_status(mock);
            if as_json {
                println!("{}", serde_json::to_string_pretty(&st).unwrap());
                return;
            }
            println!(
                "Rails : ext_5v={} usb_mux={} grove_5v={} grove_fun={}",
                opt_label(st.rails.ext_5v_out),
                if st.rails.ext_usb_gpio_fun == Some(true) {
                    "OTG"
                } else if st.rails.ext_usb_gpio_fun == Some(false) {
                    "Host"
                } else {
                    "n/a"
                },
                opt_label(st.rails.grove_5v_out),
                if st.rails.grove_fun == Some(true) {
                    "I2C"
                } else if st.rails.grove_fun == Some(false) {
                    "UART"
                } else {
                    "n/a"
                },
            );
            println!(
                "UART  : configured={} live={} reboot_pending={}",
                st.uart.configured, st.uart.live, st.uart.reboot_pending
            );
            println!(
                "Lock  : {} ({})",
                if st.lock.locked {
                    st.lock.holder.as_deref().unwrap_or("locked")
                } else {
                    "free"
                },
                st.lock.path.display()
            );
            println!(
                "Nodes : spidev0.1={} spidev0.2={} i2c-1={} ttyS0={} gpiochip0={}",
                st.nodes.spidev0_1,
                st.nodes.spidev0_2,
                st.nodes.i2c_1,
                st.nodes.tty_s0,
                st.nodes.gpiochip0
            );
            println!(
                "Vault : {}{}",
                st.vault_state,
                st.loot_banner
                    .as_deref()
                    .map(|b| format!(" {b}"))
                    .unwrap_or_default()
            );
        }
        "probe" => {
            let report = match run_probe(ProbeOptions {
                mock,
                hold_ms,
                verify_lna,
                skip_nmea: false,
                fast_classify: false,
            }) {
                Ok(r) => r,
                Err(e) => {
                    let code = exit_code_for_io(&e);
                    if as_json {
                        let out = ProbeErrJson {
                            ok: false,
                            error: e.to_string(),
                            lock: lock_status(),
                        };
                        println!("{}", serde_json::to_string_pretty(&out).unwrap());
                    } else {
                        eprintln!("cz-cap: {e}");
                    }
                    process::exit(code);
                }
            };
            if as_json {
                let out = ProbeOkJson { ok: true, report };
                println!("{}", serde_json::to_string_pretty(&out).unwrap());
                return;
            }
            match &report.detected {
                CapKind::Lora1262 {
                    pi4ioe_chip_id,
                    pi4ioe_io_dir,
                    pi4ioe_out_state,
                    pi4ioe_out_hiz,
                    sx1262_status,
                    uart_live,
                    nmea_seen,
                    nmea_sample,
                    lna_check,
                } => {
                    println!(
                        "Cap   : LoRa-1262 (PI4IOE 0x43 id=0x{pi4ioe_chip_id:02x} dir=0x{pi4ioe_io_dir:02x} out=0x{pi4ioe_out_state:02x} hiz=0x{pi4ioe_out_hiz:02x})"
                    );
                    println!(
                        "SX1262: {}",
                        sx1262_status
                            .map(|s| format!("status=0x{s:02x}"))
                            .unwrap_or_else(|| "no response".into())
                    );
                    println!("GNSS  : uart_live={uart_live} nmea_seen={nmea_seen}");
                    if let Some(s) = nmea_sample {
                        println!("NMEA  : {s}");
                    }
                    if let Some(c) = lna_check {
                        println!("LNA   : p0_only_preserved={}", c.p0_only_preserved);
                    }
                }
                CapKind::Lora868Legacy {
                    uart_live,
                    nmea_seen,
                    nmea_sample,
                } => {
                    println!(
                        "Cap   : Cap LoRa868 (legacy board without 0x43 expander) uart_live={uart_live} nmea_seen={nmea_seen}"
                    );
                    if let Some(s) = nmea_sample {
                        println!("NMEA  : {s}");
                    }
                }
                CapKind::Cc1101Nfc {
                    cc1101_version,
                    st25_identity,
                    nfc_spidev_ready,
                    uart_conflict,
                } => {
                    println!(
                        "Cap   : CC1101 & NFC (CC1101 ver=0x{cc1101_version:02x}, ST25={}, spidev0.2={nfc_spidev_ready}, uart_conflict={uart_conflict})",
                        st25_identity
                            .map(|id| format!("0x{id:02x}"))
                            .unwrap_or_else(|| "none".into())
                    );
                }
                CapKind::None => {
                    println!("Cap   : none detected");
                }
            }
            for w in &report.warnings {
                println!("WARN  : {w}");
            }
        }
        "release" => {
            let lock = lock_status();
            let refused = |code: i32, ext_5v_out: Option<bool>, message: String| -> ! {
                if as_json {
                    let out = ReleaseJson {
                        ok: false,
                        released: false,
                        ext_5v_out,
                        lock: lock.clone(),
                        message,
                    };
                    println!("{}", serde_json::to_string_pretty(&out).unwrap());
                } else {
                    eprintln!("cz-cap: {message}");
                }
                process::exit(code);
            };
            // Each read of a rail takes seconds on a blocked bus.
            if let Err(fault) = check_bus() {
                refused(1, None, format!("cannot switch ext_5v_out: {fault}"));
            }
            let rails = read_rails();
            if lock.locked {
                let who = lock.holder.as_deref().unwrap_or("another process");
                let msg = format!("refused: cz-cap.lock held by {who}");
                refused(3, rails.ext_5v_out, msg);
            }
            if rails.ext_5v_out.is_some() {
                if let Err(e) = power_off_header() {
                    let msg = format!("failed to turn off ext_5v_out: {e}");
                    refused(1, rails.ext_5v_out, msg);
                }
            }
            let after = read_rails();
            if as_json {
                let out = ReleaseJson {
                    ok: true,
                    released: true,
                    ext_5v_out: after.ext_5v_out,
                    lock,
                    message: "ext_5v_out released (0)".into(),
                };
                println!("{}", serde_json::to_string_pretty(&out).unwrap());
            } else {
                println!("Rails : ext_5v={} (released)", opt_label(after.ext_5v_out));
            }
        }
        "setup" => {
            if check_only || setup_target.is_none() {
                if let Some(t) = setup_target.as_deref() {
                    if t != "check" {
                        eprintln!("cz-cap: cannot combine --check with target '{t}'");
                        process::exit(2);
                    }
                }
                let rep = collect_setup_check();
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&rep).unwrap());
                } else {
                    println!(
                        "Network     : online={} passive={} ready_to_install={}",
                        rep.network_online, rep.passive, rep.ready_to_install
                    );
                    println!(
                        "meshtasticd : installed={} active={} enabled={} config={} dropin={}",
                        rep.packages.meshtasticd.installed,
                        rep.packages.meshtasticd.service_active,
                        rep.packages.meshtasticd.service_enabled,
                        rep.packages.meshtasticd.config_present,
                        rep.packages.meshtasticd.dropin_present
                    );
                    println!(
                        "gpsd        : installed={} active={}",
                        rep.packages.gpsd.installed, rep.packages.gpsd.service_active
                    );
                    println!(
                        "hcxdumptool : installed={}",
                        rep.packages.hcxdumptool.installed
                    );
                    if !rep.usb_serial_nodes.is_empty() {
                        println!("USB Nodes   : {}", rep.usb_serial_nodes.join(", "));
                    }
                }
                return;
            }
            match setup_target.as_deref() {
                Some("meshtastic" | "meshtasticd") => {
                    if let Err(e) = setup_meshtastic_root() {
                        eprintln!("cz-cap setup meshtastic: {e}");
                        process::exit(1);
                    }
                }
                Some(other) => {
                    eprintln!("cz-cap: unknown setup target '{other}' (expected 'meshtastic' or '--check')");
                    process::exit(2);
                }
                None => unreachable!(),
            }
        }
        "lora-power-on" => match lora_power_on() {
            Ok(rep) => {
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&rep).unwrap());
                } else {
                    println!("LoRa  : {}", rep.message);
                }
                if !rep.ok {
                    process::exit(1);
                }
            }
            Err(e) => {
                let code = exit_code_for_msg(&e);
                if as_json {
                    let out = ProbeErrJson {
                        ok: false,
                        error: e,
                        lock: lock_status(),
                    };
                    println!("{}", serde_json::to_string_pretty(&out).unwrap());
                } else {
                    eprintln!("cz-cap lora-power-on: {e}");
                }
                process::exit(code);
            }
        },
        "check-lcd" => {
            let (state, text) = match check_lcd() {
                LcdState::Running => ("running", "running"),
                LcdState::Recovered => ("recovered", "had stopped, running again after a reset"),
                LcdState::Silent => ("silent", "stopped, and a reset does not help"),
                LcdState::Unknown => ("unknown", "cannot tell"),
            };
            let ok = state != "silent";
            if as_json {
                let out = CheckLcdJson { ok, state };
                println!("{}", serde_json::to_string_pretty(&out).unwrap());
            } else {
                println!("LCD   : {text}");
            }
            if !ok {
                process::exit(1);
            }
        }
        "reset-lcd" => match reset_lcd_panel() {
            Ok(()) => {
                let after = read_rails();
                if as_json {
                    let out = ResetLcdJson {
                        ok: true,
                        ext_5v_out: after.ext_5v_out,
                        message: "ST7789 LCD panel reset pulsed".into(),
                    };
                    println!("{}", serde_json::to_string_pretty(&out).unwrap());
                } else {
                    println!(
                        "LCD   : panel reset pulsed (ext_5v={})",
                        opt_label(after.ext_5v_out)
                    );
                }
            }
            Err(e) => {
                let after = read_rails();
                if as_json {
                    let out = ResetLcdJson {
                        ok: false,
                        ext_5v_out: after.ext_5v_out,
                        message: format!("LCD reset failed: {e}"),
                    };
                    println!("{}", serde_json::to_string_pretty(&out).unwrap());
                } else {
                    eprintln!("cz-cap: LCD reset failed: {e}");
                }
                process::exit(1);
            }
        },
        _ => {
            eprintln!("cz-cap: unknown command '{cmd}'");
            usage();
            process::exit(2);
        }
    }
}
