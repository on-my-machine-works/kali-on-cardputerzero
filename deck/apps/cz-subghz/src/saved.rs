//! Finds and reads the captures that this app saved, and the same formats from other tools.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cz_cap::loot;
use serde::Deserialize;

use crate::bands::{encode_hex, BandPreset, FifoPacket};
use crate::ook::{OokBurst, PulsePair, NO_RSSI};
use crate::replay::Capture;

pub const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_FILES: usize = 256;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Format {
    Ook,
    Sub,
    Json,
}

impl Format {
    fn of(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "ook" => Some(Self::Ook),
            "sub" => Some(Self::Sub),
            "json" => Some(Self::Json),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ook => "OOK pulses",
            Self::Sub => "RAW timings",
            Self::Json => "FSK frames",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedFile {
    pub path: PathBuf,
    pub format: Format,
    pub bytes: u64,
    modified: SystemTime,
}

impl SavedFile {
    pub fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        name.chars().map(|c| if c.is_control() { '?' } else { c }).collect()
    }
}

/// The captures in `dirs`, the newest one first.
pub fn list(dirs: &[&Path]) -> Vec<SavedFile> {
    let mut found: Vec<SavedFile> = dirs
        .iter()
        .filter(|dir| fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()))
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let format = Format::of(&path)?;
            // This does not follow a link.
            let meta = entry.metadata().ok().filter(|m| m.is_file())?;
            let hidden = entry.file_name().as_encoded_bytes().starts_with(b".");
            (!hidden).then(|| SavedFile {
                path,
                format,
                bytes: meta.len(),
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            })
        })
        .collect();
    found.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.path.cmp(&a.path)));
    found.truncate(MAX_FILES);
    found
}

pub fn load(path: &Path) -> Result<Vec<Capture>, String> {
    let format = Format::of(path).ok_or("Not a capture")?;
    let bytes = loot::read_bounded_nofollow(path, MAX_FILE_BYTES).map_err(|e| e.to_string())?;
    let found = match format {
        Format::Json => parse_json(&bytes)?,
        Format::Ook => parse_ook(&String::from_utf8_lossy(&bytes))?,
        Format::Sub => vec![parse_sub(&String::from_utf8_lossy(&bytes))?],
    };
    if found.is_empty() {
        return Err("Nothing in this file".into());
    }
    Ok(found)
}

fn burst(freq_hz: u32, rssi_dbm: i16, pulses: Vec<PulsePair>, ts: String) -> Capture {
    let band = BandPreset::of_freq(freq_hz);
    Capture::Burst(Box::new(OokBurst::from_pulses(band, freq_hz, rssi_dbm, pulses, ts)))
}

