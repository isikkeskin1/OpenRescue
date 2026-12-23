use rescue_core::Error as CoreError;

pub type Result<T, E = BackupError> = std::result::Result<T, E>;

/// Why a backup could not be opened or read. Messages never contain secrets.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("this backup is encrypted; enter its backup password")]
    PasswordRequired,
    #[error("the backup password is not correct")]
    WrongPassword,
    #[error("the backup is damaged: {0}")]
    Damaged(String),
    #[error("not supported: {0}")]
    Unsupported(String),
    #[error("this folder is not an iPhone or iPad backup")]
    NotABackup,
    #[error("not a valid backup file id")]
    InvalidId,
    #[error("the backup index has no such file")]
    NotInManifest,
    #[error("the backup lists this file, but it is missing from the folder")]
    MissingOnDisk,
    /// Includes cancellation and I/O failures.
    #[error(transparent)]
    Core(#[from] CoreError),
}

impl BackupError {
    pub(crate) fn damaged(why: impl Into<String>) -> Self {
        Self::Damaged(why.into())
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Core(CoreError::Cancelled))
    }
}

impl From<std::io::Error> for BackupError {
    fn from(e: std::io::Error) -> Self {
        Self::Core(e.into())
    }
}

impl From<rusqlite::Error> for BackupError {
    fn from(e: rusqlite::Error) -> Self {
        // Only the code is kept: full messages can quote database content.
        let code = e.sqlite_error_code();
        Self::Damaged(match code {
            Some(c) => format!("a database could not be read ({c:?})"),
            None => "a database holds values of an unexpected kind".into(),
        })
    }
}
