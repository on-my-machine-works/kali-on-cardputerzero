//! `cz-ota`: signed updates from GitHub Releases or from a file, and the way back to the release
//! before.
//!
//! The panel reads the lines of `--list` and `--progress`. An older panel or an older updater can
//! be on the other side, so these lines and the files in the state folder keep their format.

mod apply;
mod configs;
mod notes;
mod pending;
mod plan;
mod release;
mod remote;
mod tree;

use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use cz_os::run::as_root;
use cz_os::{conf, files, out, users};
use serde_json::Value;

use apply::{Bundle, Report, Work};
use remote::Choice;

/// `sudo` has rules for this path, and the unit starts it.
const PROGRAM: &str = "/usr/bin/cz-ota";
const REPO: &str = "on-my-machine-works/kali-on-cardputerzero";
const STATE: &str = "var/lib/cz-ota";
const USAGE: &str = "\
Usage: cz-ota status [--json]                         Installed version and rollback backup
       cz-ota check [--channel release|nightly]       Look for signed updates
       sudo cz-ota update [VERSION|BUILD] [--force]   Download, verify, back up, and install
       sudo cz-ota install BUNDLE.tar.xz [--manifest FILE] [--sig FILE]
       sudo cz-ota rollback                           Go back to the version before the update
       cz-ota restart-pending                         True when a restart must finish an update
For the panel: --list [--all], --progress [--force] [--from-ui] [BUILD], --rollback [--from-ui]";
const WRONG_USAGE: u8 = 2;
const TUNNEL_PROXY: &str = "run/cz-tunnel/proxy.env";

/// Why a command ends early. The exit code, and what to tell. The panel shows the last line.
#[derive(Debug)]
struct Stop(u8, String);

type Result<T = ()> = std::result::Result<T, Stop>;

impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Stop {
        Stop(1, cz_os::plain(&e))
    }
}

fn at(path: &Path) -> impl Fn(io::Error) -> Stop + '_ {
    move |e| Stop(1, format!("{}: {}", path.display(), cz_os::plain(&e)))
}

struct Updater {
    /// `/`, or `CZ_OTA_ROOT` in the tests, which need no root then.
    root: PathBuf,
    is_test: bool,
    /// `/etc/default/cz-ota`
    settings: String,
    is_from_panel: bool,
}

impl Updater {
    fn from_env() -> Updater {
        let root = env::var_os("CZ_OTA_ROOT").filter(|root| !root.is_empty() && root != "/");
        let mut ota = Updater {
            is_test: root.is_some(),
            root: root.map_or("/".into(), PathBuf::from),
            settings: String::new(),
            is_from_panel: false,
        };
        ota.settings = files::text(ota.at("etc/default/cz-ota"));
        ota.use_tunnel_proxy();
        ota
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path.trim_start_matches('/'))
    }

    fn state(&self, name: &str) -> PathBuf {
        self.at(STATE).join(name)
    }

    fn setting(&self, key: &str) -> Option<String> {
        let saved = conf::get(&self.settings, key).map(str::to_string);
        saved
            .or_else(|| env::var(key).ok())
            .filter(|value| !value.is_empty())
    }

    fn is_set(&self, key: &str) -> bool {
        self.setting(key).is_some_and(|value| value == "1")
    }

    /// Never for the panel, also on a development image.
    fn allows_unsigned(&self) -> bool {
        !self.is_from_panel && self.is_set("CZ_OTA_ALLOW_UNSIGNED")
    }

    fn public_key(&self) -> PathBuf {
        let given = self.setting("CZ_OTA_PUBKEY").map(PathBuf::from);
        given.unwrap_or_else(|| self.at("usr/share/czctl/ota-pub.pem"))
    }

    fn repo(&self) -> String {
        self.setting("CZ_OTA_REPO").unwrap_or(REPO.into())
    }

    fn running_kernel(&self) -> String {
        if self.is_test {
            if let Some(kver) = self.setting("CZ_OTA_KERNEL_ABI") {
                return kver;
            }
        }
        release::kernel()
    }

    fn expected_owner(&self) -> (u32, u32) {
        if !self.is_test {
            return (0, 0);
        }
        // SAFETY: geteuid and getegid have no preconditions.
        let (euid, egid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let uid = self
            .setting("CZ_OTA_EXPECT_UID")
            .and_then(|v| v.parse().ok())
            .unwrap_or(euid);
        let gid = self
            .setting("CZ_OTA_EXPECT_GID")
            .and_then(|v| v.parse().ok())
            .unwrap_or(egid);
        (uid, gid)
    }

    fn pause(&self, seconds: u64) {
        let real = Duration::from_secs(seconds);
        std::thread::sleep(if self.is_test { real / 100 } else { real });
    }

    /// curl takes the proxy of the tunnel from the environment. Only root may name one.
    fn use_tunnel_proxy(&self) {
        let path = self.at(TUNNEL_PROXY);
        if !path.metadata().is_ok_and(|meta| meta.uid() == 0) {
            return;
        }
        let text = files::text(path);
        for name in ["ALL_PROXY", "HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY"] {
            for name in [name, &name.to_lowercase()] {
                if let Some(value) = conf::get(&text, name) {
                    env::set_var(name, value);
                }
            }
        }
    }
}

