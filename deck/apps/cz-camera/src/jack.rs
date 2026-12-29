//! Memo playback. `cz-deck --camera-player` is a process of its own: whatever happens to the
//! camera, it ends the sound and puts the speaker back.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cz_hub::speaker;
use cz_kit::audio::{play_pcm, Es8389Jack, Outcome, PwCat};

use crate::voice::RATE;

fn parent_hidden(ppid: u32) -> bool {
    if ppid <= 1 || std::env::var_os("FLIPCTL_HOSTED").is_none() {
        return false;
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .is_some_and(|dir| PathBuf::from(dir).join(format!("hidden-{ppid}")).exists())
}

/// The player process: the memo comes in on stdin. Where it plays and the outcome go out.
pub fn player() {
    static STOP: AtomicBool = AtomicBool::new(false);
    extern "C" fn on_signal(_: libc::c_int) {
        STOP.store(true, Ordering::Relaxed);
    }
    // SAFETY: `getppid` has no preconditions; the handler only sets an atomic flag.
    let ppid = unsafe { libc::getppid() as u32 };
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
    std::thread::spawn(move || {
        while !STOP.load(Ordering::Relaxed) {
            if parent_hidden(ppid) {
                speaker::set_switch(false);
                STOP.store(true, Ordering::Relaxed);
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    });
    let outcome = match (read, Es8389Jack::open()) {
        (Ok(()), Ok(jack)) => {
            let mut player = PwCat::new(RATE);
            play_pcm(jack, &mut player, &sound, RATE, &STOP, |to| say(to.label()))
        }
        _ => Outcome::Failed,
    };
    speaker::rest();
    say(Outcome::ALL
        .iter()
        .find(|(o, _)| *o == outcome)
        .map_or("failed", |(_, name)| name));
}

fn say(line: &str) {
    let mut out = io::stdout();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}
