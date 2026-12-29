//! Files that are always whole, also after a power cut or on a full disk.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{fchown, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub use cz_os::files::{first_line, is_program, names_in, sync_dir};
use cz_os::{files, signals, users};

use super::device::Device;
use super::error::{on, refused, Result};
use super::faults;

/// Longer input is not a profile or a key.
const LONGEST_INPUT: u64 = 1 << 20;

pub fn make_dir(path: &Path, mode: u32) -> Result<()> {
    files::make_dir(path, mode).map_err(on(path))
}

fn make_parent(path: &Path, mode: u32) -> Result<()> {
    match path.parent() {
        Some(parent) if !parent.is_dir() => {
            make_dir(parent, if mode & 0o077 == 0 { 0o700 } else { 0o755 })
        }
        _ => Ok(()),
    }
}

/// Writes a new file next to the old one, and then takes its place.
pub fn replace(path: &Path, content: &[u8], mode: u32, group: Option<&str>) -> Result<()> {
    make_parent(path, mode)?;
    let finish = |file: &File| {
        let mut mode = mode;
        if let Some(group) = group.filter(|_| users::euid() == 0) {
            let gid = users::group(group);
            if gid.is_none() || fchown(file, Some(0), gid).is_err() {
                mode = 0o600;
            }
        }
        file.set_permissions(Permissions::from_mode(mode))
    };
    files::replace(path, content, finish).map_err(on(path))
}

/// Needs no free block and no new inode when the file is there and is long enough.
fn write_in_place(path: &Path, content: &[u8], mode: u32) -> Result<()> {
    if path.is_symlink() {
        remove(path)?;
    }
    make_parent(path, mode)?;
    let write = || {
        let mut file = OpenOptions::new();
        file.write(true).create(true).truncate(false).mode(mode);
        let mut file = file.custom_flags(libc::O_NOFOLLOW).open(path)?;
        file.write_all(content)?;
        file.set_len(content.len() as u64)?;
        file.sync_all()?;
        file.set_permissions(Permissions::from_mode(mode))
    };
    write().map_err(on(path))
}

pub fn remove(path: &Path) -> Result<()> {
    files::remove(path).map_err(on(path))
}

/// All of the input as text, when it is not too long.
pub fn read_input(from: impl Read, what: &str) -> Result<String> {
    let mut bytes = Vec::new();
    let mut from = from.take(LONGEST_INPUT + 1);
    from.read_to_end(&mut bytes).map_err(on(what.as_ref()))?;
    if bytes.len() as u64 > LONGEST_INPUT {
        return refused(format!("{what} is longer than 1 MiB"));
    }
    match String::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(_) => refused(format!("{what} is not UTF-8 text")),
    }
}

/// Who may own a file that is read for somebody else.
#[derive(Clone, Copy)]
pub enum Owner {
    Anybody,
    Only(u32),
    RootOr(u32),
}

/// The text of a file, or `None` when there is no plain file. A link is followed.
pub fn read_file(path: &Path) -> Result<Option<String>> {
    read_plain(path, 0, Owner::Anybody)
}

/// Never follows a link, and checks the open file, so that nobody can swap it in between.
pub fn read_checked(path: &Path, owner: Owner) -> Result<Option<String>> {
    read_plain(path, libc::O_NOFOLLOW, owner)
}

pub fn read_profile(path: &Path, run: &Path) -> Result<Option<String>> {
    let profiles = run.join("profiles");
    if !path.starts_with(&profiles) {
        return read_file(path);
    }
    if path.parent() != Some(&profiles) {
        return refused("Expected a runtime profile name");
    }
    let mut dir = run.to_owned();
    let mut held = Vec::new();
    for next in ["profiles", path.file_name().and_then(OsStr::to_str).unwrap_or_default()] {
        let fd = OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(&dir).map_err(on(path))?;
        let meta = fd.metadata().map_err(on(path))?;
        if meta.uid() != users::euid() || meta.mode() & 0o022 != 0 {
            return refused("Unsafe runtime profile directory");
        }
        dir = PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd())).join(next);
        held.push(fd);
    }
    let uid = users::user("kali").map_or(users::euid(), |u| u.uid);
    read_checked(&dir, Owner::RootOr(uid))
}

