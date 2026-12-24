//! Onboard ES8389 / PipeWire audio volume & mute controls for CardputerZero.
//!
//! Queries PipeWire/WirePlumber (`wpctl` against `$XDG_RUNTIME_DIR`, falling back to
//! ALSA `amixer -c 0`) off the render thread so menu redraws stay lock-step at 60 fps.

use std::path::Path;
use std::process::Command;
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct AudioSnapshot {
    percent: u8,
    muted: bool,
    at: Option<Instant>,
    inflight: bool,
}

fn cache() -> &'static Mutex<AudioSnapshot> {
    static CACHE: OnceLock<Mutex<AudioSnapshot>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(AudioSnapshot::UNKNOWN))
}

impl AudioSnapshot {
    const UNKNOWN: Self = Self { percent: 60, muted: false, at: None, inflight: false };
}

fn runtime_dir() -> String {
    crate::xdg::runtime_dir().to_string_lossy().into_owned()
}

/// Parse `wpctl get-volume @DEFAULT_AUDIO_SINK@` output, e.g.:
///   `Volume: 0.51` -> `Some((51, false))`
///   `Volume: 0.70 [MUTED]` -> `Some((70, true))`
pub fn parse_wpctl_volume(out: &str) -> Option<(u8, bool)> {
    let line = out.lines().find(|l| l.contains("Volume:"))?;
    let after = line.split("Volume:").nth(1)?.trim();
    let num_tok = after.split_whitespace().next()?;
    let val: f32 = num_tok.parse().ok()?;
    let pct = (val * 100.0).round().clamp(0.0, 100.0) as u8;
    let muted = after.contains("[MUTED]");
    Some((pct, muted))
}

/// Parse `amixer -c 0 sget Master` output, e.g. `Mono: Playback 192 [75%] [on]`.
pub fn parse_amixer_volume(out: &str) -> Option<(u8, bool)> {
    let mut pct: Option<u8> = None;
    let mut muted = false;
    for line in out.lines() {
        if let Some(rest) = line.split('[').nth(1) {
            if let Some(num) = rest.split("%]").next() {
                if let Ok(v) = num.trim().parse::<u8>() {
                    pct = Some(v.min(100));
                }
            }
        }
        if line.contains("[off]") {
            muted = true;
        }
    }
    pct.map(|p| (p, muted))
}

fn query_live() -> Option<(u8, bool)> {
    let xdg = runtime_dir();
    if Path::new("/usr/bin/wpctl").exists() {
        if let Ok(out) = Command::new("/usr/bin/wpctl")
            .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
            .env("XDG_RUNTIME_DIR", &xdg)
            .output()
        {
            if out.status.success() {
                if let Some(parsed) = parse_wpctl_volume(&String::from_utf8_lossy(&out.stdout)) {
                    return Some(parsed);
                }
            }
        }
    }
    if Path::new("/usr/bin/amixer").exists() {
        if let Ok(out) =
            Command::new("/usr/bin/amixer").args(["-c", "0", "sget", "Master"]).output()
        {
            if out.status.success() {
                if let Some(parsed) = parse_amixer_volume(&String::from_utf8_lossy(&out.stdout)) {
                    return Some(parsed);
                }
            }
        }
    }
    None
}

/// How long the first look at the volume may hold the screen. A healthy PipeWire needs 0.1 s, or
/// up to 0.4 s right after the start. One that hangs does not answer at all.
const FIRST_WAIT: Duration = Duration::from_millis(400);

fn ensure_fresh() -> (u8, bool) {
    refresh(cache(), query_live)
}

fn refresh(
    cache: &'static Mutex<AudioSnapshot>,
    query: impl FnOnce() -> Option<(u8, bool)> + Send + 'static,
) -> (u8, bool) {
    let lock = || cache.lock().unwrap_or_else(|e| e.into_inner());
    let first = {
        let mut g = lock();
        let stale = g.at.is_none_or(|t| t.elapsed() >= Duration::from_secs(3));
        if !stale || g.inflight {
            return (g.percent, g.muted);
        }
        g.inflight = true;
        g.at.is_none()
    };
    let (done, answered) = mpsc::channel();
    thread::spawn(move || {
        let res = query();
        let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((pct, muted)) = res {
            g.percent = pct;
            g.muted = muted;
        }
        g.at = Some(Instant::now());
        g.inflight = false;
        drop(g);
        let _ = done.send(());
    });
    if first {
        // So that the row does not show a made-up volume for a moment.
        let _ = answered.recv_timeout(FIRST_WAIT);
    }
    let g = lock();
    (g.percent, g.muted)
}

pub fn status() -> String {
    let (pct, muted) = ensure_fresh();
    if muted {
        "< Muted >".into()
    } else {
        format!("< {pct}% >")
    }
}

