use std::path::PathBuf;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("cancelled")]
    Cancelled,
    #[error("read of {len} bytes at offset {offset} is outside the source")]
    OutOfBounds { offset: u64, len: usize },
    #[error("not a valid {format}: {reason}")]
    Invalid {
        format: &'static str,
        reason: String,
    },
    #[error("not supported: {0}")]
    Unsupported(String),
    #[error("{0} is on the storage being recovered; choose a different drive")]
    DestinationOnSource(PathBuf),
    #[error("verification failed after writing {0}")]
    VerifyFailed(PathBuf),
}

impl Error {
    /// A read failed here, but the device is still there, so reading elsewhere
    /// can succeed. False when it was unplugged or has no medium.
    pub fn is_bad_read(&self) -> bool {
        let Self::Io(e) = self else {
            return false;
        };
        // Not ready, device does not exist, no such device, medium changed, no
        // medium, not connected.
        #[cfg(windows)]
        const GONE: [i32; 6] = [21, 55, 433, 1110, 1112, 1167];
        // ENXIO, ENODEV, ENOMEDIUM on Linux.
        #[cfg(not(windows))]
        const GONE: [i32; 3] = [6, 19, 123];
        e.kind() != std::io::ErrorKind::NotConnected
            && e.raw_os_error().is_none_or(|c| !GONE.contains(&c))
    }

    pub fn invalid(format: &'static str, reason: impl Into<String>) -> Self {
        Self::Invalid {
            format,
            reason: reason.into(),
        }
    }
}
