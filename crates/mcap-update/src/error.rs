use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;

/// Errors with user-presentable `Display` messages (the installer shows them verbatim).
#[derive(Debug)]
pub enum Error {
    /// DNS failure, refused connection, timeout: most likely no internet.
    Offline(String),
    /// The repository has no published (non-draft, non-prerelease) release yet.
    NoRelease,
    /// The release exists but is missing an asset required by the contract.
    MissingAsset(&'static str),
    /// Release metadata could not be understood.
    BadRelease(String),
    /// Unexpected HTTP status or protocol failure.
    Http(String),
    /// Downloaded bytes do not match `MCAP.exe.sha256`.
    Checksum { expected: String, actual: String },
    /// Filesystem / OS failure with context.
    Io(String, std::io::Error),
    /// Windows API failure with context.
    Os(String),
    /// The user cancelled.
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Offline(d) => write!(f, "Could not reach GitHub. Check your internet connection. ({d})"),
            Error::NoRelease => write!(f, "No MCAP release has been published yet."),
            Error::MissingAsset(a) => write!(f, "The latest release is missing {a}."),
            Error::BadRelease(d) => write!(f, "Unexpected release data: {d}"),
            Error::Http(d) => write!(f, "Download failed: {d}"),
            Error::Checksum { expected, actual } => write!(
                f,
                "Downloaded file failed verification (expected SHA-256 {expected}, got {actual})."
            ),
            Error::Io(ctx, e) => write!(f, "{ctx}: {e}"),
            Error::Os(d) => write!(f, "{d}"),
            Error::Cancelled => write!(f, "Cancelled."),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(_, e) => Some(e),
            _ => None,
        }
    }
}

/// Attach context to an `io::Result`.
pub(crate) trait IoContext<T> {
    fn ctx(self, what: impl FnOnce() -> String) -> Result<T>;
}

impl<T> IoContext<T> for std::io::Result<T> {
    fn ctx(self, what: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|e| Error::Io(what(), e))
    }
}

#[cfg(windows)]
impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        Error::Os(format!("Windows error {:#010x}: {}", e.code().0, e.message()))
    }
}
