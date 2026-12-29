//! `rtl_433 -F json` parser, and the list of ISM events.

use std::collections::VecDeque;

use cz_hub::{Kind, Target};
use cz_kit::screen::InspectPopup;
use cz_kit::Kv;
use cz_runner::Spec;
use serde_json::{Map, Value};

pub const MAX_ISM_LINE_BYTES: usize = 4096;
pub const MAX_ISM_EVENTS: usize = 64;
pub const MAX_ISM_RAW_LINES: usize = 256;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct IsmFreq {
    pub cli: &'static str,
    pub short: &'static str,
    pub slug: &'static str,
    pub desc: &'static str,
}

pub const ISM_FREQS: &[IsmFreq] = &[
    IsmFreq {
        cli: "433.92M",
        short: "433.92M",
        slug: "433_92m",
        desc: "EU/Global ISM",
    },
    IsmFreq {
        cli: "315M",
        short: "315M",
        slug: "315m",
        desc: "NA Remote/TPMS",
    },
    IsmFreq {
        cli: "868M",
        short: "868M",
        slug: "868m",
        desc: "EU SRD Sensor",
    },
    IsmFreq {
        cli: "915M",
        short: "915M",
        slug: "915m",
        desc: "NA ISM Sensor",
    },
];

pub fn ism_spec(dev_idx: usize, freq: IsmFreq) -> Spec {
    Spec::new("rtl_433")
        .args([
            "-d",
            &dev_idx.to_string(),
            "-f",
            freq.cli,
            "-F",
            "json",
            "-M",
            "level",
        ])
        .fixture(format!("radio/rtl_433_{}.jsonl", freq.slug))
}

