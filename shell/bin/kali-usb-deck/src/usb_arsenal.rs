#![allow(unused_imports)]
use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::net_util::*;
use flipctl_app::{heading, item, pair, redraw, rule, text, App, Item, Key, Page, Row, Ui};

#[derive(Copy, Clone, PartialEq, Eq)]
enum Tab {
    Modes,
    Isos,
    Payloads,
    Log,
}

/// A payload can repeat a line 10,000 times: only the last lines stay.
const LOG_LINES: usize = 400;
const MAX_PIPE_LINE_BYTES: usize = 512;
const STOP_GRACE: Duration = Duration::from_millis(250);
const POST_EXIT_PIPE_DRAIN: Duration = Duration::from_millis(40);

fn signal_payload(child: &mut Child, sig: libc::c_int) -> bool {
    if !matches!(child.try_wait(), Ok(None)) {
        return false;
    }
    let pid = child.id() as libc::pid_t;
    if pid <= 0 {
        return false;
    }
    // SAFETY: `is_payload` children call `setpgid(0, 0)` in `pre_exec`, so `-pid` signals the
    // payload group; falling back to `pid` handles tests that spawn without a separate group.
    unsafe {
        if libc::kill(-pid, sig) == 0 {
            true
        } else {
            libc::kill(pid, sig) == 0
        }
    }
}

fn terminate_and_reap(child: &mut Child, grace: Duration) -> std::io::Result<ExitStatus> {
    let _ = signal_payload(child, libc::SIGTERM);
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = signal_payload(child, libc::SIGKILL);
                let _ = child.kill();
                return child.wait();
            }
            Err(e) => return Err(e),
        }
    }
}

fn drain_pipe_bounded(mut pipe: impl Read, tx: SyncSender<String>) {
    let mut buf = [0u8; 1024];
    let mut line = Vec::with_capacity(128);
    let mut overflowed = false;
    loop {
        let n = match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        for &b in &buf[..n] {
            if b == b'\n' {
                if !line.is_empty() {
                    if let Ok(s) = std::str::from_utf8(&line) {
                        if tx.send(s.trim_end_matches('\r').to_string()).is_err() {
                            return;
                        }
                    } else if tx
                        .send(String::from_utf8_lossy(&line).trim_end_matches('\r').into())
                        .is_err()
                    {
                        return;
                    }
                }
                line.clear();
                overflowed = false;
            } else if !overflowed {
                if line.len() < MAX_PIPE_LINE_BYTES {
                    line.push(b);
                } else {
                    overflowed = true;
                }
            }
        }
    }
    if !line.is_empty() {
        let _ = tx.send(String::from_utf8_lossy(&line).trim_end_matches('\r').into());
    }
}

#[derive(Default)]
struct JobState {
    running: bool,
    is_payload: bool,
    stop_requested: bool,
    stop_at: Option<Instant>,
    /// The payload that types, for [`JobState::stop`].
    payload: Option<Child>,
    stopped: bool,
    title: String,
    lines: Vec<String>,
}

impl JobState {
    fn push(&mut self, line: String) {
        if self.lines.len() >= LOG_LINES {
            self.lines.remove(0);
        }
        self.lines.push(line);
    }

    fn request_stop(&mut self) {
        if !self.running || !self.is_payload {
            return;
        }
        self.stop_requested = true;
        self.stopped = true;
        if self.stop_at.is_none() {
            self.stop_at = Some(Instant::now());
        }
        if let Some(child) = &mut self.payload {
            let _ = signal_payload(child, libc::SIGTERM);
        }
    }

    /// The last line: how the program ended.
    fn end(&mut self, status: std::io::Result<ExitStatus>) {
        self.push(match status {
            _ if self.stop_requested => "[STOP] Payload stopped".into(),
            Ok(s) if s.success() => "[OK] Completed.".into(),
            // `cz-badusb` lets go of the keys and gives 128 and the signal.
            Ok(s) if self.stopped && (s.code() == Some(143) || s.signal() == Some(15)) => {
                "[STOP] Payload stopped".into()
            }
            Ok(s) => format!("[ERR] Exited with {s}"),
            Err(e) => format!("[ERR] {e}"),
        });
        self.running = false;
        self.is_payload = false;
        self.stop_requested = false;
        self.stop_at = None;
        self.payload = None;
    }
}

pub struct UsbArsenal {
    tab: Tab,
    prev_tab: Tab,
    isos: Vec<(PathBuf, Option<ImageIssue>)>,
    payloads: Vec<PathBuf>,
    job: Arc<Mutex<JobState>>,
}

#[derive(Copy, Clone)]
enum ModeAction {
    Gadget(&'static [&'static str]),
    BorrowHostProxy,
}

