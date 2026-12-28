//! Files that are always whole, also after a power cut or on a full disk.

use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{ErrorKind, Result, Write};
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
