//! The commands. `cli.rs` reads their options.

use std::ffi::OsString;
use std::io::IsTerminal;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use cz_os::signals;

use super::cli::{self, Command, Import, Show};
use super::device::{Device, PROGRAM};
use super::error::{failed, refused, told, Error, Result, CANCELLED, NOT_INSTALLED, REFUSED};
use super::files::{is_program, read_input, read_profile};
use super::json::{map, pretty, Map, Value};
use super::nft::Rules;
use super::process::Program;
use super::profile::{checked_name, from_content, from_text, host_proxy, Profile};
use super::session::{storage_of, HOLD};
use super::state::State;
use super::store::{EPHEMERAL, PERSISTENT};
use super::text::{slug, strip};
use super::uri::redact;
use super::{ca, out, scenes};

/// The scanner stops by itself after 14 s. When it is killed, the camera driver can hang until the
/// next boot, so it gets a long time to end.
const SCANNER_LAST_WORDS: Duration = Duration::from_secs(20);

pub fn run(device: &Device, args: &[OsString]) -> ExitCode {
    let done = cli::parse(args.iter().cloned()).and_then(|command| device.obey(&command, args));
    match done {
        Ok(code) => code,
        Err(e) => {
            out::error(&e);
            e.code().into()
        }
    }
}

impl Device {
    fn obey(&self, command: &Command, args: &[OsString]) -> Result<ExitCode> {
        let is_for_root = !matches!(
            command,
            Command::Help(_)
                | Command::Status(_)
                | Command::Verify { .. }
                | Command::ListProfiles { .. }
                | Command::ServeCaHttp
        );
        if is_for_root && !self.is_root() {
            let is_for_users = matches!(
                command,
                Command::Up(_)
                    | Command::Down { .. }
                    | Command::Import(_)
                    | Command::PortalGrace { .. }
            );
            if is_for_users {
                return Err(self.run_as_root(args));
            }
            return Ok(REFUSED.into());
        }
        match command {
            Command::Help(text) => out::line(text.trim_end()),
            Command::Up(up) => {
                let lock = self.lock(true)?;
                let done = scenes::up(self, up);
                drop(lock);
                self.tell();
                done?;
            }
            Command::Down { keep_killswitch } => self.locked(|| self.down(*keep_killswitch))?,
            Command::Status(show) => self.status(*show)?,
            Command::Verify { json } => return self.show_report(*json),
            Command::Import(import) => self.import(import)?,
            Command::PortalGrace { seconds } => self.locked(|| self.start_grace(*seconds))?,
            Command::ListProfiles { json } => self.list_profiles(*json),
            Command::UsbEvent { action, device } => {
                if self.has_work() {
                    self.locked(|| self.usb_event(action, device))?;
                }
            }
            Command::PortalGraceWatch => {
                let done = self.watch_grace();
                super::faults::watcher_ended(self);
                if done != Err(Error::Stopped) {
                    done?;
                }
            }
            Command::ServeCaHttp => ca::serve(self)?,
            Command::RefreshShare => self.locked(|| self.refresh_share())?,
            Command::ReassertDns => self.locked(|| self.reassert_dns())?,
            Command::Reconcile { nonblock } => {
                if self.has_work() {
                    if let Some(lock) = self.lock(!nonblock)? {
                        let done = signals::uninterrupted(|| self.reconcile());
                        drop(lock);
                        self.tell();
                        done?;
                    }
                }
            }
        }
        Ok(ExitCode::SUCCESS)
    }

    /// `sudo` allows this one path without a password. This only returns when it fails.
    fn run_as_root(&self, args: &[OsString]) -> Error {
        if !self.is_on("CZ_TUNNEL_NO_SUDO_REEXEC") {
            if let Some(sudo) = self.program_in_path("sudo") {
                let again = [("CZ_TUNNEL_NO_SUDO_REEXEC", "1")];
                let mut command = std::process::Command::new(sudo);
                let _ = command.arg(PROGRAM).args(args).envs(again).exec();
            }
        }
        told(
            "This operation requires root privileges (run with: sudo cz-tunnel ...)",
            REFUSED,
        )
    }

    /// The network hooks call `cz-tunnel` all the time, mostly without a tunnel.
    fn has_work(&self) -> bool {
        self.has_state() || self.needs_dns_recovery(&State::default())
    }

