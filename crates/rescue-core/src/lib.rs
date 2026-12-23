//! Shared model for every OpenRescue engine.
//!
//! Recovery media is only reachable through [`Source`], which cannot write.

pub mod artifact;
pub mod error;
pub mod export;
pub mod job;
pub mod source;

pub use artifact::*;
pub use error::{Error, Result};
pub use export::{ExportOutcome, Exporter, sanitize_component};
pub use job::{Job, Progress};
pub use source::{FileSource, MemorySource, Source, Window};
