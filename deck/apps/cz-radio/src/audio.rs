//! Native `librtlsdr` + `48 kHz` DSP playback through `pw-cat`, with a ring-buffered `rtl_fm`
//! fallback when `librtlsdr.so.0` is absent. The speaker plays only with `Speaker` on in the
//! settings, and never in Stealth or Passive.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cz_hub::posture::Posture;
use cz_hub::speaker;
use cz_kit::audio::{
    choose_output, current_posture, probe_headphones_plugged, scale_s16le_sample,
    spawn_pw_cat_playback_with_latency, AudioOutput, AudioRouteGuard, Es8389Jack, StreamOutcome,
    CODEC_DRAIN_WAIT, DEFAULT_HEADPHONES_VOL_PCT, DEFAULT_SPEAKER_VOL_PCT, MAX_VOL_PCT,
    MIN_VOL_PCT, PLUG_IN, SINK, SPEAKER_BLOCKED, STREAM_PW_LATENCY_MS, VOL_STEP_PCT,
};
use cz_kit::{Kv, Tone};
use cz_runner::handoff::{self, find_executable, TermJob};
use cz_runner::Ending;

use crate::dsp::{Demodulator, AUDIO_RATE_HZ, CAPTURE_RATE_HZ};
use crate::rtlsdr::{self, RtlSession};
use crate::sweep::format_freq_mhz;

const PCM_RING_CAP_SAMPLES: usize = 16_384;
const PCM_PREBUFFER_SAMPLES: usize = 2_400;
const PCM_WRITE_FRAME_SAMPLES: usize = 960;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum TunerGain {
    #[default]
    Auto,
    Db9,
    Db19,
    Db28,
    Db38,
    Db48,
}

