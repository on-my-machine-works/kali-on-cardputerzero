//! cz-spiflash: safe SPI flash read / verify and partition viewer.
//!
//! Strictly read-only: the only flashrom operations ever built are a probe
//! (`-p <prog>`) and a read (`-r <file>`). Two reads must hash identically
//! before the binwalk partition map (Step 4) and `Save` unlock.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cz_cap::{set_app_background_active, BackgroundWork, CapSession};
use cz_kit::keys::{self, KeyCtx};
use cz_runner::{Job, Spec};
use slint::ComponentHandle;

pub mod header;
pub mod parse_binwalk;
pub mod parse_flashrom;
pub mod state;
pub mod verify;

use state::{Action, ProgrammerPreset, State};

slint::include_modules!();

pub const APP: &str = "cz-spiflash";
/// The name the panel shows in the breadcrumb, as on the launcher.
pub const TITLE: &str = "SPI Flash";

/// Dual-read directory: `$CZ_SPIFLASH_DIR` or [`state::TEMP_DIR`].
pub fn work_dir() -> PathBuf {
    std::env::var_os("CZ_SPIFLASH_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(state::TEMP_DIR))
}

/// argv of the read-only flashrom probe.
pub fn probe_argv(prog: &str) -> Vec<String> {
    vec!["flashrom".into(), "-p".into(), prog.into()]
}

/// argv of one read-only flashrom dump into `path`.
pub fn read_argv(prog: &str, path: &Path) -> Vec<String> {
    vec![
        "flashrom".into(),
        "-p".into(),
        prog.into(),
        "-r".into(),
        path.display().to_string(),
    ]
}

enum Msg {
    Probe(parse_flashrom::ProbeResult),
    /// Read `n` (1 or 2) finished: `Err` carries flashrom's complaint.
    Read(u8, Result<(), String>),
    Map(Vec<parse_binwalk::PartitionEntry>, Option<String>),
}

struct Inner {
    ui: slint::Weak<AppWindow>,
    state: State,
    job: Option<Job>,
    /// The header, during a probe or both reads. After `job`, so flashrom ends first.
    header: Option<CapSession>,
    prog: String,
    /// Counts the runs, as a stopped one still sends its result.
    run: u64,
    awake: Option<BackgroundWork>,
    toast_timer: slint::Timer,
    shown_toast: String,
}

thread_local! {
    static INNER: RefCell<Option<Inner>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
    INNER.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn post(run: u64, msg: Msg) {
    let _ = slint::invoke_from_event_loop(move || {
        with(|i| {
            if i.run == run {
                i.apply(msg);
                i.render();
            }
        });
    });
}

fn spec(argv: &[String], fixture: &str) -> Spec {
    Spec::new(&argv[0])
        .args(argv[1..].iter().cloned())
        .fixture(fixture)
}

fn combined(c: &cz_runner::Collected) -> String {
    format!("{}\n{}", c.stdout, c.stderr)
}

impl Inner {
    fn render(&mut self) {
        if self.state.busy != self.awake.is_some() {
            // A frozen app would not start the second read, and leave the header's power on.
            self.awake = self.state.busy.then(BackgroundWork::start);
        }
        let Some(ui) = self.ui.upgrade() else { return };
        let s = &self.state;
        ui.global::<DeckChrome>()
            .set_iface_label(s.programmer.strip_label(s.speed).as_str().into());
        let screen = s.render();
        cz_kit::apply_screen!(ui, &screen);
        if !s.toast.is_empty() && s.toast != self.shown_toast {
            self.toast_timer.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(2500),
                || {
                    with(|i| {
                        i.state.toast.clear();
                        i.render();
                    });
                },
            );
        }
        self.shown_toast = s.toast.clone();
    }

    fn act(&mut self, a: Action) {
        match a {
            Action::None => {}
            Action::Quit => {
                self.job = None;
                self.header = None;
                cz_kit::shutdown::quit();
            }
            Action::RunProbe => {
                if let Err(e) = self.connect() {
                    self.state
                        .apply_probe(parse_flashrom::ProbeResult::Error(e));
                    return;
                }
                self.state.begin_probe();
                let argv = probe_argv(&self.prog);
                let run = self.run;
                self.job = Some(cz_runner::collect(
                    spec(&argv, "spiflash/flashrom_probe.txt"),
                    move |c| {
                        let found = parse_flashrom::parse_probe(&combined(&c));
                        post(run, Msg::Probe(found));
                    },
                ));
            }
            Action::RunDualRead => {
                let dir = work_dir();
                if let Err(e) = prepare(&dir) {
                    self.state
                        .apply_dual_read_error(format!("{}: {e}", dir.display()));
                    return;
                }
                if let Err(e) = self.connect() {
                    self.state.apply_dual_read_error(e);
                    return;
                }
                self.state.begin_dual_read();
                self.read(1);
            }
            Action::Stop => {
                self.run += 1;
                if let Some(job) = self.job.take() {
                    // flashrom must be gone before the header loses its power.
                    job.end().wait();
                }
                self.header = None;
                self.state.apply_stop();
                if self.state.dual_read.is_none() {
                    clear_dumps(&work_dir());
                }
            }
            Action::RunBinwalk => {
                let Some(path) = self
                    .state
                    .dual_read
                    .as_ref()
                    .and_then(|r| r.verified_path())
                    .map(Path::to_path_buf)
                else {
                    return;
                };
                let total = self.state.total_image_bytes();
                self.state.begin_scan();
                let run = self.run;
                let argv = vec!["binwalk".to_string(), path.display().to_string()];
                self.job = Some(cz_runner::collect(
                    spec(&argv, "spiflash/binwalk.txt"),
                    move |c| {
                        let entries = parse_binwalk::parse_binwalk(&c.stdout, Some(total));
                        let err = (!c.ok() && entries.is_empty()).then(|| {
                            c.stderr
                                .lines()
                                .map(str::trim)
                                .find(|l| !l.is_empty())
                                .map(|l| cz_kit::fit(l, 52))
                                .unwrap_or_else(|| "binwalk failed".into())
                        });
                        post(run, Msg::Map(entries, err));
                    },
                ));
            }
        }
    }

    fn connect(&mut self) -> Result<(), String> {
        self.prog = self.state.programmer_arg();
        if self.state.programmer == ProgrammerPreset::ExtSpi && header::in_use() {
            self.header = Some(header::connect()?);
        }
        Ok(())
    }

    /// Start read `n` of 2 into `read{n}.bin`.
    fn read(&mut self, n: u8) {
        let path = work_dir().join(format!("read{n}.bin"));
        self.state.progress = format!("read {n}/2");
        let run = self.run;
        let argv = read_argv(&self.prog, &path);
        self.job = Some(cz_runner::collect(
            spec(&argv, "spiflash/flashrom_read.txt"),
            move |c| {
                let out = parse_flashrom::parse_read(&combined(&c));
                let r = match (c.ok() && out.done, out.error) {
                    (true, _) => {
                        if cz_runner::fixture_mode() {
                            // The recorded run cannot write the file: use the recorded image.
                            let src = cz_runner::fixture::fixture_path("spiflash/firmware.bin");
                            src.ok_or_else(|| "no fixture image".to_string())
                                .and_then(|s| {
                                    std::fs::copy(s, &path)
                                        .map(|_| ())
                                        .map_err(|e| e.to_string())
                                })
                        } else {
                            Ok(())
                        }
                    }
                    (false, Some(e)) => Err(e),
                    (false, None) => Err(c
                        .stderr
                        .lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty())
                        .map(|l| cz_kit::fit(l, 52))
                        .unwrap_or_else(|| "flashrom read failed".into())),
                };
                post(run, Msg::Read(n, r));
            },
        ));
    }

    fn apply(&mut self, m: Msg) {
        self.job = None;
        if !matches!(m, Msg::Read(1, Ok(()))) {
            self.header = None;
        }
        match m {
            Msg::Probe(r) => self.state.apply_probe(r),
            Msg::Read(_, Err(e)) => self.state.apply_dual_read_error(e),
            Msg::Read(1, Ok(())) => self.read(2),
            Msg::Read(_, Ok(())) => {
                let dir = work_dir();
                match verify::verify_dual_read(&dir.join("read1.bin"), &dir.join("read2.bin")) {
                    Ok(r) => self.state.apply_dual_read(r),
                    Err(e) => self.state.apply_dual_read_error(e.to_string()),
                }
            }
            Msg::Map(entries, err) => self.state.apply_partitions(entries, err),
        }
    }
}

