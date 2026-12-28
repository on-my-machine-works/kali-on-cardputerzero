//! Memo playback, for headphones only. `cz-deck --camera-player` is a process of its
//! own: whatever happens to the camera, it ends the sound and gives the speaker back.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

pub use cz_kit::audio::{parse_switch, Es8389, Outcome, Route, PLUG_IN};

/// Play `sound` (16 kHz mono s16le), strictly into headphones.
pub fn play(
    route: &mut impl Route,
    sound: &[u8],
    stop: &AtomicBool,
    started: impl FnOnce(),
) -> Outcome {
    cz_kit::audio::play_pcm(route, sound, crate::voice::RATE, stop, started)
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
    let outcome = match (read, Es8389::open(crate::voice::RATE)) {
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

    const CHUNK: usize = 2 * crate::voice::RATE as usize / 20;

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
