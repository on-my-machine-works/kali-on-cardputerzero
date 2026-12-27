use std::fmt;
use std::io;
use std::path::Path;

pub const REFUSED: u8 = 1;
pub const FAILED: u8 = 2;
pub const NOT_INSTALLED: u8 = 3;
pub const CANCELLED: u8 = 4;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Told {
        why: String,
        code: u8,
    },
    Os {
        errno: i32,
        path: Option<String>,
    },
    /// SIGINT or SIGTERM came.
    Stopped,
}

impl Error {
    pub fn code(&self) -> u8 {
        match self {
            Error::Told { code, .. } => *code,
            Error::Os { .. } => REFUSED,
            Error::Stopped => CANCELLED,
        }
    }

    pub fn is_full_disk(&self) -> bool {
        matches!(
            self,
            Error::Os {
                errno: libc::ENOSPC | libc::EDQUOT,
                ..
            }
        )
    }
}

/// A wrong input or a wrong state.
pub fn refused<T>(why: impl Into<String>) -> Result<T> {
    Err(told(why, REFUSED))
}

/// A step on the system that failed.
pub fn failed<T>(why: impl Into<String>) -> Result<T> {
    Err(told(why, FAILED))
}

pub fn told(why: impl Into<String>, code: u8) -> Error {
    Error::Told {
        why: why.into(),
        code,
    }
}

/// Names the file of a failed `std::fs` call, for `map_err`.
pub fn on(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    |e| Error::Os {
        errno: e.raw_os_error().unwrap_or(libc::EIO),
        path: Some(path.display().to_string()),
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Os {
            errno: e.raw_os_error().unwrap_or(libc::EIO),
            path: None,
        }
    }
}

impl From<cz_os::Error> for Error {
    fn from(e: cz_os::Error) -> Self {
        match e {
            cz_os::Error::Stopped => Error::Stopped,
            cz_os::Error::Os(e) => e.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Told { why, .. } => f.write_str(why),
            Error::Os { errno, path } => {
                write!(f, "[Errno {errno}] {}", cz_os::strerror(*errno))?;
                match path {
                    Some(path) => write!(f, ": '{path}'"),
                    None => Ok(()),
                }
            }
            Error::Stopped => f.write_str("stopped by a signal"),
        }
    }
}
