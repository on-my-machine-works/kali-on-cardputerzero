//! What `cz-vault` and `cz-tunnel` need from the system in the same way.

pub mod child;
pub mod signals;

use std::io;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug)]
pub enum Error {
    /// SIGTERM, SIGHUP or SIGINT came.
    Stopped,
    Os(io::Error),
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Os(e)
    }
}

pub fn strerror(errno: i32) -> String {
    let text = io::Error::from_raw_os_error(errno).to_string();
    match text.rfind(" (os error ") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_error_number_has_the_text_of_the_system() {
        assert_eq!(super::strerror(libc::ENOENT), "No such file or directory");
    }
}
