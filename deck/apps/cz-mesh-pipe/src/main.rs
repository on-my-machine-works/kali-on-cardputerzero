mod proto;
mod rate;

use std::env;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cz_cap::passive_enabled;
use proto::{encode_text_to_radio, frame_tcp_packet, MAX_ALERT_BYTES};
use rate::{GateVerdict, PipeState, DEFAULT_MIN_INTERVAL_SECS};
use serde::Serialize;

const DEFAULT_HOST: &str = "127.0.0.1:4403";

fn runtime_dir() -> PathBuf {
    cz_cap::user_runtime_dir()
}

fn default_input_path() -> PathBuf {
    if let Some(p) = env::var_os("CZ_WARDRIVE_ALERTS").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    runtime_dir().join("cz-wardrive-alerts.jsonl")
}

fn default_state_path() -> PathBuf {
    if let Some(p) = env::var_os("CZ_MESH_PIPE_STATE").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    runtime_dir().join("cz-mesh-pipe.state.json")
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn flag_val(args: &[String], name: &str) -> Option<String> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == name {
            return it.next().cloned();
        }
        if let Some(v) = a.strip_prefix(&format!("{name}=")) {
            return Some(v.to_string());
        }
    }
    None
}

fn normalize_host(raw: &str) -> String {
    if raw.contains(':') {
        raw.to_string()
    } else {
        format!("{raw}:4403")
    }
}

fn format_alert_line(line: &str) -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let src = v
        .get("source")
        .and_then(|s| s.as_str())
        .unwrap_or("cz-alert");
    let mac = v.get("mac").and_then(|s| s.as_str()).unwrap_or("");
    let ssid = v.get("ssid").and_then(|s| s.as_str()).unwrap_or("");
    let rssi = v.get("rssi").and_then(|n| n.as_i64());
    let key = if !mac.is_empty() {
        mac.to_ascii_uppercase()
    } else {
        line.trim().to_string()
    };
    let mut msg = if !mac.is_empty() {
        let mut s = format!("[{src}] {mac}");
        if !ssid.is_empty() {
            s.push(' ');
            s.push_str(ssid);
        }
        if let Some(r) = rssi {
            s.push_str(&format!(" {r}dBm"));
        }
        s
    } else {
        v.get("message")
            .and_then(|s| s.as_str())
            .map(|m| format!("[{src}] {m}"))
            .unwrap_or_else(|| format!("[{src}] {}", line.trim()))
    };
    if msg.len() > MAX_ALERT_BYTES {
        let mut end = MAX_ALERT_BYTES;
        while !msg.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        msg.truncate(end);
    }
    Some((key, msg))
}

#[derive(Serialize)]
struct PipeReport {
    ok: bool,
    mock: bool,
    dry_run: bool,
    sent: u64,
    dropped: u64,
    transport: String,
    message: String,
}

/// Names the daemon, and the host only when it is not this device.
fn unreachable(host: &str, why: &std::io::Error) -> String {
    let at = if host == DEFAULT_HOST { ":4403" } else { host };
    format!("meshtasticd ({at}) unreachable: {why}")
}

fn send_tcp(host: &str, text: &str, channel: u8, packet_id: u32) -> Result<(), String> {
    let addr = host
        .to_socket_addrs()
        .map_err(|e| format!("resolve {host}: {e}"))?
        .next()
        .ok_or_else(|| format!("no address for {host}"))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800))
        .map_err(|e| unreachable(host, &e))?;
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let pb = encode_text_to_radio(text, channel, packet_id, 3);
    let framed = frame_tcp_packet(&pb);
    stream
        .write_all(&framed)
        .map_err(|e| unreachable(host, &e))?;
    let _ = stream.flush();
    Ok(())
}

fn deliver(host: &str, text: &str, dry_run: bool, mock: bool) -> Result<&'static str, String> {
    if dry_run {
        return Ok("dry-run");
    }
    if mock {
        return Ok("mock");
    }
    let id = (now_secs() as u32) ^ (process::id().wrapping_mul(2654435761));
    send_tcp(host, text, 0, id).map(|()| "tcp")
}

