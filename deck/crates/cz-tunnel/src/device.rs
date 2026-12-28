//! The folders and the rights of this device. The environment can move each folder for a test.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use super::faults;
use super::hooks::News;

/// The path in `sudoers`. The file can also be a link to a program with another name.
pub const PROGRAM: &str = "/usr/bin/cz-tunnel";

pub struct Device {
    env: BTreeMap<OsString, OsString>,
    pub run_dir: PathBuf,
    pub etc_dir: PathBuf,
    pub var_dir: PathBuf,
    /// A test gave its own folders, so nothing outside them changes.
    pub sandbox: bool,
    /// Network commands are only written to a file.
    pub fake_net: bool,
    pub fake_units: bool,
    /// This process is the portal watcher, so it must not stop its own unit.
    pub is_watcher: Cell<bool>,
    pub news: RefCell<News>,
}

impl Device {
    pub fn new<K, V>(env: impl IntoIterator<Item = (K, V)>) -> Device
    where
        K: Into<OsString>,
        V: Into<OsString>,
    {
        let mut device = Device {
            env: env.into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
            run_dir: PathBuf::new(),
            etc_dir: PathBuf::new(),
            var_dir: PathBuf::new(),
            sandbox: false,
            fake_net: false,
            fake_units: false,
            is_watcher: Cell::new(false),
            news: RefCell::default(),
        };
        device.sandbox = device.has("CZ_TUNNEL_RUN_DIR");
        device.fake_net = match device.var("CZ_TUNNEL_FAKE_NET") {
            Some(value) => value == "1",
            None => device.sandbox,
        };
        device.fake_units = device.is_on("CZ_TUNNEL_FAKE_SYSTEMD");
        device.run_dir = device.path("CZ_TUNNEL_RUN_DIR", "/run/cz-tunnel");
        device.etc_dir = device.path("CZ_TUNNEL_ETC_DIR", "/etc/cz-tunnel");
        device.var_dir = match (device.sandbox, device.run_dir.parent()) {
            (true, Some(base)) => {
                let base = base.join("var-lib-cz-tunnel");
                device.given("CZ_TUNNEL_VAR_LIB_DIR").unwrap_or(base)
            }
            _ => device.path("CZ_TUNNEL_VAR_LIB_DIR", "/var/lib/cz-tunnel"),
        };
        device
    }

    pub fn environment(&self) -> &BTreeMap<OsString, OsString> {
        &self.env
    }

    /// An empty value counts as not set.
    pub fn var(&self, name: &str) -> Option<&str> {
        let value = self.env.get(OsStr::new(name))?.to_str()?.trim();
        (!value.is_empty()).then_some(value)
    }

    pub fn has(&self, name: &str) -> bool {
        self.given(name).is_some()
    }

    pub fn is_on(&self, name: &str) -> bool {
        self.var(name) == Some("1")
    }

    pub fn given(&self, name: &str) -> Option<PathBuf> {
        let value = self.env.get(OsStr::new(name)).filter(|v| !v.is_empty());
        value.map(PathBuf::from)
    }

    pub fn path(&self, name: &str, default: &str) -> PathBuf {
        self.given(name).unwrap_or_else(|| default.into())
    }

    pub fn run_file(&self, name: &str) -> PathBuf {
        self.run_dir.join(name)
    }

    pub fn worker_file(&self, name: &str) -> PathBuf {
        self.run_dir.join("workers").join(name)
    }

    pub fn has_link(&self, name: &str) -> bool {
        let links = self.path("CZ_TUNNEL_SYS_NET", "/sys/class/net");
        links.join(name).exists()
    }

    /// The USB host is there: the cable is in, and the port is not in Host mode.
    pub fn has_usb_host(&self) -> bool {
        let line = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
        let usb = self
            .path("CZ_TUNNEL_SYS_NET", "/sys/class/net")
            .join("usb0");
        if !usb.exists() || line(&usb.join("carrier")).trim() == "0" {
            return false;
        }
        let ports = super::files::names_in(&self.path("CZ_TUNNEL_SYS_UDC", "/sys/class/udc"));
        !ports.first().is_some_and(|port| {
            line(&port.join("state"))
                .trim()
                .eq_ignore_ascii_case("not attached")
        })
    }

    pub fn is_root(&self) -> bool {
        !faults::is_unprivileged(self) && (self.sandbox || cz_os::users::euid() == 0)
    }

    pub fn program_in_path(&self, name: &str) -> Option<String> {
        let folders = self.env.get(OsStr::new("PATH"))?;
        let mut programs = std::env::split_paths(folders).map(|folder| folder.join(name));
        let found = programs.find(|path| super::files::is_program(path))?;
        found.into_os_string().into_string().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folders_come_from_the_environment() {
        let none: [(&str, &str); 0] = [];
        let device = Device::new(none);
        assert!(!device.sandbox && !device.fake_net);
        assert_eq!(
            device.run_file("state.json"),
            Path::new("/run/cz-tunnel/state.json")
        );
        assert_eq!(device.var_dir, Path::new("/var/lib/cz-tunnel"));

        let device = Device::new([("CZ_TUNNEL_RUN_DIR", "/x/run"), ("CZ_TUNNEL_ETC_DIR", "")]);
        assert!(device.sandbox && device.fake_net);
        assert_eq!(device.worker_file("a"), Path::new("/x/run/workers/a"));
        assert_eq!(device.var_dir, Path::new("/x/var-lib-cz-tunnel"));
        assert_eq!(device.etc_dir, Path::new("/etc/cz-tunnel"));

        let device = Device::new([("CZ_TUNNEL_RUN_DIR", "/x/run"), ("CZ_TUNNEL_FAKE_NET", "0")]);
        assert!(device.sandbox && !device.fake_net);
    }
}
