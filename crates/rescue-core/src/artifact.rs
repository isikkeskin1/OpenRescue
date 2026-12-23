use serde::{Deserialize, Serialize};

/// Where a recovered item stood when we found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Present and not deleted.
    Existing,
    /// Marked deleted by the filesystem or database, found through what remains.
    Deleted,
    /// A copy held in a backup.
    BackupCopy,
    /// A thumbnail or cached version, not the original.
    Cached,
    /// Found by content alone. Whether it was deleted is unknown.
    Carved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Medium,
    High,
    /// Bytes match an independent checksum or authenticated structure.
    Verified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Integrity {
    Unchecked,
    /// Structure of the content was checked and is complete.
    Valid,
    /// Some of the content is known to be missing or replaced.
    Partial,
    Corrupt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    /// What was read, such as an image file name or a disk.
    pub source: String,
    /// How it was read, such as "disk image" or "backup folder".
    pub acquisition: String,
    /// The technique that found the item.
    pub method: String,
    pub original_path: Option<String>,
    pub state: State,
    pub integrity: Integrity,
    pub confidence: Confidence,
    /// Plain-language reasons behind the state and confidence.
    pub notes: Vec<String>,
}

/// A run of bytes in a source. `offset: None` is a sparse run of zeros.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extent {
    pub offset: Option<u64>,
    pub len: u64,
}

/// Where an artifact's bytes come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    /// Runs in the source, in file order, covering at least `size` bytes.
    Extents(Vec<Extent>),
    /// Small content that is not stored verbatim in the source, such as a
    /// resident NTFS file whose sectors carry fix-up values.
    Inline(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub id: u64,
    pub name: String,
    pub size: u64,
    /// Seconds since the Unix epoch, when known.
    pub modified: Option<i64>,
    pub content: Content,
    pub provenance: Provenance,
}

/// What a scanner found, and what it could not read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanReport {
    pub artifacts: Vec<Artifact>,
    /// Problems and limits the user should know about, in plain language.
    pub warnings: Vec<String>,
}
