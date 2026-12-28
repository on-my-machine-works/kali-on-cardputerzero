//! Sound on the headphones or the speaker of the ES8389. Its amplifier has a switch of its own
//! (`Speaker Switch`, GPIO24), which stays off except while a sound plays on the speaker.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::time::Duration;

use cz_hub::posture::Posture;

pub const PLUG_IN: &str = "Plug in headphones to play";
pub const PLUG_IN_WIRED: &str = "Plug in wired headphones";
pub const SPEAKER_BLOCKED_POSTURE: &str = "Speaker disabled in Stealth/Passive";
pub const HEADPHONES_UNPLUGGED_STOP: &str = "Headphones unplugged; audio stopped";
pub const CARD: &str = "ES8389Audio";
pub const SINK: &str = "alsa_output.platform-sound.stereo-fallback";
pub const JACK_INPUT: &str = "ES8389-Audio Headphones";
pub const CODEC_DRAIN_WAIT: Duration = Duration::from_millis(150);

pub const DEFAULT_HEADPHONES_VOL_PCT: u16 = 80;
pub const DEFAULT_SPEAKER_VOL_PCT: u16 = 50;
pub const MIN_VOL_PCT: u16 = 10;
pub const MAX_VOL_PCT: u16 = 100;
pub const VOL_STEP_PCT: u16 = 10;

const SW_HEADPHONE_INSERT: u8 = 1 << 2;
const EVIOCGSW_8: libc::c_ulong = 0x8008_451b;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// No headphones, or no way to tell: nothing was played.
    Refused,
    Unplugged,
    Stopped,
    Failed,
}

impl Outcome {
    pub const ALL: [(Outcome, &'static str); 5] = [
        (Self::Done, "done"),
        (Self::Refused, "refused"),
        (Self::Unplugged, "unplugged"),
        (Self::Stopped, "stopped"),
        (Self::Failed, "failed"),
    ];
}

pub trait JackControl {
    fn plugged(&mut self) -> Option<bool>;
    fn speaker(&mut self) -> Option<bool>;
    fn set_speaker(&mut self, on: bool) -> bool;
}

/// Mutes the speaker for as long as it lives.
pub struct HeadphoneGuard<J: JackControl> {
    jack: J,
    prev_speaker: bool,
    drained: bool,
}

impl<J: JackControl> HeadphoneGuard<J> {
    pub fn acquire(mut jack: J) -> Result<Self, Outcome> {
        if jack.plugged() != Some(true) {
            return Err(Outcome::Refused);
        }
        let Some(prev_speaker) = jack.speaker() else {
            return Err(Outcome::Refused);
        };
        if !jack.set_speaker(false) || jack.speaker() != Some(false) {
            return Err(Outcome::Refused);
        }
        if jack.plugged() != Some(true) {
            if prev_speaker {
                let _ = jack.set_speaker(true);
            }
            return Err(Outcome::Refused);
        }
        Ok(Self {
            jack,
            prev_speaker,
            drained: false,
        })
    }

    pub fn still_plugged(&mut self) -> bool {
        self.jack.plugged() == Some(true)
    }

    /// For a caller that already waited `CODEC_DRAIN_WAIT` after the end of the player.
    pub fn mark_drained(&mut self) {
        self.drained = true;
    }

