//! Which release is installed, and which one is kept for a rollback.

use std::path::PathBuf;

use cz_os::{conf, files};

use crate::Updater;

pub struct Release {
    pub version: String,
    pub build: String,
    pub commit: String,
    pub channel: String,
    epoch: String,
}

impl Release {
    fn parse(text: &str) -> Release {
        let get = |key, default: &str| match conf::get(text, key) {
            None | Some("") => default.to_string(),
            Some(value) => value.to_string(),
        };
        Release {
            version: get("CZ_VERSION", "v0.0.0"),
            build: get("CZ_BUILD_NUM", "1"),
            commit: get("CZ_COMMIT", "unknown"),
            channel: get("CZ_CHANNEL", "release"),
            epoch: get("CZ_IMAGE_EPOCH", "1"),
        }
    }

    pub fn number(&self) -> i64 {
        self.build.parse().unwrap_or(1)
    }

    pub fn image_epoch(&self) -> i64 {
        self.epoch.parse().unwrap_or(1)
    }

    pub fn short_commit(&self) -> &str {
        short(&self.commit)
    }
}

pub fn short(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

pub const FILE: &str = "etc/cz-release";

pub fn installed(ota: &Updater) -> Release {
    let text = files::text(ota.at(FILE));
    let mut release = Release::parse(&text);
    if text.is_empty() {
        let system = files::text(ota.at("etc/os-release"));
        if let Some(id) = conf::get(&system, "BUILD_ID").filter(|id| !id.is_empty()) {
            release.version = id.to_string();
        }
    }
    release
}

pub fn rollback_folder(ota: &Updater) -> Option<PathBuf> {
    [ota.state("rollback"), ota.state("")]
        .into_iter()
        .find(|candidate| candidate.join("prev.tar.gz").is_file())
}

/// `None` without a backup.
pub fn kept(ota: &Updater) -> Option<Release> {
    let folder = rollback_folder(ota)?;
    let text = files::text(folder.join("prev.cz-release"));
    let has_build = conf::get(&text, "CZ_BUILD_NUM").is_some_and(|build| !build.is_empty());
    has_build.then(|| Release::parse(&text))
}

/// The text of `/etc/cz-release`, or what to put there when this device has none.
pub fn text(ota: &Updater) -> String {
    let text = files::text(ota.at(FILE));
    if !text.is_empty() {
        return text;
    }
    let now = installed(ota);
    format!(
        "CZ_VERSION=\"{}\"\nCZ_BUILD_NUM=\"{}\"\nCZ_COMMIT=\"{}\"\nCZ_CHANNEL=\"{}\"\n\
         CZ_IMAGE_EPOCH=\"{}\"\nCZ_KERNEL_ABI=\"{}\"\n",
        now.version,
        now.build,
        now.commit,
        now.channel,
        now.epoch,
        ota.running_kernel(),
    )
}

pub fn kernel() -> String {
    files::text("/proc/sys/kernel/osrelease").trim().to_string()
}
