//! Checked system calls on open folders, so that a link swapped into a path is not followed.

use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::error::{os_error, Error, Result};

/// `FS_IMMUTABLE_FL` of `linux/fs.h`, which the `libc` crate does not have.
const FS_IMMUTABLE_FL: libc::c_long = 0x10;
const READ: libc::c_int = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// The calls that a test can watch or make fail.
#[cfg_attr(not(test), allow(dead_code))]
pub enum Call<'a> {
    Sync(RawFd),
    Unlink(&'a CStr),
    SetTimes,
    Space,
}

#[cfg(test)]
pub mod seam {
    use super::{Call, Result};
    use std::cell::RefCell;

    type Hook = Box<dyn FnMut(&Call) -> Result<()>>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub fn with<T>(hook: impl FnMut(&Call) -> Result<()> + 'static, work: impl FnOnce() -> T) -> T {
        HOOK.with_borrow_mut(|h| *h = Some(Box::new(hook)));
        let out = work();
        HOOK.with_borrow_mut(|h| *h = None);
        out
    }

    pub fn at(call: Call) -> Result<()> {
        HOOK.with_borrow_mut(|h| h.as_mut().map_or(Ok(()), |hook| hook(&call)))
    }
}

#[cfg(not(test))]
mod seam {
    #[inline(always)]
    pub fn at(_: super::Call) -> super::Result<()> {
        Ok(())
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub mode: u32,
    pub nlink: u64,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub atime: (i64, i64),
    pub mtime: (i64, i64),
    pub ctime: (i64, i64),
}

/// Changes when the file does.
pub type Signature = (u64, u64, u64, (i64, i64), (i64, i64));

impl Stat {
    fn kind(&self) -> u32 {
        self.mode & libc::S_IFMT
    }

    pub fn is_dir(&self) -> bool {
        self.kind() == libc::S_IFDIR
    }

    pub fn is_file(&self) -> bool {
        self.kind() == libc::S_IFREG
    }

    pub fn is_link(&self) -> bool {
        self.kind() == libc::S_IFLNK
    }

    pub fn signature(&self) -> Signature {
        (self.dev, self.ino, self.size, self.mtime, self.ctime)
    }

