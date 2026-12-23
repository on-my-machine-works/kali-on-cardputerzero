//! Bluetooth LE scans through BlueZ. If Bluetooth is off, a scan turns it on, and
//! [`release`] turns it off again.

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use cz_runner::Spec;
use serde_json::Value;

use crate::parse::{RadioType, Sighting};

pub const FIXTURE: &str = "wardrive/bt_objects.json";

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Bt {
    #[default]
    Checking,
    On,
    Off,
    Missing,
    /// Stealth, until you ask for a scan.
    Waiting,
    /// Passive.
    Locked,
}

impl Bt {
    pub fn note(self) -> Option<&'static str> {
        match self {
            Bt::Checking | Bt::On => None,
            Bt::Off => Some("off"),
            Bt::Missing => Some("no radio"),
            Bt::Waiting => Some("not scanned"),
            Bt::Locked => Some("locked"),
        }
    }
}

/// `$1` is the marker that says Bluetooth was off before. BlueZ gives a signal strength only
/// for what the running scan heard, so the devices are read before the scan ends.
const SCAN: &str = r#"
case $(busctl get-property org.bluez /org/bluez/hci0 org.bluez.Adapter1 Powered 2>/dev/null) in
    "b true") ;;
    "b false") : > "$1"; bluetoothctl power on >/dev/null 2>&1; sleep 1 ;;
    *) exit 3 ;;
esac
bluetoothctl --timeout 5 scan le >/dev/null 2>&1 &
sleep 4
busctl --json=short --timeout=3 call org.bluez / org.freedesktop.DBus.ObjectManager GetManagedObjects
wait
"#;

const RELEASE: &str = r#"[ -n "$(bluetoothctl devices Connected)" ] || bluetoothctl power off"#;

/// Not in `$XDG_RUNTIME_DIR`, which is another one for each start of the app.
fn marker() -> PathBuf {
    cz_hub::default_path().with_file_name("cz-wardrive-bt-was-off")
}

pub fn scan_spec() -> Spec {
    Spec::new("sh")
        .no_scope()
        .args(["-c", SCAN, "cz-wardrive-bt"])
        .arg(marker().display().to_string())
        .fixture(FIXTURE)
}

/// In its own process group, so that it goes on when czctl freezes the app or the app exits.
pub fn release() {
    if std::fs::remove_file(marker()).is_err() {
        return;
    }
    let child = Command::new("sh")
        .args(["-c", RELEASE])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    if let Ok(mut child) = child {
        std::thread::spawn(move || child.wait());
    }
}

pub fn parse_objects(json: &str) -> (Bt, Vec<Sighting>) {
    let reply: Value = serde_json::from_str(json).unwrap_or_default();
    let Some(objects) = reply["data"][0].as_object() else {
        return (Bt::Missing, Vec::new());
    };
    let bt = match objects
        .values()
        .find_map(|o| o["org.bluez.Adapter1"]["Powered"]["data"].as_bool())
    {
        Some(true) => Bt::On,
        Some(false) => Bt::Off,
        None => Bt::Missing,
    };
    let devices = objects.values().filter_map(|o| {
        let device = &o["org.bluez.Device1"];
        let rssi = device["RSSI"]["data"].as_i64()?;
        let mac = device["Address"]["data"].as_str()?;
        let name = device["Name"]["data"].as_str().unwrap_or_default();
        Some(Sighting {
            mac: mac.to_ascii_uppercase(),
            name: name.chars().filter(|c| !c.is_control()).collect(),
            auth_mode: "[BTLE]".into(),
            channel: 0,
            freq_mhz: 2402,
            rssi: rssi as i32,
            radio: RadioType::Ble,
            first_seen: String::new(),
            last_seen: String::new(),
            lat: None,
            lon: None,
            alt_m: None,
            hdop: None,
            hits: 1,
            watch_hit: false,
        })
    });
    (bt, devices.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_scan_heard_is_a_sighting() {
        let json = cz_runner::fixture::read_fixture(FIXTURE).unwrap();
        let (bt, devices) = parse_objects(&json);
        assert_eq!(bt, Bt::On);
        let mut got: Vec<_> = devices
            .iter()
            .map(|d| (d.mac.as_str(), d.name.as_str(), d.rssi))
            .collect();
        got.sort();
        assert_eq!(
            got,
            [
                ("10:20:30:40:50:01", "WatchTag-01", -58),
                ("10:20:30:40:50:02", "Earbuds-LE", -74),
                ("10:20:30:40:50:03", "Sensor-Temp", -86),
                ("10:20:30:40:50:04", "", -98),
            ],
            "the paired headset has no signal: it is not here"
        );
    }

    #[test]
    fn says_why_nothing_was_found() {
        let off = r#"{"data":[{"/org/bluez/hci0":{"org.bluez.Adapter1":{"Powered":{"type":"b","data":false}}}}]}"#;
        assert_eq!(parse_objects(off), (Bt::Off, Vec::new()));
        for none in ["", "not json", r#"{"data":[{}]}"#] {
            assert_eq!(parse_objects(none), (Bt::Missing, Vec::new()), "{none}");
        }
    }
}
