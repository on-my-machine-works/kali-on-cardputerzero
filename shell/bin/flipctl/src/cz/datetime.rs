//! `Settings -> System -> Date & Time`.

use flipper_ui::leds::cz;
use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

pub const TITLE: &str = "Set Date & Time";

const UTC: &str = "UTC";
/// There while systemd-timesyncd is enabled. In Passive it can be enabled and not run.
const NTP_ENABLED: &str = "/etc/systemd/system/sysinit.target.wants/systemd-timesyncd.service";

/// Work for a thread. It answers with what to tell the user when it failed.
pub type Job = Box<dyn FnOnce() -> Option<Vec<String>> + Send>;

fn timedatectl(failed: &'static str, args: Vec<String>) -> Option<Vec<String>> {
    let out = Command::new("sudo")
        .args(["-n", "/usr/bin/timedatectl"])
        .args(&args)
        .stdin(Stdio::null())
        .output();
    let why = match out {
        Ok(out) if out.status.success() => {
            eprintln!("clock          timedatectl {}", args.join(" "));
            return None;
        }
        Ok(out) => String::from_utf8_lossy(&out.stderr).into_owned(),
        Err(e) => e.to_string(),
    };
    eprintln!("clock          timedatectl {}: {}", args.join(" "), why.trim());
    Some(vec![failed.into(), super::security::helper_words(&why)])
}

fn zone() -> String {
    std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|to| Some(to.to_str()?.split_once("zoneinfo/")?.1.to_string()))
        .filter(|zone| zone != "Etc/UTC")
        .unwrap_or_else(|| UTC.into())
}

/// `America/Argentina/Buenos_Aires` as `Buenos Aires (Argentina)`.
fn city(zone: &str) -> String {
    let mut parts = zone.rsplit('/');
    let name = parts.next().unwrap_or_default();
    let area = parts.next().filter(|_| zone.matches('/').count() > 1);
    area.map_or(name.into(), |area| format!("{name} ({area})")).replace('_', " ")
}

/// Region to `(city, zone)`.
type Regions = BTreeMap<String, Vec<(String, String)>>;

fn parse_zone_tab(text: &str) -> Regions {
    let mut regions = Regions::new();
    for zone in text.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split('\t').nth(2)) {
        if let Some((region, _)) = zone.split_once('/') {
            regions.entry(region.into()).or_default().push((city(zone), zone.into()));
        }
    }
    regions.values_mut().for_each(|cities| cities.sort());
    regions
}

fn regions() -> &'static Regions {
    static REGIONS: OnceLock<Regions> = OnceLock::new();
    REGIONS.get_or_init(|| {
        parse_zone_tab(&std::fs::read_to_string("/usr/share/zoneinfo/zone.tab").unwrap_or_default())
    })
}

pub fn zone_status() -> String {
    city(&zone())
}

pub fn region_options() -> (Vec<String>, usize) {
    let names: Vec<String> = std::iter::once(UTC.into()).chain(regions().keys().cloned()).collect();
    let zone = zone();
    let region = zone.split('/').next().unwrap_or_default();
    let at = names.iter().position(|name| name == region).unwrap_or(0);
    (names, at)
}

/// City names, their zones, and the one in use. `region` counts in [`region_options`].
pub fn city_options(region: usize) -> (Vec<String>, Vec<String>, Option<usize>) {
    let cities = region.checked_sub(1).and_then(|at| regions().values().nth(at));
    let (names, zones): (Vec<_>, Vec<_>) = cities.into_iter().flatten().cloned().unzip();
    let now = zone();
    let at = zones.iter().position(|zone| *zone == now);
    (names, zones, at)
}

pub fn set_zone(zone: String) -> Job {
    let zone = if zone == UTC { "Etc/UTC".into() } else { zone };
    Box::new(move || timedatectl("Time zone not changed.", vec!["set-timezone".into(), zone]))
}

/// What `Automatic Time` was just set to: systemd takes over a second to do it.
fn pending() -> &'static Mutex<Option<bool>> {
    static PENDING: Mutex<Option<bool>> = Mutex::new(None);
    &PENDING
}

fn automatic() -> bool {
    let pending = pending().lock().ok().and_then(|to| *to);
    pending.unwrap_or_else(|| std::path::Path::new(NTP_ENABLED).is_symlink())
}

pub fn automatic_status() -> &'static str {
    match (automatic(), cz::passive_enabled()) {
        (true, true) => "Paused (Passive)",
        (true, false) => "< ON >",
        (false, _) => "< OFF >",
    }
}

