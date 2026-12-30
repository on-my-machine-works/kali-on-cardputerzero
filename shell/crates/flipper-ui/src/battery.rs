//! The battery pack as the fuel gauge last announced it.
//!
//! Every read of the gauge's sysfs is an I2C transaction: the bq27xxx driver caches
//! only capacity and flags, and goes to the chip for temperature, power, current and
//! the rest each time, on the bus the Type-C controller needs during an attach. So
//! nothing here reads it. The kernel builds each `power_supply` uevent from every
//! property at once, whoever listens, and that snapshot is kept.
//!
//! The gauge announces a change in capacity, flags or charging state, found on its
//! own poll or half a second after the charger reports one. Between those the
//! numbers stand still. The one read of the gauge is at startup, through its
//! `uevent` file, which costs what one announcement does.
//!
//! On the CardputerZero a Cap can block the gauge's bus. A read then takes seconds, or
//! gives zeros that look like an empty pack, so every read is off the caller's thread
//! and a snapshot like that is dropped (see [`judge`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use crate::i2c_bus::Fault;
use crate::netlink::Socket;

/// `NETLINK_KOBJECT_UEVENT`, and its one group: the kernel's own broadcast.
const KOBJECT_UEVENT: libc::c_int = 15;
const UEVENT_KERNEL: u32 = 1;

const SUPPLIES: &str = "/sys/class/power_supply";

/// A snapshot, by the property's sysfs name: `capacity`, `status`, `temp`, ...
pub type Props = HashMap<String, String>;

fn cell() -> &'static Mutex<Option<Arc<Props>>> {
    static LATEST: OnceLock<Mutex<Option<Arc<Props>>>> = OnceLock::new();
    LATEST.get_or_init(|| Mutex::new(None))
}

/// The pack's last snapshot, or None with no gauge. The first call starts the
/// listener, which reads the gauge once.
pub fn latest() -> Option<Arc<Props>> {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(start);
    cell().lock().ok()?.clone()
}

/// Re-read the pack's `uevent` file on demand (used by the 2s `Battery info` detail
/// poller on gauges like TI BQ27220 that do not emit uevents until integer SoC `%`
/// changes).
pub fn refresh() -> Option<Arc<Props>> {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(start);
    if let Some(fresh) = read_pack() {
        take(fresh, false);
    }
    cell().lock().ok()?.clone()
}

/// A read of `capacity` makes the bq27xxx driver, which polls every 360 s, refresh its
/// cache and announce a change. On a thread, and one at a time: the driver asks the
/// chip in the caller's.
pub fn touch_cache() {
    static STARTED: OnceLock<()> = OnceLock::new();
    static TOUCHING: AtomicBool = AtomicBool::new(false);
    STARTED.get_or_init(start);
    if TOUCHING.swap(true, Ordering::AcqRel) {
        return;
    }
    let touch = || {
        if let Some(dir) = pack_dir() {
            let _ = std::fs::read_to_string(dir.join("capacity"));
        }
        TOUCHING.store(false, Ordering::Release);
    };
    if thread::Builder::new().name("touch-battery".into()).spawn(touch).is_err() {
        TOUCHING.store(false, Ordering::Release);
    }
}

/// One property of the last snapshot.
pub fn prop(name: &str) -> Option<String> {
    latest()?.get(name).cloned()
}

/// One property, as a number.
pub fn num(name: &str) -> Option<i64> {
    prop(name)?.parse().ok()
}

fn store(props: Option<Props>) {
    if let Ok(mut held) = cell().lock() {
        *held = props.map(Arc::new);
    }
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Keep,
    /// Empty at once: true only if the gauge still says so when it is asked again.
    Again,
    Drop(String),
}

