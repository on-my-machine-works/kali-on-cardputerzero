use std::env;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{self, Command, Stdio};
use std::time::{Duration, Instant};

use cz_cap::gpsd::{
    format_utc_rfc3339, high_confidence_time, min_valid_epoch, parse_gpsd_line, GnssFix,
    MAX_VALID_EPOCH,
};
use cz_cap::pins::UART_DEV;
use cz_cap::{
    check_preflight, exit_code_for_io, exit_code_for_msg, lock_status, read_rails,
    spidev_nfc_present, CapSession, ExpectedHardware, LockOwner,
};
use serde::Serialize;

#[derive(Serialize)]
struct SyncReport {
    ok: bool,
    synced: bool,
    dry_run: bool,
    mock: bool,
    hardware_ready: bool,
    detected_cap: String,
    ext_5v_out: Option<bool>,
    locked: bool,
    lock_owner: Option<LockOwner>,
    mode: String,
    sats_used: u16,
    hdop: Option<f64>,
    epoch: Option<i64>,
    utc: Option<String>,
    message: String,
}

fn usage() {
    eprintln!(
        "Usage:
  cz-timesync [--status|--once] [--wait|--timeout SEC] [--host IP:PORT] [--dry-run] [--json] [--mock] [--no-rail]
  sudo -n cz-timesync --apply-utc <UNIX_EPOCH>"
    );
}

fn is_local_gpsd(host: &str) -> bool {
    matches!(
        host.trim(),
        "127.0.0.1:2947" | "localhost:2947" | "[::1]:2947"
    )
}

fn parse_apply_epoch(raw: &str) -> Result<i64, String> {
    if raw.len() != 10 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid epoch '{raw}'"));
    }
    let epoch: i64 = raw.parse().map_err(|_| format!("invalid epoch '{raw}'"))?;
    if !(min_valid_epoch()..=MAX_VALID_EPOCH).contains(&epoch) {
        return Err(format!("epoch out of range: {epoch}"));
    }
    Ok(epoch)
}