const MODES: &[(&str, &str, ModeAction)] = &[
    ("Combo (Net+HID)", "10.55.0.1 + hidg0", ModeAction::Gadget(&["combo"])),
    ("Borrow Host Proxy", "10.55.0.2", ModeAction::BorrowHostProxy),
    ("MTP + Serial", "~/Public + ttyGS0", ModeAction::Gadget(&["mtp"])),
    ("USB Net Only", "10.55.0.1/24", ModeAction::Gadget(&["net"])),
    ("Router LAN", "usb0 -> br-lan", ModeAction::Gadget(&["router-lan"])),
    ("Make 64M Loot", "FAT32 .img", ModeAction::Gadget(&["create-loot", "64"])),
    ("Disable (Host)", "OTG off", ModeAction::Gadget(&["off"])),
];

/// Payloads that come with the system. A file of the same name in `~/payloads` wins.
pub(crate) const SYSTEM_PAYLOADS: [&str; 2] =
    ["/usr/share/czctl/payloads", "/usr/share/flipctl/payloads"];

impl UsbArsenal {
    pub fn new() -> Self {
        let mut app = Self {
            tab: Tab::Modes,
            prev_tab: Tab::Modes,
            isos: Vec::new(),
            payloads: Vec::new(),
            job: Arc::new(Mutex::new(JobState::default())),
        };
        app.rescan();
        app
    }

    fn rescan(&mut self) {
        let home = flipctl_app::xdg::user_home();
        let home_isos = home.join("isos").to_string_lossy().into_owned();
        let home_payloads = home.join("payloads").to_string_lossy().into_owned();
        // Scan ~/isos, flagging symlinks, foreign files, or names the helper/sudoers refuse.
        let euid = unsafe { libc_euid() };
        self.isos = scan_isos(Path::new(&home_isos), euid);
        self.payloads =
            scan_files(&[&home_payloads, SYSTEM_PAYLOADS[0], SYSTEM_PAYLOADS[1]], &["duck", "txt"]);
    }

    /// The mode of the port, as the helper calls it, or `off`.
    pub(crate) fn active_mode() -> &'static str {
        let gadget = Path::new("/sys/kernel/config/usb_gadget/kali_cz");
        let read = |name: &str| std::fs::read_to_string(gadget.join(name)).unwrap_or_default();
        if read("UDC").trim().is_empty() {
            return "off";
        }
        mode_of(flipctl_app::usb_gadget_mode(), &read("strings/0x409/product"))
    }

    fn current_lun_file() -> String {
        if Self::active_mode() == "off" {
            return String::new();
        }
        std::fs::read_to_string(
            "/sys/kernel/config/usb_gadget/kali_cz/functions/mass_storage.0/lun.0/file",
        )
        .unwrap_or_default()
        .trim()
        .to_string()
    }

    fn spawn_job(&mut self, title: impl Into<String>, prog: &str, args: Vec<String>) {
        let is_payload = prog.ends_with("/cz-badusb");
        self.show_log();
        {
            let Ok(mut st) = self.job.lock() else { return };
            // One at a time: the log shows the one that is running.
            if st.running {
                return;
            }
            st.running = true;
            st.is_payload = is_payload;
            st.stop_requested = false;
            st.stop_at = None;
            st.stopped = false;
            st.payload = None;
            st.title = title.into();
            st.lines = vec![format!("$ {} {}", prog, args.join(" "))];
        }

        let job = self.job.clone();
        let prog = prog.to_string();
        std::thread::spawn(move || {
            run_spawned_job(job, prog, args, is_payload);
            redraw();
        });
    }

    fn activate_selected(&mut self, sel: usize) {
        let gadget_bin = flipctl_app::xdg::cz_bin_str("cz-usb-gadget");
        let badusb_bin = flipctl_app::xdg::cz_bin_str("cz-badusb");
        match self.tab {
            Tab::Modes => {
                if let Some((label, _, action)) = MODES.get(sel) {
                    match action {
                        ModeAction::Gadget(args) => {
                            let vec_args = args.iter().map(|s| (*s).to_string()).collect();
                            self.spawn_job(*label, &gadget_bin, vec_args);
                        }
                        ModeAction::BorrowHostProxy => {
                            let tun_bin = flipctl_app::xdg::cz_bin_str("cz-tunnel");
                            let (title, vec_args) = toggle_sidekick_args(&read_tunnel_snap());
                            self.spawn_job(title, &tun_bin, vec_args);
                        }
                    }
                }
            }
            Tab::Isos => {
                if let Some((path, issue)) = self.isos.get(sel).cloned() {
                    let name = file_label(&path);
                    if let Some(why) = issue {
                        self.show_note(format!("Cannot mount {name}"), vec![why.hint(&name)]);
                    } else {
                        let mounted = Self::current_lun_file();
                        let (title, vec_args) = iso_command_for(&path, &mounted);
                        self.spawn_job(title, &gadget_bin, vec_args);
                    }
                } else {
                    self.spawn_job(
                        "Create 64MB Loot IMG",
                        &gadget_bin,
                        vec!["create-loot".into(), "64".into()],
                    );
                }
            }
            Tab::Payloads => {
                if let Some(path) = self.payloads.get(sel).cloned() {
                    let name = file_label(&path);
                    self.spawn_job(
                        format!("BadUSB: {name}"),
                        &badusb_bin,
                        vec![path.to_string_lossy().into_owned()],
                    );
                }
            }
            Tab::Log => self.leave_log(),
        }
    }

    fn leave_log(&mut self) {
        self.rescan();
        self.tab = self.prev_tab;
    }

    /// Whether a job runs, and whether it is a payload, which can be stopped.
    fn running(&self) -> (bool, bool) {
        self.job.lock().map_or((false, false), |st| (st.running, st.running && st.is_payload))
    }

    fn stop(&mut self) {
        if let Ok(mut st) = self.job.lock() {
            st.request_stop();
        }
    }

    fn stop_and_wait(&mut self, limit: Duration) {
        self.stop();
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            let still_running = self.job.lock().is_ok_and(|st| st.running);
            if !still_running {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let orphan = self.job.lock().ok().and_then(|mut st| st.payload.take());
        if let Some(mut child) = orphan {
            let status = terminate_and_reap(&mut child, Duration::from_millis(50));
            if let Ok(mut st) = self.job.lock() {
                st.end(status);
            }
        }
    }

    /// The log page, over the tab to go back to.
    fn show_log(&mut self) {
        if self.tab != Tab::Log {
            self.prev_tab = self.tab;
            self.tab = Tab::Log;
        }
    }

    fn show_note(&mut self, title: String, lines: Vec<String>) {
        self.show_log();
        let Ok(mut st) = self.job.lock() else { return };
        if st.running {
            return;
        }
        st.title = title;
        st.lines = lines;
    }
}