    fn down(&self, keeps_closed: bool) -> Result<()> {
        let state = self.state();
        if state.active || state.status != "off" {
            self.event("down", &state);
        }
        let next = self.end(state, keeps_closed, "manual-down")?;
        out::line(if next.status == HOLD {
            "[KILL] Tunnel stopped; strict kill-switch held active."
        } else {
            "cz-tunnel: OFF"
        });
        Ok(())
    }

    fn status(&self, show: Show) -> Result<()> {
        let state = self.current()?;
        match show {
            Show::Badge if state.badge.is_empty() => {}
            Show::Badge => out::line(&state.badge),
            Show::Json => out::line(pretty(&state)),
            Show::Text => out::line(as_text(&state)),
        }
        Ok(())
    }

    fn show_report(&self, as_json: bool) -> Result<ExitCode> {
        let report = self.verify()?;
        let text = |key| report.text(key).unwrap_or("-").to_string();
        let is_true = |key| report.get(key).is_some_and(Value::is_true);
        let (address, dns, detail) = (text("exit_ip"), text("dns"), text("detail"));
        out::line(if as_json {
            pretty(&report)
        } else if !is_true("active") {
            format!("Verify    : INACTIVE ({detail})")
        } else if is_true("ok") {
            let latency = report.get("latency_ms").and_then(Value::as_integer);
            let latency = latency.unwrap_or_default();
            format!("Verify    : OK | Exit IP: {address} | Latency: {latency} ms | DNS: {dns}")
        } else {
            format!("Verify    : FAIL | Exit IP: {address} | DNS: {dns} | {detail}")
        });
        Ok(ExitCode::from(u8::from(!is_true("ok"))))
    }

    fn list_profiles(&self, as_json: bool) {
        let profiles = self.profiles();
        if as_json {
            return out::line(pretty(&profiles));
        }
        if profiles.is_empty() {
            return out::line("No saved or ephemeral cz-tunnel profiles.");
        }
        for profile in &profiles {
            let text = |key| profile.text(key).unwrap_or("-");
            out::line(format!(
                "{:20}  storage={:10}  scene={:13}  engine={:8}  {}",
                text("name"),
                text("storage"),
                text("scene"),
                text("engine"),
                text("upstream")
            ));
        }
    }

    fn import(&self, import: &Import) -> Result<()> {
        let profile = Profile::checked(&self.read_profile(import)?)?;
        let storage = if import.persistent {
            PERSISTENT
        } else {
            EPHEMERAL
        };
        let path = self.locked(|| self.save_profile(&profile, storage))?;
        let path = path.display();
        let upstream = redact(&profile.upstream);
        let (name, engine) = (profile.name.as_str(), profile.engine.as_str());
        out::line(if import.json {
            pretty(&map! {
                "ok" => true,
                "name" => name,
                "storage" => storage,
                "path" => path.to_string(),
                "scene" => profile.scene.as_str(),
                "engine" => engine,
                "upstream" => upstream,
            })
        } else {
            format!(
                "Imported profile '{name}' ({storage}, engine={engine}, upstream={upstream}) -> {path}"
            )
        });
        Ok(())
    }

    fn read_profile(&self, import: &Import) -> Result<Map> {
        let name = import.name.as_deref();
        if let Some(name) = name {
            checked_name(name)?;
        }
        let target = import.target.as_deref().filter(|target| !target.is_empty());
        let stdin = || read_input(std::io::stdin().lock(), "stdin");
        match import.from.as_str() {
            "host-auto" => host_proxy(&self.find_host_proxy(false)?, name),
            "qr" => from_text(&self.scan()?, name),
            "uri" => match target.filter(|target| *target != "-") {
                Some(uri) => from_text(uri, name),
                None if std::io::stdin().is_terminal() => {
                    refused("import --from uri requires a URI argument (or piped stdin)")
                }
                None => from_text(&stdin()?, name),
            },
            "stdin" => {
                let text = stdin()?;
                if strip(&text).is_empty() {
                    return refused("import --from stdin received empty input");
                }
                from_content(&text, name, "kvm-import")
            }
            _ => {
                let Some(path) = target else {
                    return refused("import --from file requires a file path (or '-' for stdin)");
                };
                let (text, stem) = if path == "-" {
                    (stdin()?, "imported".into())
                } else {
                    let Some(text) = read_profile(Path::new(path), &self.run_dir)? else {
                        return refused(format!("File not found: {path}"));
                    };
                    let stem = Path::new(path).file_stem().unwrap_or_default();
                    (text, slug(&stem.to_string_lossy()))
                };
                // JSON can have a name inside, which is better than the one of the file.
                let is_json = strip(&text).starts_with('{');
                let name = name.or(Some(stem.as_str()).filter(|_| !is_json));
                from_content(&text, name, &stem)
            }
        }
    }