/// The pulse text of `rtl_433`. It can hold many packages, and the FSK ones are left out.
pub fn parse_ook(text: &str) -> Result<Vec<Capture>, String> {
    struct Package {
        freq_hz: u32,
        rssi_dbm: i16,
        pulses: Vec<PulsePair>,
    }
    let mut open: Option<Package> = None;
    let mut found = Vec::new();
    // The time becomes part of a file name when the burst is saved again.
    let mut ts = String::new();
    let mut close = |open: &mut Option<Package>, ts: &str| {
        if let Some(p) = open.take().filter(|p| !p.pulses.is_empty()) {
            found.push(burst(p.freq_hz, p.rssi_dbm, p.pulses, ts.into()));
        }
    };
    for line in text.lines().map(str::trim) {
        let Some(header) = line.strip_prefix(';') else {
            let mut parts = line.split_whitespace().map(str::parse::<u32>);
            let (Some(package), Some(Ok(mark_us)), Some(Ok(gap_us)), None) =
                (&mut open, parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            package.pulses.push(PulsePair { mark_us, gap_us });
            continue;
        };
        let mut words = header.split_whitespace();
        let name = words.next().unwrap_or_default();
        let value = words.next().unwrap_or_default();
        match name {
            "timescale" if value != "1us" => return Err(format!("Unknown time scale {value}")),
            "created" => {
                let safe = |c: &char| c.is_ascii_alphanumeric() || *c == ':';
                ts = value.chars().filter(safe).take(24).collect();
            }
            "ook" => {
                close(&mut open, &ts);
                open = Some(Package { freq_hz: 0, rssi_dbm: NO_RSSI, pulses: Vec::new() });
            }
            "fsk" | "end" => close(&mut open, &ts),
            _ => {}
        }
        let Some(package) = &mut open else {
            continue;
        };
        match name {
            "freq1" | "centerfreq" if package.freq_hz == 0 => {
                package.freq_hz = value.parse().unwrap_or(0);
            }
            "rssi" => {
                package.rssi_dbm = value.parse::<f32>().map_or(NO_RSSI, |dbm| dbm.round() as i16);
            }
            _ => {}
        }
    }
    close(&mut open, &ts);
    Ok(found)
}

/// A raw `.sub` recording: `+` is the carrier and `-` is silence, both in microseconds.
pub fn parse_sub(text: &str) -> Result<Capture, String> {
    let mut freq_hz = 0;
    let mut runs: Vec<i64> = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Frequency" => freq_hz = value.parse().map_err(|_| "No valid frequency")?,
            "Protocol" if value != "RAW" => return Err("Only RAW .sub files work".into()),
            "Preset" if !value.contains("Ook") => return Err("This .sub is not OOK".into()),
            "RAW_Data" => {
                for word in value.split_whitespace() {
                    let us = i64::from(word.parse::<i32>().map_err(|_| "Damaged RAW_Data")?);
                    // Other tools break a long time in two, also where the line ends.
                    match runs.last_mut() {
                        Some(last) if last.signum() == us.signum() => *last += us,
                        _ if us != 0 => runs.push(us),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let from = runs.iter().position(|us| *us > 0).ok_or("No RAW timings")?;
    let us = |v: Option<&i64>| v.map_or(0, |us| us.unsigned_abs().min(u32::MAX.into()) as u32);
    let pulses = runs[from..]
        .chunks(2)
        .map(|pair| PulsePair { mark_us: us(pair.first()), gap_us: us(pair.get(1)) })
        .collect();
    Ok(burst(freq_hz, NO_RSSI, pulses, String::new()))
}

/// One frame, or a snapshot with all frames of a list.
pub fn parse_json(bytes: &[u8]) -> Result<Vec<Capture>, String> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum File {
        Snapshot { packets: Vec<FifoPacket> },
        Frame(FifoPacket),
    }
    let frames = match serde_json::from_slice(bytes) {
        Ok(File::Snapshot { packets }) => packets,
        Ok(File::Frame(frame)) => vec![frame],
        Err(_) => return Err("No frames in this file".into()),
    };
    let checked = |mut p: FifoPacket| {
        p.band = BandPreset::of_freq(p.freq_hz);
        p.payload_hex = encode_hex(&p.payload);
        Capture::Frame(p)
    };
    Ok(frames.into_iter().map(checked).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ook::{demo_ook_bursts, format_rtl433_ook, format_subghz_raw_sub};
    use crate::{mock_packets, FifoPreset};
    use std::os::unix::fs::symlink;

    fn only_burst(found: Vec<Capture>) -> OokBurst {
        match <[Capture; 1]>::try_from(found) {
            Ok([Capture::Burst(b)]) => *b,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn own_files_come_back_as_they_were() {
        for band in BandPreset::ALL {
            for saved in demo_ook_bursts(band) {
                let b = only_burst(parse_ook(&format_rtl433_ook(&saved)).unwrap());
                assert_eq!((b.freq_hz, b.band, &b.pulses), (saved.freq_hz, band, &saved.pulses));
                assert_eq!((b.rssi_dbm(), b.ts), (Some(saved.peak_rssi_dbm), saved.ts.clone()));
                assert_eq!(b.profile, saved.profile);

                let b = only_burst(vec![parse_sub(&format_subghz_raw_sub(&saved)).unwrap()]);
                assert_eq!((b.freq_hz, b.band, &b.pulses), (saved.freq_hz, band, &saved.pulses));
                assert_eq!(b.rssi_dbm(), None, "the format has no level");
            }
        }
        let frames = mock_packets(BandPreset::Mhz868, FifoPreset::Fsk2_4k8);
        let one = serde_json::to_vec(&frames[1]).unwrap();
        assert_eq!(parse_json(&one).unwrap(), [Capture::Frame(frames[1].clone())]);
        let snapshot = serde_json::json!({ "band": "Mhz868", "live_dbm": [-90], "packets": frames });
        let found = parse_json(snapshot.to_string().as_bytes()).unwrap();
        assert_eq!(found, frames.into_iter().map(Capture::Frame).collect::<Vec<_>>());
    }

    #[test]
    fn a_sub_file_joins_times_over_the_ends_of_lines() {
        let text = "Filetype: SubGhz RAW File\nVersion: 1\nFrequency: 315000000\n\
                    Preset: FuriHalSubGhzPresetOok270Async\nProtocol: RAW\n\
                    RAW_Data: -900 -100 300 60 -500\r\n\
                    RAW_Data: -400 0 -50 700\nRAW_Data: 20 -80 40\n";
        let b = only_burst(vec![parse_sub(text).unwrap()]);
        assert_eq!((b.freq_hz, b.band), (315_000_000, BandPreset::Mhz315));
        let pairs: Vec<_> = b.pulses.iter().map(|p| (p.mark_us, p.gap_us)).collect();
        assert_eq!(pairs, [(360, 950), (720, 80), (40, 0)]);

        for (from, to, why) in [
            ("Ook270Async", "2FSKDev238Async", "not OOK"),
            ("Protocol: RAW", "Protocol: Princeton", "Only RAW"),
            ("300 60", "3x0 60", "Damaged"),
            ("315000000", "many", "frequency"),
            ("RAW_Data", "Other_Data", "No RAW"),
        ] {
            let e = parse_sub(&text.replace(from, to)).unwrap_err();
            assert!(e.contains(why), "{e}");
        }
    }

    #[test]
    fn an_ook_file_can_hold_many_packages() {
        let text = ";pulse data\n;version 1\n;timescale 1us\n;created ../../x 12:30:01Z\n\
                    ;ook 2 pulses\n;freq1 433900000\n;centerfreq 433920000\n;rssi -7.4 dB\n\
                    400 800\n800 400\nbad line\n1 2 3\n\
                    ;fsk 2 pulses\n;freq1 1\n50 60\n;end\n5 5\n;ook 1 pulses\n300 0\n";
        let found = parse_ook(text).unwrap();
        let [Capture::Burst(a), Capture::Burst(b)] = &found[..] else {
            panic!("{found:?}");
        };
        assert_eq!((a.pulses.len(), a.freq_hz, a.rssi_dbm()), (2, 433_900_000, Some(-7)));
        assert_eq!(a.ts, "x", "nothing that is a path");
        assert_eq!((b.pulses.len(), b.freq_hz, b.rssi_dbm()), (1, 0, None));
        assert!(parse_ook(&text.replace("1us", "4us")).is_err());
        assert!(parse_ook("400 800\n").unwrap().is_empty());
    }

    #[test]
    fn a_file_can_hold_any_time() {
        let b = only_burst(parse_ook(&format!(";ook\n{}", "4294967295 7295\n".repeat(5))).unwrap());
        assert_eq!((b.profile.te_us, b.profile.baud_est), (u32::MAX, 0));
    }

    #[test]
    fn the_list_is_bounded_and_follows_no_link() {
        let base = std::env::temp_dir().join(format!("cz-subghz-saved-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (dir, other) = (base.join("session"), base.join("shared"));
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&other).unwrap();
        let burst = &demo_ook_bursts(BandPreset::Mhz433)[0];
        let write = |path: PathBuf, text: &str, at: u64| {
            fs::write(&path, text).unwrap();
            let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(at);
            fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
        };
        write(dir.join("old.ook"), &format_rtl433_ook(burst), 10);
        write(other.join("new.SUB"), &format_subghz_raw_sub(burst), 30);
        write(dir.join("empty.json"), "{\"packets\": []}", 20);
        write(dir.join("big.sub"), &" ".repeat(MAX_FILE_BYTES as usize + 1), 5);
        write(dir.join(".hidden.ook"), "", 40);
        write(dir.join("notes.txt"), "", 40);
        fs::create_dir(dir.join("folder.ook")).unwrap();
        symlink(dir.join("old.ook"), dir.join("link.ook")).unwrap();
        symlink(&other, base.join("linked")).unwrap();

        let files = list(&[&dir, &other, &base.join("linked"), &base.join("none")]);
        let names: Vec<_> = files.iter().map(SavedFile::name).collect();
        assert_eq!(names, ["new.SUB", "empty.json", "old.ook", "big.sub"]);
        assert_eq!(load(&files[0].path).unwrap().len(), 1);
        assert_eq!(load(&files[1].path).unwrap_err(), "Nothing in this file");
        assert_eq!(load(&files[2].path).unwrap().len(), 1);
        assert!(load(&files[3].path).unwrap_err().contains("limit"));
        assert!(load(&dir.join("link.ook")).is_err());
        assert!(load(&dir.join("gone.ook")).is_err());

        let fifo = std::ffi::CString::new(dir.join("pipe.sub").to_str().unwrap()).unwrap();
        // SAFETY: `fifo` is a valid C string.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(load(&dir.join("pipe.sub")).is_err(), "it does not wait for a writer");
        let _ = fs::remove_dir_all(&base);
    }
}
