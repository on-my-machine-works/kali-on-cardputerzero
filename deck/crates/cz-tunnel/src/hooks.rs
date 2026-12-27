//! Tells other programs what happened: the panel, and the hooks in `tunnel-event.d`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use cz_os::signals;

use super::device::Device;
use super::files::{first_line, is_program, names_in, remove};
use super::out;
use super::process::Program;
use super::state::{now, State};

const HOOK_LIMIT: Duration = Duration::from_secs(3);
/// `tunnel.rs` in the panel calls `_reconcile` at the same percentage.
const LOW_BATTERY: u32 = 20;
pub const LOST: &str = "cz-tunnel-reconnect-fail";
pub const LOW: &str = "cz-tunnel-low-batt";

/// What to tell after the lock is released. A hook can call `cz-tunnel` itself.
#[derive(Default)]
pub struct News {
    changed: bool,
    events: Vec<Event>,
}

struct Event {
    name: &'static str,
    scene: String,
    iface: String,
}

impl Device {
    pub fn changed(&self) {
        self.news.borrow_mut().changed = true;
    }

    pub fn event(&self, name: &'static str, state: &State) {
        self.news.borrow_mut().events.push(Event {
            name,
            scene: state.scene().into(),
            iface: state.iface().into(),
        });
    }

    pub fn tell(&self) {
        let news = self.news.take();
        signals::uninterrupted(|| {
            if news.changed && !self.sandbox {
                self.tell_panels();
            }
            news.events.iter().for_each(|event| self.run_hooks(event));
        });
    }

    /// Each user has their own panel.
    fn tell_panels(&self) {
        for folder in names_in(Path::new("/run/user")) {
            let name = folder.file_name().unwrap_or_default().to_string_lossy();
            if !folder.join("flipctl.sock").exists() || name.parse::<u32>().is_err() {
                continue;
            }
            let user = format!("#{name}");
            let runtime = format!("XDG_RUNTIME_DIR={}", folder.display());
            let _ = self.run(&Program {
                argv: &[
                    "/usr/bin/sudo",
                    "-u",
                    &user,
                    &runtime,
                    "/usr/bin/czctl",
                    "reload",
                ],
                limit: Some(Duration::from_millis(1500)),
                ..Program::default()
            });
        }
    }

    fn run_hooks(&self, event: &Event) {
        if self.sandbox && !self.has("CZ_TUNNEL_HOOKS_DIR") {
            return;
        }
        let folder = self.path("CZ_TUNNEL_HOOKS_DIR", "/etc/cz-hooks/tunnel-event.d");
        for hook in names_in(&folder).into_iter().filter(|path| is_hook(path)) {
            let done = self.run(&Program {
                argv: &[&hook.to_string_lossy()],
                limit: Some(HOOK_LIMIT),
                env: &[
                    ("CZ_TUNNEL_EVENT", event.name),
                    ("CZ_TUNNEL_SCENE", &event.scene),
                    ("CZ_TUNNEL_IFACE", &event.iface),
                ],
                ..Program::default()
            });
            let code = match done {
                Ok(done) => done.code.unwrap_or(124),
                Err(_) => 127,
            };
            if code != 0 {
                let name = hook.file_name().unwrap_or_default().to_string_lossy();
                out::error(format!("hook {name} ({}) exited {code}", event.name));
            }
        }
    }

    pub fn is_battery_low(&self) -> bool {
        let supplies = names_in(&self.path("CZ_TUNNEL_SYS_POWER", "/sys/class/power_supply"));
        supplies.iter().any(|supply| {
            let is = |file, want: &str| {
                first_line(&supply.join(file)).is_some_and(|text| text.eq_ignore_ascii_case(want))
            };
            let charge = first_line(&supply.join("capacity")).and_then(|text| text.parse().ok());
            is("type", "battery")
                && is("status", "discharging")
                && charge.is_some_and(|charge: u32| charge <= LOW_BATTERY)
        })
    }

    /// Remembers that something is wrong, so that its hook runs only once. `true` when it is new.
    pub fn mark(&self, name: &str, is_wrong: bool) -> bool {
        let path = self.mark_dir().join(name);
        if !is_wrong {
            let _ = remove(&path);
            return false;
        }
        !path.is_file() && self.write(&path, &format!("{}\n", now()), 0o644).is_ok()
    }

    fn mark_dir(&self) -> PathBuf {
        let user = Path::new("/run/user/1000");
        match self.given("CZ_TUNNEL_HOOK_STATE_DIR") {
            Some(folder) => folder,
            None if self.sandbox => self.run_dir.clone(),
            None if user.is_dir() => user.into(),
            None => "/tmp".into(),
        }
    }
}

/// Not a link, not hidden, and not a leftover of `dpkg` or of an editor.
fn is_hook(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let is_leftover = name.starts_with('.') || name.contains(".dpkg-") || name.ends_with(".bak");
    !is_leftover && !path.is_symlink() && is_program(path)
}
