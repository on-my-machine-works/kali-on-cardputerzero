use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flipctl_app::{heading, item, pair, redraw, rule, text, App, Key, Page, Ui};

use crate::passive;

// ── Bluetooth & BLE Manager (`--bt-deck`) ──────────────────────────────────

#[derive(Clone)]
struct BtDevice {
    mac: String,
    name: String,
    rssi: String,
    paired: bool,
    connected: bool,
    uuids: usize,
}

/// The adapter as last read: whether it is powered, and the devices it knows.
type Snapshot = (bool, Vec<BtDevice>);

/// What the worker does, one at a time. The adapter is read again after each.
#[derive(Clone, Debug, PartialEq)]
enum Job {
    Refresh,
    PowerOn,
    PowerOff,
    Scan,
    Connect(String),
    Disconnect(String),
    Pair(String),
    Remove(String),
}

impl Job {
    /// Whether it puts the radio on the air, which Passive forbids.
    fn transmits(&self) -> bool {
        matches!(self, Job::PowerOn | Job::Scan | Job::Connect(_) | Job::Pair(_))
    }

    fn label(&self) -> &'static str {
        match self {
            Job::Refresh => "READING..",
            Job::PowerOn | Job::PowerOff => "WAIT..",
            Job::Scan => "SCANNING..",
            Job::Connect(_) => "CONNECTING..",
            Job::Disconnect(_) => "CLOSING..",
            Job::Pair(_) => "PAIRING..",
            Job::Remove(_) => "REMOVING..",
        }
    }

    fn commands(&self) -> Vec<Vec<&str>> {
        const UNBLOCK: [&str; 3] = ["rfkill", "unblock", "bluetooth"];
        const START: [&str; 5] = ["sudo", "-n", "systemctl", "start", "bluetooth"];
        const ON: [&str; 3] = ["bluetoothctl", "power", "on"];
        match self {
            Job::Refresh => vec![],
            Job::PowerOn => vec![UNBLOCK.into(), START.into(), ON.into()],
            Job::PowerOff => {
                vec![vec!["bluetoothctl", "power", "off"], vec!["rfkill", "block", "bluetooth"]]
            }
            Job::Scan => vec![
                UNBLOCK.into(),
                START.into(),
                ON.into(),
                vec!["bluetoothctl", "--timeout", "5", "scan", "on"],
            ],
            Job::Connect(mac) => vec![
                vec!["bluetoothctl", "trust", mac],
                vec!["bluetoothctl", "pair", mac],
                vec!["bluetoothctl", "connect", mac],
            ],
            Job::Disconnect(mac) => vec![vec!["bluetoothctl", "disconnect", mac]],
            Job::Pair(mac) => vec![vec!["bluetoothctl", "pair", mac]],
            Job::Remove(mac) => vec![vec!["bluetoothctl", "remove", mac]],
        }
    }

    /// Run its commands. False when Passive, asked before each one, stopped it.
    fn run(&self, passive: &dyn Fn() -> bool, run: &mut dyn FnMut(&[&str])) -> bool {
        for command in self.commands() {
            if self.transmits() && passive() {
                return false;
            }
            run(&command);
        }
        true
    }
}

/// What the page and the worker share.
#[derive(Default)]
struct Radio {
    /// The jobs not finished yet, the one running first.
    jobs: Vec<Job>,
    found: Option<Snapshot>,
    note: Option<String>,
}

pub struct BtArsenal {
    /// `None` until the adapter has been read once.
    powered: Option<bool>,
    devices: Vec<BtDevice>,
    /// The device whose page is open, by address: a scan can move it in the list.
    detail: Option<String>,
    note: String,
    radio: Arc<Mutex<Radio>>,
    worker: Sender<Job>,
    passive: fn() -> bool,
}

