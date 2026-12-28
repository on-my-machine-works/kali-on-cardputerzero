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

#[derive(Copy, Clone, Debug, PartialEq)]
enum Adapter {
    On,
    Off,
    /// The Bluetooth service does not run.
    Stopped,
}

/// The adapter as last read, and the devices it knows.
type Snapshot = (Adapter, Vec<BtDevice>);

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

    /// Run its commands, and say why it did not work: Passive, asked before each one,
    /// or the first command that failed. When the last one works, the others do not matter.
    fn run(&self, passive: &dyn Fn() -> bool, run: &mut dyn FnMut(&[&str]) -> Done) -> Done {
        let (mut first, mut last) = (Ok(()), Ok(()));
        for command in self.commands() {
            if self.transmits() && passive() {
                return Err(passive::WHY.into());
            }
            last = run(&command);
            first = first.and(last.clone());
        }
        last.or(first)
    }
}

type Done = Result<(), String>;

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
    adapter: Option<Adapter>,
    devices: Vec<BtDevice>,
    /// The device whose page is open, by address: a scan can move it in the list.
    detail: Option<String>,
    /// The device to put the cursor on when the list is next used.
    cursor: Option<String>,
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
            adapter: None,
            devices: Vec::new(),
            detail: None,
            cursor: None,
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
        self.radio.lock().ok().and_then(|r| r.jobs.first().map(Job::label))
    }

    fn scanning(&self) -> bool {
        self.radio.lock().is_ok_and(|r| r.jobs.contains(&Job::Scan))
    }

    fn opened(&self) -> Option<&BtDevice> {
        let mac = self.detail.as_ref()?;
        self.devices.iter().find(|d| d.mac == *mac)
    }

    /// Put the cursor on the device it was on: devices move in the list.
    fn find_cursor(&mut self, ui: &mut Ui) {
        let Some(mac) = self.cursor.take() else { return };
        if let Some(at) = self.devices.iter().position(|d| d.mac == mac) {
            ui.select(at + 1);
        }
    }

    fn update(&mut self, (adapter, mut devices): Snapshot, ui: &mut Ui) {
        if self.detail.is_none() && self.cursor.is_none() && ui.selected() > 0 {
            self.cursor = self.devices.get(ui.selected() - 1).map(|d| d.mac.clone());
        }
        devices.sort_by_cached_key(|d| {
            (!d.connected, !d.paired, d.name.to_lowercase(), d.mac.clone())
        });
        self.adapter = Some(adapter);
        self.devices = devices;
        // Closed for good: it must not open by itself when the device comes back.
        if self.detail.is_some() && self.opened().is_none() {
            self.detail = None;
            if self.note.is_empty() {
                self.note = "The device is out of range".into();
            }
        } else if self.detail.is_none() {
            self.find_cursor(ui);
        }
    }

    fn toggle_power(&mut self) {
        match self.adapter {
            Some(Adapter::On) => self.start(Job::PowerOff),
            Some(_) => self.start(Job::PowerOn),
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
        let state = self.doing().unwrap_or(match self.adapter {
            Some(Adapter::On) if locked_vault => "ON TMP",
            Some(Adapter::On) => "ON",
            Some(_) if (self.passive)() => passive::LOCKED,
            Some(Adapter::Stopped) => "SERVICE OFF",
            Some(Adapter::Off) if locked_vault => "OFF TMP",
            Some(Adapter::Off) => "OFF",
            None => "READING..",
        });
        // Over the rows, so that a note is seen from every one of them.
        let head = match (self.note.as_str(), self.devices.len()) {
            ("", 1) => "1 device".into(),
            ("", n) => format!("{n} devices"),
            (note, _) => note.to_string(),
        };
        let mut items = vec![item("Adapter hci0").status(state)];
        if self.devices.is_empty() {
            items.push(item("No devices").off());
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
        Page::menu(items).id("bt-list").head(head)
    }

    fn buttons(&self) -> [&str; 5] {
        let locked = (self.passive)();
        let active = |label| if locked { passive::LOCKED } else { label };
        if let Some(d) = self.opened() {
            let link = if d.connected { "Disconn" } else { active("Connect") };
            return ["Back", "Refresh", active("Pair"), "Remove", link];
        }
        let power = match self.adapter {
            Some(Adapter::On) => "PwrOff",
            Some(_) => active("PwrOn"),
            None => "Wait..",
        };
        let scan = if self.scanning() { "Wait.." } else { active("Scan") };
        ["Close", "Info", power, "SaveLog", scan]
    }

    fn every(&self) -> Option<Duration> {
        Some(Duration::from_millis(800))
    }

    fn tick(&mut self, ui: &mut Ui) {
        let (note, found) = match self.radio.lock() {
            Ok(mut radio) => (radio.note.take(), radio.found.take()),
            Err(_) => return,
        };
        if let Some(note) = note {
            self.note = note;
        }
        match found {
            Some(found) => self.update(found, ui),
            None if self.detail.is_none() => self.find_cursor(ui),
            None => {}
        }
    }

    fn key(&mut self, key: Key, ui: &mut Ui) -> bool {
        if let Some((mac, connected)) = self.opened().map(|d| (d.mac.clone(), d.connected)) {
            return self.device_key(key, mac, connected);
        }
        self.find_cursor(ui);
        let row = ui.selected();
        match key {
            Key::View | Key::Ok if row > 0 && row <= self.devices.len() => {
                self.detail = Some(self.devices[row - 1].mac.clone());
                self.cursor = self.detail.clone();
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
        let done = job.run(&passive::active, &mut |command| run_command(command, &stop));
        let done = if stop() { Err(passive::WHY.into()) } else { done };
        let found = read_bt_snapshot();
        if let Ok(mut radio) = radio.lock() {
            radio.jobs.remove(0);
            radio.found = Some(found);
            if let Err(why) = done {
                radio.note = Some(why);
            }
        }
        redraw();
    }
}

/// How long one command may take: pairing waits for the other side.
const PATIENCE: Duration = Duration::from_secs(40);

/// What a line of `bluetoothctl` or `sudo` says went wrong, for a person to read.
fn failure(line: &str) -> Option<String> {
    const KNOWN: [(&str, &str); 12] = [
        // Paired already, which is what was asked for.
        ("AlreadyExists", ""),
        ("AuthenticationFailed", "Pairing refused by the device"),
        ("AuthenticationRejected", "Pairing refused by the device"),
        ("AuthenticationCanceled", "Pairing stopped by the device"),
        ("AuthenticationTimeout", "No answer to the pairing"),
        ("ConnectionAttemptFailed", "The device does not answer"),
        ("page-timeout", "The device does not answer"),
        ("not available", "The device is out of range"),
        ("profile-unavailable", "No service of it is usable here"),
        ("NotReady", "Bluetooth is off"),
        ("No default controller", "No Bluetooth adapter"),
        ("a password is required", "The service needs a password"),
    ];
    let at = |text: &str| line.find(text);
    let known = KNOWN.iter().find(|(text, _)| at(text).is_some());
    if at("Failed to ").is_none() && known.is_none_or(|(text, _)| text.starts_with("Auth")) {
        return None;
    }
    let words = match known {
        Some((_, words)) => words.to_string(),
        None => {
            let text = line[at("Failed to ")?..].trim();
            text.replace("org.bluez.Error.", "").chars().filter(|c| !c.is_control()).collect()
        }
    };
    (!words.is_empty()).then_some(words)
}

/// Run a command to its end, or until `stop` says so or its time is up. A scan ends
/// with the `bluetoothctl` that asked for it.
fn run_command(command: &[&str], stop: &dyn Fn() -> bool) -> Done {
    let started = Instant::now();
    let mut child = Command::new(command[0])
        .args(&command[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", command[0]))?;
    let (said, why) = channel();
    // Read as it comes: a full pipe would stop a long scan.
    let read = |from: Box<dyn std::io::Read + Send>| {
        let said = said.clone();
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            for line in BufReader::new(from).split(b'\n').map_while(Result::ok) {
                if let Some(why) = failure(&String::from_utf8_lossy(&line)) {
                    let _ = said.send(why);
                }
            }
        });
    };
    child.stdout.take().into_iter().for_each(|out| read(Box::new(out)));
    child.stderr.take().into_iter().for_each(|err| read(Box::new(err)));
    drop(said);
    let mut failed = None;
    while matches!(child.try_wait(), Ok(None)) {
        failed = failed.or(why.try_recv().ok().map(|why| (why, Instant::now())));
        // `bluetoothctl connect` can say that it failed, and then wait forever.
        let hangs = failed.as_ref().is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(1));
        let late = started.elapsed() > PATIENCE;
        if stop() || hangs || late {
            let _ = child.kill();
            let _ = child.wait();
            let words = failed.map(|(why, _)| why).filter(|_| hangs);
            return Err(words.unwrap_or_else(|| "The device does not answer".into()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    match failed.map(|(why, _)| why).or_else(|| why.recv_timeout(Duration::from_secs(1)).ok()) {
        Some(why) => Err(why),
        None => Ok(()),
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
    // Without its service, `bluetoothctl` uses up its whole time limit.
    let service = Command::new("systemctl").args(["is-active", "--quiet", "bluetooth"]).status();
    if service.is_ok_and(|status| !status.success()) {
        return (Adapter::Stopped, Vec::new());
    }
    let is_on = ask(&["show"]).lines().any(|l| l.trim() == "Powered: yes");
    let adapter = if is_on { Adapter::On } else { Adapter::Off };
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
    (adapter, devs)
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
        app.adapter = Some(Adapter::Off);
        app.devices = vec![device(MAC, "Keyboard", false, connected)];
        (app, jobs)
    }

    fn device(mac: &str, name: &str, paired: bool, connected: bool) -> BtDevice {
        let (mac, name) = (mac.into(), name.into());
        BtDevice { mac, name, rssi: String::new(), paired, connected, uuids: 0 }
    }

    fn found(app: &mut BtArsenal, ui: &mut Ui, devices: Vec<BtDevice>) {
        app.radio.lock().unwrap().found = Some((Adapter::On, devices));
        app.tick(ui);
    }

    #[test]
    fn the_cursor_stays_on_its_device_when_the_list_changes() {
        let mut ui = Ui::default();
        let (mut app, _jobs) = app(|| false, false);
        let (phone, watch) =
            (|| device("01", "phone", false, false), || device("02", "Watch", false, false));
        let macs = |app: &BtArsenal| app.devices.iter().map(|d| d.mac.clone()).collect::<Vec<_>>();
        found(&mut app, &mut ui, vec![watch(), phone()]);
        assert_eq!(macs(&app), ["01", "02"], "by name");
        assert_eq!(ui.selected(), 0, "the first row stays the first");

        ui.select(1);
        let paired = device("09", "Zed", true, false);
        let linked = device("08", "Zz", true, true);
        found(&mut app, &mut ui, vec![phone(), watch(), paired.clone(), linked.clone()]);
        assert_eq!(macs(&app), ["08", "09", "01", "02"], "connected, paired, then by name");
        assert_eq!(ui.selected(), 3, "still the phone");
        found(&mut app, &mut ui, vec![device("00", "phone", false, false), phone()]);
        assert_eq!(macs(&app), ["00", "01"], "one name twice: by address");
        assert_eq!(ui.selected(), 2);

        // It can also move while its page is open.
        let mut page = Ui::default();
        app.key(Key::Ok, &mut ui);
        assert_eq!(app.detail.as_deref(), Some("01"));
        found(&mut app, &mut page, vec![linked, paired, phone()]);
        app.key(Key::Escape, &mut page);
        app.key(Key::Down, &mut ui);
        assert_eq!(ui.selected(), 3);
    }

    #[test]
    fn a_device_that_comes_back_does_not_open_by_itself() {
        let mut ui = Ui::default();
        let (mut app, _jobs) = app(|| false, false);
        app.detail = Some(MAC.into());
        found(&mut app, &mut ui, Vec::new());
        assert!(app.detail.is_none());
        assert_eq!(app.note, "The device is out of range");
        found(&mut app, &mut ui, vec![device(MAC, "Keyboard", false, false)]);
        assert!(app.opened().is_none());
    }

    #[test]
    fn the_job_that_runs_is_shown_not_the_last_one_asked_for() {
        let mut ui = Ui::default();
        let (mut app, _jobs) = app(|| false, false);
        app.key(Key::Run, &mut ui);
        app.key(Key::Power, &mut ui);
        assert_eq!(app.doing(), Some("SCANNING.."));
        app.radio.lock().unwrap().jobs.remove(0);
        assert_eq!(app.doing(), Some("WAIT.."));
    }

    #[test]
    fn a_failure_says_why() {
        for (line, why) in [
            (
                "Failed to pair: org.bluez.Error.AuthenticationFailed",
                Some("Pairing refused by the device"),
            ),
            ("Failed to pair: org.bluez.Error.AlreadyExists", None),
            (
                "Failed to connect: org.bluez.Error.Failed br-connection-page-timeout",
                Some("The device does not answer"),
            ),
            ("Device AA:BB:CC:DD:EE:01 not available", Some("The device is out of range")),
            (
                "\u{1b}[0mFailed to set power: org.bluez.Error.Blocked",
                Some("Failed to set power: Blocked"),
            ),
            ("sudo: a password is required", Some("The service needs a password")),
            ("[CHG] Device AA:BB:CC:DD:EE:01 Connected: yes", None),
            ("Pairing successful", None),
        ] {
            assert_eq!(failure(line).as_deref(), why, "{line}");
        }
        let run = |results: [Done; 3]| {
            let mut results = results.into_iter();
            Job::Connect(MAC.into()).run(&|| false, &mut |_| results.next().unwrap())
        };
        let no = |why: &str| Err(why.to_string());
        assert_eq!(run([Ok(()), no("refused"), no("silent")]), no("refused"), "the cause");
        assert_eq!(run([no("a"), no("b"), Ok(())]), Ok(()), "it is connected");
        assert_eq!(run([Ok(()), Ok(()), no("silent")]), no("silent"));

        let sh = |script: &str| run_command(&["sh", "-c", script], &|| false);
        assert_eq!(sh("echo fine; echo Pairing successful"), Ok(()));
        let started = Instant::now();
        assert_eq!(
            sh("echo Device X not available; exec sleep 60"),
            no("The device is out of range")
        );
        assert!(started.elapsed() < Duration::from_secs(20), "it does not wait with the command");
        assert_eq!(sh("echo x: Failed to do it 1>&2; exit 1"), no("Failed to do it"));

        // The worker's note reaches both pages.
        let mut ui = Ui::default();
        let (mut app, _jobs) = app(|| false, false);
        app.radio.lock().unwrap().note = Some("refused".into());
        app.tick(&mut ui);
        assert_eq!(app.note, "refused");
    }

    #[test]
    fn a_stopped_service_is_said_and_can_be_started() {
        let mut ui = Ui::default();
        let (mut app, jobs) = app(|| false, false);
        app.radio.lock().unwrap().found = Some((Adapter::Stopped, Vec::new()));
        app.tick(&mut ui);
        assert_eq!(app.buttons()[2], "PwrOn");
        app.key(Key::Power, &mut ui);
        assert_eq!(jobs.try_recv(), Ok(Job::PowerOn));
        let start = ["sudo", "-n", "systemctl", "start", "bluetooth"];
        assert!(Job::PowerOn.commands().iter().any(|c| *c == start));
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
        app.adapter = Some(Adapter::On);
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
        let mut run = |command: &[&str]| {
            ran.borrow_mut().push(command.join(" "));
            Ok(())
        };
        let locked = Err(passive::WHY.to_string());
        assert_eq!(Job::Scan.run(&|| ran.borrow().len() >= 2, &mut run), locked);
        assert_eq!(
            *ran.borrow(),
            ["rfkill unblock bluetooth", "sudo -n systemctl start bluetooth"]
        );
        assert_eq!(Job::PowerOff.run(&|| true, &mut |_| Ok(())), Ok(()));
        assert_eq!(Job::PowerOn.run(&|| true, &mut |_| panic!("ran under Passive")), locked);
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
