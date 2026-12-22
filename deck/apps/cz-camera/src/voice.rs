//! Voice memos: 16 kHz mono Opus, through the `libsndfile` that `pw-cat` already needs.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::RawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub const RATE: u32 = 16_000;
pub const MAX_SECONDS: u32 = 20;
pub const MAX_SAMPLES: usize = (RATE * MAX_SECONDS) as usize;

pub fn length(samples: usize) -> f32 {
    samples as f32 / RATE as f32
}

/// Loudness of a stretch of sound from 0 to 1, over the 60 dB that matter for speech.
pub fn level(pcm: &[i16]) -> f32 {
    let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    if peak == 0 {
        return 0.0;
    }
    (1.0 + (f32::from(peak) / 32768.0).log10() * 20.0 / 60.0).clamp(0.0, 1.0)
}

/// A recording that cannot grow past [`MAX_SAMPLES`]. It exists only in memory.
#[derive(Debug, Default)]
pub struct Take {
    pub pcm: Vec<i16>,
    pub level: f32,
}

impl Take {
    /// Add sound from the microphone. False once the memo is full.
    pub fn add(&mut self, chunk: &[i16]) -> bool {
        let room = MAX_SAMPLES - self.pcm.len();
        self.pcm.extend_from_slice(&chunk[..chunk.len().min(room)]);
        self.level = level(chunk);
        self.pcm.len() < MAX_SAMPLES
    }
}

#[repr(C)]
#[derive(Default)]
struct Info {
    frames: i64,
    samplerate: c_int,
    channels: c_int,
    format: c_int,
    sections: c_int,
    seekable: c_int,
}

const OGG_OPUS: c_int = 0x20_0000 | 0x64;
const SFM_READ: c_int = 0x10;
const SFM_WRITE: c_int = 0x20;

type OpenFd = unsafe extern "C" fn(c_int, c_int, *mut Info, c_int) -> *mut c_void;
type WriteShort = unsafe extern "C" fn(*mut c_void, *const i16, i64) -> i64;
type ReadShort = unsafe extern "C" fn(*mut c_void, *mut i16, i64) -> i64;
type Close = unsafe extern "C" fn(*mut c_void) -> c_int;
type StrError = unsafe extern "C" fn(*mut c_void) -> *const c_char;

struct SndFile {
    lib: *mut c_void,
    open_fd: OpenFd,
    write: WriteShort,
    read: ReadShort,
    close: Close,
    error: StrError,
}

impl SndFile {
    fn load() -> io::Result<Self> {
        // SAFETY: the signatures are those of the stable libsndfile 1.x interface, and
        // the function pointers are used only while `lib` is open.
        unsafe {
            let lib = libc::dlopen(c"libsndfile.so.1".as_ptr(), libc::RTLD_NOW);
            if lib.is_null() {
                return Err(io::Error::other("libsndfile is missing"));
            }
            let sym = |name: &CStr| {
                let p = libc::dlsym(lib, name.as_ptr());
                if p.is_null() {
                    Err(io::Error::other("libsndfile is too old"))
                } else {
                    Ok(p)
                }
            };
            Ok(Self {
                lib,
                open_fd: std::mem::transmute::<*mut c_void, OpenFd>(sym(c"sf_open_fd")?),
                write: std::mem::transmute::<*mut c_void, WriteShort>(sym(c"sf_write_short")?),
                read: std::mem::transmute::<*mut c_void, ReadShort>(sym(c"sf_read_short")?),
                close: std::mem::transmute::<*mut c_void, Close>(sym(c"sf_close")?),
                error: std::mem::transmute::<*mut c_void, StrError>(sym(c"sf_strerror")?),
            })
        }
    }

    fn open(&self, fd: RawFd, mode: c_int, info: &mut Info) -> io::Result<*mut c_void> {
        // SAFETY: `info` lives through the call, and the caller keeps `fd` open.
        unsafe {
            let file = (self.open_fd)(fd, mode, info, 0);
            if !file.is_null() {
                return Ok(file);
            }
            let why = (self.error)(std::ptr::null_mut());
            Err(io::Error::other(if why.is_null() {
                "bad sound file".into()
            } else {
                CStr::from_ptr(why).to_string_lossy()
            }))
        }
    }
}

impl Drop for SndFile {
    fn drop(&mut self) {
        // SAFETY: `lib` came from dlopen and no pointer into it is left.
        unsafe { libc::dlclose(self.lib) };
    }
}

/// The onboard microphone is quiet: a voice near it peaks 40 dB below full scale. Raise
/// the memo, but not so far that the noise of an empty room becomes loud.
fn louder(pcm: &[i16]) -> Vec<i16> {
    const PEAK: f32 = 20_000.0;
    let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    let gain = (PEAK / f32::from(peak.max(1))).clamp(1.0, 16.0);
    pcm.iter().map(|s| (f32::from(*s) * gain) as i16).collect()
}