/// Whether a snapshot can be the pack's. With the bus's data line held low the gauge
/// reads as an empty pack at 0 V, and with the clock held low as one with no charge
/// level. A pack at 0 % still has a voltage.
fn judge(
    last: Option<&Props>,
    fresh: &Props,
    asked_again: bool,
    bus: impl FnOnce() -> Option<Fault>,
) -> Verdict {
    let num = |props: &Props, name: &str| props.get(name)?.parse::<i64>().ok();
    let no_voltage = num(fresh, "voltage_now") == Some(0);
    let level = num(fresh, "capacity");
    if !no_voltage && level.is_some_and(|level| level > 0) {
        return Verdict::Keep;
    }
    if let Some(fault) = bus() {
        return Verdict::Drop(fault.to_string());
    }
    if no_voltage {
        return Verdict::Drop("the gauge says 0 V".into());
    }
    // The driver keeps its last answer for 5 s, so for as long after a fault.
    let was = last.and_then(|last| num(last, "capacity"));
    match level {
        Some(_) if !asked_again && was.is_some_and(|was| was > 5) => Verdict::Again,
        _ => Verdict::Keep,
    }
}

/// Keep `fresh` in place of the last snapshot unless it cannot be true. False: ask the
/// gauge again.
fn take(fresh: Props, asked_again: bool) -> bool {
    static DROPPED: Mutex<Option<String>> = Mutex::new(None);
    let last = cell().lock().ok().and_then(|held| held.clone());
    let verdict = judge(last.as_deref(), &fresh, asked_again, crate::i2c_bus::fault);
    let why = match verdict {
        Verdict::Again => return false,
        Verdict::Keep => {
            store(Some(fresh));
            None
        }
        Verdict::Drop(why) => Some(why),
    };
    // Said once, however many readings follow.
    let mut dropped = DROPPED.lock().unwrap_or_else(|e| e.into_inner());
    if *dropped != why {
        match &why {
            Some(why) => eprintln!("battery        reading dropped, last one kept: {why}"),
            None => eprintln!("battery        readings are good again"),
        }
        *dropped = why;
    }
    true
}

/// [`take`], and the second question to the gauge. Only on the listener's thread.
fn take_or_ask_again(fresh: Props) {
    if take(fresh, false) {
        return;
    }
    thread::sleep(Duration::from_secs(6));
    if let Some(fresh) = read_pack() {
        take(fresh, true);
    }
}

/// How long the first call waits for the gauge, which takes about 20 ms.
const FIRST_READ: Duration = Duration::from_millis(200);

fn start() {
    let (read, first) = mpsc::channel::<()>();
    let spawned = thread::Builder::new().name("watch-battery".into()).spawn(move || {
        // Subscribed before the gauge is read, so an announcement in between is not lost.
        let socket = Socket::subscribe(KOBJECT_UEVENT, UEVENT_KERNEL);
        if let Some(fresh) = read_pack() {
            take(fresh, false);
        }
        drop(read);
        let socket = match socket {
            Ok(socket) => socket,
            Err(e) => {
                eprintln!("battery        no uevents, not following: {e}");
                return;
            }
        };
        let mut buf = vec![0u8; 8192];
        loop {
            let got = match socket.recv(&mut buf) {
                Ok(got) => got,
                // A burst overran the socket: what was dropped is older than what
                // comes next, so carry on.
                Err(e) if e.raw_os_error() == Some(libc::ENOBUFS) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return,
            };
            match pack_event(&buf[..got]) {
                Some(Event::Changed(props)) => take_or_ask_again(props),
                Some(Event::Removed) => store(None),
                None => {}
            }
        }
    });
    match spawned {
        // An answer or the end of the read, whichever is first.
        Ok(_) => drop(first.recv_timeout(FIRST_READ)),
        Err(e) => eprintln!("battery        no thread, not following: {e}"),
    }
}

/// The gauge's directory: the one supply whose type is Battery. Its driver has been
/// called both bq28z610 and bq28z620 (and bq27220-0 on CardputerZero). `type` comes
/// from the driver's description, not the chip.
fn pack_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    if let Some(cached) = DIR.get() {
        if cached.is_some() {
            return cached.clone();
        }
    }
    let found =
        std::fs::read_dir(SUPPLIES).ok()?.flatten().map(|e| e.path()).find(|dir| {
            std::fs::read_to_string(dir.join("type")).is_ok_and(|t| t.trim() == "Battery")
        });
    if found.is_some() {
        let _ = DIR.set(found.clone());
    }
    found
}

