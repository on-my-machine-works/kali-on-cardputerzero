//! Files that are always whole, also after a power cut or on a full disk.

use std::ffi::CString;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{Error, ErrorKind, Result, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{fchown, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Writes a new file next to the old one, and then takes its place. `finish` sets the mode and
/// the owner. Until then only this user can read it.
pub fn replace(
    path: &Path,
    content: &[u8],
    finish: impl FnOnce(&File) -> Result<()>,
) -> Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut turn = 0;
    let (mut file, temp) = loop {
        let temp = path.with_file_name(format!(".{name}.{}.{turn}", std::process::id()));
        let mut new = OpenOptions::new();
        new.write(true).create_new(true).mode(0o600);
        match new.open(&temp) {
            Ok(file) => break (file, temp),
            Err(e) if e.kind() == ErrorKind::AlreadyExists && turn < 100 => turn += 1,
            Err(e) => return Err(e),
        }
    };
    let done = file
        .write_all(content)
        .and_then(|()| finish(&file))
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&temp, path));
    if done.is_err() {
        let _ = fs::remove_file(&temp);
    }
    done
}

/// Like `replace`, with the mode and the owner of the old file, or with `mode` for a new one.
pub fn rewrite(path: &Path, content: &[u8], mode: u32) -> Result<()> {
    let old = fs::metadata(path).ok();
    replace(path, content, |file| {
        if let Some(old) = &old {
            let _ = fchown(file, Some(old.uid()), Some(old.gid()));
        }
        let mode = old.map_or(mode, |old| old.mode() & 0o7777);
        file.set_permissions(Permissions::from_mode(mode))
    })
}

pub fn make_dir(path: &Path, mode: u32) -> Result<()> {
    DirBuilder::new().recursive(true).mode(mode).create(path)?;
    // A folder that belongs to somebody else keeps its mode.
    let _ = fs::set_permissions(path, Permissions::from_mode(mode));
    Ok(())
}

pub fn sync_dir(path: &Path) {
    let _ = File::open(path).and_then(|dir| dir.sync_all());
}

pub fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Sorted by name, and empty when there is no folder.
pub fn names_in(folder: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut paths: Vec<_> = entries.map(|entry| entry.path()).collect();
    paths.sort();
    paths
}

pub fn is_program(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
}

pub fn program(name: &str) -> Option<PathBuf> {
    let folders = std::env::var_os("PATH")?;
    let mut paths = std::env::split_paths(&folders).map(|folder| folder.join(name));
    paths.find(|path| is_program(path))
}

/// Opens a file below `folder` for reading. No part of the way may be a link, and a FIFO does not
/// block, so what a user puts there cannot make root open something else.
pub fn open_below(folder: &Path, way: &Path) -> Result<File> {
    let mut at = File::open(folder)?;
    let mut parts = way.iter().filter(|part| *part != "/").peekable();
    while let Some(part) = parts.next() {
        let name = CString::new(part.as_bytes())?;
        let kind = if parts.peek().is_some() {
            libc::O_DIRECTORY
        } else {
            libc::O_NOCTTY
        };
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC | kind;
        // SAFETY: `name` ends with NUL, and the new descriptor has no other owner.
        at = unsafe {
            let fd = libc::openat(at.as_raw_fd(), name.as_ptr(), flags);
            if fd < 0 {
                return Err(Error::last_os_error());
            }
            File::from_raw_fd(fd)
        };
    }
    Ok(at)
}

/// The bytes that a user without root can still write on the file system of `path`.
pub fn free_space(path: &Path) -> Result<u64> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: a string that ends with NUL, and a plain value that the call fills in.
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        match libc::statvfs(path.as_ptr(), &mut stat) {
            0 => Ok(stat.f_bavail * stat.f_frsize),
            _ => Err(Error::last_os_error()),
        }
    }
}

/// All of a file as text, or nothing when it cannot be read.
pub fn text(path: impl AsRef<Path>) -> String {
    let bytes = fs::read(path).unwrap_or_default();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn first_line(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_string())
}
