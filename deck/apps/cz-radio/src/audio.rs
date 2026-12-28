//! Plays `rtl_fm` through `pw-cat`, in the headphones or on the speaker. The speaker is only on
//! while a sound plays: not in Stealth or Passive, and not after the app ends.

use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cz_kit::audio::{
    current_posture, force_es8389_speaker_off, probe_headphones_plugged, relay_s16le_scaled,
    spawn_pw_cat_playback, speaker_allowed_now, AudioOutput, AudioRouteGuard, Es8389RouteJack,
    StreamOutcome, CODEC_DRAIN_WAIT, DEFAULT_HEADPHONES_VOL_PCT, DEFAULT_SPEAKER_VOL_PCT,
    MAX_VOL_PCT, MIN_VOL_PCT, PLUG_IN_WIRED, SINK, SPEAKER_BLOCKED_POSTURE, VOL_STEP_PCT,
};
use cz_kit::{Kv, Tone};
use cz_runner::handoff::{self, find_executable, TermJob};
use cz_runner::Ending;

use crate::sweep::format_freq_mhz;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AudioDemod {
    Wbfm,
    AirbandAm,
    VhfNbfm,
    UhfNbfm,
}

impl AudioDemod {
    pub const ALL: [Self; 4] = [Self::Wbfm, Self::AirbandAm, Self::VhfNbfm, Self::UhfNbfm];

    pub fn next(self) -> Self {
        match self {
            Self::Wbfm => Self::AirbandAm,
            Self::AirbandAm => Self::VhfNbfm,
            Self::VhfNbfm => Self::UhfNbfm,
            Self::UhfNbfm => Self::Wbfm,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Wbfm => "WBFM Bcast",
            Self::AirbandAm => "Airband AM",
            Self::VhfNbfm => "VHF NBFM",
            Self::UhfNbfm => "UHF/ISM FM",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Wbfm => "WBFM",
            Self::AirbandAm => "AM",
            Self::VhfNbfm => "VHF-FM",
            Self::UhfNbfm => "UHF-FM",
        }
    }

