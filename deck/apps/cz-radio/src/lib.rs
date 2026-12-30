//! cz-radio: RTL-SDR receiver with an ISM sniffer, a sweep histogram, audio and an IQ server.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cz_hub::{speaker, Hub};
use cz_kit::audio::DEFAULT_HEADPHONES_VOL_PCT;
use cz_kit::keys::{self, KeyCtx};
use cz_runner::{Ending, Event, Job, Throttle};
use slint::{ComponentHandle, ModelRc, VecModel};

pub mod audio;
pub mod dsp;
pub mod hw;
pub mod ism;
pub mod rtlsdr;
pub mod save;
pub mod state;
pub mod sweep;
pub mod tcp;

use state::{Effect, Model, Msg, Preset};
pub use state::{APP, TITLE};

slint::include_modules!();

static JOB_GEN: AtomicU64 = AtomicU64::new(0);

/// `cz-deck --radio [args...]`
pub fn cli(args: &[String]) -> Option<i32> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!("Usage: cz-deck --radio [--status [--json]]");
        return Some(0);
    }
    if args.iter().any(|a| a == "--status") {
        let st = hw::discover_hardware();
        if args.iter().any(|a| a == "--json") {
            println!(
                "{}",
                serde_json::to_string_pretty(&st).unwrap_or_else(|_| "{}".into())
            );
        } else {
            println!(
                "SDR    : {}",
                st.primary_device()
                    .map(hw::SdrDevice::summary)
                    .unwrap_or_else(|| "none".into())
            );
            println!(
                "Rails  : ext_usb_gpio_fun={:?} ext_5v_out={:?} spidev0.2={}",
                st.rails.ext_usb_gpio_fun, st.rails.ext_5v_out, st.spi0_nfc_present
            );
            println!(
                "Tools  : 433={} power={} fm={} tcp={}",
                st.tools.rtl_433, st.tools.rtl_power, st.tools.rtl_fm, st.tools.rtl_tcp
            );
        }
        return Some(0);
    }
    None
}

struct Inner {
    ui: slint::Weak<AppWindow>,
    model: Model,
    hub: Hub,
    active_job: Option<Job>,
    audio_worker: Option<audio::AudioWorker>,
    audio_vol: Arc<AtomicU16>,
    /// The last receiver job, which can still be on its way out.
    ending: Option<Ending>,
    toast_timer: slint::Timer,
    shown_toast: String,
    kept_active: bool,
}

