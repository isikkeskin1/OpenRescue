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
    pub fn invalid(format: &'static str, reason: impl Into<String>) -> Self {
        Self::Invalid {
            format,
            reason: reason.into(),
        }
    }
}
