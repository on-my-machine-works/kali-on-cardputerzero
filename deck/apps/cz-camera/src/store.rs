//! Photos and their sidecars in `~/captures/photos`, or in the active session. A photo `X.jpg` owns `X.json`
//! (tag, target, barcode) and `X.opus` (voice memo): the shared name is the link.
//!
//! Every file is written as `.tmp-<pid>-<n>` next to its place, synced, then renamed.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub const SLUG_MAX: usize = 16;
pub const VOICE_EXT: &str = "opus";
const EXTENSIONS: [&str; 4] = ["jpg", "json", VOICE_EXT, "wav"];
const TMP: &str = ".tmp-";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    #[default]
    None,
    Port,
    Cred,
    Rack,
}

impl Category {
    pub const ALL: [Category; 4] = [Self::None, Self::Port, Self::Cred, Self::Rack];

    pub fn label(self) -> &'static str {
        ["None", "Port", "Cred", "Rack"][self as usize]
    }

    fn is_none(&self) -> bool {
        *self == Self::None
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub kind: String,
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    #[serde(default, skip_serializing_if = "Category::is_none")]
    pub category: Category,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Link>,
}

impl Tag {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Barcode {
    #[serde(rename = "type")]
    pub symbology: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sidecar {
    #[serde(flatten)]
    pub tag: Tag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub barcode: Option<Barcode>,
}

#[derive(Debug, Default)]
pub enum Change {
    #[default]
    Nothing,
    Tag(Tag),
    Barcode(Barcode),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Details {
    pub side: Sidecar,
    pub voice: Option<f32>,
}

/// `YYYYMMDD-HHMMSS[_cat][_slug]`
pub fn base_name(stamp: &str, tag: &Tag) -> String {
    let mut name = stamp.to_string();
    if tag.category != Category::None {
        name.push('_');
        name.push_str(&tag.category.label().to_ascii_lowercase());
    }
    if !tag.slug.is_empty() {
        name.push('_');
        name.push_str(&tag.slug);
    }
    name
}

pub fn slug_char(c: char) -> Option<char> {
    let c = c.to_ascii_lowercase();
    (c.is_ascii_alphanumeric() || c == '-').then_some(c)
}

fn rename(from: &Path, to: &Path, flags: libc::c_uint) -> io::Result<()> {
    let path = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other);
    let (from, to) = (path(from)?, path(to)?);
    // SAFETY: both are C strings that outlive the call.
    let done = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            flags,
        )
    };
    if done == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn gone_is_fine(r: io::Result<()>) -> io::Result<()> {
    r.or_else(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(e)
        }
    })
}

#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
    held: Arc<File>,
}

fn directory(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

// Jobs and the separate JPEG engine must keep using the checked mount, even
// if a lock, rename or remount changes what the path in /home points to.
fn pinned(file: &File) -> PathBuf {
    PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        file.as_raw_fd()
    ))
}

impl Store {
    pub fn open() -> io::Result<Self> {
        #[cfg(debug_assertions)]
        if let Some(dir) = std::env::var_os("CZ_CAPTURES_DIR") {
            return Self::at(Path::new(&dir), None);
        }
        cz_hub::vault::check()?;
        Self::at(
            Path::new("/home/kali/captures"),
            cz_hub::session::active_session().as_deref(),
        )
    }