impl BtArsenal {
    /// Everything `bluetoothctl` says is read by the worker, so the first frame waits
    /// for none of it.
    pub fn new() -> Self {
        let (worker, jobs) = channel();
        let mut app = Self::with(worker, passive::active);
        let radio = Arc::clone(&app.radio);
        std::thread::spawn(move || work(&jobs, &radio));
        app.start(Job::Refresh);
        app
    }

    fn with(worker: Sender<Job>, passive: fn() -> bool) -> Self {
        Self {
            powered: None,
            devices: Vec::new(),
            detail: None,
            note: String::new(),
            radio: Arc::default(),
            worker,
            passive,
        }
    }

    /// Queue a job, unless it is waiting already or Passive forbids it.
    fn start(&mut self, job: Job) {
        if job.transmits() && (self.passive)() {
            self.note = passive::WHY.into();
            return;
        }
        let Ok(mut radio) = self.radio.lock() else { return };
        if radio.jobs.contains(&job) {
            return;
        }
        self.note.clear();
        radio.jobs.push(job.clone());
        let _ = self.worker.send(job);
    }

    fn doing(&self) -> Option<&'static str> {
        self.radio.lock().ok().and_then(|r| r.jobs.last().map(Job::label))
    }

    fn scanning(&self) -> bool {
        self.radio.lock().is_ok_and(|r| r.jobs.contains(&Job::Scan))
    }

    fn opened(&self) -> Option<&BtDevice> {
        let mac = self.detail.as_ref()?;
        self.devices.iter().find(|d| d.mac == *mac)
    }

    fn toggle_power(&mut self) {
        match self.powered {
            Some(true) => self.start(Job::PowerOff),
            Some(false) => self.start(Job::PowerOn),
            None => {}
        }
    }

    fn export_report(&mut self) {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() % 100_000)
            .unwrap_or(0);
        match export_bt_devices(&self.devices, ts) {
            Ok((path, mode)) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| format!("bt_devices_{ts}.txt"));
                self.note = if mode == cz_hub::loot::StorageMode::TmpfsFallback {
                    format!("Saved {name} [TMP]")
                } else {
                    format!("Saved {name}")
                };
            }
            Err(_) => {
                self.note = "Save failed".into();
            }
        }
    }

    fn device_key(&mut self, key: Key, mac: String, connected: bool) -> bool {
        match key {
            Key::Escape | Key::Back => {
                self.detail = None;
                self.note.clear();
            }
            Key::View => self.start(Job::Refresh),
            Key::Power => self.start(Job::Pair(mac)),
            Key::Edit => {
                self.start(Job::Remove(mac));
                self.detail = None;
            }
            Key::Run if connected => self.start(Job::Disconnect(mac)),
            // Enter opened this page: pressed twice, it must not drop the link.
            Key::Ok if connected => self.start(Job::Refresh),
            Key::Run | Key::Ok => self.start(Job::Connect(mac)),
            _ => return false,
        }
        true
    }
}

impl App for BtArsenal {
    fn page(&self) -> Page {
        if let Some(d) = self.opened() {
            let state = self.doing().unwrap_or(match (d.connected, d.paired) {
                (true, _) => "Connected",
                (false, true) => "Paired",
                _ => "Discovered",
            });
            let mut rows = vec![
                heading("Device", &d.name),
                pair("MAC", &d.mac),
                pair("Signal", if d.rssi.is_empty() { "-" } else { &d.rssi }),
                pair("State", state),
                pair("Service UUIDs", d.uuids.to_string()),
            ];
            if !self.note.is_empty() {
                rows.push(rule());
                rows.push(text(&self.note).dim());
            }
            return Page::detail(rows).id("bt-detail");
        }

        let locked_vault = cz_hub::loot::is_vault_locked();
        let state = self.doing().unwrap_or(match self.powered {
            Some(true) if locked_vault => "ON TMP",
            Some(true) => "ON",
            Some(false) if (self.passive)() => passive::LOCKED,
            Some(false) if locked_vault => "OFF TMP",
            Some(false) => "OFF",
            None => "READING..",
        });
        // One row above the devices whatever there is to say, so a note never moves
        // them under the cursor.
        let head = if self.note.is_empty() { "Adapter hci0" } else { &self.note };
        let mut items = vec![item(head).status(state)];
        if self.devices.is_empty() {
            items.push(item("No devices").dim());
        }
        for d in &self.devices {
            let tag = if d.connected {
                "CONN".into()
            } else if d.paired {
                "PAIRED".into()
            } else if !d.rssi.is_empty() {
                d.rssi.clone()
            } else {
                d.mac.get(9..).unwrap_or(&d.mac).to_string()
            };
            items.push(item(&d.name).status(tag));
        }
        Page::menu(items).id("bt-list")
    }

