use std::ffi::CStr;
use std::fmt;
use std::io;
use std::path::Path;

pub const REFUSED: u8 = 1;
pub const WRONG_PASSPHRASE: u8 = 3;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsError {
    pub errno: i32,
    pub path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Refused(String),
    WrongPassphrase,
    /// SIGTERM, SIGHUP or SIGINT. The panel closes its prompt without a message on this one.
    Stopped,
    Os(OsError),
}

impl Error {
    pub fn code(&self) -> u8 {
        match self {
            Error::WrongPassphrase => WRONG_PASSPHRASE,
            _ => REFUSED,
        }
    }

    pub fn errno(&self) -> Option<i32> {
        match self {
            Error::Os(e) => Some(e.errno),
            _ => None,
        }
    }

    pub fn is_missing(&self) -> bool {
        self.errno() == Some(libc::ENOENT)
    }
}

pub fn refused<T>(why: impl Into<String>) -> Result<T> {
    Err(Error::Refused(why.into()))
}

pub fn os_error(errno: i32, path: &CStr) -> Error {
    Error::Os(OsError {
        errno,
        path: Some(path.to_string_lossy().into_owned()),
    })
}

/// Names the file of a failed `std::fs` call, for `map_err`.
pub fn on(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    |e| {
        Error::Os(OsError {
            errno: e.raw_os_error().unwrap_or(libc::EIO),
            path: Some(path.display().to_string()),
        })
    }
}

pub fn strerror(errno: i32) -> String {
    let text = io::Error::from_raw_os_error(errno).to_string();
    match text.rfind(" (os error ") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Os(OsError {
            errno: e.raw_os_error().unwrap_or(libc::EIO),
            path: None,
        })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Refused(why) => f.write_str(why),
            Error::WrongPassphrase => f.write_str("wrong passphrase"),
            Error::Stopped => f.write_str("stopped"),
            Error::Os(OsError { errno, path }) => {
                write!(f, "[Errno {errno}] {}", strerror(*errno))?;
                match path {
                    Some(path) => write!(f, ": '{path}'"),
                    None => Ok(()),
                }
            }
        }
    }
}
