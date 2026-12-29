mod link;
mod rate;

use std::env;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cz_cap::mesh::link::shared_dir;
use cz_cap::passive_enabled;
use link::{Link, DEFAULT_HOST};
use rate::{GateVerdict, PipeState, DEFAULT_MIN_INTERVAL_SECS};
use serde::Serialize;

const MAX_ALERT_BYTES: usize = 180;
const STEP: Duration = Duration::from_secs(2);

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
    msg.truncate(clip(&msg).len());
    Some((key, msg))
}

/// As much of an alert as goes out in one packet.
fn clip(text: &str) -> &str {
    let mut end = text.len().min(MAX_ALERT_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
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

fn deliver(link: &mut Link, text: &str, dry_run: bool, mock: bool) -> Result<&'static str, String> {
    if passive_enabled() {
        return Err("blocked: Passive is on".into());
    }
    if dry_run {
        return Ok("dry-run");
    }
    if mock {
        return Ok("mock");
    }
    let id = (now_secs() as u32) ^ (process::id().wrapping_mul(2654435761));
    link.send(id, clip(text))
}

fn process_new_lines(
    input: &Path,
    state: &mut PipeState,
    link: &mut Link,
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
        let passive = passive_enabled();
        match state.check(&key, ts, passive) {
            GateVerdict::Allow => match deliver(link, &msg, dry_run, mock) {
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
  cz-mesh-pipe --daemon [--input PATH] [--host HOST:PORT] [--rate-limit-secs N] [--dry-run] [--mock]
  cz-mesh-pipe --listen"
        );
        return;
    }
    if args.iter().any(|a| a == "--listen") {
        if let Err(e) = shared_dir() {
            eprintln!("cz-mesh-pipe: {e}");
            process::exit(1);
        }
        let mut link = Link::to(DEFAULT_HOST);
        loop {
            link.listen(STEP);
        }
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

    let mut link = Link::to(&host);
    if let Some(text) = flag_val(&args, "--send") {
        let ts = now_secs();
        let passive = passive_enabled();
        let rep = match state.check(&text, ts, passive) {
            GateVerdict::Allow => match deliver(&mut link, &text, dry_run, mock) {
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
            if dry_run || mock {
                thread::sleep(STEP);
            } else {
                link.listen(STEP);
            }
            let (sent, dropped, _) =
                process_new_lines(&input, &mut state, &mut link, dry_run, mock);
            if sent > 0 || dropped > 0 {
                state.save(&state_path);
            }
        }
    }

    let (sent, dropped, transport) =
        process_new_lines(&input, &mut state, &mut link, dry_run, mock);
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

    #[test]
    fn formats_compact_wardrive_alert() {
        let line = r#"{"ts":"2026-12-21T10:00:00Z","source":"cz-wardrive","mac":"DE:AD:BE:EF:00:01","ssid":"CorpNet","rssi":-62}"#;
        let (k, m) = format_alert_line(line).unwrap();
        assert_eq!(k, "DE:AD:BE:EF:00:01");
        assert_eq!(m, "[cz-wardrive] DE:AD:BE:EF:00:01 CorpNet -62dBm");
    }

    #[test]
    fn a_long_alert_is_cut_between_two_characters() {
        assert_eq!(clip("short"), "short");
        assert_eq!(clip(&"a".repeat(250)).len(), 180);
        assert_eq!(clip(&"\u{20ac}".repeat(80)).len(), 180);
        assert_eq!(clip(&format!("a{}", "\u{20ac}".repeat(80))).len(), 178);
    }
}