fn read_plain(path: &Path, flags: i32, owner: Owner) -> Result<Option<String>> {
    let mut open = OpenOptions::new();
    // A FIFO must not block here.
    open.read(true).custom_flags(flags | libc::O_NONBLOCK);
    let file = match open.open(path) {
        Ok(file) => file,
        Err(e) => {
            return match e.raw_os_error() {
                Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP | libc::ENXIO) => Ok(None),
                _ => Err(on(path)(e)),
            };
        }
    };
    let about = file.metadata().map_err(on(path))?;
    if !about.is_file() {
        return Ok(None);
    }
    let is_allowed = match owner {
        Owner::Anybody => true,
        Owner::Only(uid) => about.uid() == uid,
        Owner::RootOr(uid) => about.uid() == uid || about.uid() == 0,
    };
    let shown = path.display().to_string();
    if !is_allowed {
        return refused(format!("{shown} belongs to another user"));
    }
    read_input(file, &shown).map(Some)
}

impl Device {
    /// Only one `cz-tunnel` changes things at a time, until it closes this file. `None` when
    /// another one does it now and `wait` is false. From here on, a signal does not end the
    /// process by itself.
    pub fn lock(&self, wait: bool) -> Result<Option<File>> {
        signals::install()?;
        make_dir(&self.run_dir, 0o755)?;
        let path = self.run_file(".lock");
        let mut open = OpenOptions::new();
        open.read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o644);
        let file = open.open(&path).map_err(on(&path))?;
        let how = libc::LOCK_EX | if wait { 0 } else { libc::LOCK_NB };
        loop {
            signals::check()?;
            // SAFETY: the descriptor is open.
            if unsafe { libc::flock(file.as_raw_fd(), how) } == 0 {
                return Ok(Some(file));
            }
            match std::io::Error::last_os_error() {
                e if e.kind() == ErrorKind::WouldBlock => return Ok(None),
                e if e.kind() == ErrorKind::Interrupted => {}
                e => return Err(on(&path)(e)),
            }
        }
    }

    /// A signal waits until `work` is done, and the hooks run without the lock.
    pub fn locked<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let lock = self.lock(true)?;
        let done = signals::uninterrupted(work);
        drop(lock);
        self.tell();
        done
    }

    pub fn write(&self, path: &Path, content: &str, mode: u32) -> Result<()> {
        faults::write(self, path)?;
        replace(path, content.as_bytes(), mode, None)
    }

    /// For the shims of the user. With a password in it, only the group `netdev` can read it.
    pub fn write_shim(&self, name: &str, content: &str, has_login: bool) -> Result<()> {
        let path = self.run_file(name);
        faults::write(self, &path)?;
        let (mode, group) = if has_login {
            (0o640, Some("netdev"))
        } else {
            (0o644, None)
        };
        replace(&path, content.as_bytes(), mode, group)
    }

    /// For a file that keeps the device closed. It must also work when `/run` is full.
    pub fn write_anyway(&self, path: &Path, content: &str, mode: u32) -> Result<()> {
        match self.write(path, content, mode) {
            Err(e) if e.is_full_disk() => write_in_place(path, content.as_bytes(), mode),
            done => done,
        }
    }

    pub fn write_worker(&self, name: &str, content: &str, mode: u32) -> Result<String> {
        let path = self.worker_file(name);
        self.write(&path, content, mode)?;
        Ok(path.display().to_string())
    }
}

/// The files of a session in `/run/cz-tunnel`, for a rollback. They are small, and some hold keys.
pub struct Snapshot(Vec<(PathBuf, Saved)>);

