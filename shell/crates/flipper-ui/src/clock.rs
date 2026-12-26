//! The clock in the status bar.

use std::fmt;

const SHOW: &str = "show_clock";
const FORMAT: &str = "clock_format";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Time {
    pub hour: u8,
    pub minute: u8,
    pub twelve: bool,
}

impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { hour, minute, twelve } = *self;
        if twelve {
            let half = if hour < 12 { "AM" } else { "PM" };
            write!(f, "{}:{minute:02} {half}", (hour + 11) % 12 + 1)
        } else {
            write!(f, "{hour:02}:{minute:02}")
        }
    }
}

impl Time {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (time, half) = match text.split_once(' ') {
            Some((time, "AM")) => (time, Some(0)),
            Some((time, "PM")) => (time, Some(12)),
            Some(_) => return None,
            None => (text, None),
        };
        let (hour, minute) = time.split_once(':')?;
        let (hour, minute): (u8, u8) = (hour.parse().ok()?, minute.parse().ok()?);
        let hour = match half {
            Some(half) if (1..=12).contains(&hour) => hour % 12 + half,
            None if hour < 24 => hour,
            _ => return None,
        };
        (minute < 60).then_some(Self { hour, minute, twelve: half.is_some() })
    }
}

pub fn local() -> Option<Time> {
    // SAFETY: `now` and `tm` are distinct, initialized stack variables. `tzset` picks up
    // a changed time zone.
    let tm = unsafe {
        tzset();
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return None;
        }
        tm
    };
    Some(Time { hour: tm.tm_hour as u8, minute: tm.tm_min as u8, twelve: twelve_hour() })
}

extern "C" {
    fn tzset();
}

/// Minutes since 1970. It changes when `local` does, in every time zone.
pub(crate) fn minute() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() / 60)
}

pub fn shown() -> bool {
    crate::xdg::read_pref(SHOW).is_none_or(|saved| saved.trim() != "off")
}

pub fn toggle() {
    save(SHOW, if shown() { "off\n" } else { "on\n" });
}

pub fn twelve_hour() -> bool {
    crate::xdg::read_pref(FORMAT).is_some_and(|saved| saved.trim() == "12h")
}

pub fn toggle_format() {
    save(FORMAT, if twelve_hour() { "24h\n" } else { "12h\n" });
}

fn save(pref: &str, value: &str) {
    if let Err(e) = crate::xdg::write_pref(pref, value) {
        eprintln!("clock          {pref} not saved: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_reads_back_as_it_was_written() {
        for (hour, minute, long, short) in [
            (0, 0, "00:00", "12:00 AM"),
            (9, 5, "09:05", "9:05 AM"),
            (12, 30, "12:30", "12:30 PM"),
            (23, 59, "23:59", "11:59 PM"),
        ] {
            for (twelve, text) in [(false, long), (true, short)] {
                let time = Time { hour, minute, twelve };
                assert_eq!(time.to_string(), text);
                assert_eq!(Time::parse(text), Some(time));
            }
        }
        for bad in ["", "12", "24:00", "12:60", "-1:30", "a:b", "0:10 AM", "13:00 PM", "1:00 XM"] {
            assert_eq!(Time::parse(bad), None, "{bad}");
        }
    }
}
