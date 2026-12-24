//! Application layer: everything an interface needs, with no interface in it.

pub mod android;
pub mod backup;
pub mod database;
mod deleted;
pub mod jobs;
pub mod query;
pub mod session;
pub mod storage;
pub mod table;

pub use jobs::{Ctx, ExportSummary, Failed, JobStatus, Jobs, Outcome};
pub use query::{Item, Preview, Query, ResultPage};
pub use session::{Session, Sessions};

use serde::Serialize;

/// An error as an interface sees it: a stable code and a readable message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fault {
    pub code: &'static str,
    pub message: String,
}

pub type Result<T, E = Fault> = std::result::Result<T, E>;

impl Fault {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Fault {}

impl From<rescue_core::Error> for Fault {
    fn from(e: rescue_core::Error) -> Self {
        use rescue_core::Error as E;
        let code = match &e {
            E::Cancelled => "cancelled",
            E::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied => "permission",
            E::Unsupported(_) => "unsupported",
            E::DestinationOnSource(_) => "destination",
            _ => "failed",
        };
        Self::new(code, e.to_string())
    }
}
impl From<std::io::Error> for Fault {
    fn from(e: std::io::Error) -> Self {
        rescue_core::Error::from(e).into()
    }
}
impl From<device_manager::Error> for Fault {
    fn from(e: device_manager::Error) -> Self {
        match e {
            e if e.is_permission_error() => Self::new("permission", e.to_string()),
            device_manager::Error::Core(e) => e.into(),
            e => Self::new("failed", e.to_string()),
        }
    }
}
