//! Sound on the headphones or the speaker of the ES8389, for an app that must not be heard by
//! surprise. Headphones always win. Without them, [`cz_hub::speaker`] decides.

use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::time::{Duration, Instant};

use cz_hub::posture::Posture;
use cz_hub::speaker;

pub const PLUG_IN: &str = "Plug in headphones (speaker off)";
pub const SPEAKER_BLOCKED: &str = "Stealth/Passive: headphones only";
pub const UNPLUGGED: &str = "Headphones came out";
pub const HEADPHONES_UNPLUGGED_STOP: &str = "Headphones unplugged; audio stopped";
pub const SINK: &str = "alsa_output.platform-sound.stereo-fallback";
pub const CODEC_DRAIN_WAIT: Duration = Duration::from_millis(150);
pub const DEFAULT_PW_LATENCY_MS: u32 = 120;
pub const STREAM_PW_LATENCY_MS: u32 = 240;
const POSTURE_CACHE_TTL: Duration = Duration::from_millis(200);

pub const DEFAULT_HEADPHONES_VOL_PCT: u16 = 80;
pub const DEFAULT_SPEAKER_VOL_PCT: u16 = 50;
pub const MIN_VOL_PCT: u16 = 10;
pub const MAX_VOL_PCT: u16 = 100;
pub const VOL_STEP_PCT: u16 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// No headphones, and the speaker is off: nothing was played.
    Refused,
    /// No headphones, and the network posture keeps the speaker quiet.
    Blocked,
    Unplugged,
    Stopped,
    Failed,
}

impl Outcome {
    pub const ALL: [(Outcome, &'static str); 6] = [
        (Self::Done, "done"),
        (Self::Refused, "refused"),
        (Self::Blocked, "blocked"),
        (Self::Unplugged, "unplugged"),
        (Self::Stopped, "stopped"),
        (Self::Failed, "failed"),
    ];
}

pub trait JackControl {
    /// Whether headphones are in the jack, or `None` when that cannot be read.
    fn plugged(&mut self) -> Option<bool>;
    fn speaker(&mut self) -> Option<bool>;
    /// True only when the switch reads back as set.
    fn set_speaker(&mut self, on: bool) -> bool;
    /// `Speaker` in the settings.
    fn setting(&self) -> bool;
    fn posture(&self) -> Posture;
    fn fresh_posture(&self) -> Posture {
        self.posture()
    }