impl TunerGain {
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Db9,
        Self::Db19,
        Self::Db28,
        Self::Db38,
        Self::Db48,
    ];

    pub fn step(self, up: bool) -> Self {
        let idx = Self::ALL.iter().position(|&g| g == self).unwrap_or(0);
        let next = if up {
            (idx + 1) % Self::ALL.len()
        } else {
            (idx + Self::ALL.len() - 1) % Self::ALL.len()
        };
        Self::ALL[next]
    }

    pub fn tenth_db(self) -> Option<i32> {
        match self {
            Self::Auto => None,
            Self::Db9 => Some(90),
            Self::Db19 => Some(197),
            Self::Db28 => Some(280),
            Self::Db38 => Some(386),
            Self::Db48 => Some(480),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (AGC)",
            Self::Db9 => "9.0 dB",
            Self::Db19 => "19.7 dB",
            Self::Db28 => "28.0 dB",
            Self::Db38 => "38.6 dB",
            Self::Db48 => "48.0 dB",
        }
    }
}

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

    pub fn tuner_bw_hz(self) -> u32 {
        match self {
            Self::Wbfm => 250_000,
            Self::AirbandAm | Self::VhfNbfm | Self::UhfNbfm => 300_000,
        }
    }

    pub fn fallback_pcm_rate_hz(self) -> u32 {
        match self {
            Self::Wbfm => AUDIO_RATE_HZ,
            Self::AirbandAm | Self::VhfNbfm | Self::UhfNbfm => 24_000,
        }
    }

    pub fn active_pcm_rate_hz(self, native_librtlsdr: bool) -> u32 {
        if native_librtlsdr {
            AUDIO_RATE_HZ
        } else {
            self.fallback_pcm_rate_hz()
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
    pub gain: TunerGain,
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
            gain: TunerGain::Auto,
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

    pub fn step_gain(&mut self, up: bool) -> TunerGain {
        self.gain = self.gain.step(up);
        self.gain
    }

    pub fn rtl_fm_args(self, dev_idx: usize) -> Vec<String> {
        let mut args = vec![
            "-d".into(),
            dev_idx.to_string(),
            "-f".into(),
            self.freq_hz.to_string(),
        ];
        if let Some(g) = self.gain.tenth_db() {
            args.extend(["-g".into(), format!("{:.1}", g as f32 / 10.0)]);
        }
        match self.demod {
            AudioDemod::Wbfm => {
                args.extend([
                    "-M".into(),
                    "fm".into(),
                    "-s".into(),
                    "192000".into(),
                    "-r".into(),
                    "48000".into(),
                    "-A".into(),
                    "fast".into(),
                    "-E".into(),
                    "dc".into(),
                    "-E".into(),
                    "deemp".into(),
                    "-F".into(),
                    "9".into(),
                ]);
                if self.squelch > 0 {
                    args.extend(["-l".into(), self.squelch.to_string()]);
                }
            }
            AudioDemod::AirbandAm | AudioDemod::VhfNbfm | AudioDemod::UhfNbfm => {
                args.extend([
                    "-M".into(),
                    self.demod.rtl_fm_mod_flag().into(),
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
        ready: Result<(), &str>,
        running: bool,
        audio_backend_ok: bool,
        native_librtlsdr: bool,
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
        let (out_text, out_tone) = match ready {
            Err(why) => (why.into(), Tone::Warn),
            Ok(()) => {
                let state = if running { "LIVE" } else { "ready" };
                let on_speaker = self.output == AudioOutput::Speaker;
                let tone = if on_speaker { Tone::Accent } else { Tone::Ok };
                (format!("{} ({state})", self.output.label()), tone)
            }
        };
        let rate_hz = self.demod.active_pcm_rate_hz(native_librtlsdr);
        let status = if let Some(err) = last_err {
            (err.to_string(), Tone::Bad)
        } else if !audio_backend_ok {
            ("librtlsdr/rtl_fm missing (apt install rtl-sdr)".into(), Tone::Warn)
        } else if running {
            (
                format!(
                    "LIVE {rate_hz} Hz s16le @ {vol}% ({})",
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
            Kv::new("Gain", format!("{}  < -/+ >", self.gain.label())),
            Kv::new("State", status.0).tone(status.1),
        ]
    }
}

struct PcmQueue {
    buf: VecDeque<i16>,
    primed: bool,
    closed: bool,
}

struct PcmRing {
    lock: Mutex<PcmQueue>,
    cv: Condvar,
}

impl PcmRing {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            lock: Mutex::new(PcmQueue {
                buf: VecDeque::with_capacity(PCM_RING_CAP_SAMPLES),
                primed: false,
                closed: false,
            }),
            cv: Condvar::new(),
        })
    }

    fn push_samples(&self, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        let Ok(mut q) = self.lock.lock() else {
            return;
        };
        if q.closed {
            return;
        }
        let total = q.buf.len() + samples.len();
        if total > PCM_RING_CAP_SAMPLES {
            let drop_n = (total - PCM_RING_CAP_SAMPLES).min(q.buf.len());
            q.buf.drain(..drop_n);
        }
        q.buf.extend(samples.iter().copied());
        if q.buf.len() >= PCM_PREBUFFER_SAMPLES {
            q.primed = true;
        }
        if q.primed {
            self.cv.notify_one();
        }
    }

    fn clear_for_retune(&self) {
        if let Ok(mut q) = self.lock.lock() {
            q.buf.clear();
            q.primed = false;
        }
    }

    fn close(&self) {
        if let Ok(mut q) = self.lock.lock() {
            q.closed = true;
            self.cv.notify_all();
        }
    }

    fn drain_to_writer(
        &self,
        mut dst: impl Write,
        vol_pct: &AtomicU16,
        stop: &AtomicBool,
    ) -> io::Result<()> {
        let mut frame = Vec::with_capacity(PCM_WRITE_FRAME_SAMPLES);
        let mut bytes = Vec::with_capacity(PCM_WRITE_FRAME_SAMPLES * 2);
        while !stop.load(Ordering::Acquire) {
            frame.clear();
            {
                let Ok(mut q) = self.lock.lock() else {
                    break;
                };
                while (!q.primed || q.buf.is_empty()) && !q.closed && !stop.load(Ordering::Acquire)
                {
                    let Ok((next, _)) = self.cv.wait_timeout(q, Duration::from_millis(25)) else {
                        return Ok(());
                    };
                    q = next;
                }
                if stop.load(Ordering::Acquire) || (q.closed && q.buf.is_empty()) {
                    break;
                }
                let take = q.buf.len().min(PCM_WRITE_FRAME_SAMPLES);
                frame.extend(q.buf.drain(..take));
                if q.buf.is_empty() && !q.closed {
                    q.primed = false;
                }
            }
            if frame.is_empty() {
                continue;
            }
            let pct = vol_pct.load(Ordering::Relaxed);
            bytes.clear();
            for &s in &frame {
                bytes.extend_from_slice(&scale_s16le_sample(s, pct).to_le_bytes());
            }
            if let Err(e) = dst.write_all(&bytes) {
                if e.kind() == io::ErrorKind::BrokenPipe {
                    break;
                }
                return Err(e);
            }
        }
        Ok(())
    }
}

fn pipe_s16le_into_ring(mut src: impl Read, ring: &PcmRing, stop: &AtomicBool) {
    let mut raw = [0u8; 4096];
    let mut samples = Vec::with_capacity(2048);
    let mut carry: Option<u8> = None;
    while !stop.load(Ordering::Acquire) {
        let offset = if let Some(b0) = carry.take() {
            raw[0] = b0;
            1
        } else {
            0
        };
        let n = match src.read(&mut raw[offset..]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let filled = offset + n;
        let even = filled & !1;
        if filled > even {
            carry = Some(raw[even]);
        }
        samples.clear();
        for chunk in raw[..even].chunks_exact(2) {
            samples.push(i16::from_le_bytes([chunk[0], chunk[1]]));
        }
        ring.push_samples(&samples);
    }
    ring.close();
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

type CancelHook = Arc<dyn Fn() + Send + Sync>;

struct ActiveAbort {
    stop: Arc<AtomicBool>,
    rtl_pgid: i32,
    pw_pid: i32,
    cancel_native: Option<CancelHook>,
    done: Arc<(Mutex<bool>, Condvar)>,
}

static ACTIVE_ABORT: Mutex<Option<ActiveAbort>> = Mutex::new(None);

/// Also for the exit hook, so this does not wait for the worker without a limit.
pub fn emergency_stop() {
    let active = ACTIVE_ABORT.lock().ok().and_then(|mut g| g.take());
    if let Some(a) = active {
        a.stop.store(true, Ordering::Release);
        if let Some(cancel) = &a.cancel_native {
            cancel();
        }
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
        let Ok(finished) = lock.lock() else {
            if !cz_runner::fixture_mode() {
                speaker::rest();
            }
            return;
        };
        let _ = cv.wait_timeout_while(finished, Duration::from_millis(450), |done| !*done);
        if !cz_runner::fixture_mode() {
            speaker::rest();
        }
    } else if !cz_runner::fixture_mode() {
        speaker::rest();
    }
}

const HIDDEN_POLL: Duration = Duration::from_millis(15);

/// Nobody can see or stop the sound of a hidden app, so it ends there. The speaker goes off
/// before the programs end, which can take a while.
#[cfg(test)]
fn stop_when_hidden(
    stop: &AtomicBool,
    hidden: impl Fn() -> bool,
    speaker_off: impl Fn(),
    end: impl Fn(),
) {
    let done = (Mutex::new(false), Condvar::new());
    stop_when_hidden_until(stop, &done, hidden, speaker_off, end);
}

fn stop_when_hidden_until(
    stop: &AtomicBool,
    done: &(Mutex<bool>, Condvar),
    hidden: impl Fn() -> bool,
    speaker_off: impl Fn(),
    end: impl Fn(),
) {
    let (lock, cv) = done;
    while !stop.load(Ordering::Acquire) {
        if hidden() {
            speaker_off();
            end();
            return;
        }
        let Ok(finished) = lock.lock() else {
            return;
        };
        if *finished || stop.load(Ordering::Acquire) {
            return;
        }
        let _ = cv.wait_timeout(finished, HIDDEN_POLL);
    }
}

/// What the sound card does, for tests on a computer.
fn pretend(stop: &AtomicBool) -> StreamOutcome {
    let output = || choose_output(probe_headphones_plugged(), speaker::on(), current_posture());
    let first = match output() {
        Ok(first) => first,
        Err(why) => return why,
    };
    let mut was_plugged = first == AudioOutput::Headphones;
    while !stop.load(Ordering::Acquire) {
        let plugged = probe_headphones_plugged() == Some(true);
        if was_plugged && !plugged {
            return StreamOutcome::Unplugged;
        }
        was_plugged |= plugged;
        if output() == Err(StreamOutcome::RefusedPosture) {
            return StreamOutcome::PostureBlocked;
        }
        thread::sleep(Duration::from_millis(25));
    }
    StreamOutcome::Stopped
}

fn run_native_session(
    dev_idx: usize,
    mut cur_cfg: AudioConfig,
    jack: Es8389Jack,
    volume_pct: Arc<AtomicU16>,
    tune_slot: Arc<Mutex<Option<AudioConfig>>>,
    stop_flag: Arc<AtomicBool>,
) -> (StreamOutcome, Option<String>) {
    let session = match RtlSession::open(
        dev_idx,
        CAPTURE_RATE_HZ,
        cur_cfg.freq_hz,
        cur_cfg.demod.tuner_bw_hz(),
        cur_cfg.gain,
        stop_flag.clone(),
    ) {
        Ok(s) => Arc::new(s),
        Err(e) => return (StreamOutcome::Failed, Some(cz_kit::fit(&e, 44))),
    };

    let mut pw = match spawn_pw_cat_playback_with_latency(
        AUDIO_RATE_HZ,
        STREAM_PW_LATENCY_MS,
        Stdio::piped(),
    ) {
        Ok(c) => c,
        Err(e) => {
            session.cancel();
            return (StreamOutcome::Failed, Some(format!("pw-cat: {e}")));
        }
    };

    let Some(pw_stdin) = pw.stdin.take() else {
        kill_and_reap(&mut pw, false);
        session.cancel();
        return (
            StreamOutcome::Failed,
            Some("pw-cat stdin unavailable".into()),
        );
    };

    let mut guard = match AudioRouteGuard::acquire(jack) {
        Ok(g) => g,
        Err(reason) => {
            kill_and_reap(&mut pw, false);
            session.cancel();
            return (reason, None);
        }
    };
    if guard.output() != cur_cfg.output {
        let output = guard.output();
        let pct = AudioConfig { output, ..cur_cfg }.volume_pct();
        volume_pct.store(pct, Ordering::Relaxed);
    }

    let ring = PcmRing::new();
    let cancel_session = session.clone();
    let cancel_ring = ring.clone();
    if let Ok(mut slot) = ACTIVE_ABORT.lock() {
        if let Some(a) = slot.as_mut() {
            if Arc::ptr_eq(&a.stop, &stop_flag) {
                a.pw_pid = pw.id() as i32;
                a.cancel_native = Some(Arc::new(move || {
                    cancel_ring.close();
                    cancel_session.cancel();
                }));
            }
        }
    }

    let writer_ring = ring.clone();
    let writer_vol = volume_pct.clone();
    let writer_stop = stop_flag.clone();
    let writer_join = thread::spawn(move || {
        let _ = writer_ring.drain_to_writer(pw_stdin, &writer_vol, &writer_stop);
    });

    let mut demod = Demodulator::new(cur_cfg.demod);
    let mut pcm_scratch = Vec::with_capacity(2048);
    let mut retune_err: Option<String> = None;

    let outcome = loop {
        if stop_flag.load(Ordering::Acquire) {
            break StreamOutcome::Stopped;
        }
        if let Some(cutoff) = guard.poll_cutoff() {
            break cutoff;
        }
        if let Ok(Some(st)) = pw.try_wait() {
            break if st.success() {
                StreamOutcome::Done
            } else {
                StreamOutcome::Failed
            };
        }

        if let Some(next) = tune_slot.lock().ok().and_then(|mut g| g.take()) {
            let rf_changed = next.freq_hz != cur_cfg.freq_hz
                || next.demod != cur_cfg.demod
                || next.gain != cur_cfg.gain;
            cur_cfg = next;
            if rf_changed {
                if let Err(e) = session.retune(
                    cur_cfg.freq_hz,
                    cur_cfg.demod.tuner_bw_hz(),
                    cur_cfg.gain,
                ) {
                    retune_err = Some(cz_kit::fit(&e, 44));
                    break StreamOutcome::Failed;
                }
                ring.clear_for_retune();
                demod.reset_for_retune(cur_cfg.demod);
            }
        }

        match session.recv_iq(Duration::from_millis(25)) {
            Ok(Some(iq_buf)) => {
                pcm_scratch.clear();
                demod.process_iq(&iq_buf, cur_cfg.squelch, &mut pcm_scratch);
                session.recycle_iq(iq_buf);
                ring.push_samples(&pcm_scratch);
            }
            Ok(None) => {}
            Err(_) => {
                break if stop_flag.load(Ordering::Acquire) {
                    StreamOutcome::Stopped
                } else {
                    retune_err = Some("RTL-SDR USB stream disconnected".into());
                    StreamOutcome::Failed
                };
            }
        }
    };

    stop_flag.store(true, Ordering::Release);
    ring.close();
    session.cancel();
    kill_and_reap(&mut pw, false);
    let _ = writer_join.join();
    drop(session);
    thread::sleep(CODEC_DRAIN_WAIT);
    guard.mark_drained();
    drop(guard);

    (outcome, retune_err)
}

fn run_rtl_fm_fallback(
    dev_idx: usize,
    cfg: AudioConfig,
    jack: Es8389Jack,
    volume_pct: Arc<AtomicU16>,
    stop_flag: Arc<AtomicBool>,
) -> (StreamOutcome, Option<String>) {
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
        Err(e) => return (StreamOutcome::Failed, Some(format!("rtl_fm: {e}"))),
    };

    let Some(rtl_stdout) = rtl.stdout.take() else {
        kill_and_reap(&mut rtl, true);
        return (
            StreamOutcome::Failed,
            Some("rtl_fm stdout unavailable".into()),
        );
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

    let mut pw = match spawn_pw_cat_playback_with_latency(
        cfg.demod.fallback_pcm_rate_hz(),
        STREAM_PW_LATENCY_MS,
        Stdio::piped(),
    ) {
        Ok(c) => c,
        Err(e) => {
            kill_and_reap(&mut rtl, true);
            return (StreamOutcome::Failed, Some(format!("pw-cat: {e}")));
        }
    };

    let Some(pw_stdin) = pw.stdin.take() else {
        kill_and_reap(&mut pw, false);
        kill_and_reap(&mut rtl, true);
        return (
            StreamOutcome::Failed,
            Some("pw-cat stdin unavailable".into()),
        );
    };

    let mut guard = match AudioRouteGuard::acquire(jack) {
        Ok(g) => g,
        Err(reason) => {
            kill_and_reap(&mut pw, false);
            kill_and_reap(&mut rtl, true);
            return (reason, None);
        }
    };
    if guard.output() != cfg.output {
        let output = guard.output();
        let pct = AudioConfig { output, ..cfg }.volume_pct();
        volume_pct.store(pct, Ordering::Relaxed);
    }

    let ring = PcmRing::new();
    let cancel_ring = ring.clone();
    if let Ok(mut slot) = ACTIVE_ABORT.lock() {
        if let Some(a) = slot.as_mut() {
            if Arc::ptr_eq(&a.stop, &stop_flag) {
                a.rtl_pgid = rtl.id() as i32;
                a.pw_pid = pw.id() as i32;
                a.cancel_native = Some(Arc::new(move || cancel_ring.close()));
            }
        }
    }

    let reader_ring = ring.clone();
    let reader_stop = stop_flag.clone();
    let reader_join = thread::spawn(move || {
        pipe_s16le_into_ring(rtl_stdout, &reader_ring, &reader_stop);
    });
    let writer_ring = ring.clone();
    let writer_vol = volume_pct.clone();
    let writer_stop = stop_flag.clone();
    let writer_join = thread::spawn(move || {
        let _ = writer_ring.drain_to_writer(pw_stdin, &writer_vol, &writer_stop);
    });

    let outcome = loop {
        if stop_flag.load(Ordering::Acquire) {
            break StreamOutcome::Stopped;
        }
        if let Some(cutoff) = guard.poll_cutoff() {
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
    ring.close();
    kill_and_reap(&mut pw, false);
    kill_and_reap(&mut rtl, true);
    let _ = reader_join.join();
    let _ = writer_join.join();
    thread::sleep(CODEC_DRAIN_WAIT);
    guard.mark_drained();
    drop(guard);

    let err_msg = stderr_slot.lock().ok().and_then(|mut g| g.take());
    (outcome, err_msg)
}

pub struct AudioWorker {
    stop: Arc<AtomicBool>,
    tune_slot: Arc<Mutex<Option<AudioConfig>>>,
    native_live_tune: bool,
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
        Self::start_inner(
            dev_idx,
            cfg,
            volume_pct,
            after,
            cz_runner::fixture_mode(),
            on_done,
        )
    }

    fn start_inner(
        dev_idx: usize,
        cfg: AudioConfig,
        volume_pct: Arc<AtomicU16>,
        after: Option<Ending>,
        fixture_mode: bool,
        on_done: impl FnOnce(StreamOutcome, Option<String>) + Send + 'static,
    ) -> Self {
        volume_pct.store(cfg.volume_pct(), Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let tune_slot = Arc::new(Mutex::new(None));
        let worker_tune = tune_slot.clone();
        let native_live_tune = fixture_mode || rtlsdr::is_available();
        let done_pair = Arc::new((Mutex::new(false), Condvar::new()));
        if let Ok(mut slot) = ACTIVE_ABORT.lock() {
            *slot = Some(ActiveAbort {
                stop: stop.clone(),
                rtl_pgid: 0,
                pw_pid: 0,
                cancel_native: None,
                done: done_pair.clone(),
            });
        }
        let watched = stop.clone();
        let watcher_done = done_pair.clone();
        let watcher_join = thread::spawn(move || {
            let off = || {
                speaker::set_switch(false);
            };
            stop_when_hidden_until(
                &watched,
                &watcher_done,
                cz_cap::app_hidden,
                off,
                emergency_stop,
            );
        });
        let join = thread::spawn(move || {
            struct DoneNotify {
                stop: Arc<AtomicBool>,
                done: Arc<(Mutex<bool>, Condvar)>,
                watcher: Option<JoinHandle<()>>,
            }
            impl Drop for DoneNotify {
                fn drop(&mut self) {
                    self.stop.store(true, Ordering::Release);
                    if let Ok(mut slot) = ACTIVE_ABORT.lock() {
                        if slot.as_ref().is_some_and(|a| Arc::ptr_eq(&a.stop, &self.stop)) {
                            *slot = None;
                        }
                    }
                    let (lock, cv) = &*self.done;
                    if let Ok(mut finished) = lock.lock() {
                        *finished = true;
                        cv.notify_all();
                    }
                    if let Some(h) = self.watcher.take() {
                        let _ = h.join();
                    }
                }
            }
            let _notify = DoneNotify {
                stop: stop_flag.clone(),
                done: done_pair,
                watcher: Some(watcher_join),
            };

            if let Some(ending) = after {
                ending.wait();
            }
            if stop_flag.load(Ordering::Acquire) {
                on_done(StreamOutcome::Stopped, None);
                return;
            }
            if fixture_mode {
                on_done(pretend(&stop_flag), None);
                return;
            }

            let Ok(mut jack) = Es8389Jack::open() else {
                on_done(StreamOutcome::RefusedHardware, None);
                return;
            };
            use cz_kit::audio::JackControl as _;
            if let Err(reason) =
                choose_output(jack.plugged(), jack.setting(), jack.fresh_posture())
            {
                jack.rest();
                on_done(reason, None);
                return;
            }
            jack.rest();

            let (outcome, err_msg) = if rtlsdr::is_available() {
                run_native_session(dev_idx, cfg, jack, volume_pct, worker_tune, stop_flag)
            } else {
                run_rtl_fm_fallback(dev_idx, cfg, jack, volume_pct, stop_flag)
            };
            on_done(outcome, err_msg);
        });
        Self {
            stop,
            tune_slot,
            native_live_tune,
            join: Some(join),
        }
    }

    pub fn retune(&self, cfg: AudioConfig) -> bool {
        if !self.native_live_tune {
            return false;
        }
        if let Ok(mut slot) = self.tune_slot.lock() {
            *slot = Some(cfg);
            true
        } else {
            false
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
                let sql = cfg.squelch;
                if cfg.demod == AudioDemod::Wbfm {
                    let sql_flag = if sql > 0 {
                        format!(" -l {sql}")
                    } else {
                        String::new()
                    };
                    format!(
                        "/usr/bin/rtl_fm -d {dev_idx} -f {} -M fm -s 192000 -r 48000 -A fast -E dc -E deemp -F 9{sql_flag} - | /usr/bin/pw-cat --playback --raw --format s16 --channels 1 --rate 48000 --latency {STREAM_PW_LATENCY_MS}ms --target {SINK} -; echo; echo Press Enter to close.; read -r _",
                        cfg.freq_hz
                    )
                } else {
                    let mode = cfg.demod.rtl_fm_mod_flag();
                    let rate = cfg.demod.fallback_pcm_rate_hz();
                    format!(
                        "/usr/bin/rtl_fm -d {dev_idx} -f {} -M {mode} -s {rate} -r {rate} -l {sql} - | /usr/bin/pw-cat --playback --raw --format s16 --channels 1 --rate {rate} --latency {STREAM_PW_LATENCY_MS}ms --target {SINK} -; echo; echo Press Enter to close.; read -r _",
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

/// Whether there is a place to play now.
pub fn ready(
    headphones: Option<bool>,
    speaker: bool,
    posture: Posture,
) -> Result<AudioOutput, &'static str> {
    choose_output(headphones, speaker, posture).map_err(|why| match why {
        StreamOutcome::RefusedPosture => SPEAKER_BLOCKED,
        _ => PLUG_IN,
    })
}

pub fn launch_in_term(tpl: TermTemplate) -> Result<(), String> {
    if matches!(tpl, TermTemplate::RtlFm { .. }) {
        ready(probe_headphones_plugged(), speaker::on(), current_posture())?;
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
        assert_eq!(
            cfg.retune_hz(121_500_000).squelch,
            AudioDemod::AirbandAm.default_squelch()
        );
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
    fn pcm_ring_prebuffers_scales_volume_live_and_clears_on_retune() {
        let ring = PcmRing::new();
        let vol = AtomicU16::new(50);
        let stop = AtomicBool::new(false);

        ring.push_samples(&vec![10_000i16; 400]);
        ring.clear_for_retune();
        ring.push_samples(&vec![20_000i16; PCM_PREBUFFER_SAMPLES]);
        ring.close();

        let mut out = Vec::new();
        ring.drain_to_writer(&mut out, &vol, &stop).unwrap();
        assert_eq!(out.len(), PCM_PREBUFFER_SAMPLES * 2);
        let first = i16::from_le_bytes([out[0], out[1]]);
        assert_eq!(first, 10_000);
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

    #[test]
    fn early_startup_failure_terminates_hidden_watcher_without_manual_stop() {
        let (tx, rx) = std::sync::mpsc::channel();
        let vol = Arc::new(AtomicU16::new(80));
        // Device index 9999 fails initialization before streaming starts on any host.
        let cfg = AudioConfig::default();

        let mut worker =
            AudioWorker::start_inner(9999, cfg, vol, None, false, move |outcome, _err| {
                let _ = tx.send(outcome);
            });
        let outcome = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker failed promptly");
        assert_ne!(outcome, StreamOutcome::Done);

        // Wait directly for the worker thread handle (without calling stop_and_wait, which
        // would set `stop = true` externally); DoneNotify::drop must set `stop` and join the
        // hidden-app watcher thread on its own.
        worker.join.take().unwrap().join().unwrap();
        assert!(worker.stop.load(Ordering::Acquire));
        assert!(ACTIVE_ABORT.lock().unwrap().is_none());
    }
}