fn process_new_lines(
    input: &Path,
    state: &mut PipeState,
    dry_run: bool,
    mock: bool,
) -> (u64, u64, String) {
    let Ok(mut f) = File::open(input) else {
        return (0, 0, "none".into());
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len < state.last_offset {
        state.last_offset = 0;
    }
    if f.seek(SeekFrom::Start(state.last_offset)).is_err() {
        return (0, 0, "none".into());
    }
    let mut buf = String::new();
    if f.read_to_string(&mut buf).is_err() {
        return (0, 0, "none".into());
    }
    if buf.is_empty() {
        return (0, 0, "none".into());
    }
    state.last_offset += buf.len() as u64;

    let passive = passive_enabled();
    let mut sent = 0u64;
    let mut dropped = 0u64;
    let mut last_tx = "none".to_string();

    for line in buf.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Some((key, msg)) = format_alert_line(line) else {
            state.record_drop("invalid json alert line");
            dropped += 1;
            continue;
        };
        let ts = now_secs();
        match state.check(&key, ts, passive) {
            GateVerdict::Allow => match deliver(&state.host, &msg, dry_run, mock) {
                Ok(tr) => {
                    state.record_sent(&key, &msg, ts);
                    sent += 1;
                    last_tx = tr.to_string();
                }
                Err(e) => {
                    state.record_drop(e);
                    dropped += 1;
                }
            },
            GateVerdict::PassiveBlocked => {
                state.record_drop("blocked: Passive is on");
                dropped += 1;
            }
            GateVerdict::MinIntervalWait(rem) => {
                state.record_drop(format!("rate-limited ({rem}s left)"));
                dropped += 1;
            }
            GateVerdict::DuplicateCooldown(rem) => {
                state.record_drop(format!("dedupe cooldown ({rem}s left)"));
                dropped += 1;
            }
            GateVerdict::BurstLimited => {
                state.record_drop("burst cap reached");
                dropped += 1;
            }
        }
    }
    (sent, dropped, last_tx)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "Usage:
  cz-mesh-pipe --status [--json]
  cz-mesh-pipe --send <text> [--host HOST:PORT] [--rate-limit-secs N] [--dry-run] [--mock] [--json]
  cz-mesh-pipe --once [--input PATH] [--host HOST:PORT] [--rate-limit-secs N] [--dry-run] [--mock] [--json]
  cz-mesh-pipe --daemon [--input PATH] [--host HOST:PORT] [--rate-limit-secs N] [--dry-run] [--mock]"
        );
        return;
    }

    let as_json = args.iter().any(|a| a == "--json");
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let mock = args.iter().any(|a| a == "--mock")
        || env::var("CZ_MOCK_HW")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"));
    let host =
        normalize_host(&flag_val(&args, "--host").unwrap_or_else(|| DEFAULT_HOST.to_string()));
    let rate_secs = flag_val(&args, "--rate-limit-secs")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_MIN_INTERVAL_SECS);
    let input = flag_val(&args, "--input")
        .map(PathBuf::from)
        .unwrap_or_else(default_input_path);
    let state_path = default_state_path();
    let mut state = PipeState::load(&state_path, &host, rate_secs, &input.display().to_string());
    state.passive = passive_enabled();

    if args.iter().any(|a| a == "--status") {
        if as_json {
            println!("{}", serde_json::to_string_pretty(&state).unwrap());
        } else {
            println!(
                "host={} rate={}s passive={} fwd={} drop={} input={}",
                state.host,
                state.rate_limit_secs,
                state.passive,
                state.forwarded,
                state.dropped,
                state.input_path
            );
        }
        return;
    }

    if let Some(text) = flag_val(&args, "--send") {
        let ts = now_secs();
        let rep = match state.check(&text, ts, state.passive) {
            GateVerdict::Allow => match deliver(&state.host, &text, dry_run, mock) {
                Ok(tr) => {
                    state.record_sent(&text, &text, ts);
                    PipeReport {
                        ok: true,
                        mock,
                        dry_run,
                        sent: 1,
                        dropped: 0,
                        transport: tr.into(),
                        message: format!("delivered via {tr}: {text}"),
                    }
                }
                Err(e) => {
                    state.record_drop(e.clone());
                    PipeReport {
                        ok: false,
                        mock,
                        dry_run,
                        sent: 0,
                        dropped: 1,
                        transport: "none".into(),
                        message: e,
                    }
                }
            },
            verdict => {
                let msg = format!("blocked: {verdict:?}");
                state.record_drop(msg.clone());
                PipeReport {
                    ok: false,
                    mock,
                    dry_run,
                    sent: 0,
                    dropped: 1,
                    transport: "none".into(),
                    message: msg,
                }
            }
        };
        state.save(&state_path);
        if as_json {
            println!("{}", serde_json::to_string_pretty(&rep).unwrap());
        } else {
            println!("{}", rep.message);
        }
        if !rep.ok {
            process::exit(1);
        }
        return;
    }

    if args.iter().any(|a| a == "--daemon") {
        state.save(&state_path);
        loop {
            let (sent, dropped, _) = process_new_lines(&input, &mut state, dry_run, mock);
            if sent > 0 || dropped > 0 {
                state.save(&state_path);
            }
            thread::sleep(Duration::from_secs(2));
        }
    }

    let (sent, dropped, transport) = process_new_lines(&input, &mut state, dry_run, mock);
    state.save(&state_path);
    let rep = PipeReport {
        ok: true,
        mock,
        dry_run,
        sent,
        dropped,
        transport,
        message: format!("processed alerts: sent={sent} dropped={dropped}"),
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&rep).unwrap());
    } else {
        println!("{}", rep.message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn formats_compact_wardrive_alert() {
        let line = r#"{"ts":"2026-12-21T10:00:00Z","source":"cz-wardrive","mac":"DE:AD:BE:EF:00:01","ssid":"CorpNet","rssi":-62}"#;
        let (k, m) = format_alert_line(line).unwrap();
        assert_eq!(k, "DE:AD:BE:EF:00:01");
        assert_eq!(m, "[cz-wardrive] DE:AD:BE:EF:00:01 CorpNet -62dBm");
    }

    #[test]
    fn delivers_framed_packet_to_local_tcp_listener() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            conn.read_to_end(&mut buf).unwrap();
            buf
        });
        send_tcp(&addr.to_string(), "CZ ALERT", 0, 42).unwrap();
        let rx = handle.join().unwrap();
        assert_eq!(&rx[..2], &[0x94, 0xC3]);
        let plen = ((rx[2] as usize) << 8) | rx[3] as usize;
        assert_eq!(plen, rx.len() - 4);
        assert!(rx[4..].windows(8).any(|w| w == b"CZ ALERT"));
    }

    #[test]
    fn a_daemon_that_is_down_is_named_and_nothing_else_is_tried() {
        let refused = std::io::Error::from_raw_os_error(libc::ECONNREFUSED);
        assert_eq!(
            unreachable(DEFAULT_HOST, &refused),
            format!("meshtasticd (:4403) unreachable: {refused}")
        );

        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = free.local_addr().unwrap().to_string();
        drop(free);
        let err = deliver(&host, "CZ ALERT", false, false).unwrap_err();
        assert_eq!(
            err,
            format!("meshtasticd ({host}) unreachable: {refused}"),
            "one reason only"
        );
    }
}
