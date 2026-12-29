//! Files over MTP, with `umtprd`. It shares `~/Public` of the user, and only while the panel is
//! not locked.

use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use cz_os::run::{command, output, quiet};
use cz_os::{files, out, signals};

use super::gadget::Function;
use super::{on, Device, Result, OWNER};

const PUBLIC: &str = "/home/kali/Public";
const HOME: &str = "/home/kali";
const SERVICE: &str = "cz-mtp.service";
const LOCKED: i32 = 42;
/// As the user. What they put into their home does not send root anywhere.
const MAKE_PUBLIC: &str = "\
cd \"$1\" && [ ! -L Public ] && mkdir -p -m 0755 Public &&
    [ -O Public ] && [ -G Public ] && [ -w Public ]";

impl Device {
    fn functionfs(&self) -> PathBuf {
        self.path("dev/ffs-mtp")
    }

    /// `czctl` holds a lock on this file while the panel is not locked.
    fn permit(&self) -> Result<String> {
        let uid = self.user(OWNER)?.uid;
        let path = self.path(format!("run/user/{uid}/czctl/mtp-permit"));
        Ok(path.to_string_lossy().into())
    }

    /// Holds umtprd back while the panel is locked.
    fn gate(&self) -> String {
        self.path("usr/lib/cz-kali/libcz_mtp_gate.so")
            .to_string_lossy()
            .into()
    }

    pub fn start_mtp(&self) -> Result {
        let lock = self.prepare_mtp()?;
        let _ = signals::install();
        let address = output(&["ip", "-4", "-o", "addr", "show", "dev", "usb0"]);
        let had_net = address.is_some_and(|text| text.contains(" 10.55.0.1/24 "));
        self.stop();
        let functions = [Function::Net, Function::Files, Function::Serial];
        let started = self.start("CardputerZero Kali Net+MTP+Serial", "0x0107", &functions);
        drop(lock);
        if started.is_err() {
            signals::uninterrupted(|| {
                self.stop();
                if !had_net {
                    self.set_power("auto");
                } else if let Err(why) = self.start_net() {
                    out::error(why);
                }
            });
            return started;
        }
        self.net_up(true)?;
        quiet(&["systemctl", "start", "serial-getty@ttyGS0.service"]);
        out::line("Composite USB Net + MTP (/home/kali/Public) + Serial (ttyGS0) active");
        Ok(())
    }

