//! The speaker switch (Settings > Display & Sound).

use cz_hub::speaker;
use std::sync::{Mutex, PoisonError};

/// The mixer takes too long for the thread that draws.
pub fn toggle() {
    if let Err(e) = speaker::save(!speaker::on()) {
        eprintln!("speaker        not saved: {e}");
        return;
    }
    std::thread::spawn(|| {
        // One at a time, so the last one has the last setting.
        static MIXER: Mutex<()> = Mutex::new(());
        let _one = MIXER.lock().unwrap_or_else(PoisonError::into_inner);
        speaker::rest();
    });
}