fn apply_utc_root(epoch: i64) -> Result<(), String> {
    let ts = libc::timespec {
        tv_sec: epoch as libc::time_t,
        tv_nsec: 0,
    };
    // SAFETY: `ts` points to a valid initialized `timespec`.
    let rc = unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) };
    if rc != 0 {
        return Err(format!(
            "clock_settime failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    if Path::new("/dev/rtc0").exists() {
        let _ = Command::new("/sbin/hwclock")
            .args(["--systohc", "--utc", "--noadjfile"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    Ok(())
}

fn apply_utc(epoch: i64) -> Result<(), String> {
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return apply_utc_root(epoch);
    }
    let out = Command::new("sudo")
        .args([
            "-n",
            "/usr/bin/cz-timesync",
            "--apply-utc",
            &epoch.to_string(),
        ])
        .output()
        .map_err(|e| format!("failed to run sudo cz-timesync: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            "sudo cz-timesync --apply-utc failed".into()
        } else {
            err
        })
    }
}

fn emit(report: &SyncReport, as_json: bool) {
    if as_json {
        println!("{}", serde_json::to_string(report).unwrap());
    } else {
        println!(
            "{} | cap={} mode={} sats={} hdop={} utc={}",
            report.message,
            report.detected_cap,
            report.mode,
            report.sats_used,
            report
                .hdop
                .map(|h| format!("{h:.1}"))
                .unwrap_or_else(|| "-".into()),
            report.utc.as_deref().unwrap_or("-")
        );
    }
}

fn poll_gpsd(host: &str, timeout: Duration) -> (GnssFix, Option<String>) {
    let mut fix = GnssFix::default();
    let addr: SocketAddr = match host.parse() {
        Ok(a) => a,
        Err(e) => return (fix, Some(format!("invalid gpsd host '{host}': {e}"))),
    };
    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
        Ok(s) => s,
        Err(e) => return (fix, Some(format!("gpsd unreachable at {host}: {e}"))),
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    if let Err(e) = stream.write_all(b"?WATCH={\"enable\":true,\"json\":true};\n") {
        return (fix, Some(format!("gpsd write failed: {e}")));
    }
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let start = Instant::now();
    while start.elapsed() < timeout {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                parse_gpsd_line(&line, &mut fix);
                if high_confidence_time(&fix).is_some() {
                    return (fix, None);
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => return (fix, Some(format!("gpsd read failed: {e}"))),
        }
    }
    (fix, None)
}

fn main() {
    let mut args = env::args().skip(1);
    let mut timeout_secs: u64 = 15;
    let mut host = "127.0.0.1:2947".to_string();
    let mut status_only = false;
    let mut dry_run = false;
    let mut as_json = false;
    let mut no_rail = false;
    let mut mock = matches!(
        env::var("CZ_MOCK_HW").ok().as_deref().map(str::trim),
        Some("1" | "true" | "yes" | "on")
    );
    let mut apply_only: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                usage();
                return;
            }
            "--status" => status_only = true,
            "--dry-run" => dry_run = true,
            "--once" => {}
            "--json" => as_json = true,
            "--mock" => mock = true,
            "--no-rail" => no_rail = true,
            "--timeout" | "--wait" => {
                let Some(v) = args.next() else {
                    eprintln!("cz-timesync: {arg} requires seconds");
                    process::exit(2);
                };
                timeout_secs = match v.parse::<u64>() {
                    Ok(n) if n > 0 => n,
                    _ => {
                        eprintln!("cz-timesync: invalid timeout '{v}'");
                        process::exit(2);
                    }
                };
            }
            "--host" => {
                let Some(v) = args.next() else {
                    eprintln!("cz-timesync: --host requires IP:PORT");
                    process::exit(2);
                };
                host = v;
            }
            "--apply-utc" => {
                let Some(v) = args.next() else {
                    eprintln!("cz-timesync: --apply-utc requires unix epoch");
                    process::exit(2);
                };
                apply_only = Some(v);
            }
            other => {
                eprintln!("cz-timesync: unknown flag '{other}'");
                usage();
                process::exit(2);
            }
        }
    }

    if let Some(raw_epoch) = apply_only {
        match parse_apply_epoch(&raw_epoch).and_then(apply_utc_root) {
            Ok(()) => return,
            Err(e) => {
                eprintln!("cz-timesync: {e}");
                process::exit(1);
            }
        }
    }

    if mock {
        let epoch = 1_797_848_100i64;
        let report = SyncReport {
            ok: true,
            synced: false,
            dry_run: true,
            mock: true,
            hardware_ready: true,
            detected_cap: "Cap LoRa-1262 (GPS) ready".into(),
            ext_5v_out: Some(true),
            locked: false,
            lock_owner: None,
            mode: "3D".into(),
            sats_used: 9,
            hdop: Some(1.1),
            epoch: Some(epoch),
            utc: Some(format_utc_rfc3339(epoch)),
            message: "mock 3D fix ready (clock unchanged)".into(),
        };
        emit(&report, as_json);
        return;
    }

    let local_host = is_local_gpsd(&host);

    if status_only {
        let lk = lock_status();
        if local_host && !no_rail {
            if lk.locked {
                let cc1101_held = spidev_nfc_present()
                    || lk
                        .owner
                        .as_ref()
                        .is_some_and(|o| o.cap.contains("cc1101") || o.cap.contains("nfc"));
                if cc1101_held {
                    let rails = read_rails();
                    let report = SyncReport {
                        ok: false,
                        synced: false,
                        dry_run: true,
                        mock: false,
                        hardware_ready: false,
                        detected_cap: "Cap CC1101 + NFC (no GPS)".into(),
                        ext_5v_out: rails.ext_5v_out,
                        locked: true,
                        lock_owner: lk.owner,
                        mode: "NO FIX".into(),
                        sats_used: 0,
                        hdop: None,
                        epoch: None,
                        utc: None,
                        message: "Cap CC1101 + NFC (no GPS)".into(),
                    };
                    emit(&report, as_json);
                    process::exit(1);
                }
                let rails = read_rails();
                let uart_ok = Path::new(UART_DEV).exists();
                let (fix, err) = poll_gpsd(&host, Duration::from_millis(1200));
                let msg = if let Some(e) = err {
                    e
                } else if let Some(epoch) = high_confidence_time(&fix) {
                    format!("3D GPS fix ready ({})", format_utc_rfc3339(epoch))
                } else {
                    format!("{} ({} sats used)", fix.mode.label(), fix.sats_used)
                };
                let detected_cap = lk
                    .owner
                    .as_ref()
                    .map(|o| format!("locked ({})", o.cap))
                    .unwrap_or_else(|| "locked".into());
                let report = SyncReport {
                    ok: uart_ok,
                    synced: false,
                    dry_run: true,
                    mock: false,
                    hardware_ready: uart_ok,
                    detected_cap,
                    ext_5v_out: rails.ext_5v_out,
                    locked: true,
                    lock_owner: lk.owner,
                    mode: fix.mode.label().into(),
                    sats_used: fix.sats_used,
                    hdop: fix.hdop,
                    epoch: fix.epoch_secs,
                    utc: fix.epoch_secs.map(format_utc_rfc3339).or(fix.utc_time),
                    message: msg,
                };
                emit(&report, as_json);
                if !report.ok {
                    process::exit(1);
                }
                return;
            }

            let pre = check_preflight(ExpectedHardware::GnssUart, false);
            if !pre.ready {
                let rails = read_rails();
                let lk_now = lock_status();
                let report = SyncReport {
                    ok: false,
                    synced: false,
                    dry_run: true,
                    mock: false,
                    hardware_ready: false,
                    detected_cap: pre.detected.clone(),
                    ext_5v_out: rails.ext_5v_out,
                    locked: lk_now.locked,
                    lock_owner: lk_now.owner,
                    mode: "NO FIX".into(),
                    sats_used: 0,
                    hdop: None,
                    epoch: None,
                    utc: None,
                    message: pre.detected,
                };
                emit(&report, as_json);
                process::exit(exit_code_for_msg(&report.message));
            }
        }

        let mut session = if local_host && !no_rail && Path::new(UART_DEV).exists() {
            CapSession::acquire_for("cz-timesync", "lora1262-gnss")
                .ok()
                .map(|mut s| {
                    let _ = s.enable_ext_5v(true);
                    s
                })
        } else {
            None
        };
        let (fix, err) = poll_gpsd(&host, Duration::from_millis(1200));
        if let Some(s) = session.as_mut() {
            s.restore();
        }
        let rails = read_rails();
        let lk_after = lock_status();
        let msg = if let Some(e) = &err {
            e.clone()
        } else if let Some(epoch) = high_confidence_time(&fix) {
            format!("3D GPS fix ready ({})", format_utc_rfc3339(epoch))
        } else {
            format!("{} ({} sats used)", fix.mode.label(), fix.sats_used)
        };
        let report = SyncReport {
            ok: err.is_none(),
            synced: false,
            dry_run: true,
            mock: false,
            hardware_ready: err.is_none(),
            detected_cap: "Cap LoRa-1262 (GPS) ready".into(),
            ext_5v_out: rails.ext_5v_out,
            locked: lk_after.locked,
            lock_owner: lk_after.owner,
            mode: fix.mode.label().into(),
            sats_used: fix.sats_used,
            hdop: fix.hdop,
            epoch: fix.epoch_secs,
            utc: fix.epoch_secs.map(format_utc_rfc3339).or(fix.utc_time),
            message: msg,
        };
        emit(&report, as_json);
        if !report.ok {
            process::exit(1);
        }
        return;
    }

    if local_host && !no_rail {
        let pre = check_preflight(ExpectedHardware::GnssUart, false);
        if !pre.ready {
            let rails = read_rails();
            let lk = lock_status();
            let code = if lk.locked || pre.detected.starts_with("Busy:") {
                3
            } else {
                exit_code_for_msg(&pre.detected)
            };
            let report = SyncReport {
                ok: false,
                synced: false,
                dry_run,
                mock: false,
                hardware_ready: false,
                detected_cap: pre.detected.clone(),
                ext_5v_out: rails.ext_5v_out,
                locked: lk.locked,
                lock_owner: lk.owner,
                mode: "NO FIX".into(),
                sats_used: 0,
                hdop: None,
                epoch: None,
                utc: None,
                message: pre.detected,
            };
            emit(&report, as_json);
            process::exit(code);
        }
    }

    let mut session = if !no_rail && Path::new(UART_DEV).exists() {
        match CapSession::acquire_for("cz-timesync", "lora1262-gnss") {
            Ok(mut s) => {
                let _ = s.enable_ext_5v(true);
                Some(s)
            }
            Err(e) => {
                let code = exit_code_for_io(&e);
                let rails = read_rails();
                let lk = lock_status();
                let report = SyncReport {
                    ok: false,
                    synced: false,
                    dry_run,
                    mock: false,
                    hardware_ready: false,
                    detected_cap: "Cap lock busy".into(),
                    ext_5v_out: rails.ext_5v_out,
                    locked: lk.locked,
                    lock_owner: lk.owner,
                    mode: "NO FIX".into(),
                    sats_used: 0,
                    hdop: None,
                    epoch: None,
                    utc: None,
                    message: e.to_string(),
                };
                emit(&report, as_json);
                process::exit(code);
            }
        }
    } else {
        None
    };

    let (fix, err) = poll_gpsd(&host, Duration::from_secs(timeout_secs));
    if let Some(s) = session.as_mut() {
        s.restore();
    }
    let rails_after = read_rails();
    let lk_after = lock_status();

    if let Some(msg) = err {
        let report = SyncReport {
            ok: false,
            synced: false,
            dry_run,
            mock: false,
            hardware_ready: true,
            detected_cap: "Cap LoRa-1262 (GPS) ready".into(),
            ext_5v_out: rails_after.ext_5v_out,
            locked: lk_after.locked,
            lock_owner: lk_after.owner,
            mode: fix.mode.label().into(),
            sats_used: fix.sats_used,
            hdop: fix.hdop,
            epoch: fix.epoch_secs,
            utc: fix.utc_time,
            message: msg,
        };
        emit(&report, as_json);
        process::exit(1);
    }

    let Some(epoch) = high_confidence_time(&fix) else {
        let report = SyncReport {
            ok: false,
            synced: false,
            dry_run,
            mock: false,
            hardware_ready: true,
            detected_cap: "Cap LoRa-1262 (GPS) ready".into(),
            ext_5v_out: rails_after.ext_5v_out,
            locked: lk_after.locked,
            lock_owner: lk_after.owner,
            mode: fix.mode.label().into(),
            sats_used: fix.sats_used,
            hdop: fix.hdop,
            epoch: fix.epoch_secs,
            utc: fix.utc_time,
            message: "no 3D fix within timeout".into(),
        };
        emit(&report, as_json);
        process::exit(1);
    };

    let utc = format_utc_rfc3339(epoch);
    if dry_run {
        let report = SyncReport {
            ok: true,
            synced: false,
            dry_run: true,
            mock: false,
            hardware_ready: true,
            detected_cap: "Cap LoRa-1262 (GPS) ready".into(),
            ext_5v_out: rails_after.ext_5v_out,
            locked: lk_after.locked,
            lock_owner: lk_after.owner,
            mode: fix.mode.label().into(),
            sats_used: fix.sats_used,
            hdop: fix.hdop,
            epoch: Some(epoch),
            utc: Some(utc.clone()),
            message: format!("would sync UTC to {utc}"),
        };
        emit(&report, as_json);
        return;
    }

    match apply_utc(epoch) {
        Ok(()) => {
            let report = SyncReport {
                ok: true,
                synced: true,
                dry_run: false,
                mock: false,
                hardware_ready: true,
                detected_cap: "Cap LoRa-1262 (GPS) ready".into(),
                ext_5v_out: rails_after.ext_5v_out,
                locked: lk_after.locked,
                lock_owner: lk_after.owner,
                mode: fix.mode.label().into(),
                sats_used: fix.sats_used,
                hdop: fix.hdop,
                epoch: Some(epoch),
                utc: Some(utc.clone()),
                message: format!("synced UTC to {utc}"),
            };
            emit(&report, as_json);
        }
        Err(e) => {
            let report = SyncReport {
                ok: false,
                synced: false,
                dry_run: false,
                mock: false,
                hardware_ready: true,
                detected_cap: "Cap LoRa-1262 (GPS) ready".into(),
                ext_5v_out: rails_after.ext_5v_out,
                locked: lk_after.locked,
                lock_owner: lk_after.owner,
                mode: fix.mode.label().into(),
                sats_used: fix.sats_used,
                hdop: fix.hdop,
                epoch: Some(epoch),
                utc: Some(utc),
                message: e,
            };
            emit(&report, as_json);
            process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_apply_epoch() {
        assert_eq!(parse_apply_epoch("1797848100"), Ok(1_797_848_100));
        assert!(parse_apply_epoch("-1").is_err());
        assert!(parse_apply_epoch("123").is_err());
        assert!(parse_apply_epoch("1704067200").is_err()); // 2024 pre-floor
        assert!(parse_apply_epoch("17978481000").is_err()); // 11 digits
        assert!(parse_apply_epoch("2145916801").is_err()); // past 2038 ceiling
        assert!(parse_apply_epoch("1797848100x").is_err());
        assert!(parse_apply_epoch("9999999999").is_err());
    }
}
