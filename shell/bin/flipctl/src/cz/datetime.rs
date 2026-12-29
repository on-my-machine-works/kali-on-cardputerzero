//! `Settings -> System -> Date & Time`.

use flipper_ui::clock;
#[cfg(feature = "device")]
use flipper_ui::evdev::TypedEvent;
use flipper_ui::keyboard::Exit;
use flipper_ui::leds::cz;
use flipper_ui::ui::Root;
use flipper_ui::FlipperKey;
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

/// Year, month, day, hour, minute and second.
type Stamp = [u32; 6];

fn now() -> Stamp {
    // SAFETY: `now` and `tm` are distinct, initialized stack variables.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    [tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec]
        .map(|n| n as u32)
}

pub fn date_status() -> String {
    let [year, month, day, ..] = now();
    format!("{year:04}-{month:02}-{day:02}")
}

const YEAR: usize = 0;
const MONTH: usize = 1;
const DAY: usize = 2;
const HOUR: usize = 3;
const MINUTE: usize = 4;
const SECOND: usize = 5;
const HALF: usize = 6;

/// The hardware clock counts from 2000 to 2099.
const YEARS: (u32, u32) = (2000, 2099);

fn days_in(year: u32, month: u32) -> u32 {
    match month {
        2 => 28 + u32::from(year.is_multiple_of(4)),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn weekday(year: u32, month: u32, day: u32) -> &'static str {
    const NAMES: [&str; 7] = ["SAT", "SUN", "MON", "TUE", "WED", "THU", "FRI"];
    let (year, month) = if month < 3 { (year - 1, month + 12) } else { (year, month) };
    let days = day + 13 * (month + 1) / 5 + year + year / 4 - year / 100 + year / 400;
    NAMES[days as usize % 7]
}

/// `Set Date & Time`: one field for each number. The date and the time follow the clock
/// until one of their own fields changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edit {
    /// The day can be more than its month has: [`Edit::at`] cuts it, so the way from
    /// January to March over February does not lose the 31st.
    date: Option<[u32; 3]>,
    time: Option<[u32; 3]>,
    field: usize,
    /// The number typed so far and its digits, while the field can take one more.
    typed: Option<(u32, u32)>,
    /// A full number moved on to this field, so a sign typed after it does not.
    moved_on: bool,
    twelve: bool,
}

impl Edit {
    pub fn new(twelve: bool) -> Self {
        Self { date: None, time: None, field: YEAR, typed: None, moved_on: false, twelve }
    }

    /// A made-up time in the middle of a change, for `--png`.
    pub fn demo() -> Self {
        let twelve = clock::twelve_hour();
        let (date, time) = (Some([2026, 12, 29]), Some([13, 37, 42]));
        Self { date, time, field: HOUR, ..Self::new(twelve) }
    }

    fn at(&self, now: Stamp) -> Stamp {
        let [year, month, day, hour, minute, second] = now;
        let [year, month, day] = self.date.unwrap_or([year, month, day]);
        let [hour, minute, second] = self.time.unwrap_or([hour, minute, second]);
        [year, month, day.min(days_in(year, month)), hour, minute, second]
    }

    fn last_field(&self) -> usize {
        if self.twelve {
            HALF
        } else {
            SECOND
        }
    }

    /// The smallest and the largest number of the field.
    fn range(&self, now: Stamp) -> (u32, u32) {
        let [year, month, ..] = self.at(now);
        match self.field {
            YEAR => YEARS,
            MONTH => (1, 12),
            DAY => (1, days_in(year, month)),
            HOUR if self.twelve => (1, 12),
            HOUR => (0, 23),
            MINUTE | SECOND => (0, 59),
            _ => (0, 1),
        }
    }

    fn value(&self, field: usize, now: Stamp) -> u32 {
        let at = self.at(now);
        match field {
            HOUR if self.twelve => (at[HOUR] + 11) % 12 + 1,
            HALF => at[HOUR] / 12,
            _ => at[field],
        }
    }