fn round_ma(ua: i64) -> i32 {
    let half = if ua >= 0 { 500 } else { -500 };
    ((ua + half) / 1_000) as i32
}

/// Reads only the two registers rather than the full 16-property `uevent` file.
pub fn live_power_flow() -> (Option<i32>, Option<i32>) {
    pack_dir().map_or((None, None), |dir| live_power_flow_in(&dir))
}

fn live_power_flow_in(dir: &Path) -> (Option<i32>, Option<i32>) {
    let read_i64 = |field: &str| -> Option<i64> {
        std::fs::read_to_string(dir.join(field)).ok()?.trim().parse().ok()
    };
    let i = read_i64("current_now");
    let v = read_i64("voltage_now");
    let ma = i.map(round_ma);
    if let (Some(i), Some(v)) = (i, v) {
        return (Some(((i * v) / 1_000_000_000) as i32), ma);
    }
    let uw = read_i64("power_avg");
    let mw = uw.map(|uw| (uw / 1_000) as i32);
    let ma = ma.or_else(|| match (uw, v) {
        (Some(uw), Some(v)) if v > 0 => Some(round_ma(uw * 1_000_000 / v)),
        _ => None,
    });
    (mw, ma)
}

fn read_pack() -> Option<Props> {
    read_uevent_file(&pack_dir()?)
}

fn read_uevent_file(dir: &Path) -> Option<Props> {
    let text = std::fs::read_to_string(dir.join("uevent")).ok()?;
    Some(props(text.lines().map(str::as_bytes)))
}

/// `POWER_SUPPLY_CAPACITY=87` and the like, by sysfs name: `capacity`.
fn props<'a>(fields: impl Iterator<Item = &'a [u8]>) -> Props {
    fields
        .filter_map(|field| std::str::from_utf8(field).ok())
        .filter_map(|field| field.strip_prefix("POWER_SUPPLY_"))
        .filter_map(|field| field.split_once('='))
        .map(|(key, value)| (key.to_ascii_lowercase(), value.to_string()))
        .collect()
}

#[derive(Debug, PartialEq)]
enum Event {
    Changed(Props),
    Removed,
}

