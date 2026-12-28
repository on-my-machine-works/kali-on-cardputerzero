//! Plays `rtl_fm` through `pw-cat`, only with wired headphones in the jack.

use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cz_kit::audio::{
    probe_headphones_plugged, spawn_pw_cat_playback, Es8389Jack, HeadphoneGuard, Outcome,
    CODEC_DRAIN_WAIT, PLUG_IN_WIRED, SINK,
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
        }
    }

    pub fn tune_for_freq(freq_hz: u64) -> Self {
        let demod = AudioDemod::for_freq_hz(freq_hz);
        let (lo, hi) = demod.bounds_hz();
        Self {
            demod,
            freq_hz: freq_hz.clamp(lo, hi),
            squelch: demod.default_squelch(),
        }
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
        running: bool,
        rtl_fm_ok: bool,
        last_err: Option<&str>,
    ) -> Vec<Kv> {
        let (hp_text, hp_tone) = match headphones {
            Some(true) if running => ("Wired headphones (LIVE, speaker off)", Tone::Ok),
            Some(true) => ("Wired headphones ready (speaker muted on play)", Tone::Ok),
            Some(false) | None => (PLUG_IN_WIRED, Tone::Warn),
        };
        let sql_text = if self.squelch == 0 {
            "Open (0) | Up/Down adjusts".into()
        } else {
            format!("Level {} | Up/Down adjusts", self.squelch)
        };
        let step_khz = self.demod.step_hz() as f64 / 1_000.0;
        let status = if let Some(err) = last_err {
            (err.to_string(), Tone::Bad)
        } else if !rtl_fm_ok {
            ("rtl_fm missing (apt install rtl-sdr)".into(), Tone::Warn)
        } else if running {
            (
                format!(
                    "Streaming {} Hz s16le -> pw-cat",
                    self.demod.pcm_rate_hz()
                ),
                Tone::Ok,
            )
        } else {
            ("Stopped (press [8] Listen)".into(), Tone::Dim)
        };
        vec![
            Kv::new("Preset", format!("{} ({})", self.demod.label(), self.demod.band_desc()))
                .tone(Tone::Accent),
            Kv::new(
                "Tuned",
                format!(
                    "{} (Left/Right {:.0} kHz)",
                    format_freq_mhz(self.freq_hz as f64),
                    step_khz
                ),
            ),
            Kv::new("Squelch", sql_text),
            Kv::new("Output", hp_text).tone(hp_tone),
            Kv::new("State", status.0).tone(status.1),
            Kv::new("Safety", "Unplugging headphones stops audio at once").tone(Tone::Dim),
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

pub struct AudioWorker {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl AudioWorker {
    pub fn start(
        dev_idx: usize,
        cfg: AudioConfig,
        after: Option<Ending>,
        on_done: impl FnOnce(Outcome, Option<String>) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let join = thread::spawn(move || {
            if let Some(ending) = after {
                ending.wait();
            }
            if stop_flag.load(Ordering::Acquire) {
                on_done(Outcome::Stopped, None);
                return;
            }
            if cz_runner::fixture_mode() {
                if probe_headphones_plugged() != Some(true) {
                    on_done(Outcome::Refused, None);
                    return;
                }
                while !stop_flag.load(Ordering::Acquire) {
                    if probe_headphones_plugged() != Some(true) {
                        on_done(Outcome::Unplugged, None);
                        return;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                on_done(Outcome::Stopped, None);
                return;
            }

            let Ok(jack) = Es8389Jack::open() else {
                on_done(Outcome::Refused, None);
                return;
            };
            let Ok(mut guard) = HeadphoneGuard::acquire(jack) else {
                on_done(Outcome::Refused, None);
                return;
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
                    on_done(Outcome::Failed, Some(format!("rtl_fm: {e}")));
                    return;
                }
            };

            let Some(rtl_stdout) = rtl.stdout.take() else {
                kill_and_reap(&mut rtl, true);
                guard.mark_drained();
                drop(guard);
                on_done(Outcome::Failed, Some("rtl_fm stdout unavailable".into()));
                return;
            };

            let stderr_slot = Arc::new(std::sync::Mutex::new(None::<String>));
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

            let mut pw = match spawn_pw_cat_playback(cfg.demod.pcm_rate_hz(), Stdio::from(rtl_stdout))
            {
                Ok(c) => c,
                Err(e) => {
                    kill_and_reap(&mut rtl, true);
                    guard.mark_drained();
                    drop(guard);
                    on_done(Outcome::Failed, Some(format!("pw-cat: {e}")));
                    return;
                }
            };

            let outcome = loop {
                if stop_flag.load(Ordering::Acquire) {
                    break Outcome::Stopped;
                }
                if !guard.still_plugged() {
                    break Outcome::Unplugged;
                }
                if let Ok(Some(st)) = rtl.try_wait() {
                    break if st.success() {
                        Outcome::Done
                    } else {
                        Outcome::Failed
                    };
                }
                if let Ok(Some(st)) = pw.try_wait() {
                    break if st.success() {
                        Outcome::Done
                    } else {
                        Outcome::Failed
                    };
                }
                thread::sleep(Duration::from_millis(40));
            };

            kill_and_reap(&mut pw, false);
            kill_and_reap(&mut rtl, true);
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
    if matches!(tpl, TermTemplate::RtlFm { .. }) && probe_headphones_plugged() != Some(true) {
        return Err(PLUG_IN_WIRED.into());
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