    fn put(&mut self, value: u32, now: Stamp) {
        let [year, month, day, hour, minute, _] = now;
        if self.field <= DAY {
            self.date.get_or_insert([year, month, day])[self.field] = value;
            return;
        }
        // A new minute starts at its beginning.
        let time = self.time.get_or_insert([hour, minute, 0]);
        match self.field {
            HOUR if self.twelve => time[0] = value % 12 + time[0] / 12 * 12,
            HOUR => time[0] = value,
            MINUTE => time[1] = value,
            SECOND => time[2] = value,
            _ => time[0] = time[0] % 12 + value * 12,
        }
    }

    /// Takes over a number that was not typed to the end.
    fn settle(&mut self, now: Stamp) {
        let Some((value, digits)) = self.typed.take() else { return };
        let (low, high) = self.range(now);
        let value = match self.field {
            YEAR if digits == 3 => return,
            YEAR => YEARS.0 + value,
            DAY => value,
            _ => value.min(high),
        };
        if value >= low {
            self.put(value, now);
        }
    }

    fn go(&mut self, field: usize, now: Stamp) {
        self.settle(now);
        self.field = field.min(self.last_field());
        self.moved_on = false;
    }

    /// From the last field, right goes to the first one, and the other way round.
    fn turn(&mut self, right: bool, now: Stamp) {
        let fields = self.last_field() + 1;
        self.go((self.field + if right { 1 } else { fields - 1 }) % fields, now);
    }

    fn step(&mut self, up: bool, now: Stamp) {
        self.settle(now);
        let (low, high) = self.range(now);
        let value = self.value(self.field, now);
        self.put(
            match up {
                true if value >= high => low,
                true => value + 1,
                false if value <= low => high,
                false => value - 1,
            },
            now,
        );
        self.moved_on = false;
    }

    fn digit(&mut self, digit: u32, now: Stamp) {
        self.moved_on = false;
        let (low, high) = match self.field {
            HALF => return,
            // The month can still change after the day.
            DAY => (1, 31),
            _ => self.range(now),
        };
        let (typed, digits) = self.typed.unwrap_or_default();
        let (value, digits) = (typed * 10 + digit, digits + 1);
        let full = if self.field == YEAR {
            // `2027` and `27` are the same year.
            match (digits, value) {
                (4, _) => Some(value),
                (2, value) if value != 20 => Some(low + value),
                _ => None,
            }
        } else if value > high {
            self.typed = None;
            return self.digit(digit, now);
        } else {
            (value >= low && (digits == 2 || value * 10 > high)).then_some(value)
        };
        let Some(value) = full else {
            // A second zero where zero is no number.
            self.typed = Some((value, if value == 0 { 1 } else { digits }));
            return;
        };
        self.typed = None;
        self.put(value, now);
        if self.field < self.last_field() {
            self.field += 1;
            self.moved_on = true;
        }
    }

    fn backspace(&mut self, now: Stamp) {
        match self.typed {
            Some((value, digits)) if digits > 1 => self.typed = Some((value / 10, digits - 1)),
            Some(_) => self.typed = None,
            None => self.go(self.field.saturating_sub(1), now),
        }
    }

    /// The letters are the direction keys of the menus: nothing here needs text.
    fn char(&mut self, ch: char, now: Stamp) {
        match ch.to_ascii_lowercase() {
            '0'..='9' => self.digit(ch as u32 - '0' as u32, now),
            half @ ('a' | 'p') if self.field == HALF => self.put(u32::from(half == 'p'), now),
            'f' | 'w' | 'k' | ';' => self.step(true, now),
            'x' | 's' | 'j' | '.' => self.step(false, now),
            'z' | 'a' | 'h' | ',' => self.turn(false, now),
            'c' | 'd' | 'l' | '/' => self.turn(true, now),
            '-' | ':' | ' ' if !self.moved_on => self.go(self.field + 1, now),
            '-' | ':' | ' ' => self.moved_on = false,
            _ => {}
        }
    }

    #[cfg(feature = "device")]
    pub fn typed(&mut self, key: TypedEvent) -> Option<Exit> {
        let key = match key {
            TypedEvent::Char(ch) => {
                self.char(ch, now());
                return None;
            }
            TypedEvent::Backspace => {
                self.backspace(now());
                return None;
            }
            TypedEvent::Up => FlipperKey::Up,
            TypedEvent::Down => FlipperKey::Down,
            TypedEvent::Left => FlipperKey::Left,
            TypedEvent::Right | TypedEvent::Tab { .. } => FlipperKey::Right,
            TypedEvent::Home => FlipperKey::Home,
            TypedEvent::End => FlipperKey::End,
            TypedEvent::Enter | TypedEvent::F8 => FlipperKey::Ok,
            TypedEvent::Esc | TypedEvent::F4 => FlipperKey::Back,
            _ => return None,
        };
        self.key(key)
    }

