//! Trial changes live only on the active device. NetworkManager owns the
//! checkpoint timer, so a shell crash cannot leave a trial in effect.
use super::super::{active_device, output, run};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

const NM: &str = "org.freedesktop.NetworkManager";
const ROOT: &str = "/org/freedesktop/NetworkManager";

pub(super) enum Event {
    Confirm(Instant, Sender<bool>),
    Done(Result<&'static str, String>),
}

pub(super) fn start(
    uuid: String,
    port: String,
    was_active: bool,
    settings: Vec<String>,
) -> Result<Receiver<Event>, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("wifi-address".into())
        .spawn(move || {
            let result = apply(&uuid, &port, was_active, &settings, &tx);
            let _ = tx.send(Event::Done(result));
        })
        .map_err(|e| e.to_string())?;
    Ok(rx)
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
    let deadline = Instant::now() + Duration::from_secs(35);
    let reply = checkpoint("CheckpointCreate", &["aouu", "1", path.trim(), "45", "0"])?;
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
        change(&["nmcli", "--wait", "8", "device", "modify", dev])?;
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
            Ok("IP settings saved")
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
