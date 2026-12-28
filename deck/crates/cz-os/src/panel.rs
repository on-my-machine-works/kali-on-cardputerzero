//! Tells the panel of each user that something changed, like `czctl reload`.

use std::fs::OpenOptions;
use std::io;
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use super::files::names_in;

const SOCKET: &str = "flipctl.sock";

pub fn reload() {
    for folder in names_in(Path::new("/run/user")) {
        let _ = say(&folder.join(SOCKET), b"reload\n");
    }
}

/// The socket belongs to the user, who can put a link there, fill it or never read from it. So
/// this follows no link and does not wait.
fn say(socket: &Path, line: &[u8]) -> io::Result<()> {
    let place = libc::O_PATH | libc::O_NOFOLLOW;
    let place = OpenOptions::new()
        .read(true)
        .custom_flags(place)
        .open(socket)?;
    let name = format!("/proc/self/fd/{}", place.as_raw_fd());
    // SAFETY: all zeros is a valid address, and the short name keeps the NUL at its end.
    let mut address: libc::sockaddr_un = unsafe { mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (to, from) in address.sun_path.iter_mut().zip(name.as_bytes()) {
        *to = *from as libc::c_char;
    }
    let is_done = |n: libc::ssize_t| {
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
    // SAFETY: the new descriptor has no other owner, and both buffers are valid for their length.
    unsafe {
        let fd = libc::socket(libc::AF_UNIX, kind, 0);
        is_done(fd as libc::ssize_t)?;
        let fd = OwnedFd::from_raw_fd(fd);
        let len = mem::size_of_val(&address) as libc::socklen_t;
        is_done(libc::connect(fd.as_raw_fd(), (&raw const address).cast(), len) as libc::ssize_t)?;
        is_done(libc::send(
            fd.as_raw_fd(),
            line.as_ptr().cast(),
            line.len(),
            libc::MSG_NOSIGNAL,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_panel_gets_the_line_and_a_full_one_does_not_block() {
        let folder = std::env::temp_dir().join(format!("cz-os-panel-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(SOCKET);
        assert!(say(&path, b"reload\n").is_err(), "no panel");
        let panel = UnixListener::bind(&path).unwrap();
        say(&path, b"reload\n").unwrap();
        let mut text = String::new();
        panel.accept().unwrap().0.read_to_string(&mut text).unwrap();
        assert_eq!(text, "reload\n");

        let start = Instant::now();
        // SAFETY: a listening socket. Only one connection may wait now.
        assert_eq!(unsafe { libc::listen(panel.as_raw_fd(), 0) }, 0);
        while say(&path, b"reload\n").is_ok() {}
        assert!(start.elapsed().as_secs() < 5);
        let link = folder.join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert_eq!(
            say(&link, b"x").unwrap_err().raw_os_error(),
            Some(libc::ECONNREFUSED)
        );
        std::fs::remove_dir_all(folder).unwrap();
    }
}