#[derive(Default)]
struct Options {
    words: Vec<String>,
    is_list: bool,
    has_all: bool,
    is_progress: bool,
    is_rollback: bool,
    is_forced: bool,
    is_from_panel: bool,
    allow_unsigned: bool,
    is_json: bool,
    manifest: Option<PathBuf>,
    signature: Option<PathBuf>,
    channel: String,
}

impl Options {
    /// `None` for wrong arguments.
    fn parse(args: &[OsString]) -> Option<Options> {
        let mut options = Options::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.to_str()? {
                "--list" => options.is_list = true,
                "--all" => options.has_all = true,
                "--progress" => options.is_progress = true,
                "--rollback" => options.is_rollback = true,
                "-f" | "--force" => options.is_forced = true,
                "--from-ui" => options.is_from_panel = true,
                "--allow-unsigned" => options.allow_unsigned = true,
                "--json" => options.is_json = true,
                // An older panel and older instructions use these.
                "--every" | "-y" | "--yes" => {}
                "--manifest" => options.manifest = Some(args.next()?.into()),
                "--sig" => options.signature = Some(args.next()?.into()),
                "--channel" => options.channel = args.next()?.to_str()?.into(),
                word if word.starts_with('-') => return None,
                word => options.words.push(word.into()),
            }
        }
        Some(options)
    }
}

enum Command<'a> {
    Status,
    RestartPending,
    Check,
    List,
    /// A version, a build number, or nothing for the newest one.
    Update(&'a str),
    Install(&'a Path),
    RollBack,
    Work(Work),
}

impl Command<'_> {
    fn of(options: &Options) -> Option<Command<'_>> {
        let words: Vec<_> = options.words.iter().map(String::as_str).collect();
        let flags = [options.is_list, options.is_progress, options.is_rollback];
        let command = match (flags, &words[..]) {
            ([false, false, false], words) => match words {
                [] | ["status"] => Command::Status,
                ["restart-pending"] => Command::RestartPending,
                ["check"] => Command::Check,
                ["update"] => Command::Update(""),
                ["update", wanted] => Command::Update(wanted),
                ["install", archive] => Command::Install(Path::new(*archive)),
                ["rollback"] => Command::RollBack,
                ["_commit-staged"] => Command::Work(Work::Commit),
                ["_rollback-now"] => Command::Work(Work::Rollback),
                _ => return None,
            },
            ([true, false, false], []) => Command::List,
            ([false, true, false], []) => Command::Update(""),
            ([false, true, false], [build]) => Command::Update(build),
            ([false, false, true], []) => Command::RollBack,
            _ => return None,
        };
        Some(command)
    }
}

pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = args.into_iter().collect();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        out::line(USAGE);
        return ExitCode::SUCCESS;
    }
    let options = Options::parse(&args);
    let Some((options, command)) = options.as_ref().and_then(|o| Some((o, Command::of(o)?))) else {
        out::error(USAGE);
        return WRONG_USAGE.into();
    };
    if options.is_from_panel && options.allow_unsigned {
        out::error("Unsigned updates are unavailable from the panel.");
        return WRONG_USAGE.into();
    }
    let mut ota = Updater::from_env();
    ota.is_from_panel = options.is_from_panel;

    let is_reader = matches!(
        command,
        Command::Status | Command::RestartPending | Command::Check | Command::List
    );
    if !is_reader && users::euid() != 0 && !ota.is_test {
        return as_root(PROGRAM, &args);
    }
    let done = match command {
        Command::Status => {
            status(&ota, options.is_json);
            Ok(())
        }
        Command::RestartPending => match pending::is_restart_needed(&ota) {
            true => Ok(()),
            false => return ExitCode::FAILURE,
        },
        Command::Check => check(&ota, &options.channel),
        Command::List => list(&ota, options.has_all),
        Command::Update(wanted) => lock(&ota).and_then(|_lock| update(&ota, wanted, options)),
        Command::Install(file) => lock(&ota).and_then(|_lock| install(&ota, file, options)),
        Command::RollBack => lock(&ota).and_then(|_lock| roll_back(&ota, options)),
        Command::Work(work) => apply::work(&ota, work),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(Stop(code, why)) => {
            if !why.is_empty() {
                out::error(why);
            }
            code.into()
        }
    }
}