/// Private (0700) dump directory, emptied and registered for cleanup.
fn prepare(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    clear_dumps(dir);
    cz_runner::register_temp(dir.to_path_buf());
    Ok(())
}

fn clear_dumps(dir: &Path) {
    for n in ["read1.bin", "read2.bin"] {
        let _ = std::fs::remove_file(dir.join(n));
    }
}

pub struct App {
    pub ui: AppWindow,
    /// Keeps the shell status bar and palette live.
    _panel: slint::Timer,
}

impl App {
    pub fn new() -> Result<Self, slint::PlatformError> {
        let ui = AppWindow::new()?;
        let panel = cz_kit::attach_panel!(&ui, PanelStatus, FlipperTheme);
        ui.global::<DeckChrome>().set_app_title(TITLE.into());
        INNER.with(|c| {
            *c.borrow_mut() = Some(Inner {
                ui: ui.as_weak(),
                state: State::new(),
                job: None,
                header: None,
                prog: String::new(),
                run: 0,
                awake: None,
                toast_timer: slint::Timer::default(),
                shown_toast: String::new(),
            })
        });
        ui.global::<DeckChrome>()
            .on_deck_key(|text, ctrl, _shift, input_focused| {
                let Some(key) = keys::map(
                    &text,
                    ctrl,
                    KeyCtx {
                        input_focused,
                        search_view: false,
                    },
                ) else {
                    return false;
                };
                with(|i| {
                    let a = i.state.on_key(key);
                    i.act(a);
                    i.render();
                    true
                })
                .unwrap_or(false)
            });
        with(Inner::render);
        Ok(Self { ui, _panel: panel })
    }

