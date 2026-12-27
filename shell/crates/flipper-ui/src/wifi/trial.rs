//! Trial changes live only in NetworkManager's memory. It also owns the checkpoint
//! timer, so a shell crash cannot leave a trial in effect.
use super::form::Action;
use super::{active_device, output, run, Details};
use crate::FlipperKey as Key;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

const NM: &str = "org.freedesktop.NetworkManager";
const ROOT: &str = "/org/freedesktop/NetworkManager";

pub(super) enum Event {
    Confirm(Instant, Sender<bool>),
    Done(Result<&'static str, String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum How {
    Live,
    /// NetworkManager cannot change the MAC address of a running connection.
    Reconnect,
}

pub struct Trial {
    uuid: String,
    port: String,
    was_active: bool,
    pub(super) pending: Option<Receiver<Event>>,
    confirm: Option<(Instant, Sender<bool>)>,
    remaining: u64,
    keep_selected: bool,
}

impl Trial {
    pub(super) fn new(details: &Details, was_active: bool) -> Self {
        Self {
            uuid: details.uuid.clone(),
            port: details.port.clone(),
            was_active,
            pending: None,
            confirm: None,
            remaining: 0,
            keep_selected: false,
        }
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some() && self.confirm.is_none()
    }

    pub fn confirmation(&self) -> Option<(i32, bool)> {
        self.confirm.as_ref().map(|_| (self.remaining as i32, self.keep_selected))
    }

    pub(super) fn start(&mut self, how: How, settings: Vec<String>) -> Action {
        let (tx, rx) = mpsc::channel();
        let (uuid, port, was_active) = (self.uuid.clone(), self.port.clone(), self.was_active);
        let worker = std::thread::Builder::new().name("profile-trial".into()).spawn(move || {
            let result = apply(&uuid, &port, was_active, how, &settings, &tx);
            let _ = tx.send(Event::Done(result));
        });
        match worker {
            Ok(_) => self.pending = Some(rx),
            Err(e) => return Action::Message(e.to_string()),
        }
        Action::Stay
    }

    pub(super) fn key(&mut self, key: Key) -> bool {
        let Some((until, reply)) = &self.confirm else { return self.busy() };
        let back = matches!(key, Key::Escape | Key::Back);
        match key {
            Key::Up | Key::Left => self.keep_selected = false,
            Key::Down | Key::Right => self.keep_selected = true,
            Key::Ok | Key::Run | Key::Back | Key::Escape => {
                let keep =
                    !back && (key == Key::Run || self.keep_selected) && Instant::now() < *until;
                let _ = reply.send(keep);
                self.confirm = None;
            }
            _ => {}
        }
        true
    }

    /// The worker remains in charge of reverting even if the panel goes to sleep.
    pub fn poll(&mut self, dirty: &mut bool) -> Option<Result<&'static str, String>> {
        let rx = self.pending.as_ref()?;
        match rx.try_recv() {
            Ok(Event::Confirm(until, tx)) => {
                self.confirm = Some((until, tx));
                self.keep_selected = false;
                *dirty = true;
            }
            Err(TryRecvError::Empty) => {}
            result => {
                self.pending = None;
                self.confirm = None;
                *dirty = true;
                return Some(match result {
                    Ok(Event::Done(result)) => result,
                    _ => Err("Update interrupted".into()),
                });
            }
        }
        if let Some((until, _)) = self.confirm.as_ref() {
            let secs = until.saturating_duration_since(Instant::now()).as_secs() + 1;
            if secs != self.remaining {
                self.remaining = secs;
                *dirty = true;
            }
        }
        None
    }
}

fn checkpoint(method: &str, args: &[&str]) -> Result<String, String> {
    let mut cmd = vec!["busctl", "--system", "--timeout=5s", "call", NM, ROOT, NM, method];
    cmd.extend_from_slice(args);
    output(&cmd).ok_or_else(|| format!("NetworkManager: {method} failed"))
}

fn apply(
    uuid: &str,
    port: &str,
    was_active: bool,
    how: How,
    settings: &[String],
    tx: &Sender<Event>,
) -> Result<&'static str, String> {
    if uuid.is_empty() && port.is_empty() {
        return Err("Profile unavailable".into());
    }
    let change = |cmd: &[&str]| {
        let mut cmd = cmd.to_vec();
        cmd.extend(settings.iter().map(String::as_str));
        run(&cmd)
    };
    let save = || change(&["nmcli", "--wait", "5", "connection", "modify", "uuid", uuid]);
    let active = output(&["nmcli", "-t", "-f", "UUID,DEVICE", "connection", "show", "--active"])
        .ok_or("Can't read active profiles")?;
    let Some(dev) = active_device(&active, uuid) else {
        if was_active {
            return Err("Connection lost. Reopen settings".into());
        }
        if uuid.is_empty() {
            let mut add = vec!["nmcli", "connection", "add", "type", "ethernet"];
            add.extend(["ifname", port, "con-name", port]);
            change(&add)?;
        } else {
            save()?;
        }
        return Ok("Saved for next connection");
    };
    let path = output(&["nmcli", "-g", "GENERAL.DBUS-PATH", "device", "show", dev])
        .ok_or("Device unavailable")?;
    let (trial_secs, checkpoint_secs) = if how == How::Live { (35, "45") } else { (65, "75") };
    let deadline = Instant::now() + Duration::from_secs(trial_secs);
    let reply = checkpoint("CheckpointCreate", &["aouu", "1", path.trim(), checkpoint_secs, "0"])?;
    let id = reply
        .trim()
        .strip_prefix("o \"")
        .and_then(|s| s.strip_suffix('"'))
        .filter(|s| s.starts_with("/org/freedesktop/NetworkManager/Checkpoint/"))
        .ok_or("Invalid checkpoint")?;
    let same_link = || {
        if output(&["nmcli", "-g", "GENERAL.CON-UUID", "device", "show", dev])
            .is_some_and(|s| s.trim() == uuid)
        {
            Ok(())
        } else {
            Err("Connection changed".to_string())
        }
    };
    let trial = || -> Result<bool, String> {
        same_link()?;
        match how {
            How::Live => change(&["nmcli", "--wait", "8", "device", "modify", dev])?,
            How::Reconnect => {
                change(&["nmcli", "connection", "modify", "--temporary", "uuid", uuid])?;
                run(&["nmcli", "--wait", "30", "connection", "up", "uuid", uuid, "ifname", dev])
                    .map_err(|e| {
                        eprintln!("wifi           {e}");
                        "No connection, old address restored"
                    })?;
            }
        }
        let (answer, rx) = mpsc::channel();
        let until = deadline.min(Instant::now() + Duration::from_secs(30));
        if tx.send(Event::Confirm(until, answer)).is_err()
            || rx.recv_timeout(until.saturating_duration_since(Instant::now())) != Ok(true)
        {
            return Ok(false);
        }
        same_link()?;
        if Instant::now() >= until {
            return Ok(false);
        }
        save()?;
        Ok(true)
    };
    match trial() {
        Ok(true) => {
            checkpoint("CheckpointDestroy", &["o", id])?;
            Ok(if how == How::Live { "IP settings saved" } else { "MAC address saved" })
        }
        result => {
            let rollback = checkpoint("CheckpointRollback", &["o", id])?;
            if rollback.split_whitespace().last() != Some("0") {
                return Err("Check network: rollback failed".into());
            }
            result.map(|_| "Previous settings restored")
        }
    }
}
