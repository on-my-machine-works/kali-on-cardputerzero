//! Memo playback, for headphones only. `cz-deck --camera-player` is a process of its
//! own: whatever happens to the camera, it ends the sound and gives the speaker back.
//!
//! The speaker is switched off before the first sample and back on only after the sound
//! has drained, so pulling the plug in the middle of a memo is silent.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const PLUG_IN: &str = "Plug in headphones to play";

const CARD: &str = "ES8389Audio";
const SINK: &str = "alsa_output.platform-sound.stereo-fallback";
const JACK_INPUT: &str = "ES8389-Audio Headphones";
/// 50 ms of sound: how far the stream may run before the jack is looked at again.
const CHUNK: usize = 2 * crate::voice::RATE as usize / 20;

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

/// Play `sound` (16 kHz mono s16le), but only into headphones.
pub fn play(
    route: &mut impl Route,
    sound: &[u8],
    stop: &AtomicBool,
    started: impl FnOnce(),
) -> Outcome {
    if route.plugged() != Some(true) {
        return Outcome::Refused;
    }
    let Some(speaker) = route.speaker() else {
        return Outcome::Refused;
    };
    let outcome = if !route.set_speaker(false)
        || route.speaker() != Some(false)
        || route.plugged() != Some(true)
    {
        Outcome::Refused
    } else if route.start().is_err() {
        Outcome::Failed
    } else {
        started();
        let outcome = stream(route, sound, stop);
        route.stop();
        outcome
    };
    if speaker {
        route.set_speaker(true);
    }
    outcome
}

