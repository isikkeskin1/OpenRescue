//! Fault-tolerant discovery, decryption and extraction of iPhone and iPad
//! backups made by iOS 10 and later.
//!
//! The backup folder is only ever read. Databases inside it are copied to a
//! private temporary folder before SQLite sees them, because SQLite creates
//! files beside a database even when it opens it read-only.
//!
//! Everything here has been tested with synthetic backups only.

mod backup;
mod bplist;
mod crypto;
mod discover;
mod error;
mod keybag;
mod manifest;
mod parsers;
mod reconstruct;
mod sniff;
mod sql;
mod stale;
#[cfg(test)]
mod testkit;
#[cfg(test)]
mod tests;

pub use backup::{Backup, BackupFile, FileFilter, FileIssue, MAX_READ, ScanSummary, VerifyReport};
pub use discover::{BackupInfo, discover, discover_in};
pub use error::{BackupError, Result};
pub use manifest::Category;
pub use parsers::{
    Attachment, Call, Chat, Contact, ContactValue, ContactValueKind, Message, Messages, Note,
    Parsed, TextSource, parse_calls, parse_contacts, parse_messages, parse_notes,
};
pub use reconstruct::{KnownFile, ReconstructReport, UnnamedFile, extract_unnamed, reconstruct};
pub use sniff::FileKind;
pub use stale::remove_stale_copies;
