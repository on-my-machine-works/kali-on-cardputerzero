#![allow(unused_imports)]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

#[derive(Clone, Default)]
struct JobState {
    running: bool,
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
        std::fs::read_to_string(
            "/sys/kernel/config/usb_gadget/kali_cz/functions/mass_storage.0/lun.0/file",
        )
        .unwrap_or_default()
        .trim()
        .to_string()
    }

    fn spawn_job(&mut self, title: impl Into<String>, prog: &str, args: Vec<String>) {
        self.show_log();
        {
            let Ok(mut st) = self.job.lock() else { return };
            // One at a time: the log shows the one that is running.
            if st.running {
                return;
            }
            st.running = true;
            st.title = title.into();
            st.lines = vec![format!("$ {} {}", prog, args.join(" "))];
        }

        let job = self.job.clone();
        let prog = prog.to_string();
        std::thread::spawn(move || {
            let mut cmd = if unsafe { libc_euid() } == 0 || prog.ends_with("/cz-badusb") {
                let mut c = Command::new(&prog);
                c.args(&args);
                c
            } else {
                let mut c = Command::new("sudo");
                c.arg("-n").arg(&prog).args(&args);
                c
            };
            cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());

            match cmd.spawn() {
                Ok(mut child) => {
                    let out = child.stdout.take();
                    let err = child.stderr.take();
                    let (tx, rx) = std::sync::mpsc::channel::<String>();
                    if let Some(out) = out {
                        let tx = tx.clone();
                        std::thread::spawn(move || {
                            for line in BufReader::new(out).lines().map_while(Result::ok) {
                                let _ = tx.send(line);
                            }
                        });
                    }
                    if let Some(err) = err {
                        let tx = tx.clone();
                        std::thread::spawn(move || {
                            for line in BufReader::new(err).lines().map_while(Result::ok) {
                                let _ = tx.send(line);
                            }
                        });
                    }
                    drop(tx);
                    for line in rx {
                        if line.trim().is_empty() {
                            continue;
                        }
                        if let Ok(mut st) = job.lock() {
                            st.push(line);
                        }
                        redraw();
                    }
                    let status = child.wait();
                    if let Ok(mut st) = job.lock() {
                        match status {
                            Ok(s) if s.success() => st.lines.push("[OK] Completed.".into()),
                            Ok(s) => st.lines.push(format!("[ERR] Exited with {s}")),
                            Err(e) => st.lines.push(format!("[ERR] {e}")),
                        }
                        st.running = false;
                    }
                }
                Err(e) => {
                    if let Ok(mut st) = job.lock() {
                        st.lines.push(format!("[ERR] Failed to launch {prog}: {e}"));
                        st.running = false;
                    }
                }
            }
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
                        let is_loot = name.to_ascii_lowercase().contains("loot");
                        let subcmd = if is_loot { "loot" } else { "iso" };
                        self.spawn_job(
                            format!("Mount {name}"),
                            &gadget_bin,
                            vec![subcmd.into(), path.to_string_lossy().into_owned()],
                        );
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
            Tab::Log => {
                self.rescan();
                self.tab = self.prev_tab;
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
                            item(name).status(why.badge()).dim()
                        } else {
                            let active = !mounted.is_empty() && Path::new(&mounted) == p.as_path();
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
                    vec![item("No .duck in ~/payloads").dim()]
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
        match self.tab {
            Tab::Modes => ["Close", "[Modes]", "ISOs", "BadUSB", "Apply"],
            Tab::Isos => ["Close", "Modes", "[ISOs]", "BadUSB", "Mount"],
            Tab::Payloads => ["Close", "Modes", "ISOs", "[BadUSB]", "Fire"],
            Tab::Log => {
                let running = self.job.lock().map(|s| s.running).unwrap_or(false);
                ["Back", "Modes", "ISOs", "BadUSB", if running { "Running" } else { "Done" }]
            }
        }
    }

    fn key(&mut self, key: Key, ui: &mut Ui) -> bool {
        match key {
            Key::Escape | Key::Back if self.tab == Tab::Log => {
                self.rescan();
                self.tab = self.prev_tab;
                true
            }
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
}