impl App for UsbArsenal {
    fn page(&self) -> Page {
        match self.tab {
            Tab::Modes => {
                let sidekick = read_tunnel_snap().sidekick_status();
                Page::menu(mode_items(Self::active_mode(), &sidekick)).id("modes")
            }
            Tab::Isos => {
                let mounted = Self::current_lun_file();
                let mut items: Vec<Item> = self
                    .isos
                    .iter()
                    .map(|(p, issue)| {
                        let name = file_label(p);
                        if let Some(why) = issue {
                            item(name).status(why.badge()).off()
                        } else {
                            let active = is_mounted_path(p, &mounted);
                            let st = if active {
                                "MOUNTED".into()
                            } else {
                                human_bytes(p.metadata().map(|m| m.len()).unwrap_or(0))
                            };
                            item(name).status(st)
                        }
                    })
                    .collect();
                items.push(item("+ Create Loot 64MB").status("FAT32"));
                Page::menu(items).id("isos")
            }
            Tab::Payloads => {
                let items: Vec<Item> = if self.payloads.is_empty() {
                    vec![item("No .duck in ~/payloads").off()]
                } else {
                    self.payloads
                        .iter()
                        .map(|p| {
                            let name = file_label(p);
                            let lines = std::fs::read_to_string(p)
                                .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
                                .unwrap_or(0);
                            item(name).status(format!("{lines}L"))
                        })
                        .collect()
                };
                Page::menu(items).id("payloads")
            }
            Tab::Log => {
                let (title, lines) = self
                    .job
                    .lock()
                    .map(|s| (s.title.clone(), s.lines.clone()))
                    .unwrap_or_else(|_| ("Output".into(), Vec::new()));
                Page::log(title, lines).id("log").follow()
            }
        }
    }

    fn buttons(&self) -> [&str; 5] {
        self.buttons_for(&Ui::default())
    }

