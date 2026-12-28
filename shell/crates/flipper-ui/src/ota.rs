//! Signed GitHub Releases OTA updater (`cz-ota`) for Kali on CardputerZero.

use std::process::Command;
use std::sync::mpsc::Sender;

pub use crate::fetch::megabytes;

/// Which release channel to query.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum Channel {
    #[default]
    Nightly,
    Release,
}

impl Channel {
    pub const ALL: [Channel; 2] = [Channel::Nightly, Channel::Release];

    pub fn name(self) -> &'static str {
        match self {
            Channel::Release => "Release",
            Channel::Nightly => "Nightly",
        }
    }

    pub fn branch(self) -> &'static str {
        match self {
            Channel::Nightly => "dev",
            Channel::Release => "release",
        }
    }

    pub fn step(self, forward: bool) -> Channel {
        let at = Self::ALL.iter().position(|c| *c == self).unwrap_or(0);
        let len = Self::ALL.len();
        Self::ALL[if forward { (at + 1) % len } else { (at + len - 1) % len }]
    }
}

/// True when `cz-ota` is installed.
pub fn available() -> bool {
    crate::xdg::cz_bin("cz-ota").is_some()
}

/// A build: its number, and the version and commit it is shown by.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Build {
    pub number: u32,
    pub label: String,
}

impl Build {
    /// How the screen names it: the label, or the number when there is none.
    pub fn shown(&self) -> String {
        if self.label.is_empty() {
            self.number.to_string()
        } else {
            self.label.clone()
        }
    }
}

/// A build the server offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub build: Build,
    pub notes: Vec<String>,
    pub branch: String,
    pub bytes: u64,
}

/// What `cz-ota --list` says: the build installed, the one kept to roll back to,
/// and the builds there are to update to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub installed: Build,
    pub kept: Option<Build>,
    pub offers: Vec<Offer>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Working(Progress),
    Done,
    Failed(String),
}

/// How far a run is: the steps cz-ota named for it, the one under way, and what it
/// says about that one ("12 / 27 MB").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub percent: u8,
    pub steps: Vec<String>,
    /// Index into `steps` of the one under way.
    pub at: usize,
    pub detail: String,
}

impl Progress {
    /// A run that has one step, `name`, and is on it.
    pub fn single(name: &str) -> Self {
        Self { steps: vec![name.into()], ..Self::default() }
    }

    /// Take a line of the run. True when it changed what the page shows.
    fn feed(&mut self, line: &str) -> bool {
        if let Some((percent, detail)) = parse_progress(line) {
            (self.percent, self.detail) = (percent, detail);
        } else if let Some(steps) = parse_steps(line) {
            (self.steps, self.at) = (steps, 0);
        } else if let Some(at) = parse_step(line) {
            if at != self.at {
                self.detail.clear();
            }
            self.at = at.min(self.steps.len().saturating_sub(1));
        } else {
            return false;
        }
        true
    }
}

/// Read `cz-ota --list`. Its line formats come from the multi-profile tool cz-ota
/// replaced and are kept as they are, so that a shell and a cz-ota of different
/// releases still understand each other: of each `profile` line only the build and
/// the label are read, and only the first such line, as cz-ota prints one.
pub fn parse_list(text: &str) -> Result<Listing, String> {
    let mut installed = None;
    let mut out = Listing::default();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        match f.as_slice() {
            ["profile", _name, _kind, number, _state, rest @ ..] if installed.is_none() => {
                let number = number.parse().map_err(|_| format!("bad build number: {number}"))?;
                installed = Some(Build { number, label: rest.join(" ") });
            }
            ["kept", number, rest @ ..] => {
                out.kept =
                    number.parse().ok().map(|number| Build { number, label: rest.join(" ") });
            }
            ["build", number, branch, bytes, _kinds, rest @ ..] => {
                if let (Ok(number), Ok(bytes)) = (number.parse(), bytes.parse()) {
                    out.offers.push(Offer {
                        build: Build { number, label: rest.join(" ") },
                        notes: Vec::new(),
                        branch: (*branch).into(),
                        bytes,
                    });
                }
            }
            ["note", number, rest @ ..] if !rest.is_empty() => {
                if let Ok(number) = number.parse::<u32>() {
                    if let Some(offer) = out.offers.iter_mut().find(|o| o.build.number == number) {
                        offer.notes.push(rest.join(" "));
                    }
                }
            }
            _ => {}
        }
    }
    out.installed = installed.ok_or("cz-ota found no installed release record")?;
    Ok(out)
}

pub fn parse_progress(line: &str) -> Option<(u8, String)> {
    let rest = line.strip_prefix("@progress ")?;
    let (pct, detail) = rest.split_once(' ').unwrap_or((rest, ""));
    Some((pct.trim().parse::<u8>().ok()?.min(100), detail.trim().to_string()))
}

