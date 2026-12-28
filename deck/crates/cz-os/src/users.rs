//! Users and groups of this device.

use std::fs;
use std::path::{Path, PathBuf};

pub struct User {
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
}

pub fn euid() -> u32 {
    // SAFETY: it only returns a number.
    unsafe { libc::geteuid() }
}

fn entry(text: &str, name: &str) -> Option<Vec<String>> {
    let mut lines = text.lines().map(|line| line.split(':').map(str::to_string));
    lines.find_map(|fields| Some(fields.collect::<Vec<_>>()).filter(|f| f[0] == name))
}

pub fn user(name: &str) -> Option<User> {
    user_in(Path::new("/etc/passwd"), name)
}

pub fn user_in(passwd: &Path, name: &str) -> Option<User> {
    let fields = entry(&fs::read_to_string(passwd).ok()?, name)?;
    Some(User {
        uid: fields.get(2)?.parse().ok()?,
        gid: fields.get(3)?.parse().ok()?,
        home: fields.get(5)?.into(),
    })
}

pub fn group(name: &str) -> Option<u32> {
    entry(&fs::read_to_string("/etc/group").ok()?, name)?
        .get(2)?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_is_there() {
        let root = user("root").unwrap();
        assert_eq!((root.uid, root.gid, root.home), (0, 0, "/root".into()));
        assert_eq!(group("root"), Some(0));
        assert!(user("cz-no-such-user").is_none() && group("").is_none());
    }
}