pub fn ends() -> (bool, bool) {
    let (pct, muted) = ensure_fresh();
    (!muted && pct == 0, !muted && pct >= 100)
}

pub fn step_volume(up: bool) -> bool {
    const STEPS: [u8; 11] = [0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100];
    let (cur_pct, cur_muted) = ensure_fresh();
    let next_pct = if up {
        STEPS.into_iter().find(|&s| s > cur_pct).unwrap_or(100)
    } else {
        STEPS.into_iter().rev().find(|&s| s < cur_pct).unwrap_or(0)
    };
    if next_pct == cur_pct && !cur_muted {
        return false;
    }
    {
        let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
        g.percent = next_pct;
        g.muted = false;
        g.at = Some(Instant::now());
    }
    thread::spawn(move || {
        let xdg = runtime_dir();
        let arg = format!("{next_pct}%");
        let mut applied = false;
        if Path::new("/usr/bin/wpctl").exists() {
            let _ = Command::new("/usr/bin/wpctl")
                .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "0"])
                .env("XDG_RUNTIME_DIR", &xdg)
                .status();
            applied = Command::new("/usr/bin/wpctl")
                .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &arg])
                .env("XDG_RUNTIME_DIR", &xdg)
                .status()
                .is_ok_and(|s| s.success());
        }
        if !applied && Path::new("/usr/bin/amixer").exists() {
            let _ = Command::new("/usr/bin/amixer")
                .args(["-c", "0", "sset", "Master", &arg, "unmute"])
                .status();
        }
    });
    true
}

pub fn toggle_mute() -> bool {
    let (_, cur_muted) = ensure_fresh();
    let next_muted = !cur_muted;
    {
        let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
        g.muted = next_muted;
        g.at = Some(Instant::now());
    }
    thread::spawn(move || {
        let xdg = runtime_dir();
        let mut applied = false;
        if Path::new("/usr/bin/wpctl").exists() {
            applied = Command::new("/usr/bin/wpctl")
                .args(["set-mute", "@DEFAULT_AUDIO_SINK@", if next_muted { "1" } else { "0" }])
                .env("XDG_RUNTIME_DIR", &xdg)
                .status()
                .is_ok_and(|s| s.success());
        }
        if !applied && Path::new("/usr/bin/amixer").exists() {
            let _ = Command::new("/usr/bin/amixer")
                .args(["-c", "0", "sset", "Master", if next_muted { "mute" } else { "unmute" }])
                .status();
        }
    });
    true
}

/// Non-blocking Bluetooth adapter status for the `Network -> Bluetooth` row.
pub fn bluetooth_status() -> String {
    if !Path::new("/sys/class/bluetooth/hci0").exists() {
        return "N/A".into();
    }
    if let Ok(entries) = std::fs::read_dir("/sys/class/rfkill") {
        for e in entries.flatten() {
            let ty = std::fs::read_to_string(e.path().join("type")).unwrap_or_default();
            if ty.trim() == "bluetooth" {
                let soft = std::fs::read_to_string(e.path().join("soft")).unwrap_or_default();
                if soft.trim() == "1" {
                    return "OFF".into();
                }
            }
        }
    }
    "ON".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_look_waits_for_the_volume_but_not_for_a_pipewire_that_hangs() {
        fn new() -> &'static Mutex<AudioSnapshot> {
            Box::leak(Box::new(Mutex::new(AudioSnapshot::UNKNOWN)))
        }
        assert_eq!(refresh(new(), || Some((35, true))), (35, true));

        let cache = new();
        let (answer, hangs) = mpsc::channel();
        let start = Instant::now();
        assert_eq!(refresh(cache, move || hangs.recv().ok()), (60, false));
        assert!(start.elapsed() < FIRST_WAIT * 3, "{:?}", start.elapsed());
        // One question at a time, and no second wait.
        let start = Instant::now();
        assert_eq!(refresh(cache, || unreachable!()), (60, false));
        assert!(start.elapsed() < FIRST_WAIT / 2, "{:?}", start.elapsed());

        answer.send((20, false)).unwrap();
        while cache.lock().unwrap().inflight {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(refresh(cache, || unreachable!()), (20, false));
    }

    #[test]
    fn parses_wpctl_and_amixer_outputs() {
        assert_eq!(parse_wpctl_volume("Volume: 0.51\n"), Some((51, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.70 [MUTED]\n"), Some((70, true)));
        assert_eq!(parse_wpctl_volume("Volume: 1.25\n"), Some((100, false)));

        let amix = "Simple mixer control 'Master',0\n  Front Left: Playback 192 [75%] [on]\n";
        assert_eq!(parse_amixer_volume(amix), Some((75, false)));
        let amix_mute = "Simple mixer control 'Master',0\n  Mono: Playback 0 [0%] [off]\n";
        assert_eq!(parse_amixer_volume(amix_mute), Some((0, true)));
    }
}