enum Saved {
    Dir(u32),
    Link(PathBuf),
    File(Vec<u8>, u32),
}

/// These do not belong to a session.
const KEPT: [&str; 6] = [
    "profiles",
    ".lock",
    ".net_ops.jsonl",
    ".fake-portal-watcher.pid",
    ".fake_net_state.json",
    ".fake_net_failed_once",
];

fn is_kept(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| KEPT.contains(&name))
}

fn collect(path: PathBuf, saved: &mut Vec<(PathBuf, Saved)>) {
    let Ok(about) = fs::symlink_metadata(&path) else {
        return;
    };
    let mode = about.mode() & 0o7777;
    if about.is_dir() {
        let inside = names_in(&path);
        saved.push((path, Saved::Dir(mode)));
        inside.into_iter().for_each(|path| collect(path, saved));
    } else if about.is_symlink() {
        saved.extend(fs::read_link(&path).map(|to| (path, Saved::Link(to))));
    } else if about.is_file() {
        saved.extend(fs::read(&path).map(|content| (path, Saved::File(content, mode))));
    }
}

impl Snapshot {
    pub fn take(root: &Path) -> Snapshot {
        let mut saved = Vec::new();
        let paths = names_in(root).into_iter().filter(|path| !is_kept(path));
        paths.for_each(|path| collect(path, &mut saved));
        Snapshot(saved)
    }