pub fn toggle_automatic() -> Job {
    set_automatic(!automatic())
}

pub fn set_automatic(on: bool) -> Job {
    let note = |to| {
        if let Ok(mut pending) = pending().lock() {
            *pending = to;
        }
    };
    note(Some(on));
    Box::new(move || {
        let failed = timedatectl("Not changed.", vec!["set-ntp".into(), on.to_string()]);
        note(None);
        failed
    })
}

/// Whether internet time would undo a time set by hand, and `timedatectl` refuse it.
pub fn is_automatic() -> bool {
    automatic() && !cz::passive_enabled()
}

pub fn now() -> String {
    // SAFETY: `now` and `tm` are distinct, initialized stack variables.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

pub fn date_status() -> String {
    now().split(' ').next().unwrap_or_default().into()
}

/// Year, month, day, hour and minute, with any signs between the numbers. A minute of one
/// digit is not typed to the end, and "PM" would be read as the morning.
fn parse(text: &str) -> Option<[u32; 5]> {
    let minute = text.trim_end().rsplit(|c: char| !c.is_ascii_digit()).next()?;
    if minute.len() != 2 || text.contains(char::is_alphabetic) {
        return None;
    }
    let mut numbers = text.split(|c: char| !c.is_ascii_digit()).filter(|n| !n.is_empty());
    let mut time = [0; 5];
    for part in &mut time {
        *part = numbers.next()?.parse().ok()?;
    }
    numbers.next().is_none().then_some(time)
}

pub fn warning(text: &str) -> &'static str {
    let Some([year, month, day, hour, minute]) = parse(text) else {
        return "Use YYYY-MM-DD HH:MM.";
    };
    let leap = year % 4 == 0;
    let days = match month {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    // The hardware clock counts from 2000 to 2099.
    if !(2000..2100).contains(&year) {
        "Use a year from 2000 to 2099."
    } else if !(1..=12).contains(&month) || !(1..=days).contains(&day) {
        "There is no such date."
    } else if hour > 23 || minute > 59 {
        "There is no such time."
    } else {
        ""
    }
}

pub fn set(text: &str) -> Option<Job> {
    let [year, month, day, hour, minute] = parse(text)?;
    let time = format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:00");
    Some(Box::new(move || timedatectl("Time not set.", vec!["set-time".into(), time])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cities_are_grouped_by_region_and_sorted_by_name() {
        let regions = parse_zone_tab(
            "# comment\tof\tthe file\n\
             AR\t-3436-05827\tAmerica/Argentina/Buenos_Aires\tBuenos Aires (BA, CF)\n\
             US\t+404251-0740023\tAmerica/New_York\tEastern (most areas)\n\
             US\t+394606-0860929\tAmerica/Indiana/Indianapolis\tEastern - IN\n\
             DE\t+5230+01322\tEurope/Berlin\tmost of Germany\n",
        );
        assert_eq!(regions.keys().collect::<Vec<_>>(), ["America", "Europe"]);
        let america: Vec<&str> = regions["America"].iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(america, ["Buenos Aires (Argentina)", "Indianapolis (Indiana)", "New York"]);
        assert_eq!(regions["America"][2].1, "America/New_York");
        assert_eq!(regions["Europe"], [("Berlin".into(), "Europe/Berlin".into())]);
        assert_eq!(city(UTC), UTC);
    }

    #[test]
    fn only_a_real_date_and_time_can_be_set() {
        for good in ["2026-12-26 17:05", "2026/2/28 0.00", "2028 02 29 23 59"] {
            assert_eq!(warning(good), "", "{good}");
        }
        for (bad, why) in [
            ("", "Use YYYY-MM-DD HH:MM."),
            ("2026-12-26", "Use YYYY-MM-DD HH:MM."),
            ("2026-12-26 17:05:30", "Use YYYY-MM-DD HH:MM."),
            ("2026-12-26 17:0", "Use YYYY-MM-DD HH:MM."),
            ("2026-12-26 5:05 PM", "Use YYYY-MM-DD HH:MM."),
            ("2026-02-29 12:00", "There is no such date."),
            ("2026-13-01 12:00", "There is no such date."),
            ("2026-04-31 12:00", "There is no such date."),
            ("2026-12-26 24:00", "There is no such time."),
            ("1999-12-31 23:59", "Use a year from 2000 to 2099."),
        ] {
            assert_eq!(warning(bad), why, "{bad}");
        }
        assert_eq!(warning(&now()), "");
    }
}