/// Write `pcm` as a complete Ogg Opus file to `fd`.
pub fn encode(fd: RawFd, pcm: &[i16]) -> io::Result<()> {
    if pcm.is_empty() {
        return Err(io::Error::other("no sound"));
    }
    let pcm = louder(&pcm[..pcm.len().min(MAX_SAMPLES)]);
    let lib = SndFile::load()?;
    let mut info = Info {
        samplerate: RATE as c_int,
        channels: 1,
        format: OGG_OPUS,
        ..Info::default()
    };
    let file = lib.open(fd, SFM_WRITE, &mut info)?;
    // SAFETY: `file` is open, and `pcm` holds as many samples as it says.
    let (wrote, closed) = unsafe {
        (
            (lib.write)(file, pcm.as_ptr(), pcm.len() as i64),
            (lib.close)(file),
        )
    };
    if wrote == pcm.len() as i64 && closed == 0 {
        Ok(())
    } else {
        Err(io::Error::other("cannot write the memo"))
    }
}

/// Read a memo as 16 kHz mono, no longer than a memo can be.
pub fn decode(fd: RawFd) -> io::Result<Vec<i16>> {
    let lib = SndFile::load()?;
    let mut info = Info::default();
    let file = lib.open(fd, SFM_READ, &mut info)?;
    let mono = info.channels == 1 && info.samplerate > 0;
    let (rate, mut pcm) = (info.samplerate as usize, Vec::new());
    if mono {
        pcm.resize(
            (rate * MAX_SECONDS as usize).min(48_000 * MAX_SECONDS as usize),
            0,
        );
        // SAFETY: `file` is open, and `pcm` has room for what is asked.
        let got = unsafe { (lib.read)(file, pcm.as_mut_ptr(), pcm.len() as i64) };
        pcm.truncate(got.max(0) as usize);
    }
    // SAFETY: `file` is open and not used again.
    unsafe { (lib.close)(file) };
    if pcm.is_empty() {
        return Err(io::Error::other("not a voice memo"));
    }
    if rate != RATE as usize {
        // Opus may come back at 48 kHz, its own rate.
        let len = pcm.len() * RATE as usize / rate;
        pcm = (0..len).map(|i| pcm[i * rate / RATE as usize]).collect();
    }
    Ok(pcm)
}

pub fn open(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

/// How long the memo at `path` is, from its last page, or `None` without a memo.
pub fn seconds(path: &Path) -> Option<f32> {
    const TAIL: u64 = 66_000; // a page is never longer
    let mut file = open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if path.extension().is_some_and(|e| e == "wav") {
        return Some(len.saturating_sub(44) as f32 / (2.0 * RATE as f32));
    }
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut tail = Vec::new();
    file.take(TAIL).read_to_end(&mut tail).ok()?;
    let page = tail.windows(4).rposition(|w| w == b"OggS")?;
    let granule = tail.get(page + 6..page + 14)?.try_into().ok()?;
    Some(u64::from_le_bytes(granule) as f32 / 48_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    fn tone(seconds: f32) -> Vec<i16> {
        (0..(seconds * RATE as f32) as usize)
            .map(|i| ((i as f32 * 0.17).sin() * 9000.0) as i16)
            .collect()
    }

    #[test]
    fn a_take_stops_at_twenty_seconds() {
        let mut take = Take::default();
        let chunk = vec![1000; 1600];
        for _ in 0..199 {
            assert!(take.add(&chunk));
        }
        assert!(!take.add(&vec![1000; 5000]), "full");
        assert_eq!(take.pcm.len(), MAX_SAMPLES);
        assert!(!take.add(&chunk));
        assert_eq!(length(take.pcm.len()), 20.0);
    }

    #[test]
    fn the_meter_covers_speech() {
        assert_eq!(level(&[]), 0.0);
        assert_eq!(level(&[0, 0]), 0.0);
        assert_eq!(level(&[i16::MIN]), 1.0);
        assert!(level(&[6]) < 0.05, "a quiet room");
        assert!((0.4..0.8).contains(&level(&[800, -1200])));
    }

    #[test]
    fn a_quiet_memo_gets_louder_and_a_loud_one_stays() {
        assert_eq!(louder(&[0, 10, -20]), [0, 160, -320]); // not-a-panel-dimension
        assert_eq!(louder(&[5000, -10_000]), [10_000, -20_000]);
        assert_eq!(louder(&[300, i16::MIN]), [300, i16::MIN]);
    }

    #[test]
    fn a_memo_survives_the_trip_to_disk() {
        if SndFile::load().is_err() {
            return eprintln!("[SKIP] no libsndfile");
        }
        let path = std::env::temp_dir().join(format!("cz-voice-{}.opus", std::process::id()));
        let file = File::create_new(&path).unwrap();
        encode(file.as_raw_fd(), &tone(2.5)).unwrap();
        assert!(encode(file.as_raw_fd(), &[]).is_err());
        let secs = seconds(&path).unwrap();
        assert!((secs - 2.5).abs() < 0.05, "{secs}");
        let pcm = decode(File::open(&path).unwrap().as_raw_fd()).unwrap();
        assert!((length(pcm.len()) - 2.5).abs() < 0.05, "{}", pcm.len());
        assert!(level(&pcm) > 0.5);
        assert!(file.metadata().unwrap().len() < 40_000);
        std::fs::remove_file(path).unwrap();
    }
}