    pub fn key(&mut self, key: FlipperKey) -> Option<Exit> {
        let now = now();
        match key {
            FlipperKey::Up => self.step(true, now),
            FlipperKey::Down => self.step(false, now),
            FlipperKey::Left => self.turn(false, now),
            FlipperKey::Right => self.turn(true, now),
            FlipperKey::Home => self.go(YEAR, now),
            FlipperKey::End => self.go(self.last_field(), now),
            FlipperKey::Ok | FlipperKey::Run => {
                self.settle(now);
                return Some(Exit::Save(String::new()));
            }
            FlipperKey::Back | FlipperKey::Escape => return Some(Exit::Cancel),
            _ => {}
        }
        None
    }

    fn label(&self, field: usize, now: Stamp) -> String {
        let width = if field == YEAR { 4 } else { 2 };
        match self.typed.filter(|_| field == self.field) {
            Some((value, digits)) => {
                let typed = format!("{value:0digits$}", digits = digits as usize);
                format!("{typed:_<width$}")
            }
            None if field == HALF => ["AM", "PM"][self.value(field, now) as usize].into(),
            None => format!("{:0width$}", self.value(field, now)),
        }
    }

    pub fn apply(&self, screen: &Root) {
        let now = now();
        let fields = (0..=self.last_field()).map(|field| {
            let label = self.label(field, now);
            slint::ModelRc::new(slint::VecModel::from_iter(if field == HALF {
                vec![label.into()]
            } else {
                label.chars().map(slint::SharedString::from).collect()
            }))
        });
        screen.set_kb_fields(slint::ModelRc::new(slint::VecModel::from_iter(fields)));
        screen.set_kb_field(self.field as i32);
        let [year, month, day, ..] = self.at(now);
        screen.set_kb_weekday(weekday(year, month, day).into());
    }