thread_local! {
    static INNER: RefCell<Option<Inner>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
    INNER.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn post_if_gen(gen: u64, msg: Msg) {
    let _ = slint::invoke_from_event_loop(move || {
        if JOB_GEN.load(Ordering::Acquire) == gen {
            deliver(msg);
        }
    });
}

fn deliver(msg: Msg) {
    with(|i| {
        let mut out = Vec::new();
        i.model.apply(msg, &mut out);
        i.run(out);
        i.render();
    });
}

impl Inner {
    /// Does not wait on `cz_runner::Job`: the next receiver job waits on `self.ending`.
    fn stop_job(&mut self) {
        JOB_GEN.fetch_add(1, Ordering::AcqRel);
        if let Some(mut aw) = self.audio_worker.take() {
            aw.stop_and_wait();
            if !cz_runner::fixture_mode() {
                speaker::rest();
            }
        }
        if let Some(job) = self.active_job.take() {
            self.ending = Some(job.end());
        }
    }

    /// The program in the terminal needs the receiver, so the job must have ended before.
    fn reap_for_handoff(&mut self) {
        self.stop_job();
        if let Some(ending) = self.ending.take() {
            ending.wait();
        }
    }

    fn spawn_stream(&mut self, spec: cz_runner::Spec, preset: Preset) {
        self.stop_job();
        let gen = JOB_GEN.load(Ordering::Acquire);
        let throttle = match preset {
            Preset::Ism | Preset::Sweep => Some(Throttle::new(
                cz_runner::throttle::UI_HZ,
                move |batch: Vec<String>| {
                    if JOB_GEN.load(Ordering::Acquire) != gen {
                        return;
                    }
                    let msg = match preset {
                        Preset::Ism => Msg::IsmBatch(batch),
                        Preset::Sweep => Msg::SweepBatch(batch),
                        Preset::Audio | Preset::Tcp => return,
                    };
                    post_if_gen(gen, msg);
                },
            )),
            Preset::Audio | Preset::Tcp => None,
        };
        // Only one program at a time can have the receiver.
        let spec = spec.after(self.ending.take());
        let job = cz_runner::spawn(spec, move |ev| match ev {
            Event::Line(line) => {
                if JOB_GEN.load(Ordering::Acquire) != gen {
                    return;
                }
                if let Some(t) = &throttle {
                    t.push(line);
                } else if !tcp::is_queue_line(&line) {
                    post_if_gen(gen, Msg::TcpLine(line));
                }
            }
            Event::Stderr(line) => {
                if JOB_GEN.load(Ordering::Acquire) == gen {
                    post_if_gen(gen, Msg::StderrLine(line));
                }
            }
            Event::Exit(code) => {
                if JOB_GEN.load(Ordering::Acquire) == gen {
                    post_if_gen(gen, Msg::JobExited(code));
                }
            }
            Event::Started { .. } => {}
        });
        self.active_job = Some(job);
    }

    /// czctl freezes a hidden app, and `rtl_tcp` stops when nobody reads its output.
    fn keep_active(&mut self, active: bool) {
        if self.kept_active != active {
            self.kept_active = active;
            cz_cap::gnss::set_app_background_active(active);
        }
    }

    fn render(&mut self) {
        self.keep_active(self.model.running == Some(Preset::Tcp));
        let Some(ui) = self.ui.upgrade() else { return };
        let screen = self.model.render();
        cz_kit::apply_screen!(ui, &screen);
        ui.global::<DeckChrome>()
            .set_iface_label(self.model.iface_label().into());

        let show_sweep = self.model.show_sweep_canvas();
        ui.set_show_sweep(show_sweep);
        if show_sweep {
            let sw = self.model.sweep_view();
            ui.set_callout(sw.callout.into());
            ui.set_callout_tone(sw.callout_tone as i32);
            ui.set_status_tag(sw.status_tag.into());
            ui.set_status_tone(sw.status_tone as i32);
            ui.set_db_top(sw.snapshot.db_top.into());
            ui.set_db_mid(sw.snapshot.db_mid.into());
            ui.set_db_bot(sw.snapshot.db_bot.into());
            ui.set_axis_start(sw.axis_start.into());
            ui.set_axis_mid(sw.axis_mid.into());
            ui.set_axis_stop(sw.axis_stop.into());
            ui.set_has_bins(sw.snapshot.has_bins);
            let bars: Vec<SweepBar> = sw
                .snapshot
                .bars
                .iter()
                .map(|b| SweepBar {
                    live_pct: b.live_pct,
                    peak_pct: b.peak_pct,
                    is_peak: b.is_peak,
                    active: b.active,
                })
                .collect();
            ui.set_bins(ModelRc::new(VecModel::from(bars)));
        }

        if !screen.toast.is_empty() && screen.toast != self.shown_toast {
            self.toast_timer.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(2500),
                || {
                    with(|i| {
                        i.model.toast.clear();
                        i.render();
                    });
                },
            );
        }
        self.shown_toast = screen.toast;
    }

    fn run(&mut self, effects: Vec<Effect>) {
        for e in effects {
            match e {
                Effect::RefreshEnv => {
                    let mut out = Vec::new();
                    self.model.apply(
                        Msg::EnvRefreshed {
                            hw: hw::discover_hardware(),
                            endpoints: tcp::discover_endpoints(),
                            tcp_proc_clients: tcp::count_established_clients(),
                            posture: cz_kit::audio::current_posture(),
                            headphones: cz_kit::audio::probe_headphones_plugged(),
                            speaker: speaker::on(),
                            storage_mode: cz_cap::loot::current_mode(),
                            now_unix: cz_hub::time::now_unix(),
                        },
                        &mut out,
                    );
                    if !out.is_empty() {
                        self.run(out);
                    }
                }
                Effect::StartIsm { dev_idx, freq } => {
                    self.spawn_stream(ism::ism_spec(dev_idx, freq), Preset::Ism);
                }
                Effect::StartIsmCustom { dev_idx, freq_hz } => {
                    self.spawn_stream(ism::ism_spec_hz(dev_idx, freq_hz), Preset::Ism);
                }
                Effect::StartSweep { dev_idx, band } => {
                    self.spawn_stream(sweep::sweep_spec(dev_idx, band), Preset::Sweep);
                }
                Effect::StartAudio { dev_idx, cfg } => {
                    self.stop_job();
                    self.audio_vol
                        .store(cfg.volume_pct(), Ordering::Relaxed);
                    let gen = JOB_GEN.load(Ordering::Acquire);
                    let after = self.ending.take();
                    self.audio_worker = Some(audio::AudioWorker::start(
                        dev_idx,
                        cfg,
                        self.audio_vol.clone(),
                        after,
                        move |outcome, err| {
                            post_if_gen(gen, Msg::AudioEnded(outcome, err));
                        },
                    ));
                }
                Effect::TuneAudio(cfg) => {
                    let tuned_live = self
                        .audio_worker
                        .as_ref()
                        .is_some_and(|aw| aw.retune(cfg));
                    if !tuned_live && self.model.running == Some(Preset::Audio) {
                        let dev_idx = self.model.hw.usable_device().map(|d| d.index).unwrap_or(0);
                        self.run(vec![Effect::StartAudio { dev_idx, cfg }]);
                    }
                }
                Effect::SetAudioVolume(pct) => {
                    self.audio_vol.store(pct, Ordering::Relaxed);
                }
                Effect::SetSpeaker(on) => match speaker::save(on) {
                    Ok(()) if cz_runner::fixture_mode() => {}
                    Ok(()) => {
                        if !on || self.audio_worker.is_none() {
                            speaker::rest();
                        }
                    }
                    Err(err) => {
                        self.model.toast = cz_kit::fit(&format!("Not saved: {err}"), 44);
                    }
                },
                Effect::StartTcp { dev_idx, bind } => {
                    let spec = tcp::tcp_spec(dev_idx, bind, &self.model.endpoints);
                    self.spawn_stream(spec, Preset::Tcp);
                }
                Effect::StopJob => {
                    self.stop_job();
                }
                Effect::OpenTerm(tpl) => {
                    self.reap_for_handoff();
                    match audio::launch_in_term(tpl) {
                        Ok(()) => self.model.toast = "Opened in cz-term".into(),
                        Err(err) => self.model.toast = cz_kit::fit(&err, 24),
                    }
                }
                Effect::Publish(target) => {
                    if let Err(err) = self.hub.push(target) {
                        self.model.toast = cz_kit::fit(&format!("Hub: {err}"), 24);
                    }
                }
                Effect::SaveIsm { freq_slug, lines } => {
                    let res = save::save_ism_jsonl(&freq_slug, self.model.now_unix, &lines)
                        .map(|(p, d)| (p.display().to_string(), d.mode))
                        .map_err(|e| e.user_message());
                    let mut out = Vec::new();
                    self.model.apply(Msg::Saved(res), &mut out);
                }
                Effect::SaveSweep { band_slug, csv } => {
                    let res = save::save_sweep_csv(&band_slug, self.model.now_unix, &csv)
                        .map(|(p, d)| (p.display().to_string(), d.mode))
                        .map_err(|e| e.user_message());
                    let mut out = Vec::new();
                    self.model.apply(Msg::Saved(res), &mut out);
                }
                Effect::SaveSingle { stem, body } => {
                    let res = save::save_single_summary(&stem, self.model.now_unix, &body)
                        .map(|(p, d)| (p.display().to_string(), d.mode))
                        .map_err(|e| e.user_message());
                    let mut out = Vec::new();
                    self.model.apply(Msg::Saved(res), &mut out);
                }
                Effect::Quit => {
                    self.keep_active(false);
                    self.stop_job();
                    cz_kit::shutdown::quit();
                }
            }
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.keep_active(false);
        self.stop_job();
    }
}

pub struct App {
    pub ui: AppWindow,
    _panel: slint::Timer,
}

impl App {
    /// Starts no receiver: that waits for a key.
    pub fn new() -> Result<Self, slint::PlatformError> {
        let ui = AppWindow::new()?;
        let panel = cz_kit::attach_panel!(&ui, PanelStatus, FlipperTheme);
        ui.global::<DeckChrome>().set_app_title(TITLE.into());

        if !cz_runner::fixture_mode() {
            speaker::rest();
        }
        let posture = cz_kit::audio::current_posture();
        let model = Model::new(
            hw::discover_hardware(),
            tcp::discover_endpoints(),
            posture.passive(),
            cz_hub::time::now_unix(),
        );

        INNER.with(|c| {
            *c.borrow_mut() = Some(Inner {
                ui: ui.as_weak(),
                model,
                hub: Hub::open(),
                active_job: None,
                audio_worker: None,
                audio_vol: Arc::new(AtomicU16::new(DEFAULT_HEADPHONES_VOL_PCT)),
                ending: None,
                toast_timer: slint::Timer::default(),
                shown_toast: String::new(),
                kept_active: false,
            })
        });
        ui.global::<DeckChrome>()
            .on_deck_key(|text, ctrl, _shift, input_focused| {
                let search_view = with(|i| i.model.search_view()).unwrap_or(false);
                let Some(key) = keys::map(
                    &text,
                    ctrl,
                    KeyCtx {
                        input_focused,
                        search_view,
                    },
                ) else {
                    return false;
                };
                with(|i| {
                    let mut out = Vec::new();
                    let handled = i.model.key(key, &mut out);
                    i.run(out);
                    i.render();
                    handled
                })
                .unwrap_or(false)
            });
        with(Inner::render);
        Ok(Self { ui, _panel: panel })
    }

    pub fn inspect<R>(&self, f: impl FnOnce(&Model) -> R) -> Option<R> {
        with(|i| f(&i.model))
    }

    pub fn tick() {
        with(|i| {
            let posture = cz_kit::audio::current_posture();
            let headphones = cz_kit::audio::probe_headphones_plugged();
            let speaker = speaker::on();
            let storage_mode = cz_cap::loot::current_mode();
            let now_unix = cz_hub::time::now_unix();
            if !cz_runner::fixture_mode()
                && i.model.running == Some(Preset::Audio)
                && posture == i.model.posture
                && headphones == i.model.headphones
                && speaker == i.model.speaker
                && storage_mode == i.model.storage_mode
            {
                i.model.now_unix = now_unix;
                return;
            }
            let mut out = Vec::new();
            i.model.apply(
                Msg::EnvRefreshed {
                    hw: hw::discover_hardware(),
                    endpoints: tcp::discover_endpoints(),
                    tcp_proc_clients: tcp::count_established_clients(),
                    posture,
                    headphones,
                    speaker,
                    storage_mode,
                    now_unix,
                },
                &mut out,
            );
            i.run(out);
            i.render();
        });
    }
}

impl Drop for App {
    fn drop(&mut self) {
        INNER.with(|c| {
            if let Ok(mut g) = c.try_borrow_mut() {
                *g = None;
            }
        });
        cz_runner::shutdown();
    }
}

pub fn run() -> Result<(), slint::PlatformError> {
    cz_kit::init_backend_env();
    cz_kit::shutdown::install();
    cz_kit::shutdown::on_exit(audio::emergency_stop);
    cz_kit::shutdown::on_exit(cz_runner::shutdown);
    let app = App::new()?;
    let t = slint::Timer::default();
    t.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(1),
        App::tick,
    );
    app.ui.run()?;
    audio::emergency_stop();
    cz_runner::shutdown();
    cz_kit::shutdown::cleanup();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_group_is_reaped_on_drop() {
        let mut job = Some(cz_runner::spawn(
            cz_runner::Spec::new("sh")
                .args(["-c", "sleep 30 & wait"])
                .no_scope(),
            |_| {},
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while job.as_ref().and_then(Job::pgid).is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // Fixture mode starts no process.
        if !cz_runner::fixture_mode() {
            assert!(job.as_ref().and_then(Job::pgid).is_some());
        }
        let _ = job.take();
        cz_runner::shutdown();
        assert!(cz_runner::running_pgids().is_empty());
    }

    #[test]
    fn ending_wait_reaps_rtl_power_process_group_before_handoff() {
        let job = cz_runner::spawn(
            cz_runner::Spec::new("sh")
                .args(["-c", "sleep 30 & wait"])
                .no_scope(),
            |_| {},
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while job.pgid().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let ending = job.end();
        ending.wait();
        assert!(
            cz_runner::running_pgids().is_empty(),
            "child group still alive after Ending::wait()"
        );
    }
}