    fn scan(&self) -> Result<String> {
        let own = self.var("CZ_TUNNEL_QR_BIN");
        let programs = own.map_or(
            vec!["/usr/bin/cz-qr-scan", "/usr/lib/cz-kali/cz-qr-scan"],
            |own| vec![own],
        );
        let Some(scanner) = programs
            .into_iter()
            .find(|path| is_program(Path::new(path)))
        else {
            return Err(told(
                "Camera QR scanner (/usr/bin/cz-qr-scan) not found on this system",
                NOT_INSTALLED,
            ));
        };
        signals::install()?;
        let done = self.run(&Program {
            argv: &[scanner, "--scan", "14.0", "--tunnel-only"],
            last_words: Some(SCANNER_LAST_WORDS),
            ..Program::default()
        });
        let done = match done {
            Err(Error::Stopped) => return cancelled(),
            done => done?,
        };
        match done.code {
            Some(0) => {}
            Some(4 | 130) => return cancelled(),
            _ => {
                let why = String::from_utf8_lossy(&done.stderr).trim().to_string();
                let why = match (why.is_empty(), done.code) {
                    (true, code) => format!("cz-qr-scan exited with code {}", code.unwrap_or(-1)),
                    (false, _) => why,
                };
                return failed(format!("Camera QR scan failed: {why}"));
            }
        }
        let text = done.text();
        let text = text.strip_suffix('\n').unwrap_or(&text);
        // The first line starts with the kind of the code and a tab.
        let end = text.find('\n').unwrap_or(text.len());
        let start = text[..end].find('\t').map_or(0, |at| at + 1);
        if strip(&text[start..]).is_empty() {
            return failed("QR scan returned empty payload");
        }
        Ok(text[start..].into())
    }

    /// `cz-share` started, stopped, or changed its network.
    fn refresh_share(&self) -> Result<()> {
        let mut state = self.state();
        if !state.active || state.scene() != "travel-router" {
            return Ok(());
        }
        let share = self.share();
        self.route_session(&mut state, share.as_ref())?;
        let rules = Rules::of(&state, share.as_ref());
        if state.has_grace() {
            self.load_rules(&rules)?;
        } else {
            self.load_rules_anyway(&rules)?;
        }
        state.owned.nft_table = true;
        self.save_anyway(&mut state)
    }

    /// NetworkManager writes its own DNS servers when a connection changes.
    fn reassert_dns(&self) -> Result<()> {
        let state = self.state();
        if !state.active {
            self.recover_dns(&state);
            return Ok(());
        }
        let is_strict = state.status == "up" && state.switches.dns == "tunnel-strict";
        if is_strict && !state.tunnel_dns.is_empty() {
            self.use_dns(&state.tunnel_dns, storage_of(&state), false)?;
        }
        Ok(())
    }
}

fn cancelled<T>() -> Result<T> {
    Err(told("QR scan timed out or was cancelled", CANCELLED))
}

fn as_text(state: &State) -> String {
    let mut text = format!("Status    : {}", state.status.to_uppercase());
    if !state.badge.is_empty() {
        text += &format!(" [{}]", state.badge);
    }
    if !state.active && state.status == "off" {
        return text;
    }
    let or = |value: &str, other: &str| if value.is_empty() { other } else { value }.to_string();
    text += &format!("\nScene     : {}", or(state.scene(), "-"));
    let profile = state.profile.as_deref().unwrap_or_default();
    text += &format!("\nProfile   : {}", or(profile, "(inline)"));
    text += &format!("\nUpstream  : {}", or(&state.upstream, "-"));
    let s = &state.switches;
    text += &format!(
        "\nSwitches  : scope={} engine={} dns={} killswitch={} lan-bypass={} stealth={} storage={} \
         usb-flip={}",
        s.scope,
        s.engine,
        s.dns,
        s.killswitch,
        s.lan_bypass,
        s.stealth_couple,
        s.storage,
        s.on_usb_flip
    );
    if !state.detail.is_empty() {
        text += &format!("\nDetail    : {}", state.detail);
    }
    text
}