    fn buttons(&self) -> [&str; 5] {
        let locked = (self.passive)();
        let active = |label| if locked { passive::LOCKED } else { label };
        if let Some(d) = self.opened() {
            let link = if d.connected { "Disconn" } else { active("Connect") };
            return ["Back", "Refresh", active("Pair"), "Remove", link];
        }
        let power = match self.powered {
            Some(true) => "PwrOff",
            Some(false) => active("PwrOn"),
            None => "Wait..",
        };
        let scan = if self.scanning() { "Wait.." } else { active("Scan") };
        ["Close", "Info", power, "SaveLog", scan]
    }

    fn every(&self) -> Option<Duration> {
        Some(Duration::from_millis(800))
    }

    fn tick(&mut self, _: &mut Ui) {
        let Ok(mut radio) = self.radio.lock() else { return };
        if let Some(note) = radio.note.take() {
            self.note = note;
        }
        if let Some((powered, devices)) = radio.found.take() {
            self.powered = Some(powered);
            self.devices = devices;
        }
    }

    fn key(&mut self, key: Key, ui: &mut Ui) -> bool {
        if let Some((mac, connected)) = self.opened().map(|d| (d.mac.clone(), d.connected)) {
            return self.device_key(key, mac, connected);
        }
        let row = ui.selected();
        match key {
            Key::View | Key::Ok if row > 0 && row <= self.devices.len() => {
                self.detail = Some(self.devices[row - 1].mac.clone());
                self.note.clear();
            }
            Key::View => self.start(Job::Refresh),
            Key::Ok if row == 0 => self.toggle_power(),
            Key::Ok | Key::Run => self.start(Job::Scan),
            Key::Power => self.toggle_power(),
            Key::Edit => self.export_report(),
            _ => return false,
        }
        true
    }
}

/// The worker: each job as it comes, then the adapter read again. Ends with the app.
fn work(jobs: &Receiver<Job>, radio: &Mutex<Radio>) {
    for job in jobs {
        let stop = || job.transmits() && passive::active();
        let done = job.run(&passive::active, &mut |command| run_command(command, &stop)) && !stop();
        let found = read_bt_snapshot();
        if let Ok(mut radio) = radio.lock() {
            radio.jobs.remove(0);
            radio.found = Some(found);
            if !done {
                radio.note = Some(passive::WHY.into());
            }
        }
        redraw();
    }
}

/// How long one command may take: pairing waits for the other side.
const PATIENCE: Duration = Duration::from_secs(40);