    pub fn same_file(&self, other: &Stat) -> bool {
        (self.dev, self.ino) == (other.dev, other.ino)
    }
}

// The widths of these fields differ between aarch64 and x86_64.
#[allow(clippy::unnecessary_cast)]
fn stat_from(st: &libc::stat) -> Stat {
    Stat {
        dev: st.st_dev as u64,
        ino: st.st_ino as u64,
        mode: st.st_mode,
        nlink: st.st_nlink as u64,
        uid: st.st_uid,
        gid: st.st_gid,
        size: st.st_size as u64,
        atime: (st.st_atime as i64, st.st_atime_nsec as i64),
        mtime: (st.st_mtime as i64, st.st_mtime_nsec as i64),
        ctime: (st.st_ctime as i64, st.st_ctime_nsec as i64),
    }
}

fn errno() -> i32 {
    io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

/// Repeats a call that a signal cut short. The signal itself counts at the next `signals::check`.
fn retry(mut call: impl FnMut() -> libc::c_int) -> Result<libc::c_int, i32> {
    loop {
        match call() {
            -1 if errno() == libc::EINTR => {}
            -1 => return Err(errno()),
            n => return Ok(n),
        }
    }
}

fn named(done: Result<libc::c_int, i32>, name: &CStr) -> Result<()> {
    done.map(drop).map_err(|e| os_error(e, name))
}

fn plain(done: Result<libc::c_int, i32>) -> Result<()> {
    Ok(done.map(drop).map_err(io::Error::from_raw_os_error)?)
}

pub fn cstr(path: impl AsRef<OsStr>) -> Result<CString> {
    CString::new(path.as_ref().as_bytes())
        .map_err(|_| io::Error::from_raw_os_error(libc::EINVAL).into())
}

pub fn open_at(at: RawFd, name: &CStr, flags: libc::c_int, mode: u32) -> Result<OwnedFd> {
    // SAFETY: `name` ends with NUL, and the new descriptor has no other owner.
    let fd = retry(|| unsafe { libc::openat(at, name.as_ptr(), flags, mode) });
    let fd = fd.map_err(|e| os_error(e, name))?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub fn open(path: &Path, flags: libc::c_int, mode: u32) -> Result<OwnedFd> {
    open_at(libc::AT_FDCWD, &cstr(path)?, flags | libc::O_CLOEXEC, mode)
}

/// For reading, and never through a link or a FIFO that waits.
pub fn open_file_at(at: RawFd, name: &CStr) -> Result<OwnedFd> {
    open_at(at, name, READ | libc::O_NONBLOCK, 0)
}

pub fn folder_at(at: RawFd, name: &CStr) -> Result<OwnedFd> {
    open_at(at, name, READ | libc::O_DIRECTORY, 0)
}

pub fn folder(path: &Path) -> Result<OwnedFd> {
    folder_at(libc::AT_FDCWD, &cstr(path)?)
}

pub fn stat_at(at: RawFd, name: &CStr) -> Result<Stat> {
    let mut st = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `st` is only read after the call filled it in.
    unsafe {
        let nofollow = libc::AT_SYMLINK_NOFOLLOW;
        let done = retry(|| libc::fstatat(at, name.as_ptr(), st.as_mut_ptr(), nofollow));
        named(done, name)?;
        Ok(stat_from(st.assume_init_ref()))
    }
}

pub fn lstat(path: &Path) -> Result<Stat> {
    stat_at(libc::AT_FDCWD, &cstr(path)?)
}

pub fn fstat(fd: RawFd) -> Result<Stat> {
    let mut st = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `st` is only read after the call filled it in.
    unsafe {
        plain(retry(|| libc::fstat(fd, st.as_mut_ptr())))?;
        Ok(stat_from(st.assume_init_ref()))
    }
}

struct Listing(*mut libc::DIR);

impl Drop for Listing {
    fn drop(&mut self) {
        // SAFETY: an open stream that nothing else closes.
        unsafe { libc::closedir(self.0) };
    }
}

pub fn list(dir: RawFd) -> Result<Vec<CString>> {
    // A descriptor of its own, because `closedir` closes it and the position is shared by `dup`.
    let own = open_at(dir, c".", READ | libc::O_DIRECTORY, 0)?;
    // SAFETY: the stream takes over the descriptor when `fdopendir` succeeds.
    let stream = unsafe { libc::fdopendir(own.as_raw_fd()) };
    if stream.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    std::mem::forget(own);
    let stream = Listing(stream);
    let mut names = Vec::new();
    loop {
        // SAFETY: the stream is open. An entry is copied before the next call.
        unsafe {
            *libc::__errno_location() = 0;
            let entry = libc::readdir(stream.0);
            if entry.is_null() {
                match errno_or_end() {
                    None => break,
                    Some(e) => return Err(io::Error::from_raw_os_error(e).into()),
                }
            }
            let name = CStr::from_ptr((*entry).d_name.as_ptr());
            if name != c"." && name != c".." {
                names.push(name.to_owned());
            }
        }
    }
    names.sort();
    Ok(names)
}

fn errno_or_end() -> Option<i32> {
    // SAFETY: the location of `errno` of this thread.
    let e = unsafe { *libc::__errno_location() };
    (e != 0).then_some(e)
}

pub fn mkdir_at(at: RawFd, name: &CStr, mode: u32) -> Result<()> {
    // SAFETY: `name` ends with NUL.
    named(
        retry(|| unsafe { libc::mkdirat(at, name.as_ptr(), mode) }),
        name,
    )
}

/// Whether the folder is new.
pub fn mkdir_if_missing(at: RawFd, name: &CStr, mode: u32) -> Result<bool> {
    match mkdir_at(at, name, mode) {
        Ok(()) => Ok(true),
        Err(e) if e.errno() == Some(libc::EEXIST) => Ok(false),
        Err(e) => Err(e),
    }
}

pub fn unlink_at(at: RawFd, name: &CStr) -> Result<()> {
    seam::at(Call::Unlink(name))?;
    // SAFETY: `name` ends with NUL.
    named(
        retry(|| unsafe { libc::unlinkat(at, name.as_ptr(), 0) }),
        name,
    )
}

pub fn rmdir_at(at: RawFd, name: &CStr) -> Result<()> {
    // SAFETY: `name` ends with NUL.
    named(
        retry(|| unsafe { libc::unlinkat(at, name.as_ptr(), libc::AT_REMOVEDIR) }),
        name,
    )
}

pub fn unlink_if_there(path: &Path) -> Result<()> {
    match unlink_at(libc::AT_FDCWD, &cstr(path)?) {
        Err(e) if !e.is_missing() => Err(e),
        _ => Ok(()),
    }
}

pub fn rename_at(from: RawFd, name: &CStr, to: RawFd, new: &CStr) -> Result<()> {
    // SAFETY: both names end with NUL.
    named(
        retry(|| unsafe { libc::renameat(from, name.as_ptr(), to, new.as_ptr()) }),
        name,
    )
}

pub fn symlink_at(target: &CStr, at: RawFd, name: &CStr) -> Result<()> {
    // SAFETY: both names end with NUL.
    named(
        retry(|| unsafe { libc::symlinkat(target.as_ptr(), at, name.as_ptr()) }),
        name,
    )
}

pub fn readlink_at(at: RawFd, name: &CStr) -> Result<CString> {
    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: `buf` is valid for its length.
    let n = unsafe { libc::readlinkat(at, name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        return Err(os_error(errno(), name));
    }
    buf.truncate(n as usize);
    cstr(OsStr::from_bytes(&buf))
}

/// Gives a file that has no name one. Fails with `EEXIST` when the name is taken.
pub fn name_file(fd: RawFd, at: RawFd, name: &CStr) -> Result<()> {
    let from = fd_path(fd);
    let follow = libc::AT_SYMLINK_FOLLOW;
    // SAFETY: both names end with NUL.
    let done =
        retry(|| unsafe { libc::linkat(libc::AT_FDCWD, from.as_ptr(), at, name.as_ptr(), follow) });
    named(done, name)
}

fn fd_path(fd: RawFd) -> CString {
    CString::new(format!("/proc/self/fd/{fd}")).expect("digits have no NUL")
}

pub fn chown_at(at: RawFd, name: &CStr, uid: u32, gid: u32) -> Result<()> {
    let nofollow = libc::AT_SYMLINK_NOFOLLOW;
    // SAFETY: `name` ends with NUL.
    named(
        retry(|| unsafe { libc::fchownat(at, name.as_ptr(), uid, gid, nofollow) }),
        name,
    )
}

pub fn fchown(fd: RawFd, uid: u32, gid: u32) -> Result<()> {
    // SAFETY: plain values.
    plain(retry(|| unsafe { libc::fchown(fd, uid, gid) }))
}

pub fn fchmod(fd: RawFd, mode: u32) -> Result<()> {
    // SAFETY: plain values.
    plain(retry(|| unsafe { libc::fchmod(fd, mode) }))
}

pub fn set_times(fd: RawFd, st: &Stat) -> Result<()> {
    seam::at(Call::SetTimes)?;
    let time = |(sec, nsec): (i64, i64)| libc::timespec {
        tv_sec: sec as libc::time_t,
        tv_nsec: nsec as _,
    };
    let times = [time(st.atime), time(st.mtime)];
    // SAFETY: `times` is the pair that the call reads.
    plain(retry(|| unsafe { libc::futimens(fd, times.as_ptr()) }))
}

pub fn fsync(fd: RawFd) -> Result<()> {
    seam::at(Call::Sync(fd))?;
    // SAFETY: plain value.
    plain(retry(|| unsafe { libc::fsync(fd) }))
}

pub fn syncfs(fd: RawFd) -> Result<()> {
    // SAFETY: plain value.
    plain(retry(|| unsafe { libc::syncfs(fd) }))
}

/// Writes nothing new, but the next read comes from the disk.
pub fn drop_cache(fd: RawFd) {
    // SAFETY: plain values. It is only advice.
    unsafe { libc::posix_fadvise(fd, 0, 0, libc::POSIX_FADV_DONTNEED) };
}

pub fn read(fd: RawFd, buf: &mut [u8]) -> Result<usize> {
    loop {
        // SAFETY: `buf` is valid for its length.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n >= 0 {
            return Ok(n as usize);
        }
        if errno() != libc::EINTR {
            return Err(io::Error::last_os_error().into());
        }
    }
}

pub fn write_all(fd: RawFd, mut data: &[u8]) -> Result<()> {
    while !data.is_empty() {
        // SAFETY: `data` is valid for its length.
        let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        match n {
            -1 if errno() == libc::EINTR => {}
            -1 => return Err(io::Error::last_os_error().into()),
            0 => return Err(io::Error::from_raw_os_error(libc::EIO).into()),
            n => data = &data[n as usize..],
        }
    }
    Ok(())
}

pub fn rewind(fd: RawFd) -> Result<()> {
    // SAFETY: plain values.
    if unsafe { libc::lseek(fd, 0, libc::SEEK_SET) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

pub fn overwrite(fd: RawFd, size: u64, mut after: impl FnMut(RawFd) -> Result<()>) -> Result<()> {
    let zeros = vec![0u8; size.min(super::MIB) as usize];
    rewind(fd)?;
    let mut left = size;
    while left > 0 {
        let n = left.min(super::MIB);
        write_all(fd, &zeros[..n as usize])?;
        left -= n;
        after(fd)?;
    }
    Ok(())
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Space {
    pub total: u64,
    pub used: u64,
    pub free: u64,
}

#[allow(clippy::unnecessary_cast)]
fn space_from(fs: &libc::statvfs) -> Space {
    let bytes = |blocks: libc::fsblkcnt_t| blocks as u64 * fs.f_frsize as u64;
    Space {
        total: bytes(fs.f_blocks),
        used: bytes(fs.f_blocks - fs.f_bfree),
        free: bytes(fs.f_bavail),
    }
}

pub fn space(path: &Path) -> Result<Space> {
    let path = cstr(path)?;
    let mut fs = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `fs` is only read after the call filled it in.
    unsafe {
        named(
            retry(|| libc::statvfs(path.as_ptr(), fs.as_mut_ptr())),
            &path,
        )?;
        Ok(space_from(fs.assume_init_ref()))
    }
}

pub fn space_of(fd: RawFd) -> Result<Space> {
    seam::at(Call::Space)?;
    let mut fs = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `fs` is only read after the call filled it in.
    unsafe {
        plain(retry(|| libc::fstatvfs(fd, fs.as_mut_ptr())))?;
        Ok(space_from(fs.assume_init_ref()))
    }
}

/// Reserves the blocks, or only sets the size on a filesystem that cannot do that.
pub fn allocate(fd: RawFd, size: u64) -> Result<()> {
    let size = size as libc::off_t;
    // SAFETY: plain values. The call returns the error instead of setting `errno`.
    match unsafe { libc::posix_fallocate(fd, 0, size) } {
        0 => Ok(()),
        // SAFETY: plain values.
        libc::EOPNOTSUPP | libc::EINVAL => plain(retry(|| unsafe { libc::ftruncate(fd, size) })),
        e => Err(io::Error::from_raw_os_error(e).into()),
    }
}

/// A read lease. The kernel gives one only on a file that nobody has open for writing, and a
/// program that opens the file for writing later breaks it.
pub fn lease(fd: RawFd) -> bool {
    // SAFETY: plain values.
    unsafe { libc::fcntl(fd, libc::F_SETLEASE, libc::F_RDLCK) == 0 }
}

pub fn lease_holds(fd: RawFd) -> bool {
    // SAFETY: plain values.
    unsafe { libc::fcntl(fd, libc::F_GETLEASE) == libc::F_RDLCK }
}

pub fn immutable(fd: RawFd) -> Result<bool> {
    Ok(inode_flags(fd)? & FS_IMMUTABLE_FL != 0)
}

fn inode_flags(fd: RawFd) -> Result<libc::c_long> {
    // The kernel writes an `int` here, although the request is defined with a `long`.
    // The other half has to be zero before the call.
    let mut flags: libc::c_long = 0;
    // SAFETY: `flags` is at least as large as what the call writes.
    plain(retry(|| unsafe {
        libc::ioctl(fd, libc::FS_IOC_GETFLAGS, &mut flags)
    }))?;
    Ok(flags)
}

/// An immutable mountpoint rejects even root writers and cannot be replaced by the owner of
/// the parent when the encrypted filesystem is absent.
pub fn set_immutable(fd: RawFd, on: bool) -> Result<()> {
    let old = inode_flags(fd)?;
    let flags = if on {
        old | FS_IMMUTABLE_FL
    } else {
        old & !FS_IMMUTABLE_FL
    };
    // SAFETY: `flags` is at least as large as what the call reads.
    plain(retry(|| unsafe {
        libc::ioctl(fd, libc::FS_IOC_SETFLAGS, &flags)
    }))?;
    if immutable(fd)? != on {
        return Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP).into());
    }
    Ok(())
}

pub fn mount(source: &CStr, on: RawFd, kind: &CStr, flags: u64, data: &CStr) -> Result<(), i32> {
    let target = fd_path(on);
    // SAFETY: all the strings end with NUL.
    let done = unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            kind.as_ptr(),
            flags as libc::c_ulong,
            data.as_ptr().cast(),
        )
    };
    if done == 0 {
        Ok(())
    } else {
        Err(errno())
    }
}

pub fn unmount(path: &Path, detach: bool) -> Result<(), i32> {
    let path = cstr(path).map_err(|_| libc::EINVAL)?;
    let flags = libc::UMOUNT_NOFOLLOW | if detach { libc::MNT_DETACH } else { 0 };
    // SAFETY: `path` ends with NUL.
    if unsafe { libc::umount2(path.as_ptr(), flags) } == 0 {
        Ok(())
    } else {
        Err(errno())
    }
}

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0; N];
    // SAFETY: `out` is valid for its length. Requests of up to 256 bytes are not cut short.
    if unsafe { libc::getrandom(out.as_mut_ptr().cast(), N, 0) } != N as isize {
        return Err(io::Error::last_os_error().into());
    }
    Ok(out)
}