    pub fn inspect<R>(&self, f: impl FnOnce(&State) -> R) -> Option<R> {
        with(|i| f(&i.state))
    }
}

impl Drop for App {
    fn drop(&mut self) {
        INNER.with(|c| {
            if let Ok(mut g) = c.try_borrow_mut() {
                *g = None;
            }
        });
    }
}

pub fn run() -> Result<(), slint::PlatformError> {
    cz_kit::init_backend_env();
    cz_kit::shutdown::install();
    cz_kit::shutdown::on_exit(|| {
        cz_runner::shutdown();
        cz_cap::emergency_teardown();
        set_app_background_active(false);
    });
    let app = App::new()?;
    app.ui.run()?;
    cz_kit::shutdown::cleanup();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_is_read_only() {
        for p in ProgrammerPreset::ALL {
            let prog = p.flashrom_arg(state::SpiSpeed::Mhz2);
            let all: Vec<String> = probe_argv(&prog)
                .into_iter()
                .chain(read_argv(&prog, Path::new("/tmp/x.bin")))
                .collect();
            for bad in [
                "-w",
                "--write",
                "-E",
                "--erase",
                "-v",
                "--verify",
                "--wp-enable",
                "--wp-disable",
            ] {
                assert!(!all.iter().any(|a| a == bad), "{p:?} {all:?}");
            }
        }
    }
}
