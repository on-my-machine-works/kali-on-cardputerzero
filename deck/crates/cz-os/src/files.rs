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
    let _ = sync_dir_checked(path);
}

pub fn sync_dir_checked(path: &Path) -> Result<()> {
    let dir = File::open(path)?;
    match dir.sync_all() {
        Ok(()) => Ok(()),
        Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) => Ok(()),
        Err(e) => Err(e),
    }
}

pub fn syncfs_checked(path: &Path) -> Result<()> {
    let dir = File::open(path)?;
    // SAFETY: `dir` is an open file descriptor.
    let rc = unsafe { libc::syncfs(dir.as_raw_fd()) };
    if rc == 0 {
        return Ok(());
    }
    let err = Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::ENOSYS | libc::EINVAL | libc::EBADF) => sync_dir_checked(path),
        _ => Err(err),
    }
}

pub fn publish_dir_atomic(stage: &Path, target: &Path) -> Result<()> {
    sync_dir_checked(stage)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.is_dir() => {
            let stage_c = CString::new(stage.as_os_str().as_bytes())?;
            let target_c = CString::new(target.as_os_str().as_bytes())?;
            // SAFETY: both paths are NUL-terminated C strings.
            let rc = unsafe {
                libc::renameat2(
                    libc::AT_FDCWD,
                    stage_c.as_ptr(),
                    libc::AT_FDCWD,
                    target_c.as_ptr(),
                    libc::RENAME_EXCHANGE,
                )
            };
            if rc == 0 {
                sync_dir_checked(parent)?;
                let _ = fs::remove_dir_all(stage);
                return Ok(());
            }
            let err = Error::last_os_error();
            if !matches!(err.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) {
                return Err(err);
            }
            let old = target.with_extension(format!("old.{}", std::process::id()));
            let _ = fs::remove_dir_all(&old);
            fs::rename(target, &old)?;
            if let Err(e) = fs::rename(stage, target) {
                let _ = fs::rename(&old, target);
                return Err(e);
            }
            sync_dir_checked(parent)?;
            let _ = fs::remove_dir_all(&old);
            Ok(())
        }
        Ok(_) => {
            files_remove_any(target)?;
            fs::rename(stage, target)?;
            sync_dir_checked(parent)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            fs::rename(stage, target)?;
            sync_dir_checked(parent)
        }
        Err(e) => Err(e),
    }
}

fn files_remove_any(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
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

pub fn open_parent_below(folder: &Path, way: &Path) -> Result<(File, CString)> {
    let parts: Vec<_> = way
        .iter()
        .filter(|part| *part != "/" && *part != ".")
        .collect();
    let Some((&leaf, parents)) = parts.split_last() else {
        return Err(Error::from_raw_os_error(libc::EINVAL));
    };
    if leaf == ".." || parents.contains(&"..".as_ref()) {
        return Err(Error::from_raw_os_error(libc::ELOOP));
    }
    let mut at = File::open(folder)?;
    for part in parents {
        let name = CString::new(part.as_bytes())?;
        // openat(O_NOFOLLOW | O_DIRECTORY) can return ENOTDIR for a symlink; fstatat preserves ELOOP.
        // SAFETY: `at` is an open directory fd, `name` is NUL-terminated, `st` is zeroed.
        unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            if libc::fstatat(
                at.as_raw_fd(),
                name.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            ) != 0
            {
                return Err(Error::last_os_error());
            }
            if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK {
                return Err(Error::from_raw_os_error(libc::ELOOP));
            }
            if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
                return Err(Error::from_raw_os_error(libc::ENOTDIR));
            }
            let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_DIRECTORY;
            let fd = libc::openat(at.as_raw_fd(), name.as_ptr(), flags);
            if fd < 0 {
                return Err(Error::last_os_error());
            }
            at = File::from_raw_fd(fd);
        }
    }
    Ok((at, CString::new(leaf.as_bytes())?))
}

/// Opens a file below `folder` for reading. No part of the way may be a link, and a FIFO does not
/// block, so what a user puts there cannot make root open something else.
pub fn open_below(folder: &Path, way: &Path) -> Result<File> {
    let (parent, leaf) = open_parent_below(folder, way)?;
    let flags =
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY;
    // SAFETY: `parent` is an open directory fd and `leaf` is NUL-terminated.
    unsafe {
        let fd = libc::openat(parent.as_raw_fd(), leaf.as_ptr(), flags);
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        Ok(File::from_raw_fd(fd))
    }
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