    fn buttons_for(&self, ui: &Ui) -> [&str; 5] {
        let (running, is_payload) = self.running();
        // The key of the tab that is open would do nothing: it goes to the job that runs.
        let here = |name: &'static str| if running { "Log" } else { name };
        let act = |name: &'static str| match (running, is_payload) {
            (_, true) => "Stop",
            (true, _) => "",
            _ => name,
        };
        match self.tab {
            Tab::Modes => ["Close", here("[Modes]"), "ISOs", "BadUSB", act("Apply")],
            Tab::Isos => {
                let mounted = if running { String::new() } else { Self::current_lun_file() };
                let primary = iso_row_action(&self.isos, ui.selected(), &mounted);
                ["Close", "Modes", here("[ISOs]"), "BadUSB", act(primary)]
            }
            Tab::Payloads => {
                let fire = if self.payloads.is_empty() { "" } else { "Fire" };
                ["Close", "Modes", "ISOs", here("[BadUSB]"), act(fire)]
            }
            Tab::Log => ["Back", "Modes", "ISOs", "BadUSB", act("Done")],
        }
    }

    fn key(&mut self, key: Key, ui: &mut Ui) -> bool {
        let (running, is_payload) = self.running();
        let own_key = match self.tab {
            Tab::Modes => Some(Key::View),
            Tab::Isos => Some(Key::Power),
            Tab::Payloads => Some(Key::Edit),
            Tab::Log => None,
        };
        match key {
            Key::Escape | Key::Back if self.tab == Tab::Log => {
                self.leave_log();
                true
            }
            Key::Run if is_payload => {
                self.stop();
                true
            }
            Key::Run | Key::Ok if running && self.tab == Tab::Log => true,
            _ if running && (own_key == Some(key) || key == Key::Ok) => {
                self.show_log();
                true
            }
            Key::Run if running => true,
            Key::View => {
                self.rescan();
                self.tab = Tab::Modes;
                true
            }
            Key::Power => {
                self.rescan();
                self.tab = Tab::Isos;
                true
            }
            Key::Edit => {
                self.rescan();
                self.tab = Tab::Payloads;
                true
            }
            Key::Ok | Key::Run => {
                self.activate_selected(ui.selected());
                true
            }
            Key::Left | Key::Right if self.tab != Tab::Log => {
                let order = [Tab::Modes, Tab::Isos, Tab::Payloads];
                let pos = order.iter().position(|t| *t == self.tab).unwrap_or(0);
                let next = if key == Key::Right {
                    (pos + 1) % order.len()
                } else {
                    (pos + order.len() - 1) % order.len()
                };
                self.rescan();
                self.tab = order[next];
                true
            }
            _ => false,
        }
    }

    fn close(&mut self) {
        self.stop_and_wait(STOP_GRACE + Duration::from_millis(150));
    }
}

fn run_spawned_job(job: Arc<Mutex<JobState>>, prog: String, args: Vec<String>, is_payload: bool) {
    if is_payload {
        if let Ok(mut st) = job.lock() {
            if st.stop_requested {
                st.push("[STOP] Payload stopped".into());
                st.running = false;
                st.is_payload = false;
                st.stop_requested = false;
                st.stop_at = None;
                return;
            }
        }
    }

    let mut cmd = if unsafe { libc_euid() } == 0 || is_payload {
        let mut c = Command::new(&prog);
        c.args(&args);
        c
    } else {
        let mut c = Command::new("sudo");
        c.arg("-n").arg(&prog).args(&args);
        c
    };
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if is_payload {
        // SAFETY: async-signal-safe syscalls between fork and exec.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
                let _ = libc::setpgid(0, 0);
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            if let Ok(mut st) = job.lock() {
                st.lines.push(format!("[ERR] Failed to launch {prog}: {e}"));
                st.running = false;
                st.is_payload = false;
                st.stop_requested = false;
                st.stop_at = None;
            }
            return;
        }
    };

    let out = child.stdout.take();
    let err = child.stderr.take();

    if is_payload {
        let cancelled_early = job.lock().is_ok_and(|st| st.stop_requested);
        if cancelled_early {
            let status = terminate_and_reap(&mut child, STOP_GRACE);
            if let Ok(mut st) = job.lock() {
                st.end(status);
            }
            return;
        }
    }

    let (tx, rx) = sync_channel::<String>(64);
    if let Some(out) = out {
        let tx = tx.clone();
        std::thread::spawn(move || drain_pipe_bounded(out, tx));
    }
    if let Some(err) = err {
        let tx = tx.clone();
        std::thread::spawn(move || drain_pipe_bounded(err, tx));
    }
    drop(tx);

    let mut local_child = if is_payload {
        if let Ok(mut st) = job.lock() {
            st.payload = Some(child);
        } else {
            let _ = terminate_and_reap(&mut child, STOP_GRACE);
            return;
        }
        None
    } else {
        Some(child)
    };

    let mut exit_status: Option<std::io::Result<ExitStatus>> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(30)) {
            Ok(line) => {
                if !line.trim().is_empty() {
                    if let Ok(mut st) = job.lock() {
                        st.push(line);
                    }
                    redraw();
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }

        if let Some(c) = local_child.as_mut() {
            match c.try_wait() {
                Ok(Some(s)) => {
                    exit_status = Some(Ok(s));
                    break;
                }
                Err(e) => {
                    exit_status = Some(Err(e));
                    break;
                }
                Ok(None) => {}
            }
        } else if let Ok(mut st) = job.lock() {
            let escalate = st.stop_at.is_some_and(|at| at.elapsed() >= STOP_GRACE);
            if let Some(c) = st.payload.as_mut() {
                if escalate {
                    let _ = signal_payload(c, libc::SIGKILL);
                    let _ = c.kill();
                }
                match c.try_wait() {
                    Ok(Some(s)) => {
                        exit_status = Some(Ok(s));
                        st.payload = None;
                        break;
                    }
                    Err(e) => {
                        exit_status = Some(Err(e));
                        st.payload = None;
                        break;
                    }
                    Ok(None) => {}
                }
            } else {
                break;
            }
        }
    }

    // Avoid blocking on descendants that inherited stdout/stderr descriptors.
    let drain_until = Instant::now() + POST_EXIT_PIPE_DRAIN;
    while let Some(rem) = drain_until.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(rem.min(Duration::from_millis(10))) {
            Ok(line) => {
                if !line.trim().is_empty() {
                    if let Ok(mut st) = job.lock() {
                        st.push(line);
                    }
                }
            }
            Err(_) => break,
        }
    }

    let final_status = exit_status.or_else(|| {
        let taken = job.lock().ok().and_then(|mut st| st.payload.take());
        taken.or(local_child).map(|mut c| {
            let stopped = job.lock().is_ok_and(|st| st.stop_requested);
            if stopped {
                terminate_and_reap(&mut c, STOP_GRACE)
            } else {
                c.wait()
            }
        })
    });
    if let (Ok(mut st), Some(status)) = (job.lock(), final_status) {
        st.end(status);
    }
}

