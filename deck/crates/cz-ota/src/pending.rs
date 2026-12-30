//! Whether the device must restart to finish an update.

use std::path::PathBuf;

use cz_os::{boot, files, run};

use crate::Updater;

pub fn is_restart_needed(ota: &Updater) -> bool {
    has_new_gpu_mem(ota) || has_new_driver(ota) || has_new_board_setting()
}

/// The firmware reads `gpu_mem` from Kali's boot config only when the device starts.
fn has_new_gpu_mem(ota: &Updater) -> bool {
    let Ok(layout) = boot::resolve(&ota.root) else {
        return false;
    };
    let Some(wanted) = gpu_mem(&files::text(&layout.primary_config)) else {
        return false;
    };
    let now = run::output(&["vcgencmd", "get_mem", "gpu"]).unwrap_or_default();
    let now = now.trim().strip_prefix("gpu=");
    let now = now.and_then(|mb| mb.strip_suffix('M')?.parse().ok());
    now.is_some_and(|now: u32| now != wanted)
}

/// Only what counts for this device: the lines before the first section, and in `[all]`.
fn gpu_mem(config: &str) -> Option<u32> {
    let mut is_ours = true;
    let mut found = None;
    for line in config.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('[') {
            is_ours = line.starts_with("[all]");
        } else if let Some(value) = line.strip_prefix("gpu_mem=").filter(|_| is_ours) {
            let value = value.trim_start();
            let end = value.find(|c: char| !c.is_ascii_digit());
            found = value[..end.unwrap_or(value.len())].parse().ok();
        }
    }
    found.filter(|mb| *mb != 0)
}

/// A new driver file does nothing until the next restart loads it.
fn has_new_driver(ota: &Updater) -> bool {
    let folder = ota.at("usr/lib/modules").join(ota.running_kernel());
    let mut running = Vec::new();
    let mut drivers: Vec<PathBuf> = files::names_in(&folder.join("extra"));
    drivers.retain(|path| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let Some(name) = name.strip_suffix(".ko") else {
            return false;
        };
        let module = ota.at("sys/module").join(name.replace('-', "_"));
        let version = files::first_line(&module.join("srcversion"));
        let is_loaded = version.is_some();
        running.extend(version);
        is_loaded
    });
    if drivers.is_empty() {
        return false;
    }
    let mut command = run::command(&["modinfo", "-F", "srcversion"]);
    let on_disk = command.args(drivers).output();
    let on_disk = on_disk.map(|done| String::from_utf8_lossy(&done.stdout).into_owned());
    on_disk.map_or(true, |versions| !versions.lines().eq(running))
}

fn has_new_board_setting() -> bool {
    let status = run::output(&["cz-board", "status"]).unwrap_or_default();
    let mut fields = status.lines().filter_map(|line| line.split_once(':'));
    fields.any(|(name, value)| name.trim_end() == "Reboot Pending" && value.starts_with(" YES"))
}

#[cfg(test)]
mod tests {
    use super::gpu_mem;

    #[test]
    fn only_lines_for_every_board_count() {
        for (config, want) in [
            ("gpu_mem=48\n", Some(48)),
            (
                "gpu_mem=48\n[cm4]\ngpu_mem=128\n[all]\ndtoverlay=dwc2\n",
                Some(48),
            ),
            (
                "gpu_mem=48\n[cm4]\ngpu_mem=128\n[all]\ngpu_mem=64 # more\n",
                Some(64),
            ),
            ("[cm4]\ngpu_mem=128\n", None),
            ("#gpu_mem=64\ngpu_mem_1024=32\narm_64bit=1\n", None),
            ("gpu_mem=\n", None),
            ("gpu_mem=0\n", None),
            ("", None),
        ] {
            assert_eq!(gpu_mem(config), want, "{config:?}");
        }
    }
}
