use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MIN_VALID_EPOCH: i64 = 1_767_225_600; // 2026-01-01T00:00:00Z
pub const MAX_VALID_EPOCH: i64 = 2_145_916_800; // 2038-01-01T00:00:00Z
pub const MAX_TIMESYNC_HDOP: f64 = 5.0;
pub const MAX_FIX_AGE: std::time::Duration = std::time::Duration::from_secs(5);

pub fn min_valid_epoch() -> i64 {
    let build = std::fs::read_to_string("/etc/cz-release")
        .ok()
        .and_then(|text| {
            text.lines()
                .filter_map(|l| l.trim().strip_prefix("CZ_BUILD_NUM="))
                .next_back()
                .and_then(|v| {
                    v.trim()
                        .trim_matches('"')
                        .trim_matches('\'')
                        .parse::<i64>()
                        .ok()
                })
        })
        .filter(|&e| (MIN_VALID_EPOCH..=MAX_VALID_EPOCH).contains(&e))
        .unwrap_or(MIN_VALID_EPOCH);
    MIN_VALID_EPOCH.max(build)
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FixMode {
    #[default]
    NoFix,
    Fix2D,
    Fix3D,
}

impl FixMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::NoFix => "NO FIX",
            Self::Fix2D => "2D",
            Self::Fix3D => "3D",
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstellationStat {
    pub used: u16,
    pub visible: u16,
    pub avg_snr: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstellationSummary {
    pub gps: ConstellationStat,
    pub beidou: ConstellationStat,
    pub galileo: ConstellationStat,
    pub glonass: ConstellationStat,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GnssFix {
    pub mode: FixMode,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub alt_m: Option<f64>,
    pub speed_mps: Option<f64>,
    pub utc_time: Option<String>,
    pub epoch_secs: Option<i64>,
    pub epoch_ms: Option<i64>,
    pub hdop: Option<f64>,
    pub sats_used: u16,
    pub sats_visible: u16,
    pub constellations: ConstellationSummary,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GpsdEvent {
    Tpv,
    Sky,
    Other,
}

fn sat_bucket(sat: &Value) -> Option<u8> {
    if let Some(g) = sat.get("gnssid").and_then(Value::as_u64) {
        return match g {
            0 => Some(0), // GPS
            2 => Some(1), // Galileo
            3 => Some(2), // BeiDou
            6 => Some(3), // GLONASS
            _ => None,
        };
    }
    let prn = sat.get("PRN").and_then(Value::as_u64)?;
    match prn {
        1..=32 => Some(0),
        65..=96 => Some(3),
        201..=263 | 141..=175 => Some(2),
        301..=336 => Some(1),
        _ => Some(0),
    }
}

pub fn parse_gpsd_line(line: &str, fix: &mut GnssFix) -> Option<GpsdEvent> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let class = val.get("class").and_then(Value::as_str)?;
    match class {
        "TPV" => {
            if let Some(m) = val.get("mode").and_then(Value::as_u64) {
                fix.mode = match m {
                    2 => FixMode::Fix2D,
                    3 => FixMode::Fix3D,
                    _ => FixMode::NoFix,
                };
            }
            if let Some(lat) = val.get("lat").and_then(Value::as_f64) {
                fix.lat = Some(lat);
            }
            if let Some(lon) = val.get("lon").and_then(Value::as_f64) {
                fix.lon = Some(lon);
            }
            if let Some(alt) = val
                .get("altMSL")
                .or_else(|| val.get("alt"))
                .and_then(Value::as_f64)
            {
                fix.alt_m = Some(alt);
            }
            if let Some(spd) = val.get("speed").and_then(Value::as_f64) {
                fix.speed_mps = Some(spd);
            }
            if let Some(t) = val.get("time").and_then(Value::as_str) {
                fix.utc_time = Some(t.to_string());
                fix.epoch_ms = parse_rfc3339_utc_ms(t);
                fix.epoch_secs = fix.epoch_ms.map(|ms| ms.div_euclid(1000));
            }
            Some(GpsdEvent::Tpv)
        }
        "SKY" => {
            if let Some(hdop) = val.get("hdop").and_then(Value::as_f64) {
                fix.hdop = Some(hdop);
            }
            if let Some(sats) = val.get("satellites").and_then(Value::as_array) {
                fix.sats_visible = sats.len() as u16;
                let mut used_total = 0u16;
                let mut stats = [ConstellationStat::default(); 4];
                let mut snr_sum = [0u32; 4];
                let mut snr_cnt = [0u32; 4];
                for s in sats {
                    let is_used = s.get("used").and_then(Value::as_bool) == Some(true);
                    if is_used {
                        used_total += 1;
                    }
                    if let Some(idx) = sat_bucket(s) {
                        let b = idx as usize;
                        stats[b].visible += 1;
                        if is_used {
                            stats[b].used += 1;
                        }
                        if let Some(ss) = s.get("ss").and_then(Value::as_f64) {
                            if ss > 0.0 {
                                snr_sum[b] += ss.round() as u32;
                                snr_cnt[b] += 1;
                            }
                        }
                    }
                }
                for b in 0..4 {
                    if let Some(avg) = snr_sum[b].checked_div(snr_cnt[b]) {
                        stats[b].avg_snr = avg.min(99) as u8;
                    }
                }
                fix.sats_used = used_total;
                fix.constellations = ConstellationSummary {
                    gps: stats[0],
                    galileo: stats[1],
                    beidou: stats[2],
                    glonass: stats[3],
                };
            }
            Some(GpsdEvent::Sky)
        }
        _ => Some(GpsdEvent::Other),
    }
}

pub fn high_confidence_time(fix: &GnssFix) -> Option<i64> {
    if fix.mode != FixMode::Fix3D {
        return None;
    }
    let epoch = fix.epoch_secs?;
    if !(min_valid_epoch()..=MAX_VALID_EPOCH).contains(&epoch) {
        return None;
    }
    if fix.hdop.unwrap_or(1.0) > MAX_TIMESYNC_HDOP {
        return None;
    }
    Some(epoch)
}

/// The UTC second to set now, from a fix that arrived `age` ago. An old fix gives `None`: the
/// clock would go back by the age of the fix.
pub fn fresh_time(fix: &GnssFix, age: std::time::Duration) -> Option<i64> {
    high_confidence_time(fix)?;
    if age > MAX_FIX_AGE {
        return None;
    }
    let ms = fix.epoch_ms? + age.as_millis() as i64;
    Some((ms + 500).div_euclid(1000))
}

pub fn system_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn format_drift(gps_ms: i64, sys_ms: i64) -> (String, bool) {
    let diff_ms = sys_ms - gps_ms;
    let abs_s = (diff_ms.abs() as f64) / 1000.0;
    if diff_ms.abs() < 500 {
        (format!("In Sync ({:+.1}s)", diff_ms as f64 / 1000.0), true)
    } else if diff_ms < 0 {
        (format!("System is {abs_s:.1}s behind"), false)
    } else {
        (format!("System is {abs_s:.1}s ahead"), false)
    }
}

pub fn distance_bearing(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> (f64, &'static str) {
    const EARTH_M: f64 = 6_371_000.0;
    let p1 = lat1.to_radians();
    let p2 = lat2.to_radians();
    let dp = (lat2 - lat1).to_radians();
    let dl = (lon2 - lon1).to_radians();
    let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    let dist = EARTH_M * 2.0 * a.sqrt().atan2((1.0 - a).max(0.0).sqrt());
    let y = dl.sin() * p2.cos();
    let x = p1.cos() * p2.sin() - p1.sin() * p2.cos() * dl.cos();
    let deg = y.atan2(x).to_degrees().rem_euclid(360.0);
    let dirs = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    let idx = (((deg + 22.5) / 45.0).floor() as usize) % 8;
    (dist, dirs[idx])
}

pub fn format_distance(meters: f64, dir: &str) -> String {
    if meters < 1000.0 {
        format!("{:.0} m {dir}", meters.round())
    } else {
        format!("{:.1} km {dir}", meters / 1000.0)
    }
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    // Howard Hinnant's proleptic Gregorian algorithm.
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

pub fn format_utc_rfc3339(epoch: i64) -> String {
    let days = epoch.div_euclid(86_400);
    let rem = epoch.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let h = rem / 3600;
    let mi = (rem % 3600) / 60;
    let s = rem % 60;
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

pub fn format_utc_hms(epoch: i64) -> String {
    let rem = epoch.rem_euclid(86_400);
    let h = rem / 3600;
    let mi = (rem % 3600) / 60;
    let s = rem % 60;
    format!("{h:02}:{mi:02}:{s:02} UTC")
}

pub fn utc_hms_now() -> String {
    let secs = system_epoch_ms().div_euclid(1000);
    let rem = secs.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", rem / 3600, (rem % 3600) / 60, rem % 60)
}

pub fn parse_rfc3339_utc_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let base = s.strip_suffix('Z').or_else(|| s.strip_suffix('z'))?;
    let (date, time) = base.split_once('T').or_else(|| base.split_once('t'))?;
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let mo: u32 = dp.next()?.parse().ok()?;
    let d: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let (time_whole, frac_str) = match time.split_once('.') {
        Some((w, f)) => (w, f),
        None => (time, ""),
    };
    let mut tp = time_whole.split(':');
    let h: i64 = tp.next()?.parse().ok()?;
    let mi: i64 = tp.next()?.parse().ok()?;
    let sec: i64 = tp.next()?.parse().ok()?;
    if tp.next().is_some()
        || !(0..=23).contains(&h)
        || !(0..=59).contains(&mi)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    let mut ms = 0i64;
    let mut scale = 100i64;
    for ch in frac_str.bytes().take(3) {
        if !ch.is_ascii_digit() {
            break;
        }
        ms += i64::from(ch - b'0') * scale;
        scale /= 10;
    }
    let days = days_from_civil(y, mo, d);
    Some((days * 86_400 + h * 3600 + mi * 60 + sec) * 1000 + ms)
}

pub fn parse_rfc3339_utc(s: &str) -> Option<i64> {
    parse_rfc3339_utc_ms(s).map(|ms| ms.div_euclid(1000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_round_trips_and_drift() {
        let ms = parse_rfc3339_utc_ms("2026-12-21T10:15:00.250Z").unwrap();
        assert_eq!(ms, 1_797_848_100_250);
        assert_eq!(
            parse_rfc3339_utc("2026-12-21T10:15:00.250Z"),
            Some(1_797_848_100)
        );
        assert_eq!(format_utc_rfc3339(1_797_848_100), "2026-12-21T10:15:00Z");
        assert_eq!(format_utc_hms(1_797_848_100), "10:15:00 UTC");
        assert_eq!(parse_rfc3339_utc("2000-02-29T00:00:00Z"), Some(951_782_400));
        assert_eq!(parse_rfc3339_utc("not-a-time"), None);

        assert_eq!(
            format_drift(10_000, 10_100),
            ("In Sync (+0.1s)".into(), true)
        );
        assert_eq!(
            format_drift(10_000, 6_200),
            ("System is 3.8s behind".into(), false)
        );
        assert_eq!(
            format_drift(10_000, 12_100),
            ("System is 2.1s ahead".into(), false)
        );
    }

    #[test]
    fn parses_sky_constellations_tpv_and_distance() {
        let mut fix = GnssFix::default();
        assert_eq!(
            parse_gpsd_line(
                r#"{"class":"SKY","hdop":1.1,"satellites":[{"PRN":1,"gnssid":0,"ss":38,"used":true},{"PRN":201,"gnssid":3,"ss":34,"used":true},{"PRN":305,"gnssid":2,"ss":29,"used":false},{"PRN":66,"gnssid":6,"ss":24,"used":true}]}"#,
                &mut fix
            ),
            Some(GpsdEvent::Sky)
        );
        assert_eq!(
            (fix.sats_used, fix.sats_visible, fix.hdop),
            (3, 4, Some(1.1))
        );
        assert_eq!(
            fix.constellations.gps,
            ConstellationStat {
                used: 1,
                visible: 1,
                avg_snr: 38
            }
        );
        assert_eq!(
            fix.constellations.beidou,
            ConstellationStat {
                used: 1,
                visible: 1,
                avg_snr: 34
            }
        );
        assert_eq!(
            fix.constellations.galileo,
            ConstellationStat {
                used: 0,
                visible: 1,
                avg_snr: 29
            }
        );
        assert_eq!(
            fix.constellations.glonass,
            ConstellationStat {
                used: 1,
                visible: 1,
                avg_snr: 24
            }
        );
        assert_eq!(high_confidence_time(&fix), None);

        assert_eq!(
            parse_gpsd_line(
                r#"{"class":"TPV","mode":3,"time":"2026-12-21T10:15:00.000Z","lat":37.7749,"lon":-122.4194,"altMSL":18.5,"speed":1.2}"#,
                &mut fix
            ),
            Some(GpsdEvent::Tpv)
        );
        assert_eq!(fix.mode, FixMode::Fix3D);
        assert_eq!(high_confidence_time(&fix), Some(1_797_848_100));
        let age = std::time::Duration::from_millis;
        assert_eq!(fresh_time(&fix, age(0)), Some(1_797_848_100));
        assert_eq!(fresh_time(&fix, age(1600)), Some(1_797_848_102));
        assert_eq!(fresh_time(&fix, age(60_000)), None);

        let (dist, dir) = distance_bearing(37.7749, -122.4194, 37.7839, -122.4094);
        assert!(dist > 1200.0 && dist < 1500.0, "{dist}");
        assert_eq!(dir, "NE");
        assert!(format_distance(dist, dir).ends_with("km NE"));
        assert_eq!(format_distance(180.0, "N"), "180 m N");
    }
}
