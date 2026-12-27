//! `cz-vault status`. It needs no root, and never tells that a wipe PIN is set.

use std::fmt::Write;
use std::os::fd::AsRawFd;
use std::path::PathBuf;

use super::adopt;
use super::config::{Container, Env};
use super::error::Result;
use super::mounts;
use super::sys::{self, Space};
use super::MIB;

#[derive(Debug)]
pub struct Status {
    state: &'static str,
    container: String,
    external: bool,
    mountpoint: PathBuf,
    mounted: bool,
    size: Option<u64>,
    usage: Option<Space>,
    lock_with_screen: bool,
    ram_captures: usize,
    adopted_captures: usize,
}

fn state_of(open: bool, size: Option<u64>, explicit: bool) -> &'static str {
    match (open, size) {
        (true, _) => "unlocked",
        (false, Some(_)) => "locked",
        (false, None) if explicit => "missing",
        (false, None) => "unconfigured",
    }
}

/// On unless the newest setting says `off`. An earlier release had another folder for it.
fn lock_with_screen(env: &Env) -> bool {
    let mut newest = None;
    for folder in ["czctl", "flipctl"] {
        let path = env.home().join(".config").join(folder).join("vault_lock");
        let flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW;
        let read = || {
            let file = sys::open(&path, flags, 0).ok()?;
            let st = sys::fstat(file.as_raw_fd()).ok()?;
            let mut buf = [0; 16];
            let n = sys::read(file.as_raw_fd(), &mut buf).ok()?;
            st.is_file()
                .then(|| (st.mtime, buf[..n].trim_ascii() != b"off"))
        };
        if let Some((time, on)) = read() {
            if newest.is_none_or(|(before, _)| time > before) {
                newest = Some((time, on));
            }
        }
    }
    newest.is_none_or(|(_, on)| on)
}

impl Status {
    pub fn now(env: &Env, container: Container) -> Result<Self> {
        let size = sys::lstat(container.path.as_ref())
            .ok()
            .filter(|st| st.is_file());
        let size = size.map(|st| st.size);
        let mountpoint = env.target();
        let dev = mounts::mapping();
        let mounted = mounts::mounts_of(dev)?.contains(&mountpoint);
        Ok(Self {
            state: state_of(dev.is_some(), size, container.explicit),
            external: container.external(),
            container: container.path,
            mounted,
            size,
            usage: mounted.then(|| sys::space(&mountpoint).ok()).flatten(),
            mountpoint,
            lock_with_screen: lock_with_screen(env),
            ram_captures: adopt::ram_captures(env),
            adopted_captures: adopt::adopted_captures(env),
        })
    }

    pub fn json(&self) -> String {
        let size = self.size.map_or("null".into(), |n| n.to_string());
        let usage = self.usage.map_or("null".into(), |s| {
            format!(
                "{{\"total_bytes\": {}, \"used_bytes\": {}, \"free_bytes\": {}}}",
                s.total, s.used, s.free
            )
        });
        format!(
            "{{\"state\": \"{}\", \"container\": {}, \"backing_present\": {}, \"external\": {}, \
             \"mountpoint\": {}, \"mounted\": {}, \"size_bytes\": {size}, \"usage\": {usage}, \
             \"lock_with_screen\": {}, \"ram_captures\": {}, \"adopted_captures\": {}}}\n",
            self.state,
            quoted(&self.container),
            self.size.is_some(),
            self.external,
            quoted(&self.mountpoint.to_string_lossy()),
            self.mounted,
            self.lock_with_screen,
            self.ram_captures,
            self.adopted_captures,
        )
    }

    pub fn text(&self) -> String {
        let at = self.mountpoint.display();
        let mut out = format!("Vault: {}\n", self.state);
        if self.state == "unconfigured" {
            return out + &format!("{at} is not encrypted.\n");
        }
        out += &match self.size {
            None => format!("Container: {} (missing or USB unplugged)\n", self.container),
            Some(size) => format!("Container: {} ({} MiB)\n", self.container, size / MIB),
        };
        if let Some(Space { used, total, .. }) = self.usage {
            out += &format!("Used: {} of {} MiB in {at}\n", used / MIB, total / MIB);
        }
        out += &format!(
            "Lock with Screen: {}\n",
            if self.lock_with_screen { "on" } else { "off" }
        );
        for (what, count) in [
            ("Captures in RAM", self.ram_captures),
            (
                "Moved from RAM since the last unlock",
                self.adopted_captures,
            ),
        ] {
            if count > 0 {
                out += &format!("{what}: {count}\n");
            }
        }
        out
    }
}