    pub fn band_desc(self) -> &'static str {
        match self {
            Self::Wbfm => "88.0 - 108.0 MHz (de-emp)",
            Self::AirbandAm => "118.0 - 137.0 MHz (AM)",
            Self::VhfNbfm => "144.0 - 148.0 MHz (2m FM)",
            Self::UhfNbfm => "433 / 446 / 868 / 915 MHz",
        }
    }

    pub fn bounds_hz(self) -> (u64, u64) {
        match self {
            Self::Wbfm => (87_500_000, 108_500_000),
            Self::AirbandAm => (118_000_000, 137_000_000),
            Self::VhfNbfm => (136_000_000, 174_000_000),
            Self::UhfNbfm => (24_000_000, 1_766_000_000),
        }
    }

    pub fn default_freq_hz(self) -> u64 {
        match self {
            Self::Wbfm => 98_100_000,
            Self::AirbandAm => 121_500_000,
            Self::VhfNbfm => 146_520_000,
            Self::UhfNbfm => 446_006_250,
        }
    }

    pub fn step_hz(self) -> u64 {
        match self {
            Self::Wbfm => 100_000,
            Self::AirbandAm | Self::VhfNbfm | Self::UhfNbfm => 25_000,
        }
    }

    pub fn default_squelch(self) -> u32 {
        match self {
            Self::Wbfm => 0,
            Self::AirbandAm => 35,
            Self::VhfNbfm | Self::UhfNbfm => 30,
        }
    }

    pub fn pcm_rate_hz(self) -> u32 {
        match self {
            Self::Wbfm => 32_000,
            Self::AirbandAm | Self::VhfNbfm | Self::UhfNbfm => 24_000,
        }
    }

    pub fn rtl_fm_mod_flag(self) -> &'static str {
        match self {
            Self::Wbfm => "wbfm",
            Self::AirbandAm => "am",
            Self::VhfNbfm | Self::UhfNbfm => "fm",
        }
    }

    pub fn for_freq_hz(freq_hz: u64) -> Self {
        if (87_500_000..=108_500_000).contains(&freq_hz) {
            Self::Wbfm
        } else if (108_500_001..=137_500_000).contains(&freq_hz) {
            Self::AirbandAm
        } else if (137_500_001..=299_999_999).contains(&freq_hz) {
            Self::VhfNbfm
        } else {
            Self::UhfNbfm
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AudioConfig {
    pub demod: AudioDemod,
    pub freq_hz: u64,
    pub squelch: u32,
    pub output: AudioOutput,
    pub hp_vol_pct: u16,
    pub spk_vol_pct: u16,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self::for_demod(AudioDemod::Wbfm)
    }
}

impl AudioConfig {
    pub fn for_demod(demod: AudioDemod) -> Self {
        Self {
            demod,
            freq_hz: demod.default_freq_hz(),
            squelch: demod.default_squelch(),
            output: AudioOutput::Headphones,
            hp_vol_pct: DEFAULT_HEADPHONES_VOL_PCT,
            spk_vol_pct: DEFAULT_SPEAKER_VOL_PCT,
        }
    }

    pub fn with_demod(self, demod: AudioDemod) -> Self {
        Self {
            demod,
            freq_hz: demod.default_freq_hz(),
            squelch: demod.default_squelch(),
            ..self
        }
    }

    pub fn tune_for_freq(freq_hz: u64) -> Self {
        Self::default().retune_hz(freq_hz)
    }

    pub fn retune_hz(self, freq_hz: u64) -> Self {
        let demod = AudioDemod::for_freq_hz(freq_hz);
        let (lo, hi) = demod.bounds_hz();
        Self {
            demod,
            freq_hz: freq_hz.clamp(lo, hi),
            squelch: if demod == self.demod {
                self.squelch
            } else {
                demod.default_squelch()
            },
            ..self
        }
    }

    pub fn volume_pct(self) -> u16 {
        match self.output {
            AudioOutput::Headphones => self.hp_vol_pct,
            AudioOutput::Speaker => self.spk_vol_pct,
        }
    }

    pub fn step_volume(&mut self, up: bool) -> u16 {
        let slot = match self.output {
            AudioOutput::Headphones => &mut self.hp_vol_pct,
            AudioOutput::Speaker => &mut self.spk_vol_pct,
        };
        *slot = if up {
            (*slot + VOL_STEP_PCT).min(MAX_VOL_PCT)
        } else {
            slot.saturating_sub(VOL_STEP_PCT).max(MIN_VOL_PCT)
        };
        *slot
    }

    pub fn step_freq(&mut self, forward: bool) {
        let step = self.demod.step_hz();
        let (lo, hi) = self.demod.bounds_hz();
        self.freq_hz = if forward {
            if self.freq_hz + step > hi {
                lo
            } else {
                self.freq_hz + step
            }
        } else if self.freq_hz < lo + step {
            hi
        } else {
            self.freq_hz - step
        };
    }

    pub fn step_squelch(&mut self, up: bool) {
        self.squelch = if up {
            (self.squelch + 10).min(150)
        } else {
            self.squelch.saturating_sub(10)
        };
    }

    pub fn rtl_fm_args(self, dev_idx: usize) -> Vec<String> {
        let mut args = vec![
            "-d".into(),
            dev_idx.to_string(),
            "-f".into(),
            self.freq_hz.to_string(),
            "-M".into(),
            self.demod.rtl_fm_mod_flag().into(),
        ];
        match self.demod {
            AudioDemod::Wbfm => {
                args.extend(["-r".into(), "32000".into()]);
                if self.squelch > 0 {
                    args.extend(["-l".into(), self.squelch.to_string()]);
                }
            }
            AudioDemod::AirbandAm | AudioDemod::VhfNbfm | AudioDemod::UhfNbfm => {
                args.extend([
                    "-s".into(),
                    "24000".into(),
                    "-r".into(),
                    "24000".into(),
                    "-l".into(),
                    self.squelch.to_string(),
                ]);
            }
        }
        args.push("-".into());
        args
    }

    pub fn detail_items(
        self,
        headphones: Option<bool>,
        speaker_blocked: bool,
        running: bool,
        rtl_fm_ok: bool,
        last_err: Option<&str>,
    ) -> Vec<Kv> {
        let step_khz = self.demod.step_hz() as f64 / 1_000.0;
        let vol = self.volume_pct();
        let vol_tone = if running { Tone::Ok } else { Tone::Fg };
        let sql_text = if self.squelch == 0 {
            "Open (0)  < -/+ 10 >".into()
        } else {
            format!("Level {}  < -/+ 10 >", self.squelch)
        };
        let (out_text, out_tone) = match self.output {
            AudioOutput::Headphones => match headphones {
                Some(true) if running => ("Headphones (LIVE, spk off)  < [7] >".into(), Tone::Ok),
                Some(true) => ("Headphones ready (spk off)  < [7] >".into(), Tone::Ok),
                Some(false) | None if speaker_blocked => {
                    (format!("{PLUG_IN_WIRED} (SPK locked)"), Tone::Warn)
                }
                Some(false) | None => (format!("{PLUG_IN_WIRED}  < [7] SPK >"), Tone::Warn),
            },
            AudioOutput::Speaker => {
                if running {
                    ("Internal Speaker (LIVE)  < [7] HP >".into(), Tone::Warn)
                } else {
                    ("Internal Speaker (idle, spk off)  < [7] >".into(), Tone::Accent)
                }
            }
        };
        let status = if let Some(err) = last_err {
            (err.to_string(), Tone::Bad)
        } else if !rtl_fm_ok {
            ("rtl_fm missing (apt install rtl-sdr)".into(), Tone::Warn)
        } else if running {
            (
                format!(
                    "LIVE {} Hz s16le @ {vol}% ({})",
                    self.demod.pcm_rate_hz(),
                    self.output.short_tag()
                ),
                Tone::Ok,
            )
        } else {
            ("Stopped ([8] Listen | / cz-term)".into(), Tone::Dim)
        };
        vec![
            Kv::new(
                "Tuned",
                format!(
                    "{}  < -/+ {:.0} kHz >",
                    format_freq_mhz(self.freq_hz as f64),
                    step_khz
                ),
            )
            .tone(Tone::Accent),
            Kv::new(
                "Volume",
                format!("{vol}% ({})  < -/+ 10% >", self.output.short_tag()),
            )
            .tone(vol_tone),
            Kv::new("Squelch", sql_text),
            Kv::new("Output", out_text).tone(out_tone),
            Kv::new(
                "Preset",
                format!("{} ({})  < [6] >", self.demod.label(), self.demod.band_desc()),
            ),
            Kv::new("State", status.0).tone(status.1),
        ]
    }
}

fn kill_and_reap(child: &mut Child, pgid_kill: bool) {
    let pid = child.id() as i32;
    if pgid_kill && pid > 0 {
        // SAFETY: `child` was spawned with `process_group(0)` so `-pid` targets its group.
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
        }
    } else if pid > 0 {
        // SAFETY: `pid` is a live unwaited child process owned by `Child`.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(120) {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    if pgid_kill && pid > 0 {
        // SAFETY: the same group, which has not been waited for yet.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

struct ActiveAbort {
    stop: Arc<AtomicBool>,
    rtl_pgid: i32,
    pw_pid: i32,
    done: Arc<(Mutex<bool>, Condvar)>,
}

static ACTIVE_ABORT: Mutex<Option<ActiveAbort>> = Mutex::new(None);

/// Also for the exit hook, so this does not wait for the worker without a limit.
pub fn emergency_stop() {
    let active = ACTIVE_ABORT.lock().ok().and_then(|mut g| g.take());
    if let Some(a) = active {
        a.stop.store(true, Ordering::Release);
        if a.pw_pid > 0 {
            // SAFETY: `pw_pid` is a child that the worker has not waited for yet.
            unsafe {
                libc::kill(a.pw_pid, libc::SIGTERM);
            }
        }
        if a.rtl_pgid > 0 {
            // SAFETY: `rtl_fm` was spawned with `process_group(0)`.
            unsafe {
                libc::kill(-a.rtl_pgid, libc::SIGTERM);
            }
        }
        let (lock, cv) = &*a.done;
        if let Ok(mut finished) = lock.lock() {
            let deadline = Instant::now() + Duration::from_millis(450);
            while !*finished {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let Ok((g, _)) = cv.wait_timeout(finished, rem) else {
                    break;
                };
                finished = g;
            }
        }
    }
    let _ = force_es8389_speaker_off();
}

const HIDDEN_POLL: Duration = Duration::from_millis(15);

/// Nobody can see or stop the sound of a hidden app, so it ends there. The speaker goes off
/// before the programs end, which can take a while.
fn stop_when_hidden(
    stop: &AtomicBool,
    hidden: impl Fn() -> bool,
    speaker_off: impl Fn(),
    end: impl Fn(),
) {
    while !stop.load(Ordering::Acquire) {
        if hidden() {
            speaker_off();
            end();
            return;
        }
        thread::sleep(HIDDEN_POLL);
    }
}

pub struct AudioWorker {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl AudioWorker {
    pub fn start(
        dev_idx: usize,
        cfg: AudioConfig,
        volume_pct: Arc<AtomicU16>,
        after: Option<Ending>,
        on_done: impl FnOnce(StreamOutcome, Option<String>) + Send + 'static,
    ) -> Self {
        volume_pct.store(cfg.volume_pct(), Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let done_pair = Arc::new((Mutex::new(false), Condvar::new()));
        if let Ok(mut slot) = ACTIVE_ABORT.lock() {
            *slot = Some(ActiveAbort {
                stop: stop.clone(),
                rtl_pgid: 0,
                pw_pid: 0,
                done: done_pair.clone(),
            });
        }
        let watched = stop.clone();
        thread::spawn(move || {
            let off = || {
                let _ = force_es8389_speaker_off();
            };
            stop_when_hidden(&watched, cz_cap::app_hidden, off, emergency_stop);
        });
        let join = thread::spawn(move || {
            struct DoneNotify(Arc<(Mutex<bool>, Condvar)>);
            impl Drop for DoneNotify {
                fn drop(&mut self) {
                    if let Ok(mut slot) = ACTIVE_ABORT.lock() {
                        *slot = None;
                    }
                    let (lock, cv) = &*self.0;
                    if let Ok(mut finished) = lock.lock() {
                        *finished = true;
                        cv.notify_all();
                    }
                }
            }
            let _notify = DoneNotify(done_pair);

            if let Some(ending) = after {
                ending.wait();
            }
            if stop_flag.load(Ordering::Acquire) {
                let _ = force_es8389_speaker_off();
                on_done(StreamOutcome::Stopped, None);
                return;
            }
            if cz_runner::fixture_mode() {
                match cfg.output {
                    AudioOutput::Headphones => {
                        if probe_headphones_plugged() != Some(true) {
                            on_done(StreamOutcome::RefusedNoHeadphones, None);
                            return;
                        }
                        while !stop_flag.load(Ordering::Acquire) {
                            if probe_headphones_plugged() != Some(true) {
                                on_done(StreamOutcome::Unplugged, None);
                                return;
                            }
                            thread::sleep(Duration::from_millis(25));
                        }
                        on_done(StreamOutcome::Stopped, None);
                    }
                    AudioOutput::Speaker => {
                        if !speaker_allowed_now() {
                            on_done(StreamOutcome::RefusedPosture, None);
                            return;
                        }
                        let mut was_plugged = probe_headphones_plugged() == Some(true);
                        while !stop_flag.load(Ordering::Acquire) {
                            let now_plugged = probe_headphones_plugged() == Some(true);
                            if now_plugged {
                                was_plugged = true;
                            } else if was_plugged {
                                on_done(StreamOutcome::Unplugged, None);
                                return;
                            }
                            if !speaker_allowed_now() {
                                on_done(StreamOutcome::PostureBlocked, None);
                                return;
                            }
                            thread::sleep(Duration::from_millis(25));
                        }
                        on_done(StreamOutcome::Stopped, None);
                    }
                }
                return;
            }

            let Ok(jack) = Es8389RouteJack::open() else {
                let _ = force_es8389_speaker_off();
                on_done(StreamOutcome::RefusedHardware, None);
                return;
            };
            let mut guard = match AudioRouteGuard::acquire(jack, cfg.output) {
                Ok(g) => g,
                Err(reason) => {
                    on_done(reason, None);
                    return;
                }
            };

            let args = cfg.rtl_fm_args(dev_idx);
            let mut rtl = match Command::new("rtl_fm")
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0)
                .spawn()
            {
                Ok(c) => c,
                Err(e) => {
                    guard.mark_drained();
                    drop(guard);
                    on_done(StreamOutcome::Failed, Some(format!("rtl_fm: {e}")));
                    return;
                }
            };

            let Some(rtl_stdout) = rtl.stdout.take() else {
                kill_and_reap(&mut rtl, true);
                guard.mark_drained();
                drop(guard);
                on_done(StreamOutcome::Failed, Some("rtl_fm stdout unavailable".into()));
                return;
            };

            let stderr_slot = Arc::new(Mutex::new(None::<String>));
            if let Some(err_pipe) = rtl.stderr.take() {
                let slot = stderr_slot.clone();
                thread::spawn(move || {
                    let reader = BufReader::new(err_pipe);
                    for line in reader.lines().take(64).flatten() {
                        let t = line.trim();
                        let low = t.to_ascii_lowercase();
                        if low.contains("error")
                            || low.contains("failed")
                            || low.contains("no supported")
                            || low.contains("usb_claim_interface")
                        {
                            if let Ok(mut g) = slot.lock() {
                                *g = Some(cz_kit::fit(t, 44));
                            }
                        }
                    }
                });
            }

            let mut pw = match spawn_pw_cat_playback(cfg.demod.pcm_rate_hz(), Stdio::piped()) {
                Ok(c) => c,
                Err(e) => {
                    kill_and_reap(&mut rtl, true);
                    guard.mark_drained();
                    drop(guard);
                    on_done(StreamOutcome::Failed, Some(format!("pw-cat: {e}")));
                    return;
                }
            };

            let Some(pw_stdin) = pw.stdin.take() else {
                kill_and_reap(&mut pw, false);
                kill_and_reap(&mut rtl, true);
                guard.mark_drained();
                drop(guard);
                on_done(StreamOutcome::Failed, Some("pw-cat stdin unavailable".into()));
                return;
            };

            if let Ok(mut slot) = ACTIVE_ABORT.lock() {
                if let Some(a) = slot.as_mut() {
                    if Arc::ptr_eq(&a.stop, &stop_flag) {
                        a.rtl_pgid = rtl.id() as i32;
                        a.pw_pid = pw.id() as i32;
                    }
                }
            }

            let relay_stop = stop_flag.clone();
            let relay_vol = volume_pct.clone();
            let relay_join = thread::spawn(move || {
                let _ = relay_s16le_scaled(rtl_stdout, pw_stdin, &relay_vol, &relay_stop);
            });

            let outcome = loop {
                if stop_flag.load(Ordering::Acquire) {
                    break StreamOutcome::Stopped;
                }
                if let Some(cutoff) = guard.poll_cutoff(current_posture()) {
                    break cutoff;
                }
                if let Ok(Some(st)) = rtl.try_wait() {
                    break if st.success() {
                        StreamOutcome::Done
                    } else {
                        StreamOutcome::Failed
                    };
                }
                if let Ok(Some(st)) = pw.try_wait() {
                    break if st.success() {
                        StreamOutcome::Done
                    } else {
                        StreamOutcome::Failed
                    };
                }
                thread::sleep(Duration::from_millis(35));
            };

            stop_flag.store(true, Ordering::Release);
            kill_and_reap(&mut pw, false);
            kill_and_reap(&mut rtl, true);
            let _ = relay_join.join();
            thread::sleep(CODEC_DRAIN_WAIT);
            guard.mark_drained();
            drop(guard);

            let err_msg = stderr_slot.lock().ok().and_then(|mut g| g.take());
            on_done(outcome, err_msg);
        });
        Self {
            stop,
            join: Some(join),
        }
    }

    pub fn stop_and_wait(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AudioWorker {
    fn drop(&mut self) {
        self.stop_and_wait();
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TermTemplate {
    Rtl433 { dev_idx: usize, freq_hz: u64 },
    RtlFm { dev_idx: usize, cfg: AudioConfig },
}

impl TermTemplate {
    /// `launcher_script` refuses quotes and brackets.
    pub fn shell_command(self) -> String {
        match self {
            Self::Rtl433 { dev_idx, freq_hz } => format!(
                "/usr/bin/rtl_433 -d {dev_idx} -f {freq_hz} -M level; echo; echo Press Enter to close.; read -r _"
            ),
            Self::RtlFm { dev_idx, cfg } => {
                let mode = cfg.demod.rtl_fm_mod_flag();
                let rate = cfg.demod.pcm_rate_hz();
                let sql = cfg.squelch;
                if cfg.demod == AudioDemod::Wbfm && sql == 0 {
                    format!(
                        "/usr/bin/rtl_fm -d {dev_idx} -f {} -M {mode} -r {rate} - | /usr/bin/pw-cat --playback --raw --format s16 --channels 1 --rate {rate} --target {SINK} -; echo; echo Press Enter to close.; read -r _",
                        cfg.freq_hz
                    )
                } else {
                    format!(
                        "/usr/bin/rtl_fm -d {dev_idx} -f {} -M {mode} -s {rate} -r {rate} -l {sql} - | /usr/bin/pw-cat --playback --raw --format s16 --channels 1 --rate {rate} --target {SINK} -; echo; echo Press Enter to close.; read -r _",
                        cfg.freq_hz
                    )
                }
            }
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Rtl433 { .. } => "RTL-SDR 433 CLI",
            Self::RtlFm { .. } => "RTL-SDR FM CLI",
        }
    }

    pub fn file_slug(self) -> &'static str {
        match self {
            Self::Rtl433 { .. } => "radio-rtl433",
            Self::RtlFm { .. } => "radio-rtlfm",
        }
    }
}

pub fn launch_in_term(tpl: TermTemplate) -> Result<(), String> {
    if let TermTemplate::RtlFm { cfg, .. } = tpl {
        match cfg.output {
            AudioOutput::Headphones => {
                let _ = force_es8389_speaker_off();
                if probe_headphones_plugged() != Some(true) {
                    return Err(PLUG_IN_WIRED.into());
                }
            }
            AudioOutput::Speaker => {
                if !speaker_allowed_now() {
                    let _ = force_es8389_speaker_off();
                    return Err(SPEAKER_BLOCKED_POSTURE.into());
                }
            }
        }
    }
    let term = find_executable(
        "CZ_RADIO_TERM_BIN",
        &["/usr/bin/cz-term", "/usr/bin/cz-flipper-term"],
        "cz-term",
    )
    .ok_or_else(|| "cz-term not installed".to_string())?;
    let cmd = tpl.shell_command();
    let argv = ["/bin/sh", "-c", cmd.as_str()];
    let job = TermJob {
        app: crate::APP,
        file: tpl.file_slug(),
        title: tpl.title(),
        argv: &argv,
    };
    let _ = Path::new(&term);
    handoff::open_in_term(&term, &job).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_app_mutes_the_speaker_first_and_then_ends_the_sound() {
        use std::cell::{Cell, RefCell};
        let stop = AtomicBool::new(false);
        let looks = Cell::new(0);
        let done = RefCell::new(Vec::new());
        stop_when_hidden(
            &stop,
            || {
                looks.set(looks.get() + 1);
                looks.get() == 3
            },
            || done.borrow_mut().push("speaker off"),
            || done.borrow_mut().push("end"),
        );
        assert_eq!(looks.get(), 3);
        assert_eq!(*done.borrow(), ["speaker off", "end"]);

        // Sound that ended by itself needs nothing.
        stop.store(true, Ordering::Release);
        stop_when_hidden(&stop, || true, || panic!("off"), || panic!("end"));
    }

    #[test]
    fn a_new_frequency_keeps_the_squelch_of_the_same_demodulator() {
        let mut cfg = AudioConfig::tune_for_freq(146_520_000);
        cfg.step_squelch(true);
        cfg.step_squelch(true);
        assert_eq!(cfg.squelch, 50);
        assert_eq!(cfg.retune_hz(145_500_000).squelch, 50);
        assert_eq!(cfg.retune_hz(121_500_000).squelch, AudioDemod::AirbandAm.default_squelch());
    }

    #[test]
    fn auto_selects_demod_for_broadcast_airband_vhf_and_uhf() {
        assert_eq!(
            AudioConfig::tune_for_freq(99_500_000).demod,
            AudioDemod::Wbfm
        );
        assert_eq!(
            AudioConfig::tune_for_freq(124_850_000).demod,
            AudioDemod::AirbandAm
        );
        assert_eq!(
            AudioConfig::tune_for_freq(146_520_000).demod,
            AudioDemod::VhfNbfm
        );
        assert_eq!(
            AudioConfig::tune_for_freq(433_920_000).demod,
            AudioDemod::UhfNbfm
        );
    }

    #[test]
    fn term_templates_validate_through_cz_runner_launcher_script() {
        let term = Path::new("/usr/bin/cz-term");
        for tpl in [
            TermTemplate::Rtl433 {
                dev_idx: 0,
                freq_hz: 433_950_000,
            },
            TermTemplate::RtlFm {
                dev_idx: 0,
                cfg: AudioConfig::tune_for_freq(98_100_000),
            },
            TermTemplate::RtlFm {
                dev_idx: 1,
                cfg: AudioConfig::tune_for_freq(121_500_000),
            },
        ] {
            let cmd = tpl.shell_command();
            let argv = ["/bin/sh", "-c", cmd.as_str()];
            let job = TermJob {
                app: "cz-radio",
                file: tpl.file_slug(),
                title: tpl.title(),
                argv: &argv,
            };
            let script = handoff::launcher_script(term, &job).expect("valid launcher script");
            assert!(script.contains("/usr/bin/rtl_"), "{script}");
        }
    }
}