/// The steps a run will go through, from "@steps Download|Verify|...".
pub fn parse_steps(line: &str) -> Option<Vec<String>> {
    let rest = line.strip_prefix("@steps ")?;
    Some(rest.split('|').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
}

/// Which step is under way, from "@step N", N counting from 1: an index into them.
pub fn parse_step(line: &str) -> Option<usize> {
    line.strip_prefix("@step ")?.trim().parse::<usize>().ok()?.checked_sub(1)
}

/// The builds newer than the one installed, or with `all` every one.
pub fn list(all: bool) -> Result<Listing, String> {
    let mut cmd = Command::new(crate::xdg::cz_bin_str("cz-ota"));
    cmd.args(["--list", "--every"]);
    if all {
        cmd.arg("--all");
    }
    let out = cmd.output().map_err(|e| format!("cannot start cz-ota: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("cz-ota failed to check releases")
            .into());
    }
    parse_list(&String::from_utf8_lossy(&out.stdout))
}

/// Install `build`; with `force`, whether or not it is newer.
pub fn update(build: u32, force: bool, tx: &Sender<Step>) {
    let ota_bin = crate::xdg::cz_bin_str("cz-ota");
    let number = build.to_string();
    let mut args = vec![ota_bin.as_str(), "--progress", "--from-ui"];
    if force {
        args.push("--force");
    }
    args.push(&number);
    run_cmd(crate::admin::Action::Update, &args, tx);
}

/// Put the kept build back.
pub fn rollback(tx: &Sender<Step>) {
    let _ = tx.send(Step::Working(Progress::single("Restore previous version")));
    let ota_bin = crate::xdg::cz_bin_str("cz-ota");
    run_cmd(crate::admin::Action::Rollback, &[&ota_bin, "--rollback", "--from-ui"], tx);
}

fn run_cmd(action: crate::admin::Action, args: &[&str], tx: &Sender<Step>) {
    let mut now = Progress::single("Starting");
    let result = crate::admin::run(action, args, |line: String| {
        if now.feed(&line) {
            let _ = tx.send(Step::Working(now.clone()));
        }
    });
    let _ = tx.send(match result {
        Ok(()) => Step::Done,
        Err(e) => Step::Failed(e),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ota_labels_and_notes() {
        let l = parse_list(
            "profile @Kali Kali 2026112601 booted v2026.11.26 (28147ea)\n\
             booted @Kali\n\
             kept 2026112501 v2026.11.25 (b927fe1)\n\
             build 2026112602 release 19845120 Kali v2026.11.26-2 (a1b2c3d)\n\
             note 2026112602 Lock down Web KVM with PIN\n\
             note 2026112602 Add Hostile-Network Stealth Mode\n",
        )
        .unwrap();
        assert_eq!(l.installed.shown(), "v2026.11.26 (28147ea)");
        assert_eq!(
            l.kept,
            Some(Build { number: 2026112501, label: "v2026.11.25 (b927fe1)".into() })
        );
        assert_eq!(l.offers[0].build.shown(), "v2026.11.26-2 (a1b2c3d)");
        assert_eq!(l.offers[0].branch, "release");
        assert_eq!(
            l.offers[0].notes,
            ["Lock down Web KVM with PIN", "Add Hostile-Network Stealth Mode"]
        );
        assert!(parse_list("booted @Kali\n").is_err());
        assert_eq!(Build { number: 7, label: String::new() }.shown(), "7");
    }

    /// Unpacking and backing up can take minutes before their first number.
    #[test]
    fn a_step_shows_before_its_first_progress() {
        let mut now = Progress::single("Starting");
        assert!(!now.feed("Checking the bundle"));
        assert!(now.feed("@steps Download|Verify|Unpack|Back up|Install"));
        assert_eq!((now.at, now.steps.len()), (0, 5));
        assert!(now.feed("@step 1") && now.feed("@progress 38 12 / 27 MB"));
        assert!(now.feed("@step 3"));
        assert_eq!((now.at, now.percent, now.detail.as_str()), (2, 38, ""));
        assert!(now.feed("@step 9"), "never past the last one");
        assert_eq!(now.at, 4);
    }

    #[test]
    fn reads_progress_lines() {
        assert_eq!(parse_progress("@progress 42 12 / 27 MB"), Some((42, "12 / 27 MB".into())));
        assert_eq!(parse_progress("@progress 250 Done"), Some((100, "Done".into())));
        assert_eq!(parse_progress("@progress 68 "), Some((68, String::new())));
        assert_eq!(parse_progress("@progress 68"), Some((68, String::new())));
        assert_eq!(
            parse_steps("@steps Download|Verify|Back up").unwrap(),
            ["Download", "Verify", "Back up"]
        );
        assert_eq!(parse_step("@step 2"), Some(1));
        assert_eq!(parse_step("@step 0"), None);
    }
}