/// A JSON string in plain ASCII.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            ' '..='~' => out.push(c),
            c => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out + "\""
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, UNIX_EPOCH};

    use super::super::testing::Temp;
    use super::*;

    fn sample() -> Status {
        Status {
            state: "unlocked",
            container: "/media/kali/USB/vault.img".into(),
            external: true,
            mountpoint: "/home/kali/captures".into(),
            mounted: true,
            size: Some(256 * MIB), // not-a-panel-dimension
            usage: Some(Space {
                total: 230 * MIB,
                used: 5 * MIB + 1,
                free: 200 * MIB,
            }),
            lock_with_screen: true,
            ram_captures: 0,
            adopted_captures: 0,
        }
    }

    #[test]
    fn the_state_follows_from_the_mapping_and_the_file() {
        for (open, size, explicit, want) in [
            (false, None, false, "unconfigured"),
            (false, None, true, "missing"),
            (false, Some(MIB), false, "locked"),
            (false, Some(MIB), true, "locked"),
            (true, Some(MIB), false, "unlocked"),
            (true, None, true, "unlocked"),
        ] {
            assert_eq!(state_of(open, size, explicit), want);
        }
    }

    #[test]
    fn json_has_the_same_bytes_as_before() {
        assert_eq!(
            sample().json(),
            "{\"state\": \"unlocked\", \"container\": \"/media/kali/USB/vault.img\", \
             \"backing_present\": true, \"external\": true, \"mountpoint\": \
             \"/home/kali/captures\", \"mounted\": true, \"size_bytes\": 268435456, \"usage\": \
             {\"total_bytes\": 241172480, \"used_bytes\": 5242881, \"free_bytes\": 209715200}, \
             \"lock_with_screen\": true, \"ram_captures\": 0, \"adopted_captures\": 0}\n"
        );
        let none = Status {
            state: "unconfigured",
            mounted: false,
            size: None,
            usage: None,
            lock_with_screen: false,
            ..sample()
        };
        assert_eq!(
            none.json(),
            "{\"state\": \"unconfigured\", \"container\": \"/media/kali/USB/vault.img\", \
             \"backing_present\": false, \"external\": true, \"mountpoint\": \
             \"/home/kali/captures\", \"mounted\": false, \"size_bytes\": null, \"usage\": null, \
             \"lock_with_screen\": false, \"ram_captures\": 0, \"adopted_captures\": 0}\n"
        );
    }

    #[test]
    fn json_strings_are_escaped_as_ascii() {
        assert_eq!(
            quoted("/a/ü\"\\\u{7f}😀"),
            r#""/a/\u00fc\"\\\u007f\ud83d\ude00""#
        );
    }

    #[test]
    fn text_shows_only_what_there_is() {
        assert_eq!(
            sample().text(),
            "Vault: unlocked\nContainer: /media/kali/USB/vault.img (256 MiB)\n\
             Used: 5 of 230 MiB in /home/kali/captures\nLock with Screen: on\n"
        );
        let status = Status {
            state: "missing",
            size: None,
            usage: None,
            lock_with_screen: false,
            ram_captures: 2,
            adopted_captures: 3,
            ..sample()
        };
        assert_eq!(
            status.text(),
            "Vault: missing\nContainer: /media/kali/USB/vault.img (missing or USB unplugged)\n\
             Lock with Screen: off\nCaptures in RAM: 2\nMoved from RAM since the last unlock: 3\n"
        );
        let status = Status {
            state: "unconfigured",
            ..sample()
        };
        assert_eq!(
            status.text(),
            "Vault: unconfigured\n/home/kali/captures is not encrypted.\n"
        );
    }

    #[test]
    fn lock_with_screen_is_on_until_the_newest_setting_is_off() {
        let temp = Temp::new("status-pref");
        let env = Env::with(&[("CZ_VAULT_HOME", &temp.path(""))]);
        assert!(lock_with_screen(&env));
        for (folder, on, time) in [
            ("flipctl", false, 100),
            ("czctl", true, 200),
            ("flipctl", false, 300),
        ] {
            let path = temp.dir(&format!(".config/{folder}")).join("vault_lock");
            fs::write(&path, if on { "on\n" } else { "off\n" }).unwrap();
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(time))
                .unwrap();
            assert_eq!(lock_with_screen(&env), on, "{folder} at {time}");
        }
    }
}