pub fn is_root() -> bool {
    // SAFETY: always succeeds.
    unsafe { libc::geteuid() == 0 }
}

pub fn effective_ids() -> (u32, u32) {
    // SAFETY: both always succeed.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

pub fn user_ids(name: &CStr) -> Option<(u32, u32)> {
    let mut buf = vec![0u8; 16384];
    let mut user = MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    // SAFETY: `user` is only read when `found` says that the call filled it in.
    unsafe {
        libc::getpwnam_r(
            name.as_ptr(),
            user.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut found,
        );
        (!found.is_null()).then(|| ((*found).pw_uid, (*found).pw_gid))
    }
}

/// Root works as `(uid, gid)` for as long as this lives, so that a link swapped in on either
/// side reaches nothing that this user could not reach.
pub struct ActAs(Option<(Vec<libc::gid_t>, libc::gid_t)>);

impl ActAs {
    pub fn user((uid, gid): (u32, u32)) -> Result<Self> {
        if !is_root() {
            return Ok(Self(None));
        }
        let check = |done| match done {
            0 => Ok(()),
            _ => Err(Error::from(io::Error::last_os_error())),
        };
        // SAFETY: `groups` is valid for the length that the kernel gave.
        unsafe {
            let n = libc::getgroups(0, std::ptr::null_mut());
            let mut groups = vec![0; usize::try_from(n).unwrap_or(0)];
            let n = libc::getgroups(groups.len() as libc::c_int, groups.as_mut_ptr());
            groups.truncate(usize::try_from(n).unwrap_or(0));
            let back = Self(Some((groups, libc::getegid())));
            check(libc::setgroups(0, std::ptr::null()))?;
            check(libc::setegid(gid))?;
            check(libc::seteuid(uid))?;
            Ok(back)
        }
    }
}

impl Drop for ActAs {
    fn drop(&mut self) {
        if let Some((groups, gid)) = &self.0 {
            // SAFETY: the real user is still root, and `groups` is valid for its length.
            unsafe {
                libc::seteuid(0);
                libc::setegid(*gid);
                libc::setgroups(groups.len() as _, groups.as_ptr());
            }
        }
    }
}

pub fn if_there<T>(done: Result<T>) -> Result<Option<T>> {
    match done {
        Ok(x) => Ok(Some(x)),
        Err(e) if e.is_missing() => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn exists_at(at: RawFd, name: &CStr) -> Result<bool, Error> {
    Ok(if_there(stat_at(at, name))?.is_some())
}