/// What a uevent says about the pack, or None for anything else.
fn pack_event(message: &[u8]) -> Option<Event> {
    let fields = || message.split(|b| *b == 0);
    let has = |want: &[u8]| fields().any(|field| field == want);
    if !has(b"SUBSYSTEM=power_supply") || !has(b"POWER_SUPPLY_TYPE=Battery") {
        return None;
    }
    if has(b"ACTION=remove") {
        return Some(Event::Removed);
    }
    Some(Event::Changed(props(fields())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(fields: &[&str]) -> Vec<u8> {
        fields.iter().flat_map(|f| f.bytes().chain([0])).collect()
    }

    #[test]
    fn a_pack_announcement_is_its_properties() {
        let message = event(&[
            "change@/devices/platform/i2c/bq28z620-0/power_supply/bq28z620-0",
            "ACTION=change",
            "SUBSYSTEM=power_supply",
            "POWER_SUPPLY_NAME=bq28z620-0",
            "POWER_SUPPLY_TYPE=Battery",
            "POWER_SUPPLY_STATUS=Discharging",
            "POWER_SUPPLY_CAPACITY=87",
            "POWER_SUPPLY_TEMP=312",
            "POWER_SUPPLY_POWER_AVG=-2412000",
        ]);
        let Some(Event::Changed(p)) = pack_event(&message) else { panic!() };
        assert_eq!(p["capacity"], "87");
        assert_eq!(p["status"], "Discharging");
        assert_eq!(p["temp"], "312");
        assert_eq!(p["power_avg"], "-2412000");
        assert!(!p.contains_key("action"));
    }

    #[test]
    fn the_charger_and_other_subsystems_are_not_the_pack() {
        let charger = event(&[
            "ACTION=change",
            "SUBSYSTEM=power_supply",
            "POWER_SUPPLY_TYPE=USB",
            "POWER_SUPPLY_ONLINE=1",
        ]);
        let typec = event(&["ACTION=change", "SUBSYSTEM=typec"]);
        assert_eq!(pack_event(&charger), None);
        assert_eq!(pack_event(&typec), None);
        let gone = event(&["ACTION=remove", "SUBSYSTEM=power_supply", "POWER_SUPPLY_TYPE=Battery"]);
        assert_eq!(pack_event(&gone), Some(Event::Removed));
    }

    fn snapshot(fields: &[(&str, &str)]) -> Props {
        fields.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn zeros_from_a_blocked_bus_are_not_an_empty_pack() {
        let last = snapshot(&[("capacity", "87"), ("voltage_now", "3900000")]);
        let zeros = snapshot(&[("capacity", "0"), ("voltage_now", "0"), ("temp", "-2731")]);
        let drop = |why: &str| Verdict::Drop(why.into());
        let sda = || Some(Fault::Sda);
        assert_eq!(judge(Some(&last), &zeros, false, sda), drop("i2c-1 SDA held low"));
        assert_eq!(judge(None, &zeros, true, sda), drop("i2c-1 SDA held low"));
        // The bus was freed after the read.
        assert_eq!(judge(Some(&last), &zeros, true, || None), drop("the gauge says 0 V"));
        // The level is still the driver's, the voltage is not.
        let half = snapshot(&[("capacity", "87"), ("voltage_now", "0")]);
        assert_eq!(judge(Some(&last), &half, false, sda), drop("i2c-1 SDA held low"));
        // With the clock held low the driver leaves out what it could not read.
        let none = snapshot(&[("status", "Discharging")]);
        let scl = judge(Some(&last), &none, false, || Some(Fault::Scl));
        assert_eq!(scl, drop("i2c-1 SCL stuck / timeout"));
    }

    #[test]
    fn a_low_pack_is_believed() {
        let never = || panic!("a plain reading costs no look at the bus");
        let low = snapshot(&[("capacity", "4"), ("voltage_now", "3300000")]);
        assert_eq!(judge(None, &low, false, never), Verdict::Keep);

        let empty = snapshot(&[("capacity", "0"), ("voltage_now", "3100000")]);
        let ok = || None;
        assert_eq!(judge(Some(&low), &empty, false, ok), Verdict::Keep, "from 4 % to 0 %");
        assert_eq!(judge(None, &empty, false, ok), Verdict::Keep);
        // From 87 % to 0 % only when the gauge says it twice.
        let last = snapshot(&[("capacity", "87"), ("voltage_now", "3900000")]);
        assert_eq!(judge(Some(&last), &empty, false, ok), Verdict::Again);
        assert_eq!(judge(Some(&last), &empty, true, ok), Verdict::Keep);
        // A gauge that has no level or no voltage to say.
        let other = snapshot(&[("status", "Full")]);
        assert_eq!(judge(None, &other, false, ok), Verdict::Keep);
    }

    #[test]
    fn the_uevent_file_reads_the_same_way() {
        let dir = std::env::temp_dir().join(format!("flipper-battery-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("uevent"),
            "POWER_SUPPLY_NAME=bq28z620-0\nPOWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_CAPACITY=5\n",
        )
        .unwrap();
        let p = read_uevent_file(&dir).unwrap();
        assert_eq!((p["capacity"].as_str(), p["type"].as_str()), ("5", "Battery"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn live_power_flow_reads_mw_and_ma_with_fallbacks() {
        let dir = std::env::temp_dir().join(format!("flipper-power-flow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(dir.join("current_now"), "-176800\n").unwrap();
        std::fs::write(dir.join("voltage_now"), "3800000\n").unwrap();
        assert_eq!(live_power_flow_in(&dir), (Some(-671), Some(-177)));

        std::fs::write(dir.join("current_now"), "849600\n").unwrap();
        assert_eq!(live_power_flow_in(&dir), (Some(3228), Some(850)));

        std::fs::remove_file(dir.join("current_now")).unwrap();
        std::fs::write(dir.join("power_avg"), "-760000\n").unwrap();
        assert_eq!(live_power_flow_in(&dir), (Some(-760), Some(-200)));

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
