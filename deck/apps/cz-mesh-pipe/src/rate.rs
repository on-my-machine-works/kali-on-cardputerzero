use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const DEFAULT_MIN_INTERVAL_SECS: u64 = 60;
pub const DEFAULT_DEDUPE_SECS: u64 = 300;
pub const BURST_CAP: usize = 5;
pub const BURST_WINDOW_SECS: u64 = 600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateVerdict {
    Allow,
    StealthBlocked,
    MinIntervalWait(u64),
    DuplicateCooldown(u64),
    BurstLimited,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PipeState {
    pub enabled: bool,
    pub host: String,
    pub rate_limit_secs: u64,
    pub input_path: String,
    pub stealth_active: bool,
    pub forwarded: u64,
    pub dropped: u64,
    pub last_offset: u64,
    pub last_sent_ts: Option<u64>,
    pub last_message: String,
    pub last_error: Option<String>,
    pub dedupe_seen: BTreeMap<String, u64>,
    pub recent_sends: VecDeque<u64>,
}

impl PipeState {
    pub fn load(path: &PathBuf, host: &str, rate_limit_secs: u64, input_path: &str) -> Self {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(mut s) = serde_json::from_str::<PipeState>(&raw) {
                s.host = host.to_string();
                s.rate_limit_secs = rate_limit_secs;
                s.input_path = input_path.to_string();
                return s;
            }
        }
        Self {
            enabled: true,
            host: host.to_string(),
            rate_limit_secs,
            input_path: input_path.to_string(),
            ..Default::default()
        }
    }

    pub fn save(&self, path: &PathBuf) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            use std::io::Write;
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            if let Ok(mut f) = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(path)
            {
                let _ = f.write_all(&json);
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
            }
        }
    }

    pub fn check(&mut self, key: &str, now_secs: u64, stealth: bool) -> GateVerdict {
        self.stealth_active = stealth;
        if stealth {
            return GateVerdict::StealthBlocked;
        }
        while let Some(&ts) = self.recent_sends.front() {
            if now_secs.saturating_sub(ts) >= BURST_WINDOW_SECS {
                self.recent_sends.pop_front();
            } else {
                break;
            }
        }
        if let Some(prev) = self.last_sent_ts {
            let elapsed = now_secs.saturating_sub(prev);
            if elapsed < self.rate_limit_secs {
                return GateVerdict::MinIntervalWait(self.rate_limit_secs - elapsed);
            }
        }
        if let Some(&seen) = self.dedupe_seen.get(key) {
            let elapsed = now_secs.saturating_sub(seen);
            if elapsed < DEFAULT_DEDUPE_SECS {
                return GateVerdict::DuplicateCooldown(DEFAULT_DEDUPE_SECS - elapsed);
            }
        }
        if self.recent_sends.len() >= BURST_CAP {
            return GateVerdict::BurstLimited;
        }
        GateVerdict::Allow
    }

    pub fn record_sent(&mut self, key: &str, msg: &str, now_secs: u64) {
        self.forwarded += 1;
        self.last_sent_ts = Some(now_secs);
        self.last_message = msg.to_string();
        self.last_error = None;
        self.dedupe_seen.insert(key.to_string(), now_secs);
        self.recent_sends.push_back(now_secs);
    }

    pub fn record_drop(&mut self, reason: impl Into<String>) {
        self.dropped += 1;
        self.last_error = Some(reason.into());
    }
}

pub fn parse_stealth(text: &str) -> bool {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("STEALTH_MODE="))
        .next_back()
        .map(|v| v.trim().trim_matches('"').trim_matches('\'') == "on")
        .unwrap_or(false)
}

pub fn stealth_active() -> bool {
    if let Ok(v) = std::env::var("CZ_STEALTH") {
        return matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        );
    }
    let path = std::env::var_os("CZ_STEALTH_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/default/cz-stealth"));
    fs::read_to_string(path)
        .map(|t| parse_stealth(&t))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_stealth_interval_dedupe_and_burst() {
        let mut s = PipeState {
            rate_limit_secs: 60,
            ..Default::default()
        };
        assert_eq!(s.check("aa", 100, true), GateVerdict::StealthBlocked);
        assert_eq!(s.check("aa", 100, false), GateVerdict::Allow);
        s.record_sent("aa", "m1", 100);
        assert_eq!(s.check("bb", 120, false), GateVerdict::MinIntervalWait(40));
        assert_eq!(
            s.check("aa", 200, false),
            GateVerdict::DuplicateCooldown(200)
        );
        for i in 1..BURST_CAP {
            let t = 100 + (i as u64) * 65;
            let k = format!("k{i}");
            assert_eq!(s.check(&k, t, false), GateVerdict::Allow);
            s.record_sent(&k, "m", t);
        }
        assert_eq!(s.check("extra", 500, false), GateVerdict::BurstLimited);
        assert_eq!(s.check("after_win", 705, false), GateVerdict::Allow);
    }
}