    /// Removes what came later, too.
    pub fn put_back(&self, root: &Path) -> Result<()> {
        for path in names_in(root).into_iter().filter(|path| !is_kept(path)) {
            let _ = if path.is_dir() && !path.is_symlink() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
        }
        for (path, saved) in &self.0 {
            match saved {
                Saved::Dir(mode) => make_dir(path, *mode)?,
                Saved::File(content, mode) => replace(path, content, *mode, None)?,
                Saved::Link(to) => std::os::unix::fs::symlink(to, path).map_err(on(path))?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temp::Temp;
    use std::os::unix::fs::symlink;

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    #[test]
    fn a_new_file_takes_the_place_of_the_old_one() {
        let temp = Temp::new("replace");
        let path = temp.0.join("sub/state.json");
        replace(&path, b"one", 0o600, None).unwrap();
        assert_eq!((mode(&path), mode(path.parent().unwrap())), (0o600, 0o700));
        symlink("/etc/passwd", temp.0.join("link")).unwrap();
        replace(&temp.0.join("link"), b"two", 0o644, None).unwrap();
        assert!(!temp.0.join("link").is_symlink());
        assert_eq!(names_in(&temp.0.join("sub")).len(), 1);

        let folder = temp.0.join("sub");
        assert!(replace(&folder, b"x", 0o600, None).is_err());
        assert_eq!(names_in(&temp.0).len(), 2, "no temporary file stays");
    }

    #[test]
    fn writing_in_place_keeps_the_inode_and_never_follows_a_link() {
        let temp = Temp::new("in-place");
        let path = temp.0.join("nftables.conf");
        fs::write(&path, "a long old text").unwrap();
        let before = fs::metadata(&path).unwrap().ino();
        write_in_place(&path, b"new", 0o600).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(
            (fs::metadata(&path).unwrap().ino(), mode(&path)),
            (before, 0o600)
        );

        let other = temp.0.join("other");
        fs::write(&other, "other").unwrap();
        symlink(&other, temp.0.join("link")).unwrap();
        write_in_place(&temp.0.join("link"), b"new", 0o600).unwrap();
        assert_eq!(fs::read(&other).unwrap(), b"other");
        assert_eq!(fs::read(temp.0.join("link")).unwrap(), b"new");
    }

    #[test]
    fn only_a_plain_file_of_the_right_user_is_read() {
        let temp = Temp::new("checked");
        let me = users::euid();
        let key = temp.0.join("key");
        fs::write(&key, "text").unwrap();
        let text = |path: &Path, owner| read_checked(path, owner);
        assert_eq!(text(&key, Owner::Only(me)).unwrap().unwrap(), "text");
        assert_eq!(text(&key, Owner::RootOr(me)).unwrap().unwrap(), "text");
        assert!(text(&key, Owner::Only(me + 1)).is_err());
        assert!(text(&key, Owner::RootOr(me + 1)).is_err() || me == 0);
        assert!(text(Path::new("/etc/passwd"), Owner::RootOr(me))
            .unwrap()
            .is_some());

        symlink(&key, temp.0.join("link")).unwrap();
        let fifo = temp.0.join("fifo");
        let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid C string.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        for other in ["link", "fifo", "none"] {
            assert_eq!(
                text(&temp.0.join(other), Owner::Anybody).unwrap(),
                None,
                "{other}"
            );
        }
        assert_eq!(text(&temp.0, Owner::Anybody).unwrap(), None);

        fs::write(&key, vec![b'x'; LONGEST_INPUT as usize + 1]).unwrap();
        assert!(text(&key, Owner::Anybody)
            .unwrap_err()
            .to_string()
            .contains("1 MiB"));
        fs::write(&key, [0xff]).unwrap();
        assert!(text(&key, Owner::Anybody)
            .unwrap_err()
            .to_string()
            .contains("UTF-8"));
    }

    #[test]
    fn a_snapshot_brings_back_files_links_and_modes() {
        let temp = Temp::new("snapshot");
        let run = temp.0.as_path();
        make_dir(&run.join("workers"), 0o711).unwrap();
        replace(&run.join("workers/wg0.conf"), b"key", 0o600, None).unwrap();
        replace(&run.join("proxy.env"), b"env", 0o640, None).unwrap();
        symlink("x", run.join("resolv.conf")).unwrap();
        make_dir(&run.join("profiles"), 0o700).unwrap();
        replace(&run.join("profiles/a.json"), b"1", 0o600, None).unwrap();

        let snapshot = Snapshot::take(run);
        fs::remove_dir_all(run.join("workers")).unwrap();
        fs::remove_file(run.join("resolv.conf")).unwrap();
        replace(&run.join("proxy.env"), b"new", 0o644, None).unwrap();
        replace(&run.join("nftables.conf"), b"new", 0o600, None).unwrap();
        replace(&run.join("profiles/a.json"), b"2", 0o600, None).unwrap();
        snapshot.put_back(run).unwrap();

        assert_eq!(fs::read(run.join("workers/wg0.conf")).unwrap(), b"key");
        assert_eq!(mode(&run.join("workers")), 0o711);
        assert_eq!(mode(&run.join("workers/wg0.conf")), 0o600);
        assert_eq!(mode(&run.join("proxy.env")), 0o640);
        assert_eq!(
            fs::read_link(run.join("resolv.conf")).unwrap(),
            Path::new("x")
        );
        assert!(!run.join("nftables.conf").exists());
        assert_eq!(fs::read(run.join("profiles/a.json")).unwrap(), b"2");
    }
}

#[cfg(test)]
mod promotion {
    use super::*;
    #[test]
    fn rejects_replaced_profiles() {
        let dir = std::env::temp_dir().join(format!("promotion-{}",std::process::id()));
        let folder = dir.join("profiles");
        fs::create_dir_all(&folder).unwrap();
        for d in [&dir, &folder] { fs::set_permissions(d,Permissions::from_mode(0o700)).unwrap(); }
        let path = folder.join("example.json");
        fs::write(&path,"ok").unwrap();
        assert_eq!(read_profile(&path,&dir).unwrap().unwrap(),"ok");
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("/etc/passwd",&path).unwrap();
        assert!(read_profile(&path,&dir).unwrap().is_none());
        fs::set_permissions(&folder,Permissions::from_mode(0o777)).unwrap();
        assert!(read_profile(&path,&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
