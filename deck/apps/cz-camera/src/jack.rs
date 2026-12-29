//! Memo playback. `cz-deck --camera-player` is a process of its own: whatever happens to the
//! camera, it ends the sound and puts the speaker back.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use cz_kit::audio::{play_pcm, Es8389Jack, Outcome, PwCat};

use crate::voice::RATE;

/// The player process: the memo comes in on stdin. Where it plays and the outcome go out.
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
    let outcome = match (read, Es8389Jack::open()) {
        (Ok(()), Ok(jack)) => {
            let mut player = PwCat::new(RATE);
            play_pcm(jack, &mut player, &sound, RATE, &STOP, |to| say(to.label()))
        }
        _ => Outcome::Failed,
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