    fn at(captures: &Path, session: Option<&str>) -> io::Result<Self> {
        let root = directory(captures)?;
        let meta = root.metadata()?;
        if meta.mode() & 0o200 == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                cz_hub::vault::LOCKED,
            ));
        }
        let mut held = root;
        let parts = session.map(|name| ["sessions", name, "artifacts"]);
        for part in parts.iter().flatten().copied().chain(["photos"]) {
            let path = pinned(&held).join(part);
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => held.sync_all()?,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
            held = directory(&path)?;
        }
        let held = Arc::new(held);
        let photos = held.metadata()?;
        if photos.dev() != meta.dev() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if photos.mode() & 0o7777 != 0o700 {
            held.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self {
            dir: pinned(&held),
            held,
        })
    }

    pub fn same_directory(&self, other: &Self) -> bool {
        match (self.held.metadata(), other.held.metadata()) {
            (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
            _ => false,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self, base: &str, ext: &str) -> PathBuf {
        self.dir.join(format!("{base}.{ext}"))
    }

    pub fn temp(&self) -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        self.dir.join(format!("{TMP}{}-{n}", std::process::id()))
    }

    /// Remove unfinished files: this process's on exit, and at start those of a
    /// camera that was killed or lost power.
    pub fn sweep(&self, mine: bool) {
        let me = std::process::id().to_string();
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let Some((pid, seq)) = name
                .to_str()
                .and_then(|n| n.strip_prefix(TMP))
                .and_then(|n| n.split_once('-'))
            else {
                continue;
            };
            if pid.parse::<u32>().is_err() || seq.parse::<u32>().is_err() {
                continue;
            }
            if pid == me || (!mine && !Path::new("/proc").join(pid).exists()) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    fn sync_dir(&self) -> io::Result<()> {
        self.held.sync_all()
    }

    pub fn write_temp(
        &self,
        fill: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<PathBuf> {
        let tmp = self.temp();
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        let done = if cz_kit::shutdown::exiting() {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            fill(&mut f).and_then(|()| f.sync_all())
        };
        if let Err(e) = done {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(tmp)
    }

    fn taken(&self, base: &str) -> bool {
        EXTENSIONS
            .iter()
            .any(|ext| fs::symlink_metadata(self.path(base, ext)).is_ok())
    }

    /// Give the finished photo `tmp` its name, or the next free one, and never replace
    /// a file. Returns the name it got, and whether its sidecar could be written too.
    pub fn publish(
        &self,
        tmp: &Path,
        base: &str,
        side: &Sidecar,
    ) -> io::Result<(String, io::Result<()>)> {
        let mut name = base.to_string();
        for n in 2..1000 {
            if !self.taken(&name) {
                match rename(tmp, &self.path(&name, "jpg"), libc::RENAME_NOREPLACE) {
                    Ok(()) => {
                        let synced = self.sync_dir();
                        let noted = if *side == Sidecar::default() {
                            Ok(())
                        } else {
                            self.write_side(&name, side, false)
                        };
                        return Ok((name, synced.and(noted)));
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => {
                        let _ = fs::remove_file(tmp);
                        return Err(e);
                    }
                }
            }
            name = format!("{base}-{n}");
        }
        let _ = fs::remove_file(tmp);
        Err(io::ErrorKind::AlreadyExists.into())
    }

    /// Put `tmp` in place of a sidecar, as long as its photo is still there.
    fn commit_side(&self, tmp: &Path, base: &str, ext: &str, replace: bool) -> io::Result<()> {
        let flags = if replace { 0 } else { libc::RENAME_NOREPLACE };
        let done = fs::symlink_metadata(self.path(base, "jpg"))
            .and_then(|_| rename(tmp, &self.path(base, ext), flags));
        if done.is_err() {
            let _ = fs::remove_file(tmp);
        }
        done.and_then(|()| self.sync_dir())
    }

    fn write_side(&self, base: &str, side: &Sidecar, replace: bool) -> io::Result<()> {
        if *side == Sidecar::default() {
            gone_is_fine(fs::remove_file(self.path(base, "json")))?;
            return self.sync_dir();
        }
        let mut text = serde_json::to_vec_pretty(side)?;
        text.push(b'\n');
        let tmp = self.write_temp(|f| f.write_all(&text))?;
        self.commit_side(&tmp, base, "json", replace)
    }

    fn read_side(&self, base: &str) -> io::Result<Option<Sidecar>> {
        let path = self.path(base, "json");
        let file = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if !file.metadata()?.is_file() || file.metadata()?.len() > 1024 * 1024 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Some(serde_json::from_reader(io::BufReader::new(file))?))
    }

    pub fn change(&self, base: &str, change: Change) -> io::Result<Sidecar> {
        let old = self.read_side(base)?;
        let replace = old.is_some();
        let mut side = old.unwrap_or_default();
        match change {
            Change::Nothing => return Ok(side),
            Change::Tag(tag) => side.tag = tag,
            Change::Barcode(code) => side.barcode = Some(code),
        }
        self.write_side(base, &side, replace)?;
        Ok(side)
    }

    pub fn list(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.starts_with('.') && !n.contains(char::is_control))
            .filter_map(|n| n.strip_suffix(".jpg").map(str::to_string))
            .collect();
        names.sort_unstable_by(|a, b| b.cmp(a));
        names
    }

    pub fn details(&self, base: &str) -> Details {
        let voice = [VOICE_EXT, "wav"]
            .iter()
            .find_map(|ext| crate::voice::seconds(&self.path(base, ext)));
        Details {
            side: self.read_side(base).ok().flatten().unwrap_or_default(),
            voice,
        }
    }

    /// Delete a photo and everything that belongs to it. The photo goes first, so a
    /// failure cannot leave it without its notes.
    pub fn delete(&self, base: &str) -> io::Result<()> {
        for ext in EXTENSIONS {
            gone_is_fine(fs::remove_file(self.path(base, ext)))?;
        }
        self.sync_dir()
    }

    pub fn delete_voice(&self, base: &str) -> io::Result<()> {
        for ext in [VOICE_EXT, "wav"] {
            gone_is_fine(fs::remove_file(self.path(base, ext)))?;
        }
        self.sync_dir()
    }

    pub fn save_voice(&self, base: &str, pcm: &[i16], replace: bool) -> io::Result<()> {
        let tmp = self.write_temp(|f| crate::voice::encode(f.as_raw_fd(), pcm))?;
        self.commit_side(&tmp, base, VOICE_EXT, replace)?;
        gone_is_fine(fs::remove_file(self.path(base, "wav")))
    }

    pub fn load_voice(&self, base: &str) -> io::Result<Vec<i16>> {
        let open = |ext| crate::voice::open(&self.path(base, ext));
        let file = open(VOICE_EXT).or_else(|_| open("wav"))?;
        crate::voice::decode(file.as_raw_fd())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("cz-camera-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        Store::at(&dir, None).unwrap()
    }

    fn photo(store: &Store, base: &str, side: &Sidecar) -> String {
        let tmp = store.write_temp(|f| f.write_all(b"jpeg")).unwrap();
        let (name, noted) = store.publish(&tmp, base, side).unwrap();
        noted.unwrap();
        name
    }

    fn files(store: &Store) -> Vec<String> {
        let mut v: Vec<_> = fs::read_dir(store.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    fn port(slug: &str) -> Tag {
        Tag {
            category: Category::Port,
            slug: slug.into(),
            target: None,
        }
    }

    #[test]
    fn rejects_redirected_and_locked_directories() {
        let s = scratch("redirect");
        let base = s.dir().join("..");
        let path = base.join("photos");
        fs::rename(&path, base.join("other")).unwrap();
        std::os::unix::fs::symlink("other", &path).unwrap();
        assert!(Store::at(&base, None).is_err());
        let session = Store::at(&base, Some("ops-1")).unwrap();
        assert!(base.join("sessions/ops-1/artifacts/photos").is_dir());
        assert!(session.same_directory(&Store::at(&base, Some("ops-1")).unwrap()));
        assert!(!session.same_directory(&s));
        fs::create_dir(base.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink("../elsewhere", base.join("sessions/ops-2")).unwrap();
        assert!(Store::at(&base, Some("ops-2")).is_err());
        fs::set_permissions(&base, fs::Permissions::from_mode(0o500)).unwrap();
        assert_eq!(
            Store::at(&base, None).unwrap_err().to_string(),
            cz_hub::vault::LOCKED
        );
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn only_owned_temps_and_valid_sidecars_are_replaced() {
        let s = scratch("collision");
        photo(&s, "x", &Sidecar::default());
        fs::write(s.path("x", "json"), "damaged").unwrap();
        assert!(s.change("x", Change::Tag(port("new"))).is_err());
        let tmp = s.write_temp(|_| Ok(())).unwrap();
        assert!(s.commit_side(&tmp, "x", "json", false).is_err());
        assert_eq!(fs::read_to_string(s.path("x", "json")).unwrap(), "damaged");
        assert!(!tmp.exists());
    }

    #[test]
    fn names_carry_the_tag() {
        assert_eq!(
            base_name("20261221-101500", &Tag::default()),
            "20261221-101500"
        );
        assert_eq!(
            base_name("20261221-101500", &port("")),
            "20261221-101500_port"
        );
        assert_eq!(
            base_name("20261221-101500", &port("2f-idf")),
            "20261221-101500_port_2f-idf"
        );
        let slug = Tag {
            slug: "lab".into(),
            ..Tag::default()
        };
        assert_eq!(base_name("20261221-101500", &slug), "20261221-101500_lab");
        assert_eq!(
            "2F-/. é_".chars().filter_map(slug_char).collect::<String>(),
            "2f-"
        );
    }

    #[test]
    fn files_are_private_and_a_photo_is_never_replaced() {
        let s = scratch("publish");
        let side = Sidecar {
            tag: port("a"),
            barcode: None,
        };
        assert_eq!(photo(&s, "x", &side), "x");
        assert_eq!(photo(&s, "x", &Sidecar::default()), "x-2", "same second");
        // A memo or a note left by itself keeps its name too.
        fs::write(s.path("y", "opus"), b"").unwrap();
        assert_eq!(photo(&s, "y", &Sidecar::default()), "y-2");
        assert_eq!(
            files(&s),
            ["x-2.jpg", "x.jpg", "x.json", "y-2.jpg", "y.opus"],
            "no empty sidecar, no .tmp"
        );
        assert_eq!(fs::metadata(s.dir()).unwrap().mode() & 0o777, 0o700);
        for f in ["x.jpg", "x.json"] {
            assert_eq!(
                fs::metadata(s.dir().join(f)).unwrap().mode() & 0o777,
                0o600,
                "{f}"
            );
        }
        assert_eq!(s.list(), ["y-2", "x-2", "x"]);
    }

    #[test]
    fn a_sidecar_keeps_what_a_change_does_not_name() {
        let s = scratch("side");
        photo(&s, "x", &Sidecar::default());
        let code = Barcode {
            symbology: "QR-Code".into(),
            text: "10.0.0.1\n\"é\"".into(),
        };
        s.change("x", Change::Barcode(code.clone())).unwrap();
        s.change("x", Change::Tag(port("idf"))).unwrap();
        assert_eq!(
            s.read_side("x").unwrap().unwrap(),
            Sidecar {
                tag: port("idf"),
                barcode: Some(code)
            }
        );
        let text: serde_json::Value =
            serde_json::from_slice(&fs::read(s.path("x", "json")).unwrap()).unwrap();
        assert_eq!(text["category"], "port");
        assert_eq!(text["barcode"]["type"], "QR-Code");
        assert!(text.get("target").is_none());
    }

    #[test]
    fn a_note_for_a_deleted_photo_leaves_nothing() {
        let s = scratch("orphan");
        assert!(s.change("gone", Change::Tag(port("x"))).is_err());
        assert!(files(&s).is_empty());
    }

    #[test]
    fn delete_takes_every_sidecar_and_only_those() {
        let s = scratch("delete");
        for base in ["x", "x-2"] {
            photo(
                &s,
                base,
                &Sidecar {
                    tag: port("a"),
                    barcode: None,
                },
            );
            fs::write(s.path(base, "opus"), b"").unwrap();
            fs::write(s.path(base, "wav"), b"").unwrap();
        }
        s.delete_voice("x-2").unwrap();
        s.delete("x").unwrap();
        assert_eq!(files(&s), ["x-2.jpg", "x-2.json"]);
    }

    #[test]
    fn sweep_removes_unfinished_files_but_not_those_of_a_running_camera() {
        let s = scratch("sweep");
        photo(&s, "x", &Sidecar::default());
        let mine = s.temp();
        fs::write(&mine, b"").unwrap();
        fs::write(s.dir().join(".tmp-999999999-0"), b"").unwrap();
        fs::write(s.dir().join(".tmp-1-0"), b"").unwrap(); // init always runs
        s.sweep(true);
        assert_eq!(files(&s), [".tmp-1-0", ".tmp-999999999-0", "x.jpg"]);
        s.sweep(false);
        assert_eq!(files(&s), [".tmp-1-0", "x.jpg"]);
        assert!(s.write_temp(|_| Err(io::Error::other("full"))).is_err());
        assert_eq!(
            files(&s),
            [".tmp-1-0", "x.jpg"],
            "a failed write cleans up after itself"
        );
    }
}