pub fn ism_spec_hz(dev_idx: usize, freq_hz: u64) -> Spec {
    Spec::new("rtl_433")
        .args([
            "-d",
            &dev_idx.to_string(),
            "-f",
            &freq_hz.to_string(),
            "-F",
            "json",
            "-M",
            "level",
        ])
        .fixture("radio/rtl_433_433_92m.jsonl")
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedIsmPacket {
    pub freq_short: String,
    pub model: String,
    pub device_id: String,
    pub channel: String,
    pub time: String,
    pub telemetry_short: String,
    pub rssi_db: Option<f64>,
    pub snr_db: Option<f64>,
    pub modulation: String,
    pub battery_low: bool,
    pub raw_json: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct IsmEvent {
    pub key: (String, String, String, String),
    pub freq_short: String,
    pub model: String,
    pub device_id: String,
    pub channel: String,
    pub last_time: String,
    pub telemetry_short: String,
    pub rssi_db: Option<f64>,
    pub snr_db: Option<f64>,
    pub modulation: String,
    pub battery_low: bool,
    pub hits: u32,
    pub raw_json: String,
}

impl IsmEvent {
    pub fn id_cell(&self) -> String {
        if !self.channel.is_empty() && !self.device_id.is_empty() {
            format!("{} c{}", self.device_id, self.channel)
        } else if !self.device_id.is_empty() {
            self.device_id.clone()
        } else if !self.channel.is_empty() {
            format!("ch{}", self.channel)
        } else {
            "-".into()
        }
    }

    pub fn hits_cell(&self) -> String {
        format!("x{}", self.hits)
    }

    pub fn sub_line(&self) -> String {
        let mut parts = vec![self.freq_short.clone()];
        if let Some(rssi) = self.rssi_db {
            parts.push(format!("{rssi:.1}dB"));
        }
        if let Some(snr) = self.snr_db {
            parts.push(format!("snr {snr:.1}"));
        }
        if self.battery_low {
            parts.push("LOWBAT".into());
        } else if !self.last_time.is_empty() {
            parts.push(short_time(&self.last_time));
        }
        parts.join(" ")
    }

    pub fn detail_items(&self) -> Vec<Kv> {
        let rf = match (self.rssi_db, self.snr_db) {
            (Some(r), Some(s)) => format!("{r:.1} dB / SNR {s:.1}"),
            (Some(r), None) => format!("{r:.1} dB"),
            (None, Some(s)) => format!("SNR {s:.1}"),
            (None, None) => "N/A".into(),
        };
        let batt = if self.battery_low { "LOW" } else { "OK / n/a" };
        let mod_text = if self.modulation.is_empty() {
            "n/a".into()
        } else {
            self.modulation.clone()
        };
        vec![
            Kv::new("Model", self.model.clone()),
            Kv::new("ID / Ch", self.id_cell()),
            Kv::new("Freq", format!("{} (hits x{})", self.freq_short, self.hits)),
            Kv::new("Data", self.telemetry_short.clone()),
            Kv::new("RF", rf),
            Kv::new("Mod", format!("{mod_text} | Batt {batt}")),
            Kv::new("Time", self.last_time.clone()),
            Kv::new("Raw", self.raw_json.clone()),
        ]
    }

    pub fn inspect(&self) -> InspectPopup {
        let head = format!("Seen {} time(s) on {}\n", self.hits, self.freq_short);
        let fields = match serde_json::from_str(&self.raw_json) {
            Ok(Value::Object(map)) => map
                .iter()
                .map(|(k, v)| match v {
                    Value::String(s) => format!("{k}: {s}\n"),
                    v => format!("{k}: {v}\n"),
                })
                .collect(),
            _ => self.raw_json.clone(),
        };
        InspectPopup::text(self.model.as_str(), &(head + &fields))
    }

    pub fn to_hub_target(&self) -> Target {
        let value = format!("{} {} {}", self.freq_short, self.model, self.id_cell());
        let label = format!("{} (x{})", self.telemetry_short, self.hits);
        Target::new(Kind::Serial, value, crate::APP, label)
    }
}

fn short_time(ts: &str) -> String {
    if let Some((_, clock)) = ts.split_once(' ') {
        clock.chars().take(8).collect()
    } else {
        ts.chars().take(8).collect()
    }
}

fn value_as_id(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn first_id(map: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| map.get(*k).and_then(value_as_id))
        .unwrap_or_default()
}

fn extract_telemetry(map: &Map<String, Value>, modulation: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(t) = map.get("temperature_C").and_then(value_as_f64) {
        parts.push(format!("{t:.1}C"));
    } else if let Some(t) = map.get("temperature_F").and_then(value_as_f64) {
        parts.push(format!("{t:.1}F"));
    }
    if let Some(h) = map.get("humidity").and_then(value_as_f64) {
        parts.push(format!("{h:.0}%"));
    }
    if let Some(p) = map.get("pressure_kPa").and_then(value_as_f64) {
        parts.push(format!("{p:.0}kPa"));
    } else if let Some(p) = map.get("pressure_PSI").and_then(value_as_f64) {
        parts.push(format!("{p:.1}psi"));
    } else if let Some(p) = map.get("pressure_bar").and_then(value_as_f64) {
        parts.push(format!("{p:.2}bar"));
    } else if let Some(p) = map.get("pressure_hPa").and_then(value_as_f64) {
        parts.push(format!("{p:.0}hPa"));
    }
    if let Some(r) = map.get("rain_mm").and_then(value_as_f64) {
        parts.push(format!("{r:.1}mm"));
    }
    if let Some(w) = map.get("wind_avg_km_h").and_then(value_as_f64) {
        parts.push(format!("{w:.0}km/h"));
    }
    if let Some(btn) = map
        .get("cmd")
        .or_else(|| map.get("command"))
        .or_else(|| map.get("button"))
        .and_then(value_as_id)
    {
        parts.push(format!("btn={btn}"));
    }
    if let Some(st) = map.get("state").and_then(value_as_id) {
        parts.push(st);
    }
    if map.get("contact_open").and_then(Value::as_i64) == Some(1)
        || map.get("contact_open").and_then(Value::as_bool) == Some(true)
    {
        parts.push("OPEN".into());
    } else if map.get("contact_open").and_then(Value::as_i64) == Some(0)
        || map.get("contact_open").and_then(Value::as_bool) == Some(false)
    {
        parts.push("CLOSED".into());
    }
    if map.get("motion").and_then(Value::as_i64) == Some(1)
        || map.get("motion").and_then(Value::as_bool) == Some(true)
    {
        parts.push("MOTION".into());
    }
    if map.get("alarm").and_then(Value::as_i64) == Some(1)
        || map.get("alarm").and_then(Value::as_bool) == Some(true)
    {
        parts.push("ALARM".into());
    }
    if let Some(flags) = map.get("flags").and_then(value_as_id) {
        if parts.len() < 2 {
            parts.push(format!("flg={flags}"));
        }
    } else if let Some(status) = map.get("status").and_then(value_as_id) {
        if parts.len() < 2 {
            parts.push(format!("st={status}"));
        }
    }
    if parts.is_empty() {
        if let Some(data) = map.get("data").and_then(value_as_id) {
            let short: String = data.chars().take(12).collect();
            parts.push(short);
        } else if !modulation.is_empty() {
            parts.push(modulation.to_string());
        } else {
            parts.push("frame".into());
        }
    } else if parts.len() == 1 && !modulation.is_empty() {
        parts.push(modulation.to_string());
    }
    parts.into_iter().take(3).collect::<Vec<_>>().join(" ")
}

pub fn parse_rtl433_line(line: &str, freq_short: &str) -> Option<ParsedIsmPacket> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ISM_LINE_BYTES {
        return None;
    }
    let Value::Object(map) = serde_json::from_str::<Value>(trimmed).ok()? else {
        return None;
    };
    let model = map
        .get("model")
        .and_then(value_as_id)
        .or_else(|| {
            map.get("protocol")
                .and_then(value_as_id)
                .map(|p| format!("proto-{p}"))
        })?;
    let device_id = first_id(
        &map,
        &["id", "sensor_id", "code", "house_code", "address", "uid"],
    );
    let channel = first_id(&map, &["channel"]);
    let time = map
        .get("time")
        .and_then(value_as_id)
        .unwrap_or_default();
    let rssi_db = map.get("rssi").and_then(value_as_f64);
    let snr_db = map.get("snr").and_then(value_as_f64);
    let modulation = map
        .get("mod")
        .or_else(|| map.get("modulation"))
        .and_then(value_as_id)
        .unwrap_or_default();
    let battery_low = map
        .get("battery_ok")
        .and_then(value_as_f64)
        .is_some_and(|v| v <= 0.0);
    let telemetry_short = extract_telemetry(&map, &modulation);

    Some(ParsedIsmPacket {
        freq_short: freq_short.to_string(),
        model,
        device_id,
        channel,
        time,
        telemetry_short,
        rssi_db,
        snr_db,
        modulation,
        battery_low,
        raw_json: trimmed.to_string(),
    })
}

#[derive(Clone, Debug, Default)]
pub struct IsmStore {
    pub events: Vec<IsmEvent>,
    pub raw_lines: VecDeque<String>,
    pub total_frames: u64,
    pub skipped_lines: u64,
}

impl IsmStore {
    pub fn clear(&mut self) {
        self.events.clear();
        self.raw_lines.clear();
        self.total_frames = 0;
        self.skipped_lines = 0;
    }

    pub fn feed_line(&mut self, line: &str, freq_short: &str) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(pkt) = parse_rtl433_line(trimmed, freq_short) else {
            self.skipped_lines = self.skipped_lines.saturating_add(1);
            return false;
        };
        self.total_frames = self.total_frames.saturating_add(1);
        if self.raw_lines.len() >= MAX_ISM_RAW_LINES {
            self.raw_lines.pop_front();
        }
        self.raw_lines.push_back(pkt.raw_json.clone());

        let key = (
            pkt.freq_short.clone(),
            pkt.model.clone(),
            pkt.device_id.clone(),
            pkt.channel.clone(),
        );
        if let Some(existing) = self.events.iter_mut().find(|e| e.key == key) {
            existing.hits = existing.hits.saturating_add(1);
            existing.last_time = pkt.time;
            existing.telemetry_short = pkt.telemetry_short;
            existing.rssi_db = pkt.rssi_db.or(existing.rssi_db);
            existing.snr_db = pkt.snr_db.or(existing.snr_db);
            if !pkt.modulation.is_empty() {
                existing.modulation = pkt.modulation;
            }
            existing.battery_low = pkt.battery_low;
            existing.raw_json = pkt.raw_json;
        } else {
            if self.events.len() >= MAX_ISM_EVENTS {
                self.events.remove(0);
            }
            self.events.push(IsmEvent {
                key,
                freq_short: pkt.freq_short,
                model: pkt.model,
                device_id: pkt.device_id,
                channel: pkt.channel,
                last_time: pkt.time,
                telemetry_short: pkt.telemetry_short,
                rssi_db: pkt.rssi_db,
                snr_db: pkt.snr_db,
                modulation: pkt.modulation,
                battery_low: pkt.battery_low,
                hits: 1,
                raw_json: pkt.raw_json,
            });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_weather_tpms_remote_and_unknown_schemas() {
        let weather = r#"{"time":"2026-12-22 10:15:00","model":"Acurite-Tower","id":1234,"channel":"A","battery_ok":1,"temperature_C":21.4,"humidity":58,"rssi":-12.3,"snr":14.2,"mod":"ASK"}"#;
        let p = parse_rtl433_line(weather, "433.92M").unwrap();
        assert_eq!(p.model, "Acurite-Tower");
        assert_eq!(p.device_id, "1234");
        assert_eq!(p.channel, "A");
        assert_eq!(p.telemetry_short, "21.4C 58%");
        assert!(!p.battery_low);

        let tpms = r#"{"time":"2026-12-22 10:15:02","model":"Schrader-EG53MA4","id":"a1b2c3","pressure_kPa":236.5,"temperature_C":27.5,"flags":"80","battery_ok":0,"rssi":-18.1}"#;
        let p = parse_rtl433_line(tpms, "315M").unwrap();
        assert_eq!(p.model, "Schrader-EG53MA4");
        assert_eq!(p.device_id, "a1b2c3");
        assert!(p.telemetry_short.contains("236kPa"));
        assert!(p.telemetry_short.contains("27.5C"));
        assert!(p.battery_low);

        let remote = r#"{"time":"2026-12-22 10:15:05","model":"Generic-Remote","id":5501,"cmd":2,"mod":"OOK","rssi":-9.4}"#;
        let p = parse_rtl433_line(remote, "433.92M").unwrap();
        assert_eq!(p.telemetry_short, "btn=2 OOK");

        let unknown = r#"{"model":"Mystery-Sensor-X","foo":"bar","nested":{"k":1},"data":"deadbeef"}"#;
        let p = parse_rtl433_line(unknown, "868M").unwrap();
        assert_eq!(p.model, "Mystery-Sensor-X");
        assert_eq!(p.telemetry_short, "deadbeef");
    }

    #[test]
    fn rejects_malformed_non_object_and_overlong_lines() {
        let mut store = IsmStore::default();
        assert!(!store.feed_line("{broken json", "433.92M"));
        assert!(!store.feed_line("[1,2,3]", "433.92M"));
        assert!(!store.feed_line("\"hello\"", "433.92M"));
        assert!(!store.feed_line("{\"id\":1}", "433.92M"));
        let huge = format!("{{\"model\":\"X\",\"pad\":\"{}\"}}", "a".repeat(MAX_ISM_LINE_BYTES));
        assert!(!store.feed_line(&huge, "433.92M"));
        assert_eq!(store.skipped_lines, 5);
        assert_eq!(store.total_frames, 0);
        assert!(store.events.is_empty());
    }

    #[test]
    fn deduplicates_hits_and_bounds_event_store() {
        let mut store = IsmStore::default();
        let line1 = r#"{"model":"Acurite-Tower","id":42,"channel":"B","temperature_C":20.0,"humidity":50}"#;
        let line2 = r#"{"model":"Acurite-Tower","id":42,"channel":"B","temperature_C":20.5,"humidity":51}"#;
        assert!(store.feed_line(line1, "433.92M"));
        assert!(store.feed_line(line2, "433.92M"));
        assert_eq!(store.events.len(), 1);
        assert_eq!(store.events[0].hits, 2);
        assert_eq!(store.events[0].telemetry_short, "20.5C 51%");

        for i in 0..(MAX_ISM_EVENTS + 10) {
            let l = format!(r#"{{"model":"Dev","id":{i},"data":"aa"}}"#);
            assert!(store.feed_line(&l, "433.92M"));
        }
        assert_eq!(store.events.len(), MAX_ISM_EVENTS);
        assert_eq!(store.total_frames, (MAX_ISM_EVENTS + 12) as u64);
    }
}