fn is_mounted_path(path: &Path, mounted: &str) -> bool {
    !mounted.is_empty() && Path::new(mounted) == path
}

fn iso_row_action(
    isos: &[(PathBuf, Option<ImageIssue>)],
    sel: usize,
    mounted: &str,
) -> &'static str {
    match isos.get(sel) {
        Some((path, None)) if is_mounted_path(path, mounted) => "Unmount",
        Some(_) => "Mount",
        None => "Create",
    }
}

fn iso_command_for(path: &Path, mounted: &str) -> (String, Vec<String>) {
    let name = file_label(path);
    if is_mounted_path(path, mounted) {
        (format!("Unmount {name}"), vec!["off".into()])
    } else {
        let is_loot = name.to_ascii_lowercase().contains("loot");
        let subcmd = if is_loot { "loot" } else { "iso" };
        (format!("Mount {name}"), vec![subcmd.into(), path.to_string_lossy().into_owned()])
    }
}

/// `net` and `router-lan` have the same functions, and only another name for the computer.
fn mode_of(mode: &'static str, product: &str) -> &'static str {
    if mode == "net" && product.contains("Router LAN") {
        "router-lan"
    } else {
        mode
    }
}

fn mode_items(active: &str, sidekick: &str) -> Vec<Item> {
    let status = |desc: &str, action: &ModeAction| match action {
        ModeAction::BorrowHostProxy => sidekick.to_string(),
        ModeAction::Gadget(args) if args[0] == active => "ACTIVE".into(),
        // These modes have no row of their own, and this one ends them.
        ModeAction::Gadget(["off"]) if ["iso", "loot", "hid"].contains(&active) => {
            format!("ends {}", active.to_uppercase())
        }
        ModeAction::Gadget(_) => desc.into(),
    };
    MODES.iter().map(|(label, desc, action)| item(*label).status(status(desc, action))).collect()
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImageIssue {
    DirSymlink,
    Symlink,
    NotRegular,
    WrongOwner,
    DisallowedName,
}

impl ImageIssue {
    pub(crate) fn badge(self) -> &'static str {
        match self {
            Self::DirSymlink => "~/isos link",
            Self::Symlink => "symlink",
            Self::NotRegular => "not a file",
            Self::WrongOwner => "not owned",
            Self::DisallowedName => "rename",
        }
    }

    /// What to do about it, in one line of the log page.
    pub(crate) fn hint(self, name: &str) -> String {
        match self {
            Self::DirSymlink => "Make ~/isos a real folder, not a link".into(),
            Self::Symlink => "Copy the image itself into ~/isos".into(),
            Self::NotRegular => "Not a disk image: replace the file".into(),
            Self::WrongOwner => format!("sudo chown $USER ~/isos/{name}"),
            Self::DisallowedName if name.len() > MAX_NAME => {
                format!("Shorten the name to {MAX_NAME} characters")
            }
            Self::DisallowedName if name.starts_with(['.', '+', '-']) => {
                "Start the name with a letter or digit".into()
            }
            Self::DisallowedName => "Rename with letters, digits and . _ + - only".into(),
        }
    }
}

pub(crate) fn scan_isos(dir: &Path, euid: u32) -> Vec<(PathBuf, Option<ImageIssue>)> {
    let Ok(dir_meta) = std::fs::symlink_metadata(dir) else { return Vec::new() };
    let dir_link = dir_meta.file_type().is_symlink();
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        let ok_ext = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ["iso", "img"].iter().any(|want| e.eq_ignore_ascii_case(want)));
        if !ok_ext {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.is_dir() {
            continue;
        }
        let issue = image_issue(&path, &meta, dir_link, euid);
        out.push((path, issue));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Why the gadget helper or sudoers allowlist will refuse `path`, or `None` when it
/// can be attached for `euid`.
fn image_issue(
    path: &Path,
    meta: &std::fs::Metadata,
    dir_link: bool,
    euid: u32,
) -> Option<ImageIssue> {
    use std::os::unix::fs::MetadataExt;
    if euid == 0 {
        if !path.is_file() {
            return Some(if meta.file_type().is_symlink() {
                ImageIssue::Symlink
            } else {
                ImageIssue::NotRegular
            });
        }
        return None;
    }
    if dir_link {
        return Some(ImageIssue::DirSymlink);
    }
    if meta.file_type().is_symlink() {
        return Some(ImageIssue::Symlink);
    }
    if !meta.is_file() {
        return Some(ImageIssue::NotRegular);
    }
    if meta.uid() != euid {
        return Some(ImageIssue::WrongOwner);
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if !allowed_name(name) {
        return Some(ImageIssue::DisallowedName);
    }
    None
}

/// The longest image name the sudoers allowlist takes.
const MAX_NAME: usize = 128;

/// The image name rule of the sudoers allowlist: `[A-Za-z0-9_][A-Za-z0-9_.+-]{0,127}`.
fn allowed_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        && name.len() <= MAX_NAME
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything `cz-badusb --menu` does has a row on a tab here.
    #[test]
    fn the_text_menu_has_nothing_this_app_lacks() {
        let gadget: Vec<&[&str]> = MODES
            .iter()
            .filter_map(|(_, _, action)| match action {
                ModeAction::Gadget(args) => Some(*args),
                ModeAction::BorrowHostProxy => None,
            })
            .collect();
        for args in [&["create-loot", "64"][..], &["mtp"], &["combo"], &["off"]] {
            assert!(gadget.contains(&args), "{args:?}");
        }
        // Payloads and images have a tab each, a soft key away from any other.
        for tab in [Tab::Modes, Tab::Isos, Tab::Payloads, Tab::Log] {
            let app = UsbArsenal {
                tab,
                prev_tab: Tab::Modes,
                isos: Vec::new(),
                payloads: Vec::new(),
                job: Arc::default(),
            };
            let keys = app.buttons();
            assert!(["Close", "Back"].contains(&keys[0]));
            assert!(keys[1].contains("Modes") && keys[2].contains("ISOs"));
            assert!(keys[3].contains("BadUSB"));
        }
    }

    #[test]
    fn only_the_mode_in_use_is_marked() {
        let marked = |active: &str| {
            let items = mode_items(active, "10.55.0.2");
            let is_marked = |i: &&Item| i.status == "ACTIVE" || i.status.starts_with("ends");
            let found = items.iter().filter(is_marked);
            found.map(|i| (i.label.clone(), i.status.clone())).collect::<Vec<_>>()
        };
        for (active, label, status) in [
            ("combo", "Combo (Net+HID)", "ACTIVE"),
            ("mtp", "MTP + Serial", "ACTIVE"),
            ("net", "USB Net Only", "ACTIVE"),
            ("router-lan", "Router LAN", "ACTIVE"),
            ("off", "Disable (Host)", "ACTIVE"),
            ("iso", "Disable (Host)", "ends ISO"),
            ("loot", "Disable (Host)", "ends LOOT"),
        ] {
            assert_eq!(marked(active), [(label.to_string(), status.to_string())], "{active}");
        }
        assert_eq!(mode_of("net", "CardputerZero Kali Router LAN\n"), "router-lan");
        assert_eq!(mode_of("net", "CardputerZero Kali Net\n"), "net");
        assert_eq!(mode_of("combo", "Router LAN"), "combo");
    }

    fn empty() -> UsbArsenal {
        UsbArsenal {
            tab: Tab::Payloads,
            prev_tab: Tab::Modes,
            isos: Vec::new(),
            payloads: Vec::new(),
            job: Arc::default(),
        }
    }

    /// An app whose payload has begun to type, and would not end by itself.
    fn typing(name: &str) -> (UsbArsenal, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("cz-badusb-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("cz-badusb");
        std::fs::write(&tool, "#!/bin/sh\necho typing\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut app = empty();
        app.payloads = vec!["a.duck".into()];
        app.spawn_job("BadUSB: a.duck", &tool.to_string_lossy(), Vec::new());
        wait_for(&app, |st| st.payload.is_some() && st.lines.len() == 2);
        (app, dir)
    }

    fn wait_for(app: &UsbArsenal, done: impl Fn(&JobState) -> bool) {
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while !done(&app.job.lock().unwrap()) {
            assert!(std::time::Instant::now() < end, "{:?}", app.job.lock().unwrap().lines);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn stop_and_close_end_a_payload_that_types() {
        let mut ui = Ui::default();
        let (mut app, dir) = typing("stop");
        assert!(app.tab == Tab::Log);
        assert_eq!(app.buttons(), ["Back", "Modes", "ISOs", "BadUSB", "Stop"]);
        // Every tab has a way back to the log, and Stop.
        for (key, own) in [(Key::View, 1), (Key::Power, 2), (Key::Edit, 3)] {
            app.key(key, &mut ui);
            assert!(app.tab != Tab::Log);
            assert_eq!((app.buttons()[own], app.buttons()[4]), ("Log", "Stop"));
            app.key(key, &mut ui);
            assert!(app.tab == Tab::Log);
        }
        app.key(Key::Ok, &mut ui);
        assert!(app.running().0, "only Stop stops it");
        app.key(Key::Run, &mut ui);
        wait_for(&app, |st| !st.running);
        assert_eq!(app.job.lock().unwrap().lines.last().unwrap(), "[STOP] Payload stopped");
        assert_eq!(app.buttons()[4], "Done");
        std::fs::remove_dir_all(dir).unwrap();

        let (mut app, dir) = typing("close");
        app.close();
        wait_for(&app, |st| !st.running);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_a_stop_by_the_user_is_no_error() {
        let (exit_143, sigterm, exit_1) = (143 << 8, 15, 1 << 8);
        for (stopped, status, line) in [
            (true, exit_143, "[STOP] Payload stopped"),
            (true, sigterm, "[STOP] Payload stopped"),
            (true, 0, "[OK] Completed."),
            (true, exit_1, "[ERR] Exited with exit status: 1"),
            (false, exit_143, "[ERR] Exited with exit status: 143"),
            (false, sigterm, "[ERR] Exited with signal: 15 (SIGTERM)"),
        ] {
            let mut st = JobState { running: true, stopped, ..Default::default() };
            st.end(Ok(ExitStatus::from_raw(status)));
            assert_eq!((st.lines.last().unwrap().as_str(), st.running), (line, false));
        }
    }

    #[test]
    fn a_stop_does_not_count_for_the_next_payload() {
        let mut ui = Ui::default();
        let (mut app, dir) = typing("again");
        app.key(Key::Run, &mut ui);
        wait_for(&app, |st| !st.running);
        let tool = dir.join("cz-badusb");
        std::fs::write(&tool, "#!/bin/sh\nexit 143\n").unwrap();
        app.spawn_job("BadUSB: a.duck", &tool.to_string_lossy(), Vec::new());
        wait_for(&app, |st| !st.running);
        let last = app.job.lock().unwrap().lines.last().unwrap().clone();
        assert_eq!(last, "[ERR] Exited with exit status: 143");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fire_needs_a_payload_and_a_long_log_keeps_its_end() {
        let mut app = empty();
        assert_eq!(app.buttons(), ["Close", "Modes", "ISOs", "[BadUSB]", ""]);
        app.payloads = vec!["a.duck".into()];
        assert_eq!(app.buttons()[4], "Fire");
        let mut st = JobState::default();
        (0..LOG_LINES + 5).for_each(|i| st.push(i.to_string()));
        assert_eq!((st.lines.len(), st.lines[0].as_str()), (LOG_LINES, "5"));
    }

    #[test]
    fn each_refused_image_gets_one_short_hint() {
        let long = format!("{}.iso", "a".repeat(140));
        for (issue, name) in [
            (ImageIssue::DirSymlink, "a.iso"),
            (ImageIssue::Symlink, "a.iso"),
            (ImageIssue::NotRegular, "a.iso"),
            (ImageIssue::WrongOwner, "a.iso"),
            (ImageIssue::DisallowedName, "my disk.iso"),
            (ImageIssue::DisallowedName, ".hidden.iso"),
            (ImageIssue::DisallowedName, long.as_str()),
        ] {
            let hint = issue.hint(name);
            assert!(hint.len() <= 46 && !hint.contains('\n'), "{hint}");
        }
    }

    #[test]
    fn names_follow_the_allowlist() {
        for ok in ["kali-2026.1.iso", "boot+1.img", "loot_1.img", "_x.iso"] {
            assert!(allowed_name(ok), "{ok}");
        }
        let long = format!("{}.iso", "a".repeat(125));
        for bad in ["-x.iso", ".hidden.iso", "my disk.iso", "a(1).iso", "", long.as_str()] {
            assert!(!allowed_name(bad), "{bad}");
        }
    }

    #[test]
    fn invalid_entries_stay_visible_with_their_specific_reason() {
        let dir = std::env::temp_dir().join(format!("usb-arsenal-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let valid = dir.join("disk.img");
        std::fs::write(&valid, b"x").unwrap();
        let bad_name = dir.join("my disk.iso");
        std::fs::write(&bad_name, b"x").unwrap();
        let link = dir.join("link.img");
        std::os::unix::fs::symlink(&valid, &link).unwrap();

        let uid = if unsafe { libc_euid() } == 0 { 1000 } else { unsafe { libc_euid() } };
        let found = scan_isos(&dir, uid);
        let issue_for = |name: &str| {
            found
                .iter()
                .find(|(p, _)| p.file_name().and_then(|s| s.to_str()) == Some(name))
                .map(|(_, i)| *i)
        };
        if unsafe { libc_euid() } != 0 {
            assert_eq!(issue_for("disk.img"), Some(None));
        } else {
            assert_eq!(issue_for("disk.img"), Some(Some(ImageIssue::WrongOwner)));
        }
        assert_eq!(issue_for("link.img"), Some(Some(ImageIssue::Symlink)));
        if unsafe { libc_euid() } != 0 {
            assert_eq!(issue_for("my disk.iso"), Some(Some(ImageIssue::DisallowedName)));
        }

        let valid_meta = std::fs::symlink_metadata(&valid).unwrap();
        assert_eq!(
            image_issue(&valid, &valid_meta, false, uid.wrapping_add(1)),
            Some(ImageIssue::WrongOwner)
        );

        let dir_link = dir.with_extension("link");
        let _ = std::fs::remove_file(&dir_link);
        std::os::unix::fs::symlink(&dir, &dir_link).unwrap();
        let via_link = scan_isos(&dir_link, 1000);
        assert!(via_link.iter().all(|(_, i)| *i == Some(ImageIssue::DirSymlink)));

        std::fs::remove_file(&dir_link).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn early_stop_before_publish_and_sigterm_ignoring_payload_escalate_cleanly() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("usb-arsenal-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("typed");
        let fake_badusb = dir.join("cz-badusb");

        std::fs::write(&fake_badusb, format!("#!/bin/sh\necho ran > '{}'\n", marker.display()))
            .unwrap();
        std::fs::set_permissions(&fake_badusb, std::fs::Permissions::from_mode(0o755)).unwrap();

        let job = Arc::new(Mutex::new(JobState {
            running: true,
            is_payload: true,
            ..Default::default()
        }));
        job.lock().unwrap().request_stop();
        run_spawned_job(job.clone(), fake_badusb.display().to_string(), Vec::new(), true);
        assert!(!marker.exists(), "cancelled payload must not execute");
        let st = job.lock().unwrap();
        assert!(!st.running);
        assert_eq!(st.lines.last().map(String::as_str), Some("[STOP] Payload stopped"));
        drop(st);

        std::fs::write(
            &fake_badusb,
            "#!/bin/sh\ntrap '' TERM\n(sleep 30) &\necho ready\nsleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_badusb, std::fs::Permissions::from_mode(0o755)).unwrap();

        let job2 = Arc::new(Mutex::new(JobState {
            running: true,
            is_payload: true,
            ..Default::default()
        }));
        let worker_job = job2.clone();
        let bin = fake_badusb.display().to_string();
        let handle = std::thread::spawn(move || {
            run_spawned_job(worker_job, bin, Vec::new(), true);
        });
        let wait_ready = Instant::now();
        while wait_ready.elapsed() < Duration::from_secs(2) {
            if job2.lock().unwrap().lines.iter().any(|l| l.trim() == "ready") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let stop_started = Instant::now();
        job2.lock().unwrap().request_stop();
        handle.join().unwrap();
        assert!(
            stop_started.elapsed() < Duration::from_secs(2),
            "SIGKILL escalation or pipe drain hung: {:?}",
            stop_started.elapsed()
        );
        let st2 = job2.lock().unwrap();
        assert!(!st2.running && st2.payload.is_none());
        assert_eq!(st2.lines.last().map(String::as_str), Some("[STOP] Payload stopped"));
        drop(st2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn active_iso_switches_mount_action_and_command_to_unmount() {
        let base = std::env::temp_dir().join("cz-iso-test");
        let boot = base.join("kali-2026.1.iso");
        let loot = base.join("kali-loot-64m.img");
        let bad = base.join("link.iso");
        let boot_s = boot.display().to_string();
        let loot_s = loot.display().to_string();
        let bad_s = bad.display().to_string();
        let isos =
            vec![(boot.clone(), None), (loot.clone(), None), (bad, Some(ImageIssue::Symlink))];

        assert_eq!(iso_row_action(&isos, 0, ""), "Mount");
        assert_eq!(iso_row_action(&isos, 0, &boot_s), "Unmount");
        assert_eq!(iso_row_action(&isos, 1, &boot_s), "Mount");
        assert_eq!(iso_row_action(&isos, 1, &loot_s), "Unmount");
        assert_eq!(iso_row_action(&isos, 2, &bad_s), "Mount");
        assert_eq!(iso_row_action(&isos, 3, &boot_s), "Create");

        assert_eq!(
            iso_command_for(&boot, ""),
            ("Mount kali-2026.1.iso".into(), vec!["iso".into(), boot_s.clone()])
        );
        assert_eq!(
            iso_command_for(&boot, &boot_s),
            ("Unmount kali-2026.1.iso".into(), vec!["off".into()])
        );
        assert_eq!(
            iso_command_for(&loot, ""),
            ("Mount kali-loot-64m.img".into(), vec!["loot".into(), loot_s.clone()])
        );
        assert_eq!(
            iso_command_for(&loot, &loot_s),
            ("Unmount kali-loot-64m.img".into(), vec!["off".into()])
        );
    }
}