/// Two updates at the same time would unpack into the same folder.
fn lock(ota: &Updater) -> Result<File> {
    let path = ota.at("run/cz-ota.lock");
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path);
    let file = file.map_err(at(&path))?;
    // SAFETY: an open descriptor.
    match unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } {
        0 => Ok(file),
        _ => Err(Stop(1, "Another update or rollback is running".into())),
    }
}

fn status(ota: &Updater, is_json: bool) {
    let now = release::installed(ota);
    let kept = release::kept(ota);
    let new_defaults = configs::waiting(&ota.root);
    let saved = configs::saved(&ota.root, &ota.state(tree::SAVED));
    let is_restart_needed = pending::is_restart_needed(ota);
    let failed = ota.state(apply::SETUP_FAILED);
    let kernel = release::kernel();
    if is_json {
        let text = |text: &str| Value::from(text).to_string();
        let number = |text: &str| match text.parse::<u64>() {
            Ok(number) => number.to_string(),
            Err(_) => Value::from(text).to_string(),
        };
        let list = |names: &[String]| {
            let names: Vec<_> = names.iter().map(|name| text(name)).collect();
            format!("[{}]", names.join(", "))
        };
        let kept = |shown: &dyn Fn(&release::Release) -> String| {
            kept.as_ref().map_or("null".into(), shown)
        };
        let fields = [
            ("version", text(&now.version)),
            ("build_num", number(&now.build)),
            ("commit", text(&now.commit)),
            ("channel", text(&now.channel)),
            ("kernel_abi", text(&kernel)),
            ("rollback_version", kept(&|kept| text(&kept.version))),
            ("rollback_build_num", kept(&|kept| number(&kept.build))),
            ("rollback_commit", kept(&|kept| text(&kept.commit))),
            ("restart_pending", is_restart_needed.to_string()),
            ("preserved_cz_new_count", new_defaults.len().to_string()),
            ("preserved_cz_new", list(&new_defaults)),
            ("retired_cz_save", list(&saved)),
            ("setup_failed", failed.is_file().to_string()),
        ];
        let fields = fields.map(|(name, value)| format!("\"{name}\": {value}"));
        return out::line(format!("{{{}}}", fields.join(", ")));
    }
    out::line(format!("Installed Version : {}", shown(&now, "commit ")));
    out::line(format!("Channel           : {}", now.channel));
    out::line(format!("Kernel ABI        : {kernel}"));
    let backup = kept.map_or("none".into(), |kept| shown(&kept, "commit "));
    out::line(format!("Rollback Backup   : {backup}"));
    if !new_defaults.is_empty() {
        let count = new_defaults.len();
        out::line(format!(
            "Preserved Configs : {count} (*.cz-new pending review)"
        ));
    }
    if !saved.is_empty() {
        let count = saved.len();
        out::line(format!(
            "Retired Configs   : {count} (your edits are in *.cz-save)"
        ));
    }
    if failed.is_file() {
        let why = files::text(failed);
        out::line(format!(
            "Last Update       : setup did not finish ({})",
            why.trim_end()
        ));
    }
    if is_restart_needed {
        out::line("Restart           : needed, to finish the update");
    }
    let key = ota.public_key();
    let key = match key.is_file() {
        true => format!("present ({})", key.display()),
        false => "missing".into(),
    };
    out::line(format!("OTA Public Key    : {key}"));
}

fn shown(release: &release::Release, commit: &str) -> String {
    let (version, build) = (&release.version, &release.build);
    format!(
        "{version} ({commit}{}, build {build})",
        release.short_commit()
    )
}

fn check(ota: &Updater, channel: &str) -> Result {
    let now = release::installed(ota);
    out::line(format!("Installed : {}", shown(&now, "")));
    let offers = remote::offers(ota)?;
    let is_wanted = |offer: &&remote::Offer| {
        channel.is_empty() || offer.text("channel") == channel || offer.text("branch") == channel
    };
    let mut newer = offers.iter().filter(|offer| offer.build > now.number());
    let Some(offer) = newer.find(is_wanted) else {
        out::line("Status    : Up to date (no newer signed release found)");
        return Ok(());
    };
    let (version, build) = (offer.text("version"), offer.build);
    let commit = release::short(offer.text("commit"));
    let mb = offer.size() as f64 / 1048576.0;
    out::line(format!(
        "Available : {version} ({commit}, build {build}, {mb:.1} MB)"
    ));
    for note in notes::of(offer) {
        out::line(format!("  - {}", notes::for_terminal(note)));
    }
    out::line(
        "Run 'sudo cz-ota update' (or open Settings -> Apps & Updates -> Update Kali CZ) to install.",
    );
    Ok(())
}