    pub fn hint(&self) -> &'static str {
        if self.field == HALF {
            "Press A or P, or use Up and Down."
        } else {
            "Type a number, or use Up and Down."
        }
    }

    /// The second on the screen: it runs until the time changes.
    pub fn second(&self) -> u32 {
        self.at(now())[SECOND]
    }

    fn command(&self, now: Stamp) -> Option<String> {
        if self.date.is_none() && self.time.is_none() {
            return None;
        }
        let [year, month, day, hour, minute, second] = self.at(now);
        Some(format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"))
    }

    /// Nothing to do when nothing changed: the clock would only lose its seconds.
    pub fn set(&self) -> Option<Job> {
        let time = self.command(now())?;
        Some(Box::new(move || timedatectl("Time not set.", vec!["set-time".into(), time])))
    }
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

    const NOW: Stamp = [2026, 12, 29, 19, 53, 41];

    fn play(edit: &mut Edit, keys: &str) {
        keys.chars().for_each(|key| edit.char(key, NOW));
    }

    fn typed(twelve: bool, field: usize, keys: &str) -> Edit {
        let mut edit = Edit { field, ..Edit::new(twelve) };
        play(&mut edit, keys);
        edit.settle(NOW);
        edit
    }

    fn labels(edit: &Edit) -> String {
        let all: Vec<_> = (0..=edit.last_field()).map(|field| edit.label(field, NOW)).collect();
        all.join(" ")
    }

    #[test]
    fn a_time_can_be_typed_with_or_without_the_signs() {
        for (keys, second) in [
            ("202702281705", "00"),
            ("20270228170509", "09"),
            ("2027-02-28 17:05:09", "09"),
            ("27 2 28 17 5 9", "09"),
            ("2722817059", "09"),
            ("2027-2-28 17:5", "00"),
        ] {
            let edit = typed(false, YEAR, keys);
            assert_eq!(edit.command(NOW).unwrap(), format!("2027-02-28 17:05:{second}"), "{keys}");
        }
        for (keys, time) in [
            ("5", "05:53:00"),
            ("2", "02:53:00"),
            ("27", "07:53:00"),
            ("2:7", "02:07:00"),
            ("0", "00:53:00"),
            ("000000", "00:00:00"),
            ("1799", "17:09:09"),
            ("170567", "17:05:07"),
        ] {
            let edit = typed(false, HOUR, keys);
            assert_eq!(edit.command(NOW).unwrap(), format!("2026-12-29 {time}"), "{keys}");
        }
    }

    #[test]
    fn a_full_number_or_a_sign_goes_to_the_next_field() {
        for (field, keys, then) in [
            (YEAR, "2027", MONTH),
            (YEAR, "2027-", MONTH),
            (YEAR, "2027--", DAY),
            (MONTH, "1", MONTH),
            (MONTH, "1-", DAY),
            (MONTH, "001", DAY),
            (MINUTE, "07", SECOND),
            (SECOND, "07", SECOND),
            (SECOND, "7::", SECOND),
        ] {
            assert_eq!(typed(false, field, keys).field, then, "{keys}");
        }
    }

    #[test]
    fn a_field_never_holds_a_wrong_number() {
        for (field, keys, date) in [
            (YEAR, "1999", "2019-09-09"),
            (YEAR, "2100", "2021-12-29"),
            (YEAR, "202", "2026-12-29"),
            (YEAR, "20", "2020-12-29"),
            (MONTH, "0", "2026-12-29"),
            (MONTH, "00", "2026-12-29"),
            (MONTH, "002", "2026-02-28"),
            (MONTH, "13", "2026-03-29"),
            (DAY, "0", "2026-12-29"),
            (DAY, "32", "2026-12-02"),
            (DAY, "31", "2026-12-31"),
        ] {
            let edit = typed(false, field, keys);
            let shown = labels(&edit);
            if let Some(set) = edit.command(NOW) {
                assert!(set.starts_with(date), "{field} {keys}: {set}");
            }
            assert_eq!(shown[..10].replace(' ', "-"), date, "{field} {keys}");
        }
    }

    #[test]
    fn the_day_fits_its_month_and_comes_back_after_a_short_one() {
        let mut edit = typed(false, DAY, "31");
        edit.go(MONTH, NOW);
        for (i, day) in [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31].iter().enumerate() {
            edit.step(true, NOW);
            assert_eq!(labels(&edit)[5..10], format!("{:02} {day}", i + 1));
        }
        for _ in 0..8 {
            edit.step(false, NOW);
        }
        // From here on it is the 30th.
        edit.go(DAY, NOW);
        edit.step(true, NOW);
        assert_eq!(labels(&edit)[5..10], *"04 01");
        assert_eq!(labels(&typed(false, YEAR, "28 02 29"))[..10], *"2028 02 29");
        assert_eq!(labels(&typed(false, YEAR, "27 02 29"))[..10], *"2027 02 28");
    }

    #[test]
    fn up_and_down_go_round_without_a_change_of_the_other_fields() {
        for (field, up, down) in [
            (YEAR, "2027 12 29 19 53 41", "2025 12 29 19 53 41"),
            (MONTH, "2026 01 29 19 53 41", "2026 11 29 19 53 41"),
            (DAY, "2026 12 30 19 53 41", "2026 12 28 19 53 41"),
            (HOUR, "2026 12 29 20 53 00", "2026 12 29 18 53 00"),
            (MINUTE, "2026 12 29 19 54 00", "2026 12 29 19 52 00"),
            (SECOND, "2026 12 29 19 53 42", "2026 12 29 19 53 40"),
        ] {
            assert_eq!(labels(&typed(false, field, "f")), up);
            assert_eq!(labels(&typed(false, field, "x")), down);
        }
        assert_eq!(labels(&typed(false, MINUTE, "59zf")), "2026 12 29 19 00 00");
        assert_eq!(labels(&typed(false, SECOND, "59f")), "2026 12 29 19 53 00");
        assert_eq!(labels(&typed(false, HOUR, "1f")), "2026 12 29 02 53 00");
        assert_eq!(labels(&typed(false, HOUR, "00zx")), "2026 12 29 23 53 00");
        assert_eq!(labels(&typed(false, YEAR, "2099zf")), "2000 12 29 19 53 41");
    }

    #[test]
    fn twelve_hours_have_a_field_for_the_half_of_the_day() {
        assert_eq!(labels(&typed(true, HOUR, "")), "2026 12 29 07 53 41 PM");
        for (field, keys, shown, hour) in [
            (HOUR, "12", "12 53 00 PM", "12:53:00"),
            (HOUR, "120000a", "12 00 00 AM", "00:00:00"),
            (HOUR, "5 30 7 p", "05 30 07 PM", "17:30:07"),
            (HOUR, "x", "06 53 00 PM", "18:53:00"),
            (HALF, "a", "07 53 00 AM", "07:53:00"),
            (HALF, "f", "07 53 00 AM", "07:53:00"),
            (HALF, "9", "07 53 41 PM", "19:53:41"),
            (HOUR, "0", "07 53 41 PM", "19:53:41"),
        ] {
            let edit = typed(true, field, keys);
            assert_eq!(labels(&edit)[11..], *shown, "{keys}");
            let [_, _, _, h, m, s] = edit.at(NOW);
            assert_eq!(format!("{h:02}:{m:02}:{s:02}"), hour, "{keys}");
        }
    }

    #[test]
    fn what_was_not_changed_follows_the_clock() {
        let later = [2026, 12, 30, 0, 1, 7];
        let edit = Edit::new(false);
        assert_eq!(edit.command(later), None);
        assert_eq!(edit.at(later), later);
        let date = typed(false, DAY, "24");
        assert_eq!(date.command(later).unwrap(), "2026-12-24 00:01:07");
        let time = typed(false, MINUTE, "10");
        assert_eq!(time.command(later).unwrap(), "2026-12-30 19:10:00");
        let second = typed(false, SECOND, "5");
        assert_eq!(second.command(later).unwrap(), "2026-12-30 19:53:05");
    }

    #[test]
    fn backspace_takes_a_digit_away_and_then_goes_back() {
        let mut edit = Edit { field: YEAR, ..Edit::new(false) };
        play(&mut edit, "202");
        assert_eq!(edit.label(YEAR, NOW), "202_");
        edit.backspace(NOW);
        assert_eq!(edit.label(YEAR, NOW), "20__");
        edit.backspace(NOW);
        edit.backspace(NOW);
        assert_eq!((edit.label(YEAR, NOW), edit.date), ("2026".into(), None));
        assert_eq!(edit.field, YEAR);
        edit.turn(false, NOW);
        assert_eq!(edit.field, SECOND);
        edit.backspace(NOW);
        assert_eq!(edit.field, MINUTE);
        play(&mut edit, "cccc");
        assert_eq!(edit.field, DAY);
        edit.backspace(NOW);
        assert_eq!(edit.field, MONTH);
    }

    #[cfg(feature = "device")]
    #[test]
    fn enter_sets_the_time_and_esc_leaves_it() {
        let mut edit = Edit::new(false);
        assert_eq!(edit.typed(TypedEvent::Enter), Some(Exit::Save(String::new())));
        assert!(edit.set().is_none());
        for ch in "20271".chars() {
            assert_eq!(edit.typed(TypedEvent::Char(ch)), None);
        }
        assert_eq!(edit.key(FlipperKey::Run), Some(Exit::Save(String::new())));
        assert_eq!(edit.date.map(|[year, month, _]| (year, month)), Some((2027, 1)));
        assert_eq!(edit.typed(TypedEvent::Down), None);
        assert_eq!(edit.date.map(|[_, month, _]| month), Some(12));
        assert!(edit.set().is_some());
        for key in [TypedEvent::Esc, TypedEvent::F4] {
            assert_eq!(edit.typed(key), Some(Exit::Cancel));
        }
        assert_eq!(edit.key(FlipperKey::Escape), Some(Exit::Cancel));
    }

    #[test]
    fn the_name_of_the_day_is_right() {
        for (date, name) in [
            ([2000, 1, 1], "SAT"),
            ([2024, 2, 29], "THU"),
            ([2026, 12, 29], "TUE"),
            ([2099, 12, 31], "THU"),
        ] {
            let [year, month, day] = date;
            assert_eq!(weekday(year, month, day), name, "{date:?}");
        }
    }
}