    /// Everything that can go wrong before the gadget in use has to go. An update of the device
    /// waits for the lock.
    fn prepare_mtp(&self) -> Result<File> {
        let path = self.path("run/cz-mtp-update.lock");
        let lock = File::create(&path).map_err(on(&path))?;
        // SAFETY: an open descriptor.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("ERROR: MTP update or startup in progress.".into());
        }
        let permit = self.permit()?;
        let code = LOCKED.to_string();
        // Only the lock counts. A file that a crash left behind does not.
        if as_owner(&["flock", "-s", "-n", "-E", &code, &permit, "true"]) != Some(LOCKED) {
            return Err("ERROR: Unlock the device before starting MTP.".into());
        }
        let (config, gate) = (self.path("etc/umtprd/umtprd.conf"), self.gate());
        if files::program("umtprd").is_none() || !config.is_file() || !Path::new(&gate).is_file() {
            return Err(format!(
                "ERROR: Missing umtprd, its configuration or {gate}."
            ));
        }
        // Nothing but the gate can make this program succeed.
        let (preload, permit) = (
            format!("LD_PRELOAD={gate}"),
            format!("CZ_MTP_PERMIT={permit}"),
        );
        let probe = [
            "env",
            "-i",
            &preload,
            &permit,
            "CZ_MTP_PROBE=1",
            "/usr/bin/false",
        ];
        if as_owner(&probe) != Some(0) {
            return Err("ERROR: Cannot load MTP lock protection.".into());
        }
        let home = self.path(HOME);
        if as_owner(&["sh", "-c", MAKE_PUBLIC, "sh", &home.to_string_lossy()]) != Some(0) {
            return Err(format!("ERROR: Check {PUBLIC} ownership and permissions."));
        }
        Ok(lock)
    }

    pub fn add_files(&self) -> Result {
        self.add("usb_f_fs", "ffs.mtp")?;
        self.link("ffs.mtp")?;
        let folder = self.functionfs();
        fs::create_dir_all(&folder).map_err(on(&folder))?;

        let template = self.path("etc/umtprd/umtprd.conf");
        let text = fs::read(&template).map_err(on(&template))?;
        let is_folder =
            |path: &str| fs::symlink_metadata(self.path(path)).is_ok_and(|entry| entry.is_dir());
        let config = config(&String::from_utf8_lossy(&text), &self.serial(), is_folder);
        for path in &config.refused {
            out::error(format!(
                "cz-usb-gadget: not shared over MTP, its name has a quote: {path}"
            ));
        }
        let used = self.path("run/umtprd.conf");
        files::rewrite(&used, config.text.as_bytes(), 0o644).map_err(on(&used))?;

        let owner = self.user(OWNER)?;
        if !self.is_mounted(&folder, "functionfs") {
            let options = format!("uid={},gid={}", owner.uid, owner.gid);
            let folder = folder.to_string_lossy();
            if !quiet(&["mount", "-t", "functionfs", "-o", &options, "mtp", &folder]) {
                return Err(format!("ERROR: {folder} did not mount"));
            }
        }
        self.start_responder(&config.binds, &used)?;
        // The computer may see the gadget only when umtprd has described its part of it.
        for _ in 0..40 {
            if folder.join("ep1").exists() {
                let is_up = quiet(&["systemctl", "is-active", "--quiet", SERVICE]);
                return is_up.then_some(()).ok_or("ERROR: umtprd stopped".into());
            }
            let pause = Duration::from_millis(if self.is_real { 100 } else { 2 });
            signals::pause(pause).map_err(|_| "ERROR: stopped by a signal")?;
        }
        Err(format!(
            "ERROR: umtprd did not initialize {}/ep1",
            folder.display()
        ))
    }

    /// In a home that has only the shared folders, also when they hold links. systemd waits until
    /// the gate says that it is there.
    fn start_responder(&self, binds: &[String], config: &Path) -> Result {
        let (gate, permit) = (self.gate(), self.permit()?);
        let own = [
            "--unit=cz-mtp".into(),
            format!("--uid={OWNER}"),
            format!("--gid={OWNER}"),
            "--service-type=notify".into(),
            "--property=NotifyAccess=main".into(),
            "--property=TimeoutStartSec=5s".into(),
            "--property=NoNewPrivileges=yes".into(),
            "--property=ProtectHome=tmpfs".into(),
            format!("--property=BindPaths={PUBLIC}:{PUBLIC}:norbind"),
        ];
        let last = [
            format!("--property=BindReadOnlyPaths={permit}"),
            format!("--setenv=LD_PRELOAD={gate}"),
            format!("--setenv=CZ_MTP_PERMIT={permit}"),
        ];
        let program = files::program("umtprd").unwrap_or("umtprd".into());
        let mut run = command(&["systemd-run", "--quiet", "--collect"]);
        run.args(own.iter().chain(binds).chain(&last))
            .arg(program)
            .arg("-conf")
            .arg(config);
        let is_started = run.status().is_ok_and(|status| status.success());
        let failed = "ERROR: MTP responder did not confirm lock protection.";
        is_started.then_some(()).ok_or(failed.into())
    }

    pub fn stop_responder(&self) {
        quiet(&["systemctl", "stop", SERVICE]);
        // Releases before v0.13 started it without a unit.
        quiet(&["pkill", "-x", "umtprd"]);
    }

    pub fn unmount_functionfs(&self) {
        let folder = self.functionfs();
        if self.is_mounted(&folder, "functionfs") {
            quiet(&["umount", &folder.to_string_lossy()]);
        }
    }
}

fn as_owner(argv: &[&str]) -> Option<i32> {
    let user = [
        "setpriv",
        "--reuid",
        OWNER,
        "--regid",
        OWNER,
        "--clear-groups",
    ];
    command(&[&user, argv].concat()).status().ok()?.code()
}

struct Config {
    text: String,
    /// `systemd-run` options for the folders in the home of the user.
    binds: Vec<String>,
    /// Folders with a `"` in the name, which systemd cannot write.
    refused: Vec<String>,
}

/// The settings of umtprd with the serial number of the device, and with `~/Public` in the place
/// of the whole home, which older releases shared.
///
/// Without inotify, because umtprd 1.3.10 waits until the computer reads its event about a new
/// file, and takes no other request until then. Not every computer reads the events.
fn config(template: &str, serial: &str, is_folder: impl Fn(&str) -> bool) -> Config {
    let public = format!("storage \"{PUBLIC}\" \"Public\" \"rw\"\n");
    let mut has_public = false;
    let (mut binds, mut refused) = (Vec::new(), Vec::new());
    let mut text = String::from("no_inotify 0x1\n");
    for line in template.split_inclusive('\n') {
        if is_setting(line, "serial") {
            text += &format!("serial \"{serial}\"\n");
            continue;
        }
        if is_setting(line, "no_inotify") {
            continue;
        }
        if !is_setting(line, "storage") {
            text += line;
            continue;
        }
        let words = words(line);
        let path = words.get(1).map(|path| normal(path)).unwrap_or_default();
        if path == PUBLIC && !has_public {
            text += &public;
            has_public = true;
        }
        if path == PUBLIC || path == HOME {
            continue;
        }
        let is_in_home = path.starts_with("/home/kali/");
        if is_in_home && path.contains('"') {
            refused.push(path);
            continue;
        }
        text += line.trim_end_matches('\n');
        text += "\n";
        if is_in_home && is_folder(&path) {
            let is_read_only = words
                .get(3)
                .is_some_and(|f| f.to_lowercase().contains("ro"));
            let kind = if is_read_only {
                "BindReadOnlyPaths"
            } else {
                "BindPaths"
            };
            let path = escaped(&path);
            binds.push(format!("--property={kind}={path}:{path}:norbind"));
        }
    }
    if !has_public {
        if !text.ends_with('\n') {
            text += "\n";
        }
        text += &public;
    }
    Config {
        text,
        binds,
        refused,
    }
}