/// Run a command to its end, or until `stop` says so or its time is up. A scan ends
/// with the `bluetoothctl` that asked for it.
fn run_command(command: &[&str], stop: &dyn Fn() -> bool) {
    let started = Instant::now();
    let Ok(mut child) = Command::new(command[0])
        .args(&command[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    while matches!(child.try_wait(), Ok(None)) {
        if stop() || started.elapsed() > PATIENCE {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What `bluetoothctl` answers, with a limit: without its daemon it waits forever.
fn ask(args: &[&str]) -> String {
    Command::new("timeout")
        .args(["5", "bluetoothctl"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn read_bt_snapshot() -> Snapshot {
    let show = ask(&["show"]);
    if show.trim().is_empty() {
        return (false, Vec::new());
    }
    let powered = show.lines().any(|l| l.trim() == "Powered: yes");
    let mut devs = Vec::new();
    for line in ask(&["devices"]).lines() {
        let Some(rest) = line.trim().strip_prefix("Device ") else { continue };
        let Some((mac, name)) = rest.split_once(' ') else { continue };
        let mac = mac.trim().to_string();
        let info = ask(&["info", &mac]);
        let mut rssi = String::new();
        let mut paired = false;
        let mut connected = false;
        let mut uuids = 0usize;
        for il in info.lines().map(str::trim) {
            if il == "Paired: yes" {
                paired = true;
            } else if il == "Connected: yes" {
                connected = true;
            } else if il.starts_with("UUID:") {
                uuids += 1;
            } else if let Some(r) = il.strip_prefix("RSSI:") {
                let dbm = r.split('(').nth(1).and_then(|s| s.strip_suffix(')')).unwrap_or(r.trim());
                rssi = format!("{dbm}dBm").replace(" dBmdBm", "dBm");
            }
        }
        devs.push(BtDevice { mac, name: name.trim().to_string(), rssi, paired, connected, uuids });
    }
    (powered, devs)
}

fn export_bt_devices(
    devices: &[BtDevice],
    ts: u64,
) -> std::io::Result<(std::path::PathBuf, cz_hub::loot::StorageMode)> {
    let dir = cz_hub::loot::resolve("cz-bt")?;
    let filename = format!("bt_devices_{ts}.txt");
    let mut body = String::from("MAC\tNAME\tRSSI\tPAIRED\tCONNECTED\tUUIDS\n");
    for d in devices {
        body.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            d.mac, d.name, d.rssi, d.paired, d.connected, d.uuids
        ));
    }
    let path = cz_hub::loot::atomic_write_private(&dir.path, &filename, body.as_bytes())?;
    Ok((path, dir.mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: &str = "AA:BB:CC:DD:EE:01";

    fn app(passive: fn() -> bool, connected: bool) -> (BtArsenal, Receiver<Job>) {
        let (worker, jobs) = channel();
        let mut app = BtArsenal::with(worker, passive);
        app.powered = Some(false);
        app.devices = vec![BtDevice {
            mac: MAC.into(),
            name: "Keyboard".into(),
            rssi: String::new(),
            paired: false,
            connected,
            uuids: 0,
        }];
        (app, jobs)
    }

    #[test]
    fn passive_keeps_the_radio_off_the_air() {
        let mut ui = Ui::default();
        let (mut app, jobs) = app(|| true, false);
        assert_eq!(app.buttons(), ["Close", "Info", "[LOCKED]", "SaveLog", "[LOCKED]"]);
        for key in [Key::Run, Key::Power, Key::Ok] {
            assert!(app.key(key, &mut ui));
            assert_eq!(app.note, passive::WHY);
        }
        app.detail = Some(MAC.into());
        assert_eq!(app.buttons(), ["Back", "Refresh", "[LOCKED]", "Remove", "[LOCKED]"]);
        for key in [Key::Run, Key::Power, Key::Ok] {
            assert!(app.key(key, &mut ui));
        }
        assert!(jobs.try_recv().is_err(), "nothing that transmits was started");
        // Going quieter stays possible.
        app.devices[0].connected = true;
        assert_eq!(app.buttons()[4], "Disconn");
        assert!(app.key(Key::Run, &mut ui));
        assert_eq!(jobs.try_recv(), Ok(Job::Disconnect(MAC.into())));
        app.detail = None;
        app.powered = Some(true);
        assert!(app.key(Key::Power, &mut ui));
        assert_eq!(jobs.try_recv(), Ok(Job::PowerOff));
    }

    #[test]
    fn soft_keys_scan_and_connect_on_the_last_slot() {
        let mut ui = Ui::default();
        let (mut app, jobs) = app(|| false, false);
        assert_eq!(app.buttons(), ["Close", "Info", "PwrOn", "SaveLog", "Scan"]);
        app.key(Key::Run, &mut ui);
        app.key(Key::Run, &mut ui);
        assert_eq!(jobs.try_iter().collect::<Vec<_>>(), [Job::Scan], "one scan at a time");
        ui.select(1);
        app.key(Key::Ok, &mut ui);
        assert_eq!(app.buttons(), ["Back", "Refresh", "Pair", "Remove", "Connect"]);
        app.key(Key::Run, &mut ui);
        assert_eq!(jobs.try_recv(), Ok(Job::Connect(MAC.into())));
    }

    #[test]
    fn passive_turned_on_during_a_job_stops_it() {
        let ran = std::cell::RefCell::new(Vec::new());
        let mut run = |command: &[&str]| ran.borrow_mut().push(command.join(" "));
        assert!(!Job::Scan.run(&|| ran.borrow().len() >= 2, &mut run));
        assert_eq!(
            *ran.borrow(),
            ["rfkill unblock bluetooth", "sudo -n systemctl start bluetooth"]
        );
        assert!(Job::PowerOff.run(&|| true, &mut |_| {}));
        assert!(!Job::PowerOn.run(&|| true, &mut |_| panic!("ran under Passive")));
    }

    #[test]
    fn the_first_frame_waits_for_no_command() {
        let (worker, _jobs) = channel();
        let mut app = BtArsenal::with(worker, || false);
        app.start(Job::Refresh);
        assert_eq!(app.doing(), Some("READING.."));
        assert_eq!(app.buttons(), ["Close", "Info", "Wait..", "SaveLog", "Scan"]);
        assert!(app.key(Key::Power, &mut Ui::default()));
        assert_eq!(app.radio.lock().unwrap().jobs, [Job::Refresh], "power is not known yet");
    }

    #[test]
    fn export_routes_to_session_when_unlocked_and_tmpfs_when_locked() {
        use std::os::unix::fs::PermissionsExt;

        let _g = crate::TEST_ENV_LOCK.lock().unwrap();
        let base = std::env::temp_dir().join(format!("cz-bt-loot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cap = base.join("captures");
        let tmp = base.join("tmp-loot");
        let hub = base.join("hub.json");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(&hub, r#"{"active_session":"bt-ops"}"#).unwrap();

        std::env::set_var("CZ_CAPTURES_DIR", &cap);
        std::env::set_var("CZ_LOOT_TMPFS_DIR", &tmp);
        std::env::set_var("CZ_HUB_PATH", &hub);

        let (mut app, _jobs) = app(|| false, false);

        std::env::set_var("CZ_MOCK_VAULT", "open");
        app.export_report();
        assert!(app.note.starts_with("Saved bt_devices_"));
        assert!(!app.note.contains("[TMP]"));
        let sess_dir = cap.join("sessions/bt-ops/artifacts/cz-bt");
        let sess_files: Vec<_> = std::fs::read_dir(&sess_dir).unwrap().flatten().collect();
        assert_eq!(sess_files.len(), 1);
        assert_eq!(
            std::fs::metadata(sess_files[0].path()).unwrap().permissions().mode() & 0o777,
            0o600
        );

        std::env::set_var("CZ_MOCK_VAULT", "locked");
        app.export_report();
        assert!(app.note.ends_with("[TMP]"), "note={}", app.note);
        let ram_dir = tmp.join("cz-bt");
        let ram_files: Vec<_> = std::fs::read_dir(&ram_dir).unwrap().flatten().collect();
        assert_eq!(ram_files.len(), 1);
        assert_eq!(
            std::fs::metadata(ram_files[0].path()).unwrap().permissions().mode() & 0o777,
            0o600
        );

        std::env::remove_var("CZ_MOCK_VAULT");
        std::env::remove_var("CZ_CAPTURES_DIR");
        std::env::remove_var("CZ_LOOT_TMPFS_DIR");
        std::env::remove_var("CZ_HUB_PATH");
        let _ = std::fs::remove_dir_all(&base);
    }
}
