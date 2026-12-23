use std::io;
use std::net::SocketAddr;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "administrator rights are needed to read {0} directly; restart OpenRescue as administrator, \
         or work from a disk image"
    )]
    NeedsAdministrator(String),
    #[error(
        "no ADB server answered at {addr} ({source}). Install Android SDK Platform-Tools and start \
         the server (`adb start-server`), then try again"
    )]
    AdbServerUnavailable { addr: SocketAddr, source: io::Error },
    /// The server or device refused a request and said why.
    #[error("ADB refused the request: {0}")]
    Adb(String),
    #[error("unexpected ADB response: {0}")]
    Protocol(String),
    #[error("the ADB connection closed before the operation finished")]
    Disconnected,
    #[error("ADB did not respond in time")]
    Timeout,
    #[error("{0} already exists on the device and was not overwritten")]
    RemoteExists(String),
    #[error("{0} was not found on the device, or cannot be read")]
    RemoteNotFound(String),
    #[error("not a usable path or identifier: {0}")]
    InvalidInput(String),
    #[error(transparent)]
    Core(#[from] rescue_core::Error),
}

impl Error {
    /// True when the operation failed only for lack of rights.
    pub fn is_permission_error(&self) -> bool {
        match self {
            Self::NeedsAdministrator(_) => true,
            Self::Core(rescue_core::Error::Io(e)) => e.kind() == io::ErrorKind::PermissionDenied,
            _ => false,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Core(e.into())
    }
}
