//! Disk images that a computer sees as a USB drive.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{lchown, MetadataExt};
use std::path::{Path, PathBuf};

use cz_os::run::checked;
use cz_os::{files, out};

use super::{on, Device, Result, OWNER};

/// `f_mass_storage` inquiry payload (`%-8s%-16s%04x`): 8-byte vendor, 16-byte product, 4-byte rev.
pub const SCSI_INQUIRY: &str = "Kali    CardputerZero   0100";

pub struct Drive {
    /// The kernel opens this. For a user it is `file`, so a link that comes later changes nothing.
    path: PathBuf,
    _file: Option<File>,
    is_iso: bool,
    is_read_only: bool,
}

impl Drive {
    /// For root any image. For a user through `sudo` only their own file directly in `~/isos`.
    pub fn open(device: &Device, path: &Path, is_loot: bool) -> Result<Drive> {
        let is_iso = matches!(
            path.extension().and_then(OsStr::to_str),
            Some("iso" | "ISO")
        );
        let is_read_only = is_iso || !is_loot;
        let Some(user) = device.asking_user() else {
            if !path.is_file() {
                return Err(format!("ERROR: Image file not found: {}", path.display()));
            }
            let path = path.into();
            return Ok(Drive {
                path,
                _file: None,
                is_iso,
                is_read_only,
            });
        };
        let user = device.user(&user)?;
        let folder = user.home.join("isos");
        let name = path.file_name().filter(|_| path.parent() == Some(&folder));
        let name = name.ok_or_else(|| {
            format!(
                "ERROR: put the image in {}: {}",
                folder.display(),
                path.display()
            )
        })?;
        let shown = folder.join(name);
        let shown = shown.display();
        let file = files::open_below(&device.root, &folder.join(name))
            .map_err(|e| format!("ERROR: cannot open {shown}: {}", cz_os::plain(&e)))?;
        let what = file.metadata().map_err(on(path))?;
        if !what.is_file() {
            return Err(format!("ERROR: not a regular file: {shown}"));
        }
        if what.uid() != user.uid {
            return Err(format!("ERROR: {shown} does not belong to the user"));
        }
        let path = format!("/proc/self/fd/{}", file.as_raw_fd()).into();
        Ok(Drive {
            path,
            _file: Some(file),
            is_iso,
            is_read_only,
        })
    }
}

impl Device {
    pub fn add_drive(&self, drive: &Drive) -> Result {
        let folder = self.add("usb_f_mass_storage", "mass_storage.0")?;
        let lun = folder.join("lun.0");
        let flag = |is_on: bool| if is_on { "1" } else { "0" };
        self.write(&folder.join("stall"), "1")?;
        self.write(&lun.join("removable"), "1")?;
        self.write(&lun.join("cdrom"), flag(drive.is_iso))?;
        self.write(&lun.join("ro"), flag(drive.is_read_only))?;
        self.write(&lun.join("inquiry_string"), SCSI_INQUIRY)?;
        let image = lun.join("file");
        let line = [drive.path.as_os_str().as_bytes(), b"\n"].concat();
        fs::write(&image, line).map_err(on(&image))?;
        self.link("mass_storage.0")
    }

    /// An empty FAT32 image. The user makes it, not root, so a link that they left in their folder
    /// leads nowhere new.
    pub fn create_loot(&self, args: &[OsString]) -> Result {
        let size = args
            .first()
            .map_or("64".into(), |size| size.to_string_lossy());
        if !size.parse::<u32>().is_ok_and(|mb| mb > 0) {
            return Err(format!("ERROR: not a size in MB: {size}"));
        }
        let given = args.get(1).filter(|path| !path.is_empty());
        let asker = self.asking_user();
        let user = match (&asker, given) {
            (Some(user), _) => Some(user.as_str()),
            (None, None) => Some(OWNER),
            (None, Some(_)) => None,
        };
        let path = match given {
            Some(path) => path.into(),
            None => {
                let home = self.user(user.unwrap_or(OWNER))?.home;
                self.path(home.join(format!("isos/kali-loot-{size}m.img")))
            }
        };
        let shown = &path.to_string_lossy();
        if path.symlink_metadata().is_ok() {
            return Err(format!("ERROR: {shown} exists; move or delete it first"));
        }
        if files::program("mkfs.vfat").is_none() {
            return Err("ERROR: mkfs.vfat (dosfstools) not installed.".into());
        }
        let run = |argv: &[&str]| {
            let start = user.map(|user| ["runuser", "-u", user, "--"]);
            let done = checked(&[start.as_ref().map_or(&[][..], |start| start), argv].concat());
            done.then_some(())
                .ok_or_else(|| format!("ERROR: {} failed", argv[0]))
        };
        let folder = path
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty());
        let folder = folder.unwrap_or(Path::new(".")).to_string_lossy();
        run(&["install", "-d", "-m", "755", &folder])?;
        out::line(format!("Creating {size}MB FAT32 loot image at {shown} ..."));
        let made = run(&["truncate", "-s", &format!("{size}M"), shown])
            .and_then(|()| run(&["mkfs.vfat", "-F", "32", "-n", "KALILOOT", shown]));
        if made.is_err() {
            let _ = run(&["rm", "-f", shown]);
            return made;
        }
        if user.is_none() {
            if let Ok(owner) = self.user(OWNER) {
                let _ = lchown(&path, Some(owner.uid), Some(owner.gid));
            }
        }
        out::line(format!("Created FAT32 loot image: {shown}"));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scsi_inquiry_respects_f_mass_storage_vendor_and_product_fields() {
        assert_eq!(SCSI_INQUIRY.len(), 28);
        assert_eq!(&SCSI_INQUIRY[..8], "Kali    ");
        assert_eq!(&SCSI_INQUIRY[8..24], "CardputerZero   ");
        assert_eq!(&SCSI_INQUIRY[24..28], "0100");
        assert!(!SCSI_INQUIRY.contains("Flipper"));
    }
}