/// The names in these lines come from an older tool with more than one system.
fn list(ota: &Updater, has_all: bool) -> Result {
    let now = release::installed(ota);
    let named =
        |release: &release::Release| format!("{} ({})", release.version, release.short_commit());
    let end = match pending::is_restart_needed(ota) {
        true => ", restart to finish",
        false => "",
    };
    out::line(format!(
        "profile @Kali Kali {} booted {}{end}",
        now.build,
        named(&now)
    ));
    out::line("booted @Kali");
    if let Some(kept) = release::kept(ota) {
        out::line(format!("kept {} {}", kept.build, named(&kept)));
    }
    remote::tell_panel(&remote::offers(ota)?, now.number(), has_all);
    Ok(())
}

fn report(options: &Options) -> Report {
    Report {
        is_for_panel: options.is_progress,
        is_from_panel: options.is_from_panel,
    }
}

fn update(ota: &Updater, wanted: &str, options: &Options) -> Result {
    apply::check_free_space(ota)?;
    let now = release::installed(ota);
    let report = report(options);
    let repo = ota.repo();
    report.start(&format!("[*] Querying signed OTA releases from {repo} ..."));
    let offers = remote::offers(ota)?;
    let offer = match remote::choose(&offers, wanted, now.number(), options.is_forced) {
        Choice::Install(offer) => offer,
        // For the panel this is no success: after one, it waits for the shell to restart.
        Choice::UpToDate if options.is_progress => {
            return Err(Stop(1, format!("Already at {}", now.version)));
        }
        Choice::UpToDate => {
            let (version, build) = (now.version, now.build);
            out::line(format!(
                "Already up to date ({version}, build {build}). Pass --force to reinstall."
            ));
            return Ok(());
        }
        Choice::NotFound => {
            let wanted = match wanted {
                "" => String::new(),
                wanted => format!(" for '{wanted}'"),
            };
            return Err(Stop(
                1,
                format!("No matching signed OTA release found{wanted}."),
            ));
        }
    };

    let name = Path::new(offer.text("archive")).file_name();
    let archive = ota
        .at("var/cache/cz-ota")
        .join(name.unwrap_or("ota.tar.xz".as_ref()));
    let tell = |percent, detail: &str| {
        if report.is_for_panel {
            out::line(format!("@progress {percent} {detail}"));
        }
    };
    remote::download(offer.text("download_url"), offer.size(), &archive, tell)?;
    let manifest = remote::cache(ota).join(format!("{}.json", offer.build));
    let bundle = Bundle {
        archive: &archive,
        manifest: Some((manifest.clone(), remote::signature_of(&manifest))),
        allow_unsigned: options.allow_unsigned,
    };
    let done = apply::install(ota, &bundle, report);
    let _ = fs::remove_file(&archive);
    done
}

fn install(ota: &Updater, archive: &Path, options: &Options) -> Result {
    let Some(archive) = archive.canonicalize().ok().filter(|path| path.is_file()) else {
        let why = format!("There is no update file {}", archive.display());
        return Err(Stop(1, why));
    };
    // The two small files of a release are often in the same folder.
    let near = archive.with_file_name("ota-manifest.json");
    let manifest = options.manifest.clone().or(near.is_file().then_some(near));
    let manifest = manifest.map(|manifest| {
        let signature = options.signature.clone();
        let signature = signature.unwrap_or_else(|| remote::signature_of(&manifest));
        (manifest, signature)
    });
    apply::check_free_space(ota)?;
    let bundle = Bundle {
        archive: &archive,
        manifest,
        allow_unsigned: options.allow_unsigned,
    };
    apply::install(ota, &bundle, report(options))
}

fn roll_back(ota: &Updater, options: &Options) -> Result {
    let Some(kept) = release::kept(ota) else {
        return Err(Stop(1, "No earlier version is saved for rollback".into()));
    };
    let is_for_panel = options.is_rollback;
    if !is_for_panel {
        let (version, commit) = (&kept.version, kept.short_commit());
        out::line(format!(
            "[*] Rolling back to {version} (commit {commit}) ..."
        ));
    }
    apply::roll_back(ota, report(options))?;
    if is_for_panel {
        out::line(format!("Kali is back at {} ({})", kept.version, kept.build));
        return Ok(());
    }
    out::line(format!("[OK] Rolled back to {}", kept.version));
    if pending::is_restart_needed(ota) {
        out::line("[i] Restart the device to finish.");
    }
    Ok(())
}