    fn rest(&mut self) {
        self.set_speaker(false);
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
}

/// Where a sound plays now, or why it does not.
pub fn choose_output(
    plugged: Option<bool>,
    speaker: bool,
    posture: Posture,
) -> Result<AudioOutput, StreamOutcome> {
    match (plugged, speaker) {
        (Some(true), _) => Ok(AudioOutput::Headphones),
        (_, false) => Err(StreamOutcome::RefusedNoHeadphones),
        _ if posture != Posture::Off => Err(StreamOutcome::RefusedPosture),
        _ => Ok(AudioOutput::Speaker),
    }
}

pub fn current_posture() -> Posture {
    cz_hub::posture::current()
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

impl From<StreamOutcome> for Outcome {
    fn from(why: StreamOutcome) -> Self {
        match why {
            StreamOutcome::Done => Self::Done,
            StreamOutcome::RefusedNoHeadphones => Self::Refused,
            StreamOutcome::RefusedPosture | StreamOutcome::PostureBlocked => Self::Blocked,
            StreamOutcome::Unplugged => Self::Unplugged,
            StreamOutcome::Stopped => Self::Stopped,
            StreamOutcome::RefusedHardware | StreamOutcome::Failed => Self::Failed,
        }
    }
}

/// Holds the speaker as the sound needs it, and puts it back when it goes away.
pub struct AudioRouteGuard<J: JackControl> {
    jack: J,
    output: AudioOutput,
    was_plugged: bool,
    drained: bool,
}

impl<J: JackControl> AudioRouteGuard<J> {
    pub fn acquire(mut jack: J) -> Result<Self, StreamOutcome> {
        let output = choose_output(jack.plugged(), jack.setting(), jack.fresh_posture())?;
        let on = output == AudioOutput::Speaker;
        if on && jack.fresh_posture() != Posture::Off {
            jack.rest();
            return Err(StreamOutcome::RefusedPosture);
        }
        let set = jack.set_speaker(on) && jack.speaker() == Some(on);
        // From here on, `drop` puts the speaker back.
        let mut guard = Self {
            jack,
            output,
            was_plugged: !on,
            drained: true,
        };
        if !set {
            if on && guard.jack.fresh_posture() != Posture::Off {
                return Err(StreamOutcome::RefusedPosture);
            }
            return Err(StreamOutcome::RefusedHardware);
        }
        if let Some(why) = guard.poll_cutoff_with(true) {
            return Err(why);
        }
        guard.drained = false;
        Ok(guard)
    }

    pub fn output(&self) -> AudioOutput {
        self.output
    }

    fn poll_cutoff_with(&mut self, fresh: bool) -> Option<StreamOutcome> {
        let plugged = self.jack.plugged() == Some(true);
        let why = if plugged {
            self.was_plugged = true;
            None
        } else if self.was_plugged {
            Some(StreamOutcome::Unplugged)
        } else {
            let posture = if fresh {
                self.jack.fresh_posture()
            } else {
                self.jack.posture()
            };
            (posture != Posture::Off).then_some(StreamOutcome::PostureBlocked)
        };
        if why.is_some() {
            self.jack.set_speaker(false);
        }
        why
    }

    /// Why the sound has to end now, if it does. The speaker is off then: when headphones come
    /// out, the driver turns it on.
    pub fn poll_cutoff(&mut self) -> Option<StreamOutcome> {
        self.poll_cutoff_with(false)
    }

    /// For a caller that already waited `CODEC_DRAIN_WAIT` after the end of the player.
    pub fn mark_drained(&mut self) {
        self.drained = true;
    }
}

impl<J: JackControl> Drop for AudioRouteGuard<J> {
    fn drop(&mut self) {
        if !self.drained {
            std::thread::sleep(CODEC_DRAIN_WAIT);
        }
        self.jack.rest();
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

pub trait Player {
    fn start(&mut self) -> io::Result<()>;
    /// Play a little. `Ok(false)` while there is no room for more yet.
    fn feed(&mut self, sound: &[u8]) -> io::Result<bool>;
    /// Whether everything fed has been played.
    fn drained(&mut self) -> bool;
    /// End the stream, at once, and wait until none of it is left in a buffer.
    fn stop(&mut self);
    fn wait(&mut self);
}

/// Play buffered mono `s16le` PCM at `rate_hz`.
pub fn play_pcm(
    jack: impl JackControl,
    player: &mut impl Player,
    sound: &[u8],
    rate_hz: u32,
    stop: &AtomicBool,
    started: impl FnOnce(AudioOutput),
) -> Outcome {
    if stop.load(Ordering::Relaxed) {
        let mut jack = jack;
        jack.rest();
        return Outcome::Stopped;
    }
    let mut guard = match AudioRouteGuard::acquire(jack) {
        Ok(guard) => guard,
        Err(why) => return why.into(),
    };
    let chunk_bytes = (2 * rate_hz as usize / 20).max(2);
    let outcome = if player.start().is_err() {
        Outcome::Failed
    } else if guard.output() == AudioOutput::Speaker && guard.jack.fresh_posture() != Posture::Off {
        guard.jack.set_speaker(false);
        player.stop();
        Outcome::Blocked
    } else {
        started(guard.output());
        let outcome = stream_chunks(&mut guard, player, sound, chunk_bytes, stop);
        player.stop();
        outcome
    };
    guard.mark_drained();
    outcome
}

fn stream_chunks(
    guard: &mut AudioRouteGuard<impl JackControl>,
    player: &mut impl Player,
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
        if let Some(why) = guard.poll_cutoff() {
            return why.into();
        }
        match next {
            Some(chunk) => match player.feed(chunk) {
                Ok(true) => next = chunks.next(),
                Ok(false) => player.wait(),
                Err(_) => return Outcome::Failed,
            },
            None if player.drained() => return Outcome::Done,
            None => player.wait(),
        }
    }
}

fn mock_headphones() -> Option<Option<bool>> {
    let mock = std::env::var("CZ_MOCK_HEADPHONES").ok()?;
    Some(match mock.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "in" | "plugged" => Some(true),
        "0" | "false" | "no" | "out" | "unplugged" => Some(false),
        _ => None,
    })
}

/// `None` without a sensor in the jack.
pub fn probe_headphones_plugged() -> Option<bool> {
    mock_headphones().unwrap_or_else(speaker::plugged)
}

pub fn pw_cat_playback_args(rate_hz: u32, latency_ms: u32) -> Vec<String> {
    vec![
        "--playback".into(),
        "--raw".into(),
        "--format".into(),
        "s16".into(),
        "--channels".into(),
        "1".into(),
        "--rate".into(),
        rate_hz.to_string(),
        "--latency".into(),
        format!("{latency_ms}ms"),
        "--target".into(),
        SINK.into(),
        // Pin to ES8389 so WirePlumber never migrates the stream to HDMI or Bluetooth.
        "-P".into(),
        "{ node.dont-fallback = true node.dont-reconnect = true node.dont-move = true }".into(),
        "-".into(),
    ]
}

pub fn spawn_pw_cat_playback(rate_hz: u32, stdin: Stdio) -> io::Result<Child> {
    spawn_pw_cat_playback_with_latency(rate_hz, DEFAULT_PW_LATENCY_MS, stdin)
}

pub fn spawn_pw_cat_playback_with_latency(
    rate_hz: u32,
    latency_ms: u32,
    stdin: Stdio,
) -> io::Result<Child> {
    let mut cmd = Command::new("/usr/bin/pw-cat");
    cmd.args(pw_cat_playback_args(rate_hz, latency_ms))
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

#[derive(Default)]
struct PostureCache {
    permitted_at: Cell<Option<Instant>>,
}

impl PostureCache {
    fn read_fresh(&self) -> Posture {
        let now = current_posture();
        if now == Posture::Off && std::env::var_os("CZ_STEALTH").is_none() {
            self.permitted_at.set(Some(Instant::now()));
        } else {
            self.permitted_at.set(None);
        }
        now
    }

    fn read_cached(&self) -> Posture {
        if std::env::var_os("CZ_STEALTH").is_some() {
            self.permitted_at.set(None);
            return current_posture();
        }
        if let Some(at) = self.permitted_at.get() {
            if at.elapsed() < POSTURE_CACHE_TTL {
                return Posture::Off;
            }
        }
        self.read_fresh()
    }
}

/// Only one app at a time. V0.3 has no sensor in the jack, so a file in the runtime folder is
/// the lock there.
pub struct Es8389Jack {
    jack: Option<File>,
    _lock_fallback: Option<File>,
    posture_cache: PostureCache,
}

impl Es8389Jack {
    pub fn open() -> io::Result<Self> {
        match speaker::open_jack() {
            Ok(jack) => {
                // SAFETY: `jack` is a valid open fd locked exclusively across the audio session.
                if unsafe { libc::flock(jack.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Self {
                    jack: Some(jack),
                    _lock_fallback: None,
                    posture_cache: PostureCache::default(),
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
                    posture_cache: PostureCache::default(),
                })
            }
            Err(e) => Err(e),
        }
    }
}

impl JackControl for Es8389Jack {
    fn plugged(&mut self) -> Option<bool> {
        mock_headphones().unwrap_or_else(|| self.jack.as_ref().and_then(speaker::read_jack))
    }

    fn speaker(&mut self) -> Option<bool> {
        speaker::switch()
    }

    fn set_speaker(&mut self, on: bool) -> bool {
        if on && self.posture_cache.read_fresh() != Posture::Off {
            let _ = speaker::set_switch(false);
            return false;
        }
        speaker::set_switch(on)
    }

    fn setting(&self) -> bool {
        speaker::on()
    }

    fn posture(&self) -> Posture {
        self.posture_cache.read_cached()
    }

    fn fresh_posture(&self) -> Posture {
        self.posture_cache.read_fresh()
    }
}

pub struct PwCat {
    rate_hz: u32,
    player: Option<Child>,
}

impl PwCat {
    pub fn new(rate_hz: u32) -> Self {
        Self {
            rate_hz,
            player: None,
        }
    }
}

impl Player for PwCat {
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
    use std::cell::RefCell;
    use std::rc::Rc;

    const IN: Option<bool> = Some(true);
    const OUT: Option<bool> = Some(false);
    const RATE: u32 = 16_000;
    const CHUNK: usize = 2 * RATE as usize / 20;

    /// The sound card, as the jack and as the player.
    #[derive(Clone)]
    struct Fake(Rc<RefCell<State>>);

    struct State {
        /// The answers of the jack, the last one for ever.
        jack: Vec<Option<bool>>,
        speaker: Option<bool>,
        stuck: bool,
        setting: bool,
        posture: Posture,
        log: Vec<&'static str>,
        heard: usize,
        /// Goes into Stealth after this many chunks.
        hides_after: usize,
    }

    impl Fake {
        fn new(jack: &[Option<bool>], setting: bool) -> Self {
            Self(Rc::new(RefCell::new(State {
                jack: jack.to_vec(),
                speaker: Some(false),
                stuck: false,
                setting,
                posture: Posture::Off,
                log: Vec::new(),
                heard: 0,
                hides_after: usize::MAX,
            })))
        }

        fn run(&self) -> Outcome {
            let sound = [0; 5 * CHUNK];
            let output = |on: AudioOutput| self.0.borrow_mut().log.push(on.short_tag());
            let stop = AtomicBool::new(false);
            play_pcm(self.clone(), &mut self.clone(), &sound, RATE, &stop, output)
        }

        fn log(&self) -> Vec<&'static str> {
            self.0.borrow().log.clone()
        }

        fn chunks(&self) -> usize {
            self.0.borrow().heard / CHUNK
        }
    }

    impl JackControl for Fake {
        fn plugged(&mut self) -> Option<bool> {
            let mut s = self.0.borrow_mut();
            let was = s.jack[0];
            if s.jack.len() > 1 {
                s.jack.remove(0);
                // The driver.
                if (was, s.jack[0]) == (IN, OUT) {
                    s.speaker = Some(true);
                }
            }
            was
        }

        fn speaker(&mut self) -> Option<bool> {
            self.0.borrow().speaker
        }

        fn set_speaker(&mut self, on: bool) -> bool {
            let mut s = self.0.borrow_mut();
            if !s.stuck {
                s.speaker = Some(on);
                s.log.push(if on { "on" } else { "off" });
            }
            s.speaker == Some(on)
        }

        fn setting(&self) -> bool {
            self.0.borrow().setting
        }

        fn posture(&self) -> Posture {
            self.0.borrow().posture
        }
    }

    impl Player for Fake {
        fn start(&mut self) -> io::Result<()> {
            self.0.borrow_mut().log.push("start");
            Ok(())
        }

        fn feed(&mut self, sound: &[u8]) -> io::Result<bool> {
            let mut s = self.0.borrow_mut();
            s.heard += sound.len();
            if s.heard / CHUNK == s.hides_after {
                s.posture = Posture::Stealth;
            }
            Ok(true)
        }

        fn drained(&mut self) -> bool {
            true
        }

        fn stop(&mut self) {
            self.0.borrow_mut().log.push("stop");
        }

        fn wait(&mut self) {}
    }

    #[test]
    fn headphones_win_and_the_speaker_needs_the_setting_and_no_stealth() {
        use AudioOutput::{Headphones, Speaker};
        use StreamOutcome::{RefusedNoHeadphones, RefusedPosture};
        let all = [Posture::Off, Posture::Stealth, Posture::Passive];
        for posture in all {
            for setting in [true, false] {
                assert_eq!(choose_output(IN, setting, posture), Ok(Headphones));
            }
            for jack in [OUT, None] {
                assert_eq!(choose_output(jack, false, posture), Err(RefusedNoHeadphones));
            }
        }
        for jack in [OUT, None] {
            assert_eq!(choose_output(jack, true, Posture::Off), Ok(Speaker));
            for posture in &all[1..] {
                assert_eq!(choose_output(jack, true, *posture), Err(RefusedPosture));
            }
        }
    }

    #[test]
    fn speaker_switch_is_on_only_while_playing_and_returns_to_off_at_rest() {
        for (jack, setting, log) in [
            (IN, true, ["off", "HP", "start", "stop", "off"]),
            (IN, false, ["off", "HP", "start", "stop", "off"]),
            (OUT, true, ["on", "SPK", "start", "stop", "off"]),
            (None, true, ["on", "SPK", "start", "stop", "off"]),
        ] {
            let f = Fake::new(&[jack], setting);
            assert_eq!(f.0.borrow().speaker, Some(false), "amp off before stream");
            assert_eq!((f.run(), f.chunks()), (Outcome::Done, 5));
            let mut got = f.log();
            got.swap(1, 2);
            assert_eq!(got, log, "{jack:?} {setting}");
            assert_eq!(f.0.borrow().speaker, Some(false), "amp off after stream");
        }
    }

    #[test]
    fn nothing_plays_and_nothing_changes_without_a_place_to_play() {
        for jack in [OUT, None] {
            let f = Fake::new(&[jack], false);
            assert_eq!((f.run(), f.log()), (Outcome::Refused, vec![]));
            let f = Fake::new(&[jack], true);
            f.0.borrow_mut().posture = Posture::Passive;
            assert_eq!((f.run(), f.log()), (Outcome::Blocked, vec![]));
        }
    }

    #[test]
    fn a_speaker_that_cannot_be_switched_means_no_sound() {
        let f = Fake::new(&[IN], true);
        f.0.borrow_mut().speaker = Some(true);
        f.0.borrow_mut().stuck = true;
        assert_eq!((f.run(), f.chunks()), (Outcome::Failed, 0));
    }

    #[test]
    fn a_sound_ends_when_headphones_come_out_and_does_not_go_on_on_the_speaker() {
        for setting in [true, false] {
            let f = Fake::new(&[IN, IN, IN, IN, OUT], setting);
            assert_eq!((f.run(), f.chunks()), (Outcome::Unplugged, 2));
            let log = f.log();
            assert_eq!(log[log.len() - 3..], ["off", "stop", "off"], "quiet first: {log:?}");
            assert_eq!(f.0.borrow().speaker, Some(false));
        }
        // They went in while the speaker played.
        let f = Fake::new(&[OUT, OUT, OUT, IN, OUT], true);
        assert_eq!((f.run(), f.chunks()), (Outcome::Unplugged, 2));
        assert_eq!(f.0.borrow().speaker, Some(false));
        let f = Fake::new(&[IN, OUT], true);
        assert_eq!((f.run(), f.chunks()), (Outcome::Unplugged, 0), "between the checks");
        assert_eq!(f.0.borrow().speaker, Some(false));
    }

    #[test]
    fn stealth_ends_the_sound_on_the_speaker_only() {
        for (jack, outcome, chunks) in [(OUT, Outcome::Blocked, 3), (IN, Outcome::Done, 5)] {
            let f = Fake::new(&[jack], true);
            f.0.borrow_mut().hides_after = 3;
            assert_eq!((f.run(), f.chunks()), (outcome, chunks));
        }
    }

    #[test]
    fn stop_is_heard() {
        let f = Fake::new(&[OUT], true);
        f.0.borrow_mut().speaker = Some(true);
        let stop = AtomicBool::new(true);
        let outcome = play_pcm(f.clone(), &mut f.clone(), &[0; 99], RATE, &stop, |_| {});
        assert_eq!((outcome, f.0.borrow().heard), (Outcome::Stopped, 0));
        assert_eq!(f.0.borrow().speaker, Some(false));
    }

    #[test]
    fn what_the_screens_say_fits() {
        for text in [PLUG_IN, UNPLUGGED, SPEAKER_BLOCKED] {
            assert_eq!(crate::fit_title_px(text, 185), text);
        }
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

    #[test]
    fn pw_cat_args_pin_target_rate_and_explicit_latency() {
        let args = pw_cat_playback_args(48_000, STREAM_PW_LATENCY_MS);
        assert!(args.windows(2).any(|w| w == ["--rate", "48000"]));
        assert!(args.windows(2).any(|w| w == ["--latency", "240ms"]));
        assert!(args.windows(2).any(|w| w == ["--target", SINK]));
    }

    #[test]
    fn fresh_posture_read_denies_speaker_immediately_after_sub_20ms_passive_toggle() {
        struct CachedFileJack {
            speaker: Option<bool>,
            switched_on: bool,
            cache: PostureCache,
        }

        impl JackControl for CachedFileJack {
            fn plugged(&mut self) -> Option<bool> {
                OUT
            }

            fn speaker(&mut self) -> Option<bool> {
                self.speaker
            }

            fn set_speaker(&mut self, on: bool) -> bool {
                if on && self.cache.read_fresh() != Posture::Off {
                    self.speaker = Some(false);
                    return false;
                }
                if on {
                    self.switched_on = true;
                }
                self.speaker = Some(on);
                true
            }

            fn setting(&self) -> bool {
                true
            }

            fn posture(&self) -> Posture {
                self.cache.read_cached()
            }

            fn fresh_posture(&self) -> Posture {
                self.cache.read_fresh()
            }
        }

        let prev_stealth = std::env::var_os("CZ_STEALTH");
        let prev_file = std::env::var_os("CZ_STEALTH_FILE");
        let posture_path =
            std::env::temp_dir().join(format!("cz-audio-posture-{}", std::process::id()));
        std::fs::write(&posture_path, "STEALTH_MODE=off\nPASSIVE_MODE=off\n").unwrap();
        std::env::remove_var("CZ_STEALTH");
        std::env::set_var("CZ_STEALTH_FILE", &posture_path);

        let mut jack = CachedFileJack {
            speaker: Some(false),
            switched_on: false,
            cache: PostureCache::default(),
        };

        let t0 = Instant::now();
        assert_eq!(jack.posture(), Posture::Off);

        std::fs::write(&posture_path, "STEALTH_MODE=on\nPASSIVE_MODE=on\n").unwrap();
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(20),
            "posture toggle took {elapsed:?}"
        );
        // Steady-state polling still uses the 200 ms permission cache until invalidated.
        assert_eq!(jack.posture(), Posture::Off);

        // Speaker acquisition performs an uncached fresh read and invalidates the cache.
        assert!(!jack.set_speaker(true));
        assert!(!jack.switched_on);
        assert_eq!(jack.posture(), Posture::Passive);

        // Re-prime cache with Off, toggle to Passive in < 20 ms, and test AudioRouteGuard::acquire.
        std::fs::write(&posture_path, "STEALTH_MODE=off\nPASSIVE_MODE=off\n").unwrap();
        let t1 = Instant::now();
        assert_eq!(jack.fresh_posture(), Posture::Off);
        std::fs::write(&posture_path, "STEALTH_MODE=on\nPASSIVE_MODE=on\n").unwrap();
        assert!(t1.elapsed() < Duration::from_millis(20));
        assert_eq!(jack.posture(), Posture::Off);

        let res = AudioRouteGuard::acquire(jack);
        assert!(matches!(res, Err(StreamOutcome::RefusedPosture)));

        match prev_stealth {
            Some(v) => std::env::set_var("CZ_STEALTH", v),
            None => std::env::remove_var("CZ_STEALTH"),
        }
        match prev_file {
            Some(v) => std::env::set_var("CZ_STEALTH_FILE", v),
            None => std::env::remove_var("CZ_STEALTH_FILE"),
        }
        let _ = std::fs::remove_file(&posture_path);
    }
}