fn is_setting(line: &str, name: &str) -> bool {
    let line = line.trim_start();
    let has_name = line
        .get(..name.len())
        .is_some_and(|word| word.eq_ignore_ascii_case(name));
    has_name && line[name.len()..].starts_with(char::is_whitespace)
}

/// The words of a line, like in a shell: with quotes, `\` and a comment after `#`. When a quote is
/// open, the words between the spaces.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = line.chars();
    let mut quote = None;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (Some('"'), '\\') => match chars.next() {
                Some(c @ ('"' | '\\')) => word.get_or_insert_default().push(c),
                Some(c) => word.get_or_insert_default().extend(['\\', c]),
                None => break,
            },
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, '\\') => word.get_or_insert_default().extend(chars.next()),
            (None, '#') => break,
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return line.split_whitespace().map(String::from).collect();
    }
    words.extend(word);
    words
}

/// Without `.`, `..` and double slashes.
fn normal(path: &str) -> String {
    let mut out = PathBuf::new();
    for part in Path::new(path).components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            _ => out.push(part),
        }
    }
    out.to_string_lossy().into()
}

/// For a path in a property of systemd.
fn escaped(path: &str) -> String {
    let mut out = String::new();
    for c in path.chars() {
        if c == '\\' || c == ':' || c == '\'' || c.is_whitespace() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_like_in_a_shell() {
        for (line, want) in [
            (
                "storage \"/a b\" 'c d' \"rw\"\n",
                &["storage", "/a b", "c d", "rw"][..],
            ),
            ("a\\ b \"c\\\"d\\e\\\\\" # x \"\n", &["a b", "c\"d\\e\\"]),
            ("a \"\" b'c'\"d\"#e", &["a", "", "bcd"]),
            ("storage \"/open x\n", &["storage", "\"/open", "x"]),
            (" \t\n", &[]),
        ] {
            assert_eq!(words(line), want, "{line:?}");
        }
    }

    #[test]
    fn paths_without_dots() {
        for (path, want) in [
            ("/home/kali/", "/home/kali"),
            ("/home//kali/./x/../Public", "/home/kali/Public"),
            ("/../home/kali", "/home/kali"),
            ("", ""),
        ] {
            assert_eq!(normal(path), want);
        }
    }

    #[test]
    fn the_home_is_never_shared() {
        let template = "  Serial x\nserialx\nNo_Inotify 0x0\nstorage\t/home/kali Home rw\n\
                        STORAGE \"/home/kali/Public/\" \"x\" \"ro\"\nstorage /home/kali/Public\n\
                        storage /home/kali/a\\ b A RO # note\nstorage /mnt/x X rw\n\
                        storage /home/kali/gone G rw\nstorage '/home/kali/a\"b' Q rw";
        let got = config(template, "S1", |path| !path.ends_with("gone"));
        assert_eq!(
            got.text,
            "no_inotify 0x1\nserial \"S1\"\nserialx\nstorage \"/home/kali/Public\" \"Public\" \"rw\"\n\
             storage /home/kali/a\\ b A RO # note\nstorage /mnt/x X rw\n\
             storage /home/kali/gone G rw\n"
        );
        let path = "/home/kali/a\\ b";
        assert_eq!(
            got.binds,
            [format!(
                "--property=BindReadOnlyPaths={path}:{path}:norbind"
            )]
        );
        assert_eq!(got.refused, ["/home/kali/a\"b"]);

        let got = config("usb_vendor_id 1", "S", |_| true);
        assert_eq!(
            got.text,
            "no_inotify 0x1\nusb_vendor_id 1\nstorage \"/home/kali/Public\" \"Public\" \"rw\"\n"
        );
        assert_eq!(escaped("a:b\\c'd e"), "a\\:b\\\\c\\'d\\ e");
    }
}
