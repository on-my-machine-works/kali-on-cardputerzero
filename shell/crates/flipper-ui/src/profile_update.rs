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

/// True when using CardputerZero's signed GitHub Releases `cz-ota` backend.
pub fn ota_mode() -> bool {
    available()
}

/// Format a `@Name` or `@Kind__Clone__` identifier as a clean display label.
pub fn display_name(raw: &str) -> String {
    let s = raw.trim_start_matches('@');
    if let Some((_, rest)) = s.split_once("__") {
        if let Some((label, _)) = rest.split_once("__") {
            return format!("[{}]", label.replace('-', " "));
        }
    }
    s.replace('-', " ")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub number: u32,
    pub label: String,
    pub notes: Vec<String>,
    pub branch: String,
    pub bytes: u64,
    pub kinds: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub kind: String,
    pub build: u32,
    pub label: String,
    pub state: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub profiles: Vec<Profile>,
    pub booted: Option<String>,
    pub kept: Option<u32>,
    pub kept_label: Option<String>,
    pub offers: Vec<Offer>,
}

impl Listing {
    pub fn going(&self, offer: &Offer, force: bool, only: Option<&str>) -> Vec<&Profile> {
        self.profiles
            .iter()
            .filter(|p| only.is_none_or(|o| p.name == o))
            .filter(|p| offer.kinds.contains(&p.kind))
            .filter(|p| force || (updatable(&p.state) && p.build < offer.number))
            .collect()
    }
}

pub fn updatable(word: &str) -> bool {
    matches!(word, "pristine" | "booted" | "customized")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Working(u8, String),
    Done(Vec<String>),
    Failed(String),
}

pub fn parse_list(text: &str) -> Result<Listing, String> {
    let mut out = Listing::default();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        match f.as_slice() {
            ["profile", name, kind, build, state, rest @ ..] => out.profiles.push(Profile {
                name: (*name).into(),
                kind: (*kind).into(),
                build: build.parse().map_err(|_| format!("bad build number: {build}"))?,
                label: rest.join(" "),
                state: (*state).into(),
            }),
            ["booted", name] => out.booted = Some((*name).into()),
            ["kept", build, rest @ ..] => {
                out.kept = build.parse().ok();
                if !rest.is_empty() {
                    out.kept_label = Some(rest.join(" "));
                }
            }
            ["build", number, branch, bytes, kinds, rest @ ..] => {
                if let (Ok(number), Ok(bytes)) = (number.parse(), bytes.parse()) {
                    let kinds = kinds.split(',').map(String::from).collect();
                    out.offers.push(Offer {
                        number,
                        label: rest.join(" "),
                        notes: Vec::new(),
                        branch: (*branch).into(),
                        bytes,
                        kinds,
                    });
                }
            }
            ["note", number, rest @ ..] if !rest.is_empty() => {
                if let Ok(number) = number.parse::<u32>() {
                    if let Some(offer) = out.offers.iter_mut().find(|o| o.number == number) {
                        offer.notes.push(rest.join(" "));
                    }
                }
            }
            _ => {}
        }
    }
    if out.profiles.is_empty() {
        return Err("cz-ota found no installed release record".into());
    }
    Ok(out)
}

pub fn parse_result(line: &str) -> Option<String> {
    let f: Vec<&str> = line.strip_prefix("result ")?.split_whitespace().collect();
    let name = |p: &str| display_name(p);
    Some(match f.as_slice() {
        [p, "updated", from, to] => format!("{} {from} to {to}", name(p)),
        [p, "blocked", ..] => format!("{} blocked", name(p)),
        [p, "current", build] => format!("{} already at {build}", name(p)),
        [p, "unavailable"] => format!("{} not in this build", name(p)),
        [p, "failed"] => format!("{} failed", name(p)),
        _ => return None,
    })
}

pub fn parse_progress(line: &str) -> Option<(u8, String)> {
    let rest = line.strip_prefix("@progress ")?;
    let (pct, step) = rest.split_once(' ')?;
    Some((pct.parse::<u8>().ok()?.min(100), step.trim().to_string()))
}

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

pub fn update(build: u32, force: bool, _only: Option<&Profile>, tx: &Sender<Step>) {
    let number = build.to_string();
    let ota_bin = crate::xdg::cz_bin_str("cz-ota");
    let mut cmd = Command::new("sudo");
    cmd.args(["-n", &ota_bin, "--progress", "--from-ui"]);
    if force {
        cmd.arg("--force");
    }
    cmd.arg(&number);
    run_cmd(&mut cmd, Some(format!("Updated to build {build}")), tx);
}

pub fn rollback(tx: &Sender<Step>) {
    let _ = tx.send(Step::Working(0, "Rolling back".into()));
    let ota_bin = crate::xdg::cz_bin_str("cz-ota");
    let mut cmd = Command::new("sudo");
    cmd.args(["-n", &ota_bin, "--rollback", "--from-ui"]);
    run_cmd(&mut cmd, Some("Rolled back to previous version".into()), tx);
}

fn run_cmd(cmd: &mut Command, done: Option<String>, tx: &Sender<Step>) {
    let mut profile = String::new();
    let mut results = Vec::new();
    let result = crate::app::run_logged(cmd, &mut |line: String| {
        if let Some((pct, step)) = parse_progress(&line) {
            let step = if profile.is_empty() { step } else { format!("{profile}: {step}") };
            let _ = tx.send(Step::Working(pct, step));
        } else if let Some(name) = line.strip_prefix("@profile ") {
            profile = display_name(name.trim());
        } else if let Some(said) = parse_result(&line) {
            results.push(said);
        }
    });
    let _ = tx.send(match result {
        Err(e) if results.is_empty() => Step::Failed(e),
        Ok(()) if results.is_empty() => Step::Done(done.into_iter().collect()),
        _ => Step::Done(results),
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
        assert_eq!(l.profiles[0].label, "v2026.11.26 (28147ea)");
        assert_eq!(l.kept, Some(2026112501));
        assert_eq!(l.kept_label.as_deref(), Some("v2026.11.25 (b927fe1)"));
        assert_eq!(l.offers[0].label, "v2026.11.26-2 (a1b2c3d)");
        assert_eq!(
            l.offers[0].notes,
            ["Lock down Web KVM with PIN", "Add Hostile-Network Stealth Mode"]
        );
    }

    #[test]
    fn reads_result_and_progress_lines() {
        assert_eq!(
            parse_result("result @Desktop updated 1230 1235").as_deref(),
            Some("Desktop 1230 to 1235")
        );
        assert_eq!(
            parse_result("result @Desktop__Desktop-clone__ current 1235").as_deref(),
            Some("[Desktop clone] already at 1235")
        );
        assert_eq!(parse_progress("@progress 42 Downloading"), Some((42, "Downloading".into())));
        assert_eq!(parse_progress("@progress 250 Done"), Some((100, "Done".into())));
    }
}