    pub fn into_inner_checked(mut self) -> J {
        if !self.drained {
            std::thread::sleep(CODEC_DRAIN_WAIT);
            self.drained = true;
        }
        if self.prev_speaker {
            let _ = self.jack.set_speaker(true);
            self.prev_speaker = false;
        }
        let ptr = &self.jack as *const J;
        std::mem::forget(self);
        // SAFETY: `self` was forgotten without dropping `jack`, so reading `ptr` moves ownership once.
        unsafe { std::ptr::read(ptr) }
    }
}

impl<J: JackControl> Drop for HeadphoneGuard<J> {
    fn drop(&mut self) {
        if !self.drained {
            std::thread::sleep(CODEC_DRAIN_WAIT);
        }
        if self.prev_speaker {
            let _ = self.jack.set_speaker(true);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioOutput {
    #[default]
    Headphones,
    Speaker,
}

impl AudioOutput {
    pub fn label(self) -> &'static str {
        match self {
            Self::Headphones => "Headphones",
            Self::Speaker => "Speaker",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Headphones => "HP",
            Self::Speaker => "SPK",
        }
    }

    pub fn default_volume_pct(self) -> u16 {
        match self {
            Self::Headphones => DEFAULT_HEADPHONES_VOL_PCT,
            Self::Speaker => DEFAULT_SPEAKER_VOL_PCT,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Headphones => Self::Speaker,
            Self::Speaker => Self::Headphones,
        }
    }
}

pub fn speaker_allowed_for_posture(posture: Posture) -> bool {
    posture == Posture::Off
}

pub fn current_posture() -> Posture {
    cz_hub::posture::current()
}

pub fn speaker_allowed_now() -> bool {
    speaker_allowed_for_posture(current_posture())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamOutcome {
    Done,
    RefusedNoHeadphones,
    RefusedPosture,
    RefusedHardware,
    Unplugged,
    PostureBlocked,
    Stopped,
    Failed,
}

/// Turns the speaker on or off for `output`, and always off when it goes away.
pub struct AudioRouteGuard<J: JackControl> {
    jack: J,
    output: AudioOutput,
    was_plugged: bool,
    drained: bool,
}

impl<J: JackControl> AudioRouteGuard<J> {
    pub fn acquire(jack: J, output: AudioOutput) -> Result<Self, StreamOutcome> {
        Self::acquire_with_posture(jack, output, current_posture())
    }

    pub fn acquire_with_posture(
        mut jack: J,
        output: AudioOutput,
        posture: Posture,
    ) -> Result<Self, StreamOutcome> {
        match output {
            AudioOutput::Headphones => {
                if jack.plugged() != Some(true) {
                    let _ = jack.set_speaker(false);
                    return Err(StreamOutcome::RefusedNoHeadphones);
                }
                if !jack.set_speaker(false) || jack.speaker() != Some(false) {
                    return Err(StreamOutcome::RefusedHardware);
                }
                if jack.plugged() != Some(true) {
                    return Err(StreamOutcome::RefusedNoHeadphones);
                }
                Ok(Self {
                    jack,
                    output,
                    was_plugged: true,
                    drained: false,
                })
            }
            AudioOutput::Speaker => {
                if !speaker_allowed_for_posture(posture) {
                    let _ = jack.set_speaker(false);
                    return Err(StreamOutcome::RefusedPosture);
                }
                let was_plugged = jack.plugged() == Some(true);
                if !jack.set_speaker(true) || jack.speaker() != Some(true) {
                    let _ = jack.set_speaker(false);
                    return Err(StreamOutcome::RefusedHardware);
                }
                if was_plugged && jack.plugged() != Some(true) {
                    let _ = jack.set_speaker(false);
                    return Err(StreamOutcome::Unplugged);
                }
                Ok(Self {
                    jack,
                    output,
                    was_plugged,
                    drained: false,
                })
            }
        }
    }

    pub fn output(&self) -> AudioOutput {
        self.output
    }

    /// Why the sound has to end now, if it does.
    pub fn poll_cutoff(&mut self, posture: Posture) -> Option<StreamOutcome> {
        let now_plugged = self.jack.plugged() == Some(true);
        if now_plugged {
            self.was_plugged = true;
        }
        match self.output {
            AudioOutput::Headphones => (!now_plugged).then_some(StreamOutcome::Unplugged),
            AudioOutput::Speaker => {
                if self.was_plugged && !now_plugged {
                    Some(StreamOutcome::Unplugged)
                } else if !speaker_allowed_for_posture(posture) {
                    Some(StreamOutcome::PostureBlocked)
                } else {
                    None
                }
            }
        }
    }

    pub fn mark_drained(&mut self) {
        self.drained = true;
    }

    pub fn into_inner_checked(mut self) -> J {
        if !self.drained {
            std::thread::sleep(CODEC_DRAIN_WAIT);
            self.drained = true;
        }
        let _ = self.jack.set_speaker(false);
        let ptr = &self.jack as *const J;
        std::mem::forget(self);
        // SAFETY: `self` was forgotten without dropping `jack`, so reading `ptr` moves ownership once.
        unsafe { std::ptr::read(ptr) }
    }
}

impl<J: JackControl> Drop for AudioRouteGuard<J> {
    fn drop(&mut self) {
        if !self.drained {
            std::thread::sleep(CODEC_DRAIN_WAIT);
        }
        let _ = self.jack.set_speaker(false);
    }
}

#[inline]
pub fn scale_s16le_sample(sample: i16, vol_pct: u16) -> i16 {
    let pct = i32::from(vol_pct.min(MAX_VOL_PCT));
    if pct >= 100 {
        return sample;
    }
    if pct == 0 {
        return 0;
    }
    let prod = i32::from(sample) * pct;
    let rounded = if prod >= 0 {
        (prod + 50) / 100
    } else {
        (prod - 50) / 100
    };
    rounded.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

pub fn scale_s16le_in_place(pcm_even: &mut [u8], vol_pct: u16) {
    let pct = vol_pct.min(MAX_VOL_PCT);
    if pct >= 100 {
        return;
    }
    if pct == 0 {
        pcm_even.fill(0);
        return;
    }
    for chunk in pcm_even.chunks_exact_mut(2) {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]);
        let out = scale_s16le_sample(s, pct).to_le_bytes();
        chunk[0] = out[0];
        chunk[1] = out[1];
    }
}

/// A read of a pipe can end in the middle of a sample. Its first byte goes to the next round.
pub fn relay_s16le_scaled(
    mut src: impl Read,
    mut dst: impl Write,
    vol_pct: &AtomicU16,
    stop: &AtomicBool,
) -> io::Result<u64> {
    let mut buf = [0u8; 4096];
    let mut carry: Option<u8> = None;
    let mut total_bytes = 0u64;

    while !stop.load(Ordering::Acquire) {
        let offset = if let Some(b0) = carry.take() {
            buf[0] = b0;
            1
        } else {
            0
        };
        let n = match src.read(&mut buf[offset..]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let filled = offset + n;
        let even_len = filled & !1;
        if filled > even_len {
            carry = Some(buf[even_len]);
        }
        if even_len == 0 {
            continue;
        }
        let pct = vol_pct.load(Ordering::Relaxed);
        scale_s16le_in_place(&mut buf[..even_len], pct);
        if let Err(e) = dst.write_all(&buf[..even_len]) {
            if e.kind() == io::ErrorKind::BrokenPipe {
                break;
            }
            return Err(e);
        }
        total_bytes = total_bytes.saturating_add(even_len as u64);
    }
    Ok(total_bytes)
}

pub trait Route {
    /// Whether headphones are in the jack, or `None` when that cannot be read.
    fn plugged(&mut self) -> Option<bool>;
    fn speaker(&mut self) -> Option<bool>;
    /// True only when the switch reads back as set.
    fn set_speaker(&mut self, on: bool) -> bool;
    fn start(&mut self) -> io::Result<()>;
    /// Play a little. `Ok(false)` while there is no room for more yet.
    fn feed(&mut self, sound: &[u8]) -> io::Result<bool>;
    /// Whether everything fed has been played.
    fn drained(&mut self) -> bool;
    /// End the stream, at once, and wait until none of it is left in a buffer.
    fn stop(&mut self);
    fn wait(&mut self);
}

/// Play buffered mono `s16le` PCM at `rate_hz`, strictly into wired headphones.
pub fn play_pcm(
    route: &mut impl Route,
    sound: &[u8],
    rate_hz: u32,
    stop: &AtomicBool,
    started: impl FnOnce(),
) -> Outcome {
    if route.plugged() != Some(true) {
        return Outcome::Refused;
    }
    let Some(speaker) = route.speaker() else {
        return Outcome::Refused;
    };
    let chunk_bytes = (2 * rate_hz as usize / 20).max(2);
    let outcome = if !route.set_speaker(false)
        || route.speaker() != Some(false)
        || route.plugged() != Some(true)
    {
        Outcome::Refused
    } else if route.start().is_err() {
        Outcome::Failed
    } else {
        started();
        let outcome = stream_chunks(route, sound, chunk_bytes, stop);
        route.stop();
        outcome
    };
    if speaker {
        route.set_speaker(true);
    }
    outcome
}

fn stream_chunks(
    route: &mut impl Route,
    sound: &[u8],
    chunk_bytes: usize,
    stop: &AtomicBool,
) -> Outcome {
    let mut chunks = sound.chunks(chunk_bytes);
    let mut next = chunks.next();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Outcome::Stopped;
        }
        if route.plugged() != Some(true) {
            return Outcome::Unplugged;
        }
        match next {
            Some(chunk) => match route.feed(chunk) {
                Ok(true) => next = chunks.next(),
                Ok(false) => route.wait(),
                Err(_) => return Outcome::Failed,
            },
            None if route.drained() => return Outcome::Done,
            None => route.wait(),
        }
    }
}

pub fn parse_switch(text: &str) -> Option<bool> {
    match text
        .lines()
        .find_map(|l| l.trim().strip_prefix(": values="))?
    {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

fn find_jack_event_file() -> io::Result<File> {
    for dir in fs::read_dir("/sys/class/input")?
        .flatten()
    {
        let name = fs::read_to_string(dir.path().join("device/name")).unwrap_or_default();
        if name.trim() == JACK_INPUT && dir.file_name().as_encoded_bytes().starts_with(b"event") {
            return File::open(Path::new("/dev/input").join(dir.file_name()));
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

fn read_jack_sw(file: &File) -> Option<bool> {
    let mut bits = [0u8; 8];
    // SAFETY: `EVIOCGSW_8` writes at most 8 bytes into `bits`.
    let got = unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGSW_8 as _, bits.as_mut_ptr()) };
    (got >= 0).then_some(bits[0] & SW_HEADPHONE_INSERT != 0)
}

/// `None` without a sensor in the jack.
pub fn probe_headphones_plugged() -> Option<bool> {
    if let Ok(mock) = std::env::var("CZ_MOCK_HEADPHONES") {
        return match mock.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "in" | "plugged" => Some(true),
            "0" | "false" | "no" | "out" | "unplugged" => Some(false),
            _ => None,
        };
    }
    let file = find_jack_event_file().ok()?;
    read_jack_sw(&file)
}

pub fn spawn_pw_cat_playback(rate_hz: u32, stdin: Stdio) -> io::Result<Child> {
    let rate = rate_hz.to_string();
    let mut cmd = Command::new("/usr/bin/pw-cat");
    cmd.args([
        "--playback",
        "--raw",
        "--format",
        "s16",
        "--channels",
        "1",
        "--rate",
        &rate,
        "--target",
        SINK,
    ])
    // Pin to ES8389 so WirePlumber never migrates the stream to HDMI or Bluetooth.
    .args([
        "-P",
        "{ node.dont-fallback = true node.dont-reconnect = true node.dont-move = true }",
        "-",
    ])
    .env_remove("PIPEWIRE_NODE");
    if std::env::var_os("PIPEWIRE_RUNTIME_DIR").is_none() {
        let has_pw_in_xdg = std::env::var_os("XDG_RUNTIME_DIR")
            .is_some_and(|d| Path::new(&d).join("pipewire-0").exists());
        if !has_pw_in_xdg {
            // SAFETY: `getuid` has no preconditions.
            let user_rt = format!("/run/user/{}", unsafe { libc::getuid() });
            if Path::new(&user_rt).join("pipewire-0").exists() {
                cmd.env("PIPEWIRE_RUNTIME_DIR", user_rt);
            }
        }
    }
    cmd.stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

pub struct Es8389Jack {
    jack: File,
}

impl Es8389Jack {
    pub fn open() -> io::Result<Self> {
        let jack = find_jack_event_file()?;
        // Two players must never restore GPIO24 underneath one another.
        // SAFETY: `jack` is a valid open fd held through speaker restoration.
        if unsafe { libc::flock(jack.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { jack })
    }

    fn amixer(args: &[&str]) -> Option<bool> {
        let out = Command::new("/usr/bin/amixer")
            .args(["-c", CARD])
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        parse_switch(&String::from_utf8_lossy(&out.stdout)).filter(|_| out.status.success())
    }
}

impl JackControl for Es8389Jack {
    fn plugged(&mut self) -> Option<bool> {
        read_jack_sw(&self.jack)
    }

    fn speaker(&mut self) -> Option<bool> {
        Self::amixer(&["cget", "name=Speaker Switch"])
    }

    fn set_speaker(&mut self, on: bool) -> bool {
        Self::amixer(&["cset", "name=Speaker Switch", if on { "on" } else { "off" }]) == Some(on)
    }
}

/// V0.3 has no sensor in the jack. Then a file in the runtime folder is the lock.
pub struct Es8389RouteJack {
    jack: Option<File>,
    _lock_fallback: Option<File>,
}

impl Es8389RouteJack {
    pub fn open() -> io::Result<Self> {
        match find_jack_event_file() {
            Ok(jack) => {
                // SAFETY: `jack` is a valid open fd locked exclusively across the audio session.
                if unsafe { libc::flock(jack.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Self {
                    jack: Some(jack),
                    _lock_fallback: None,
                })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let lock_dir = std::env::var_os("XDG_RUNTIME_DIR")
                    .filter(|p| !p.is_empty())
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(std::env::temp_dir);
                let lock_path = lock_dir.join(".cz-es8389-route.lock");
                let lock = OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(lock_path)?;
                // SAFETY: `lock` is a valid open fd.
                if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Self {
                    jack: None,
                    _lock_fallback: Some(lock),
                })
            }
            Err(e) => Err(e),
        }
    }
}

impl JackControl for Es8389RouteJack {
    fn plugged(&mut self) -> Option<bool> {
        if let Ok(mock) = std::env::var("CZ_MOCK_HEADPHONES") {
            return match mock.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "in" | "plugged" => Some(true),
                "0" | "false" | "no" | "out" | "unplugged" => Some(false),
                _ => None,
            };
        }
        self.jack.as_ref().and_then(read_jack_sw)
    }

    fn speaker(&mut self) -> Option<bool> {
        Es8389Jack::amixer(&["cget", "name=Speaker Switch"])
    }

    fn set_speaker(&mut self, on: bool) -> bool {
        Es8389Jack::amixer(&["cset", "name=Speaker Switch", if on { "on" } else { "off" }])
            == Some(on)
    }
}

/// Also for the exit hook. False without the sound card, or when the switch stays on.
pub fn force_es8389_speaker_off() -> bool {
    let asound = Path::new("/proc/asound");
    if asound.exists() && !asound.join(CARD).exists() {
        return false;
    }
    Es8389Jack::amixer(&["cset", "name=Speaker Switch", "off"]) == Some(false)
}

pub struct Es8389 {
    jack: Es8389Jack,
    rate_hz: u32,
    player: Option<Child>,
}

impl Es8389 {
    pub fn open(rate_hz: u32) -> io::Result<Self> {
        Ok(Self {
            jack: Es8389Jack::open()?,
            rate_hz,
            player: None,
        })
    }
}

impl Route for Es8389 {
    fn plugged(&mut self) -> Option<bool> {
        self.jack.plugged()
    }

    fn speaker(&mut self) -> Option<bool> {
        self.jack.speaker()
    }

    fn set_speaker(&mut self, on: bool) -> bool {
        self.jack.set_speaker(on)
    }

    fn start(&mut self) -> io::Result<()> {
        let mut child = spawn_pw_cat_playback(self.rate_hz, Stdio::piped())?;
        let pipe = child.stdin.as_ref().expect("piped").as_raw_fd();
        // SAFETY: `pipe` is open. A short pipe keeps writes in step with the sound.
        unsafe {
            libc::fcntl(pipe, libc::F_SETPIPE_SZ, 4096);
            if libc::fcntl(pipe, libc::F_SETFL, libc::O_NONBLOCK) < 0 {
                let err = io::Error::last_os_error();
                let _ = child.kill();
                let _ = child.wait();
                return Err(err);
            }
        }
        self.player = Some(child);
        Ok(())
    }

    fn feed(&mut self, sound: &[u8]) -> io::Result<bool> {
        let Some(pipe) = self.player.as_mut().and_then(|p| p.stdin.as_mut()) else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        match pipe.write(sound) {
            Ok(n) if n == sound.len() => Ok(true),
            Ok(_) => Err(io::ErrorKind::WriteZero.into()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn drained(&mut self) -> bool {
        self.player.as_mut().is_none_or(|p| {
            p.stdin = None;
            !matches!(p.try_wait(), Ok(None))
        })
    }

    fn stop(&mut self) {
        if let Some(mut p) = self.player.take() {
            let _ = p.kill();
            let _ = p.wait();
        }
        std::thread::sleep(CODEC_DRAIN_WAIT);
    }

    fn wait(&mut self) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockJack {
        jack: Vec<Option<bool>>,
        speaker: Option<bool>,
        stuck: bool,
        log: Vec<&'static str>,
    }

    impl MockJack {
        fn new(jack: &[Option<bool>]) -> Self {
            Self {
                jack: jack.to_vec(),
                speaker: Some(true),
                stuck: false,
                log: Vec::new(),
            }
        }
    }

    impl JackControl for MockJack {
        fn plugged(&mut self) -> Option<bool> {
            if self.jack.len() > 1 {
                self.jack.remove(0)
            } else {
                self.jack[0]
            }
        }

        fn speaker(&mut self) -> Option<bool> {
            self.speaker
        }

        fn set_speaker(&mut self, on: bool) -> bool {
            if !self.stuck {
                self.speaker = Some(on);
                self.log.push(if on { "speaker on" } else { "speaker off" });
            }
            self.speaker == Some(on)
        }
    }

    #[test]
    fn headphone_guard_refuses_when_unplugged_or_mute_fails_and_restores_on_unplug() {
        for bad in [Some(false), None] {
            let j = MockJack::new(&[bad]);
            assert_eq!(HeadphoneGuard::acquire(j).err(), Some(Outcome::Refused));
        }

        let mut stuck = MockJack::new(&[Some(true)]);
        stuck.stuck = true;
        assert_eq!(HeadphoneGuard::acquire(stuck).err(), Some(Outcome::Refused));

        let pulled = MockJack::new(&[Some(true), Some(false)]);
        assert_eq!(HeadphoneGuard::acquire(pulled).err(), Some(Outcome::Refused));

        let j = MockJack::new(&[Some(true), Some(true), Some(true), Some(false)]);
        let mut guard = HeadphoneGuard::acquire(j).expect("acquired");
        assert!(guard.still_plugged());
        assert!(!guard.still_plugged());
        guard.mark_drained();
        let inner = guard.into_inner_checked();
        assert_eq!(inner.speaker, Some(true));
        assert_eq!(inner.log, ["speaker off", "speaker on"]);

        let mut muted = MockJack::new(&[Some(true), Some(true)]);
        muted.speaker = Some(false);
        let mut guard2 = HeadphoneGuard::acquire(muted).expect("acquired");
        guard2.mark_drained();
        let inner2 = guard2.into_inner_checked();
        assert_eq!(inner2.speaker, Some(false));
        assert_eq!(inner2.log, ["speaker off"]);
    }

    #[test]
    fn parse_switch_is_strict() {
        let on = "numid=21,iface=MIXER,name='Speaker Switch'\n  ; type=BOOLEAN,access=rw------,values=1\n  : values=on\n";
        assert_eq!(parse_switch(on), Some(true));
        assert_eq!(parse_switch(&on.replace("=on", "=off")), Some(false));
        assert_eq!(parse_switch(&on.replace("=on", "=on,off")), None);
        assert_eq!(parse_switch(""), None);
    }

    #[test]
    fn audio_route_guard_enforces_posture_unplug_edge_and_unconditional_speaker_off() {
        assert_eq!(AudioOutput::default(), AudioOutput::Headphones);
        assert_eq!(AudioOutput::Headphones.default_volume_pct(), 80);
        assert_eq!(AudioOutput::Speaker.default_volume_pct(), 50);
        assert!(speaker_allowed_for_posture(Posture::Off));
        assert!(!speaker_allowed_for_posture(Posture::Stealth));
        assert!(!speaker_allowed_for_posture(Posture::Passive));

        for blocked in [Posture::Stealth, Posture::Passive] {
            let j = MockJack::new(&[Some(false)]);
            let res = AudioRouteGuard::acquire_with_posture(j, AudioOutput::Speaker, blocked);
            assert_eq!(res.err(), Some(StreamOutcome::RefusedPosture));
        }

        let mut idle_off = MockJack::new(&[Some(false)]);
        idle_off.speaker = Some(false);
        let mut spk_guard =
            AudioRouteGuard::acquire_with_posture(idle_off, AudioOutput::Speaker, Posture::Off)
                .expect("speaker acquired");
        assert_eq!(spk_guard.poll_cutoff(Posture::Off), None);
        assert_eq!(
            spk_guard.poll_cutoff(Posture::Stealth),
            Some(StreamOutcome::PostureBlocked)
        );
        spk_guard.mark_drained();
        let inner = spk_guard.into_inner_checked();
        assert_eq!(inner.speaker, Some(false));
        assert_eq!(inner.log, ["speaker on", "speaker off"]);

        let plugged_then_yanked = MockJack::new(&[Some(true), Some(true), Some(false)]);
        let mut spk_hp = AudioRouteGuard::acquire_with_posture(
            plugged_then_yanked,
            AudioOutput::Speaker,
            Posture::Off,
        )
        .expect("speaker acquired with headphones inserted");
        assert_eq!(spk_hp.poll_cutoff(Posture::Off), Some(StreamOutcome::Unplugged));
        spk_hp.mark_drained();
        let inner_hp = spk_hp.into_inner_checked();
        assert_eq!(inner_hp.speaker, Some(false));

        let hp_j = MockJack::new(&[Some(true), Some(true), Some(true)]);
        let mut hp_guard =
            AudioRouteGuard::acquire_with_posture(hp_j, AudioOutput::Headphones, Posture::Stealth)
                .expect("headphones allowed in Stealth");
        assert_eq!(hp_guard.poll_cutoff(Posture::Passive), None);
        hp_guard.mark_drained();
        let inner_after_hp = hp_guard.into_inner_checked();
        assert_eq!(inner_after_hp.speaker, Some(false));
    }

    #[test]
    fn s16le_scaling_and_odd_chunk_relay_clamp_cleanly_without_overflow() {
        assert_eq!(scale_s16le_sample(20_000, 0), 0);
        assert_eq!(scale_s16le_sample(20_000, 10), 2_000);
        assert_eq!(scale_s16le_sample(20_000, 50), 10_000);
        assert_eq!(scale_s16le_sample(20_000, 100), 20_000);
        assert_eq!(scale_s16le_sample(i16::MIN, 0), 0);
        assert_eq!(scale_s16le_sample(i16::MIN, 50), -16_384);
        assert_eq!(scale_s16le_sample(i16::MIN, 100), i16::MIN);
        assert_eq!(scale_s16le_sample(i16::MIN, u16::MAX), i16::MIN);
        assert_eq!(scale_s16le_sample(i16::MAX, 50), 16_384);
        assert_eq!(scale_s16le_sample(i16::MAX, 100), i16::MAX);

        struct OddChunks<'a> {
            slices: &'a [&'a [u8]],
            idx: usize,
        }
        impl Read for OddChunks<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.idx >= self.slices.len() {
                    return Ok(0);
                }
                let src = self.slices[self.idx];
                self.idx += 1;
                buf[..src.len()].copy_from_slice(src);
                Ok(src.len())
            }
        }

        let samples: [i16; 4] = [10_000, -20_000, i16::MAX, i16::MIN];
        let mut raw = Vec::new();
        for s in samples {
            raw.extend_from_slice(&s.to_le_bytes());
        }
        let chunks: [&[u8]; 3] = [&raw[0..3], &raw[3..6], &raw[6..8]];
        let reader = OddChunks {
            slices: &chunks,
            idx: 0,
        };
        let mut out = Vec::new();
        let vol = AtomicU16::new(50);
        let stop = AtomicBool::new(false);
        let written = relay_s16le_scaled(reader, &mut out, &vol, &stop).unwrap();
        assert_eq!(written, 8);
        let got: Vec<i16> = out
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(got, vec![5_000, -10_000, 16_384, -16_384]);
    }
}