fn stream(route: &mut impl Route, sound: &[u8], stop: &AtomicBool) -> Outcome {
    let mut chunks = sound.chunks(CHUNK);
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

/// The ES8389 card: the jack's input switch (GPIO17), the speaker's mixer switch
/// (GPIO24), and PipeWire for the sound.
struct Es8389 {
    jack: File,
    player: Option<Child>,
}

impl Es8389 {
    fn open() -> io::Result<Self> {
        for dir in fs::read_dir("/sys/class/input")?.flatten() {
            let name = fs::read_to_string(dir.path().join("device/name")).unwrap_or_default();
            if name.trim() == JACK_INPUT && dir.file_name().as_encoded_bytes().starts_with(b"event")
            {
                let jack = File::open(std::path::Path::new("/dev/input").join(dir.file_name()))?;
                // Two players must never restore GPIO24 underneath one another.
                // SAFETY: the file stays open through speaker restoration.
                if unsafe { libc::flock(jack.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                return Ok(Self { jack, player: None });
            }
        }
        Err(io::ErrorKind::NotFound.into())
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

fn parse_switch(text: &str) -> Option<bool> {
    match text
        .lines()
        .find_map(|l| l.trim().strip_prefix(": values="))?
    {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

impl Route for Es8389 {
    fn plugged(&mut self) -> Option<bool> {
        const SW_HEADPHONE_INSERT: u8 = 1 << 2;
        const EVIOCGSW_8: libc::c_ulong = 0x8008_451b;
        let mut bits = [0u8; 8];
        // SAFETY: the ioctl writes at most the 8 bytes its number names.
        let got = unsafe { libc::ioctl(self.jack.as_raw_fd(), EVIOCGSW_8 as _, bits.as_mut_ptr()) };
        (got >= 0).then_some(bits[0] & SW_HEADPHONE_INSERT != 0)
    }

    fn speaker(&mut self) -> Option<bool> {
        Self::amixer(&["cget", "name=Speaker Switch"])
    }

    fn set_speaker(&mut self, on: bool) -> bool {
        Self::amixer(&["cset", "name=Speaker Switch", if on { "on" } else { "off" }]) == Some(on)
    }

    fn start(&mut self) -> io::Result<()> {
        let rate = crate::voice::RATE.to_string();
        let mut child = Command::new("/usr/bin/pw-cat")
            .args([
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
            // Without this, WirePlumber moves the stream to another sink, such as HDMI.
            .args([
                "-P",
                "{ node.dont-fallback = true node.dont-reconnect = true node.dont-move = true }",
                "-",
            ])
            .env_remove("PIPEWIRE_NODE")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let pipe = child.stdin.as_ref().expect("piped").as_raw_fd();
        // SAFETY: `pipe` is open. A short pipe keeps the writes in step with the sound.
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
        // Up to 4096 bytes, a pipe takes all of a write or nothing.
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
        // What the codec still holds must not reach a speaker switched on again.
        std::thread::sleep(Duration::from_millis(150));
    }

    fn wait(&mut self) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The player process: the memo comes in on stdin, `playing` and the outcome go out.
pub fn player() {
    static STOP: AtomicBool = AtomicBool::new(false);
    extern "C" fn on_signal(_: libc::c_int) {
        STOP.store(true, Ordering::Relaxed);
    }
    // SAFETY: the handler only sets a flag. In a session of its own, the process is not
    // in the group that czctl kills with the app.
    unsafe {
        libc::setsid();
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(sig, on_signal as *const () as libc::sighandler_t);
        }
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let mut len = [0u8; 4];
    let mut sound = Vec::new();
    let read = io::stdin().read_exact(&mut len).and_then(|()| {
        let len = (u32::from_le_bytes(len) as usize).min(2 * crate::voice::MAX_SAMPLES);
        sound.resize(len, 0);
        io::stdin().read_exact(&mut sound)
    });
    // The other end stays open while the camera lives. Its end means: stop.
    std::thread::spawn(|| {
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        STOP.store(true, Ordering::Relaxed);
    });
    let outcome = match (read, Es8389::open()) {
        (Ok(()), Ok(mut card)) => play(&mut card, &sound, &STOP, || say("playing")),
        _ => Outcome::Refused,
    };
    say(Outcome::ALL
        .iter()
        .find(|(o, _)| *o == outcome)
        .map_or("failed", |(_, name)| name));
}

fn say(line: &str) {
    let mut out = io::stdout();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        /// The jack's answers, the last one for ever.
        jack: Vec<Option<bool>>,
        speaker: Option<bool>,
        stuck: bool,
        log: Vec<&'static str>,
        heard: usize,
    }

    impl Fake {
        fn new(jack: &[Option<bool>]) -> Self {
            Self {
                jack: jack.to_vec(),
                speaker: Some(true),
                stuck: false,
                log: Vec::new(),
                heard: 0,
            }
        }

        fn run(&mut self) -> Outcome {
            play(self, &[0; 5 * CHUNK], &AtomicBool::new(false), || {})
        }
    }

    impl Route for Fake {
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
        fn start(&mut self) -> io::Result<()> {
            self.log.push("start");
            Ok(())
        }
        fn feed(&mut self, sound: &[u8]) -> io::Result<bool> {
            assert_eq!(self.speaker, Some(false), "sound with the speaker on");
            self.heard += sound.len();
            Ok(true)
        }
        fn drained(&mut self) -> bool {
            true
        }
        fn stop(&mut self) {
            assert_eq!(
                self.speaker,
                Some(false),
                "the speaker came back before the sound ended"
            );
            self.log.push("stop");
        }
        fn wait(&mut self) {}
    }

    const IN: Option<bool> = Some(true);
    const OUT: Option<bool> = Some(false);

    #[test]
    fn headphones_hear_all_of_it_and_the_speaker_comes_back() {
        let mut f = Fake::new(&[IN]);
        assert_eq!(f.run(), Outcome::Done);
        assert_eq!(f.heard, 5 * CHUNK);
        assert_eq!(f.log, ["speaker off", "start", "stop", "speaker on"]);
    }

    #[test]
    fn no_headphones_or_no_answer_means_no_sound() {
        for jack in [OUT, None] {
            let mut f = Fake::new(&[jack]);
            assert_eq!(f.run(), Outcome::Refused);
            assert!(f.log.is_empty(), "{:?}", f.log);
        }
    }

    #[test]
    fn a_speaker_that_cannot_be_switched_off_means_no_sound() {
        let mut f = Fake::new(&[IN]);
        f.stuck = true;
        assert_eq!(f.run(), Outcome::Refused);
        f.stuck = false;
        f.speaker = None;
        assert_eq!(f.run(), Outcome::Refused);
        assert_eq!(f.heard, 0);
    }

    #[test]
    fn pulling_the_plug_ends_the_sound_before_the_speaker_is_back() {
        for gone in [OUT, None] {
            let mut f = Fake::new(&[IN, IN, IN, IN, gone]);
            assert_eq!(f.run(), Outcome::Unplugged);
            assert_eq!(f.heard, 2 * CHUNK);
            assert_eq!(f.log, ["speaker off", "start", "stop", "speaker on"]);
        }
        let mut f = Fake::new(&[IN, OUT]);
        assert_eq!(f.run(), Outcome::Refused, "pulled between the checks");
        assert_eq!(f.log, ["speaker off", "speaker on"]);
    }

    #[test]
    fn a_speaker_that_was_off_stays_off() {
        let mut f = Fake::new(&[IN]);
        f.speaker = Some(false);
        assert_eq!(f.run(), Outcome::Done);
        assert_eq!(f.log, ["speaker off", "start", "stop"]);
    }

    #[test]
    fn stop_is_heard() {
        let mut f = Fake::new(&[IN]);
        assert_eq!(
            play(&mut f, &[0; 99], &AtomicBool::new(true), || {}),
            Outcome::Stopped
        );
        assert_eq!(f.heard, 0);
    }

    #[test]
    fn the_mixer_answer_is_read_strictly() {
        let on = "numid=21,iface=MIXER,name='Speaker Switch'\n  ; type=BOOLEAN,access=rw------,values=1\n  : values=on\n";
        assert_eq!(parse_switch(on), Some(true));
        assert_eq!(parse_switch(&on.replace("=on", "=off")), Some(false));
        assert_eq!(parse_switch(&on.replace("=on", "=on,off")), None);
        assert_eq!(parse_switch(""), None);
    }
}
